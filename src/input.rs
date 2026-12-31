//! Blocking input producer. All reads and temporary file operations run off the
//! async runtime. A closed job channel stops enumeration of a Cartesian product.
pub(crate) mod length;
mod pipe;

use crate::field_regex::FieldRegex;
use crate::model::{InputOptions, Job, Payload, Source, SourceKind};
use crate::template::length::Layout;
use anyhow::{Context, Result, bail, ensure};
use rand::seq::SliceRandom;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};
use tempfile::SpooledTempFile;
use tokio::sync::{
    mpsc::{Receiver, Sender},
    oneshot,
};

type Row = Vec<Vec<u8>>;

pub(crate) fn spool(limit: usize, tmpdir: Option<&Path>) -> SpooledTempFile {
    match tmpdir {
        Some(dir) => SpooledTempFile::new_in(limit, dir),
        None => SpooledTempFile::new(limit),
    }
}

/// Check input syntax before opening logs or reading any source.
pub(crate) fn validate_options(opts: &InputOptions, tee: bool) -> Result<()> {
    Columns::new(opts)?;
    if opts.pipe || opts.pipepart {
        pipe::validate_options(opts, tee)?;
    }
    Ok(())
}

pub(crate) fn validate_group_by(opts: &InputOptions) -> Result<()> {
    pipe::validate_group_by(opts)
}

pub(crate) fn validate_distribution(opts: &InputOptions) -> Result<()> {
    pipe::validate_distribution(opts)
}

struct Jobs {
    tx: Sender<Job>,
    seq: usize,
    headers: Arc<HashMap<String, usize>>,
}

impl Jobs {
    fn send(&mut self, args: Row, payload: Option<Payload>) -> bool {
        self.seq += 1;
        self.send_to(self.seq, args, payload)
    }

    // A sequence of zero is an internal scheduling barrier. It never gets
    // rendered as a command or included in a progress or resume count.
    fn send_to(&self, seq: usize, args: Row, payload: Option<Payload>) -> bool {
        self.tx
            .blocking_send(Job {
                seq,
                headers: self.headers.clone(),
                args,
                payload,
            })
            .is_ok()
    }
}

/// Counts argument jobs only when the caller needs the total in advance.
/// Run on a dedicated blocking thread, separate from the input producer.
pub(crate) fn count_jobs(
    mut rx: Receiver<Job>,
    tx: Sender<Job>,
    mut total: oneshot::Sender<usize>,
    tmpdir: Option<&Path>,
) -> Result<()> {
    let mut replay = Replay::new(tmpdir);
    let mut first_headers = None;
    let mut count = 0;
    // The upstream reader can remain blocked on an open stdin indefinitely.
    // Wake immediately when the consumer leaves, releasing the spool file.
    tokio::runtime::Builder::new_current_thread()
        .build()?
        .block_on(async {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    _ = total.closed() => break,
                    next = rx.recv() => next,
                };
                let Some(job) = next else { break };
                ensure!(
                    job.payload.is_none(),
                    "Pre-counting jobs is unavailable with --pipe or --pipe-part"
                );
                first_headers.get_or_insert(job.headers);
                count += usize::from(job.seq != 0);
                replay.data.write_all(&job.seq.to_le_bytes())?;
                replay.push(&job.args)?;
            }
            Ok::<_, anyhow::Error>(())
        })?;
    if tx.is_closed() || total.send(count).is_err() {
        return Ok(());
    }
    let jobs = Jobs {
        tx,
        seq: 0,
        headers: first_headers.unwrap_or_default(),
    };
    replay.rewind()?;
    for _ in 0..replay.len {
        let seq = replay.number()?;
        if !jobs.send_to(seq, replay.read_row()?, None) {
            break;
        }
    }
    Ok(())
}

pub fn produce(mut opts: InputOptions, tx: Sender<Job>) -> Result<()> {
    validate_group_by(&opts)?;
    validate_distribution(&opts)?;
    ensure!(
        opts.group_by.is_none() || opts.pipe || opts.pipepart,
        "--group-by requires pipe input"
    );
    let mut jobs = Jobs {
        tx,
        seq: 0,
        headers: Arc::default(),
    };
    let mut sources = std::mem::take(&mut opts.sources);
    if sources.is_empty() {
        sources.push(Source {
            kind: SourceKind::Stdin,
            linked: false,
        });
    }
    if opts.pipepart || opts.pipe {
        return pipe::run(&opts, sources, &mut jobs);
    }
    // The reference tests the truth of the EOF marker before comparing.
    if matches!(opts.eof.as_deref(), Some(b"" | b"0")) {
        opts.eof = None;
    }
    let columns = Columns::new(&opts)?;
    let mut groups: Vec<Vec<Table>> = Vec::new();
    let mut first_column = 1;
    for (idx, source) in sources.into_iter().enumerate() {
        if idx == 0 || !(source.linked || opts.link) {
            groups.push(Vec::new());
        }
        let file_name = match &source.kind {
            SourceKind::File(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        };
        // These consume physical input before -r, -E or CSV decoding. In
        // particular a blank first line must not eat the next data record.
        let mut input = BufReader::new(reader(source.kind, &columns.sep)?);
        if idx == 0 && opts.skip_first_line {
            read_record(&mut input, &columns.sep, &mut Vec::new())?;
        }
        if let Some(header) = opts.header.as_deref() {
            let headers = Arc::make_mut(&mut jobs.headers);
            if header == "0" {
                if let Some(name) = file_name {
                    headers.insert(name, first_column);
                }
                first_column += 1;
            } else {
                for name in columns.read_header(&mut input)? {
                    headers.insert(String::from_utf8_lossy(&name).into_owned(), first_column);
                    first_column += 1;
                }
            }
        }
        groups
            .last_mut()
            .unwrap()
            .push(Table::new(input, &opts, &columns));
    }

    // The final count is unknown until after batching. Reserve enough
    // digits for any usize when the command contains {##} or {0#}.
    let mut template = opts.sizing_template.take().unwrap_or_default();
    template.total_jobs.get_or_insert(usize::MAX);
    let words = template
        .command
        .iter()
        .map(|w| crate::raw(w))
        .collect::<Vec<_>>();
    let example = Job {
        seq: 1,
        args: vec![],
        headers: jobs.headers.clone(),
        payload: None,
    };
    let mut batch = Batch {
        layout: Layout::new(&template, &example, &opts, &words)?,
        limit: length::limit(opts.max_chars, &template),
        size: None,
        rows: Vec::new(),
        retained: 0,
    };
    let mut shuffled = Vec::new();
    let mut replay = Replay::new(opts.tmpdir.as_deref());
    let sender = jobs.tx.clone();
    // GNU shuffles the records, including barriers, before job packing.
    let mut pack = |row: Row| -> Result<bool> {
        if is_milestone(&row, &opts) {
            batch.finish(&opts, &mut jobs);
            return Ok(jobs.send_to(0, Vec::new(), None));
        }
        batch.add(row, &opts, &mut jobs)
    };
    let mut receive = |row: Row| -> Result<bool> {
        if opts.shuf {
            // Shuffle offsets, keeping only one u64 per row in memory.
            shuffled.push(replay.data.stream_position()?);
            replay.push(&row)?;
            Ok(!sender.is_closed())
        } else {
            pack(row)
        }
    };
    if opts.link && groups[0].len() > 1 {
        linked(&mut groups[0], &opts, &columns, &mut receive)?;
    } else {
        product(&mut groups, &opts, &columns, &mut receive)?;
    }
    if opts.shuf {
        shuffled.shuffle(&mut rand::rng());
        for pos in shuffled {
            replay.data.seek(SeekFrom::Start(pos))?;
            let row = replay.read_row()?;
            if !pack(row)? {
                return Ok(());
            }
        }
    }
    batch.finish(&opts, &mut jobs);
    Ok(())
}

fn reader(kind: SourceKind, sep: &[u8]) -> Result<Box<dyn Read>> {
    Ok(match kind {
        SourceKind::Stdin => Box::new(io::stdin()),
        SourceKind::File(path) => {
            Box::new(File::open(&path).with_context(|| format!("Cannot open {}", path.display()))?)
        }
        SourceKind::Values(values) => {
            // ::: has the same delimiter semantics as a file, including
            // embedded delimiters and a terminating delimiter on every value.
            let mut data = Vec::new();
            for value in values {
                data.extend_from_slice(&value);
                data.extend_from_slice(sep);
            }
            Box::new(Cursor::new(data))
        }
    })
}

struct Columns {
    sep: Vec<u8>,
    csv_delimiter: Option<u8>,
    split: Option<FieldRegex>,
    left: bool,
    right: bool,
}

impl Columns {
    fn new(opts: &InputOptions) -> Result<Self> {
        let sep = opts.delimiter.clone().unwrap_or_else(|| vec![b'\n']);
        let colsep = opts
            .colsep
            .as_deref()
            .or_else(|| (opts.header.is_some() && !opts.csv).then_some("\t"));
        let split = match colsep {
            Some(re) if !opts.csv => Some(FieldRegex::new(re, false).context("Invalid --colsep")?),
            _ => None,
        };
        let csv_delimiter = if opts.csv {
            ensure!(sep.len() == 1, "--csv requires a single-byte delimiter");
            Some(match colsep {
                None => b',',
                Some("\\t") => b'\t',
                Some(s) if s.len() == 1 => s.as_bytes()[0],
                _ => bail!("--csv requires a single-byte --colsep"),
            })
        } else {
            None
        };
        let trim = opts
            .trim
            .as_deref()
            .unwrap_or(if colsep.is_some() { "lr" } else { "n" });
        ensure!(
            matches!(trim, "l" | "r" | "lr" | "rl" | "n"),
            "Invalid --trim {trim}"
        );
        Ok(Self {
            sep,
            csv_delimiter,
            split,
            left: trim.contains('l'),
            right: trim.contains('r'),
        })
    }

    fn read_header(&self, input: &mut impl BufRead) -> Result<Row> {
        let mut line = Vec::new();
        if !read_record(input, &self.sep, &mut line)? {
            return Ok(Vec::new());
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        // GNU interprets header names literally, including any CSV quotes.
        let mut names = match self.csv_delimiter {
            Some(delim) => line.split(|&b| b == delim).map(<[u8]>::to_vec).collect(),
            None => self.fields(line)?,
        };
        while names.last().is_some_and(Vec::is_empty) {
            names.pop();
        }
        Ok(names)
    }

    fn clean(&self, mut v: &[u8]) -> Vec<u8> {
        if self.left {
            v = v.trim_ascii_start();
        }
        if self.right {
            v = v.trim_ascii_end();
        }
        v.to_vec()
    }

    fn fields(&self, buf: Vec<u8>) -> Result<Row> {
        let Some(re) = &self.split else {
            return Ok(if self.left || self.right {
                vec![self.clean(&buf)]
            } else {
                vec![buf]
            });
        };
        let mut row = Vec::new();
        visit_fields(re, &buf, |_, value| {
            row.push(self.clean(value));
            None::<()>
        })?;
        Ok(row)
    }
}

// Perl split /pattern/, $line, -1 retains trailing empty fields and inserts
// captures. Stop at the requested column when routing a potentially huge row.
fn visit_fields<'a, T>(
    re: &FieldRegex,
    buf: &'a [u8],
    mut visit: impl FnMut(usize, &'a [u8]) -> Option<T>,
) -> Result<Option<T>> {
    use std::ops::Range;
    let mut start = 0;
    let mut index = 0;
    let mut separator =
        |range: Range<usize>, captures: &mut dyn Iterator<Item = Option<Range<usize>>>| {
            if range.end == 0 {
                return None;
            }
            let field = &buf[start..range.start];
            start = range.end;
            for value in
                std::iter::once(field).chain(captures.map(|m| m.map_or(&[][..], |r| &buf[r])))
            {
                if let Some(result) = visit(index, value) {
                    return Some(result);
                }
                index += 1;
            }
            None
        };
    match re {
        FieldRegex::Simple(re) if re.captures_len() == 1 => {
            for m in re.find_iter(buf) {
                if let Some(value) = separator(m.range(), &mut std::iter::empty()) {
                    return Ok(Some(value));
                }
            }
        }
        FieldRegex::Simple(re) => {
            for captures in re.captures_iter(buf) {
                if let Some(value) = separator(
                    captures.get(0).unwrap().range(),
                    &mut captures.iter().skip(1).map(|m| m.map(|v| v.range())),
                ) {
                    return Ok(Some(value));
                }
            }
        }
        FieldRegex::Fancy(re) => {
            for captures in re.captures_iter(buf) {
                let captures = captures.context("--colsep match failed")?;
                if let Some(value) = separator(
                    captures.get(0).unwrap().range(),
                    &mut captures.iter().skip(1).map(|m| m.map(|v| v.range())),
                ) {
                    return Ok(Some(value));
                }
            }
        }
    }
    Ok(visit(index, &buf[start..]))
}

// The csv crate skips blank lines. GNU instead counts a blank record as
// one empty argument, which matters for {#} and sequence-based resumption.
// Frame one logical record at a time, applying -r and -E to the original
// bytes before quoting the blank records for the streaming CSV decoder.
struct CsvInput {
    input: BufReader<Box<dyn Read>>,
    record: Cursor<Vec<u8>>,
    sep: u8,
    delimiter: u8,
    eof: Option<Vec<u8>>,
    skip_empty: bool,
    continue_lines: bool,
}

// The csv decoder accepts stray quotes. Validate only framing here and let
// the decoder handle the actual fields, including escapes and binary data.
fn csv_quoted(line: &[u8], delimiter: u8, mut quoted: bool) -> io::Result<bool> {
    let mut special = memchr::memchr2_iter(b'"', b'\r', line);
    while let Some(i) = special.next() {
        if line[i] == b'\r' {
            if quoted {
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bare CR in CSV field",
            ));
        }
        if quoted && line.get(i + 1) == Some(&b'"') {
            special.next(); // Escaped double quote.
            continue;
        }
        if quoted && line.get(i + 1).is_some_and(|&b| b != delimiter)
            || !quoted && i != 0 && line[i - 1] != delimiter
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected quote in CSV field",
            ));
        }
        quoted = !quoted;
    }
    Ok(quoted)
}

impl Read for CsvInput {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() || self.record.position() < self.record.get_ref().len() as u64 {
            return self.record.read(dst);
        }
        self.record.set_position(0);
        let buf = self.record.get_mut();
        buf.clear();
        let mut quoted = false;
        loop {
            let start = buf.len();
            if self.input.read_until(self.sep, buf)? == 0 {
                if quoted {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unterminated quoted CSV field",
                    ));
                }
                if buf.is_empty() {
                    return Ok(0);
                }
                break;
            }
            // Strip the terminator for validation only. Preserve embedded
            // newlines (including CRLF) inside a quoted field.
            let part = &buf[start..];
            let line = if self.sep == b'\n' {
                part.strip_suffix(b"\r\n")
                    .or_else(|| part.strip_suffix(b"\n"))
            } else {
                part.strip_suffix(&[self.sep])
            }
            .unwrap_or(part);
            quoted = csv_quoted(line, self.delimiter, quoted)?;
            if quoted {
                continue;
            }
            buf.truncate(start + line.len());
            if self.eof.as_deref() == Some(buf.as_slice()) {
                return Ok(0);
            }
            if self.skip_empty && buf.trim_ascii().is_empty() {
                buf.clear();
                continue;
            }
            if self.continue_lines && buf.last().is_some_and(|c| matches!(c, b' ' | b'\t')) {
                continue;
            }
            if buf.is_empty() {
                buf.extend_from_slice(b"\"\"");
            }
            buf.push(self.sep);
            break;
        }
        self.record.read(dst)
    }
}

enum Records {
    Delimited(BufReader<Box<dyn Read>>),
    Csv(Box<csv::Reader<CsvInput>>),
}

struct Table {
    records: Records,
    done: bool,
    replay: Replay,
}

impl Table {
    fn new(input: BufReader<Box<dyn Read>>, opts: &InputOptions, cols: &Columns) -> Self {
        let records = if let Some(sep) = cols.csv_delimiter {
            let mut builder = csv::ReaderBuilder::new();
            builder.has_headers(false).flexible(true).delimiter(sep);
            if cols.sep != b"\n" {
                builder.terminator(csv::Terminator::Any(cols.sep[0]));
            }
            Records::Csv(Box::new(builder.from_reader(CsvInput {
                input,
                record: Cursor::default(),
                sep: cols.sep[0],
                delimiter: sep,
                eof: opts.eof.clone(),
                skip_empty: opts.skip_empty,
                continue_lines: opts.max_lines.is_some(),
            })))
        } else {
            Records::Delimited(input)
        };
        Self {
            records,
            done: false,
            replay: Replay::new(opts.tmpdir.as_deref()),
        }
    }

    fn record(&mut self, opts: &InputOptions, cols: &Columns) -> Result<Option<Row>> {
        while !self.done {
            match &mut self.records {
                Records::Csv(r) => {
                    let mut record = csv::ByteRecord::new();
                    if !r.read_byte_record(&mut record)? {
                        break;
                    }
                    return Ok(Some(record.iter().map(|s| cols.clean(s)).collect()));
                }
                Records::Delimited(r) => {
                    let mut buf = Vec::new();
                    if !read_record(r, &cols.sep, &mut buf)? {
                        break;
                    }
                    if opts.eof.as_deref() == Some(&buf) {
                        break;
                    }
                    if opts.skip_empty && buf.trim_ascii().is_empty() {
                        continue;
                    }
                    if opts.max_lines.is_some() {
                        while buf.last().is_some_and(|c| matches!(c, b' ' | b'\t')) {
                            if !read_record(r, &cols.sep, &mut buf)? {
                                break;
                            }
                        }
                    }
                    return Ok(Some(cols.fields(buf)?));
                }
            }
        }
        self.done = true;
        Ok(None)
    }

    fn next(&mut self, opts: &InputOptions, cols: &Columns, cache: bool) -> Result<Option<Row>> {
        if self.done {
            return Ok(self.replay.read()?);
        }
        let row = self.record(opts, cols)?;
        if cache && let Some(row) = &row {
            self.replay.push(row)?;
        }
        Ok(row)
    }
}

fn read_record(input: &mut impl BufRead, sep: &[u8], out: &mut Vec<u8>) -> io::Result<bool> {
    if sep.is_empty() {
        return Ok(input.read_to_end(out)? != 0);
    }
    let start = out.len();
    loop {
        let n = input.read_until(*sep.last().unwrap(), out)?;
        if n == 0 {
            return Ok(out.len() > start);
        }
        if out[start..].ends_with(sep) {
            out.truncate(out.len() - sep.len());
            return Ok(true);
        }
    }
}

// Inner dimensions and cycling --link sources need replay. Never retain the
// Cartesian product, and spill large individual sources to anonymous files.
struct Replay {
    data: SpooledTempFile,
    len: usize,
    remaining: usize,
}

impl Replay {
    fn new(tmpdir: Option<&Path>) -> Self {
        Self {
            data: spool(1 << 20, tmpdir),
            len: 0,
            remaining: 0,
        }
    }

    fn push(&mut self, row: &Row) -> io::Result<()> {
        self.data.write_all(&row.len().to_le_bytes())?;
        for field in row {
            self.data.write_all(&field.len().to_le_bytes())?;
            self.data.write_all(field)?;
        }
        self.len += 1;
        Ok(())
    }

    fn rewind(&mut self) -> io::Result<()> {
        self.data.rewind()?;
        self.remaining = self.len;
        Ok(())
    }

    fn number(&mut self) -> io::Result<usize> {
        let mut bytes = [0u8; size_of::<usize>()];
        self.data.read_exact(&mut bytes)?;
        Ok(usize::from_le_bytes(bytes))
    }

    fn read(&mut self) -> io::Result<Option<Row>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        self.read_row().map(Some)
    }

    fn read_row(&mut self) -> io::Result<Row> {
        let n = self.number()?;
        let mut row = Vec::with_capacity(n);
        for _ in 0..n {
            let mut field = vec![0; self.number()?];
            self.data.read_exact(&mut field)?;
            row.push(field);
        }
        Ok(row)
    }
}

// --link recycles shorter inputs. :::+ instead zips just its own group and
// stops at its shortest source. Cartesian ordering is rightmost-fastest.
fn linked(
    tables: &mut [Table],
    opts: &InputOptions,
    cols: &Columns,
    emit: &mut impl FnMut(Row) -> Result<bool>,
) -> Result<()> {
    loop {
        let mut row = Vec::new();
        let mut fresh = false;
        let mut missing = false;
        for table in tables.iter_mut() {
            if let Some(fields) = table.next(opts, cols, true)? {
                fresh |= !table.done;
                row.extend(fields);
            } else {
                table.replay.rewind()?;
                if let Some(fields) = table.replay.read()? {
                    row.extend(fields);
                } else {
                    missing = true;
                }
            }
        }
        if !fresh {
            return Ok(());
        }
        ensure!(!missing, "--link cannot recycle an empty input source");
        if !emit(row)? {
            return Ok(());
        }
    }
}

fn product(
    groups: &mut [Vec<Table>],
    opts: &InputOptions,
    cols: &Columns,
    emit: &mut impl FnMut(Row) -> Result<bool>,
) -> Result<()> {
    if groups.len() == 1 && groups[0].len() == 1 {
        while let Some(row) = groups[0][0].record(opts, cols)? {
            if !emit(row)? {
                break;
            }
        }
        return Ok(());
    }
    let mut parts = vec![Row::new(); groups.len()];
    let mut idx = 0;
    let mut any_input = false;
    loop {
        let mut fields = Row::new();
        let mut available = true;
        for table in &mut groups[idx] {
            if let Some(row) = table.next(opts, cols, idx != 0)? {
                any_input = true;
                fields.extend(row);
            } else if parts[idx].is_empty() {
                // GNU supplies an initial empty argument for an empty
                // dimension, but never emits a job if all sources are empty.
                fields.push(vec![]);
            } else {
                available = false;
                break;
            }
        }
        if available {
            parts[idx] = fields;
            if is_milestone(&parts[idx], opts) {
                // An outer marker separates whole subproducts, so no need
                // to generate the same empty barrier once per inner row.
                if !emit(parts[idx].clone())? {
                    return Ok(());
                }
            } else if idx + 1 == groups.len() {
                if !any_input || !emit(parts.concat())? {
                    return Ok(());
                }
            } else {
                idx += 1;
            }
        } else if idx == 0 {
            return Ok(());
        } else {
            // GNU appends a milestone to each input dimension when cycling
            // a Cartesian product, including runs without a final marker.
            if let Some(marker) = &opts.milestone
                && !emit(vec![marker.clone()])?
            {
                return Ok(());
            }
            for table in &mut groups[idx] {
                table.done = true;
                table.replay.rewind()?;
            }
            parts[idx].clear();
            idx -= 1;
        }
    }
}

fn is_milestone(row: &Row, opts: &InputOptions) -> bool {
    opts.milestone
        .as_ref()
        .is_some_and(|marker| row.contains(marker))
}

struct Batch<'a> {
    layout: Layout<'a>,
    limit: isize,
    size: Option<usize>,
    rows: Vec<Row>,
    retained: usize,
}

impl Batch<'_> {
    fn add(&mut self, mut row: Row, opts: &InputOptions, jobs: &mut Jobs) -> Result<bool> {
        let count = opts.max_args.or(opts.max_lines);
        if count == Some(0) {
            row.clear();
        }
        let single = !opts.xargs && count.unwrap_or(1) <= 1;
        if single && self.layout.fits(&row, self.limit) {
            return Ok(jobs.send(row, None));
        }

        // A tiny replacement can hide a large original input, e.g. {/}
        // after a long directory. Keep retained data bounded as well.
        let bytes = row
            .iter()
            .map(|arg| arg.len() + size_of::<Vec<u8>>())
            .sum::<usize>();
        let full = count.is_some_and(|n| self.rows.len() >= n.max(1))
            || self.retained + bytes > 8 * 1024 * 1024;
        if full && !self.rows.is_empty() && !self.flush(jobs) {
            return Ok(false);
        }
        let mut job = Job {
            seq: jobs.seq + 1,
            args: row,
            headers: jobs.headers.clone(),
            payload: None,
        };
        let limit = self.limit.max(0) as usize;
        let mut size = self.layout.append(self.size, &job)?;
        if size >= limit && !self.rows.is_empty() {
            // Retry this row on its own before reporting an oversized job.
            if !self.flush(jobs) {
                return Ok(false);
            }
            job.seq = jobs.seq + 1;
            size = self.layout.append(None, &job)?;
        }
        if size >= limit {
            let mut sample = vec![];
            for (i, arg) in job.args.iter().enumerate() {
                if i > 0 {
                    sample.push(b' ');
                }
                sample.extend_from_slice(&arg[..arg.len().min(51 - sample.len())]);
                if sample.len() > 50 {
                    break;
                }
            }
            if sample.len() > 50 {
                sample.truncate(50);
                sample.extend_from_slice(b"...");
            }
            return Err(crate::compat::Diagnostic(format!(
                "Command line too long ({size} >= {}) at input 0: {}",
                self.limit,
                String::from_utf8_lossy(&sample),
            ))
            .into());
        }
        if single {
            return Ok(jobs.send(job.args, None));
        }
        self.size = Some(size);
        self.retained += bytes;
        self.rows.push(job.args);
        // In -m/-X mode GNU balances the final batch across the job slots,
        // even if that batch happens to be the exact size of -n.
        Ok(
            if !opts.xargs && count.is_some_and(|n| self.rows.len() >= n) {
                self.flush(jobs)
            } else {
                !jobs.tx.is_closed()
            },
        )
    }

    fn flush(&mut self, jobs: &mut Jobs) -> bool {
        self.size = None;
        self.retained = 0;
        jobs.send(self.rows.drain(..).flatten().collect(), None)
    }

    fn finish(&mut self, opts: &InputOptions, jobs: &mut Jobs) {
        if self.rows.is_empty() {
            return;
        }
        if opts.xargs {
            let n = self.rows.len().div_ceil(opts.jobs.max(1));
            for chunk in self.rows.chunks(n) {
                if !jobs.send(chunk.concat(), None) {
                    break;
                }
            }
            self.rows.clear();
            self.size = None;
            self.retained = 0;
        } else {
            self.flush(jobs);
        }
    }
}

#[cfg(test)]
mod tests;
