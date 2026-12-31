//! Stream byte blocks to workers. --pipe cuts *before* an incomplete final
//! record; --pipe-part seeks forward from a nominal offset to the next split.
mod distribute;
mod group;
mod timed;
use super::{InputOptions, Jobs, Payload, Source, SourceKind, spool};
use anyhow::{Context, Result, bail, ensure};
use bytes::{Bytes, BytesMut};
pub(super) use distribute::validate_distribution;
pub(super) use group::validate_group_by;
use memchr::{memchr2_iter, memmem};
use regex::bytes::{Regex, RegexBuilder};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};
use tempfile::{SpooledData, SpooledTempFile};

const DEFAULT_BLOCK: usize = 1 << 20;
const IN_MEMORY: usize = 8 << 20;
const READ_SIZE: usize = 64 << 10;

fn spill_file(opts: &InputOptions) -> io::Result<File> {
    match &opts.tmpdir {
        Some(dir) => tempfile::tempfile_in(dir),
        None => tempfile::tempfile(),
    }
}

fn validate_part_counts(opts: &InputOptions) -> Result<()> {
    ensure!(
        opts.group_by.is_some() || (opts.max_args.is_none() && opts.max_lines.is_none()),
        "--pipe-part is incompatible with -N/-n/-L"
    );
    Ok(())
}

pub(super) fn validate_options(opts: &InputOptions, tee: bool) -> Result<()> {
    if opts.pipepart {
        let files = opts
            .sources
            .iter()
            .filter(|s| matches!(s.kind, SourceKind::File(_)))
            .count();
        if tee {
            ensure!(
                files > 0,
                "--pipe-part --tee requires a file via -a or ::::"
            );
        } else {
            validate_part_counts(opts)?;
            ensure!(
                files > 0 && files == opts.sources.len(),
                "--pipe-part requires seekable files supplied with -a or ::::"
            );
        }
    } else if opts.sources.len() > 1 {
        ensure!(
            !opts
                .sources
                .iter()
                .any(|s| matches!(s.kind, SourceKind::Stdin)),
            "Cannot use stdin for both --pipe and an argument source"
        );
    }
    if !tee {
        Boundary::new(opts)?;
        if let Some(spec) = opts.header.as_deref()
            && spec != ":"
            && spec.parse::<usize>().is_err()
        {
            header_regex(spec)?;
        }
    }
    Ok(())
}

pub(super) fn run(opts: &InputOptions, sources: Vec<Source>, jobs: &mut Jobs) -> Result<()> {
    if opts.pipepart {
        return parts(opts, sources, jobs, &Boundary::new(opts)?);
    }
    let mut args = None;
    if !matches!(
        &sources[..],
        [Source {
            kind: SourceKind::Stdin,
            ..
        }]
    ) {
        ensure!(
            !sources.iter().any(|s| matches!(s.kind, SourceKind::Stdin)),
            "Cannot use stdin for both --pipe and an argument source"
        );
        // With --pipe, ::: and -a provide replacement arguments, while the
        // payload still comes from stdin. Keep this queue bounded as well.
        let mut params = opts.clone();
        params.pipe = false;
        params.group_by = None;
        params.shard = None;
        params.bin = None;
        params.block_timeout = None;
        params.header = None;
        params.skip_first_line = false;
        params.sources = sources;
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let join = std::thread::spawn(move || super::produce(params, tx));
        args = Some((rx, join));
    }
    let mut input = BufReader::with_capacity(READ_SIZE, io::stdin());
    if let Some(column) = opts.bin.as_deref().or(opts.shard.as_deref()) {
        let mut rows = vec![];
        if let Some((mut rx, join)) = args {
            while let Some(job) = rx.blocking_recv() {
                ensure!(
                    rows.len() < opts.jobs,
                    "--bin or --shard has more arguments than job slots"
                );
                rows.push(job.args);
            }
            join.join()
                .map_err(|_| anyhow::anyhow!("argument reader panicked"))??;
        }
        return distribute::route(input, opts, column, jobs, rows);
    }
    let boundary = Boundary::new(opts)?;
    let header = header(&mut input, opts)?;
    // Negative blocks require the full length before any split. Pauses
    // while spooling that input are not errors or block boundaries.
    let input: Box<dyn Read> = if let Some(timeout) = opts.block_timeout
        && opts.blocks_per_job.is_none()
    {
        // GNU truncates fractional durations to whole seconds.
        Box::new(timed::TimedInput::new(
            input,
            std::time::Duration::from_secs(timeout.as_secs()),
        )?)
    } else {
        Box::new(input)
    };
    let mut read_error = None;
    let result = stream(input, opts, &boundary, &header, |chunk| {
        // An empty, stripped block still occupies a position in GNU's
        // sequence and in :::, but must not launch a child. Persistent
        // workers get one argument per worker, never per empty write.
        let empty = matches!(&chunk, Payload::Bytes(b) if b.is_empty());
        if empty && opts.round_robin {
            return true;
        }
        let row = match args.as_mut().and_then(|(rx, _)| rx.blocking_recv()) {
            Some(job) => job.args,
            None => {
                if let Some((_, join)) = args.take()
                    && let Err(e) = join
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("argument reader panicked")))
                {
                    read_error = Some(e);
                    return false;
                }
                Vec::new()
            }
        };
        if empty {
            jobs.seq += 1;
            return !jobs.tx.is_closed();
        }
        jobs.send(row, Some(chunk))
    });
    if let Some(e) = read_error {
        return Err(e);
    }
    if let Some((rx, join)) = args {
        drop(rx);
        join.join()
            .map_err(|_| anyhow::anyhow!("argument reader panicked"))??;
    }
    result
}

fn header_regex(spec: &str) -> Result<Regex> {
    RegexBuilder::new(&format!(r"\A(?:{spec})"))
        .unicode(false)
        .build()
        .context("Invalid --header")
}

fn header(src: &mut impl BufRead, opts: &InputOptions) -> Result<Vec<u8>> {
    if opts.skip_first_line {
        src.skip_until(b'\n')?;
    }
    let by_name = opts
        .group_by
        .as_ref()
        .is_some_and(|s| s.parse::<usize>().is_err());
    let Some(spec) = opts.header.as_deref().or(by_name.then_some(":")) else {
        return Ok(Vec::new());
    };
    let mut buf = vec![];
    if let Ok(n) = (if spec == ":" { "1" } else { spec }).parse::<usize>() {
        for _ in 0..n {
            if src
                .by_ref()
                .take((IN_MEMORY + 1 - buf.len()) as u64)
                .read_until(b'\n', &mut buf)?
                == 0
            {
                break;
            }
            ensure!(
                buf.len() <= IN_MEMORY,
                "Pipe header exceeds {IN_MEMORY} bytes"
            );
        }
    } else {
        let re = header_regex(spec)?;
        loop {
            let bytes = src.fill_buf()?;
            let n = bytes.len().min(IN_MEMORY - buf.len());
            if n == 0 {
                bail!("Input does not match --header within {IN_MEMORY} bytes");
            }
            let prev = buf.len();
            buf.extend_from_slice(&bytes[..n]);
            if let Some(m) = re.find(&buf) {
                let end = m.end();
                ensure!(end >= prev, "Invalid --header match");
                src.consume(end - prev);
                buf.truncate(end);
                break;
            }
            src.consume(n);
        }
    }
    Ok(buf)
}

enum Boundary {
    Raw,
    Literal {
        marker: Vec<u8>,
        end_len: usize,
    },
    Pattern {
        marker: Regex,
        start: Regex,
        end: Regex,
    },
    Csv,
}

// For both block and record reads, a CSV row ends at a newline outside
// quotes. Keep the parity across reads, including split doubled quotes.
fn csv_newlines<'a>(bytes: &'a [u8], quoted: &'a mut bool) -> impl Iterator<Item = usize> + 'a {
    memchr2_iter(b'"', b'\n', bytes).filter(move |&i| {
        if bytes[i] == b'"' {
            *quoted = !*quoted;
            false
        } else {
            !*quoted
        }
    })
}

// GNU --csv takes precedence over -N/-n, even in combination with -L.
// -L alone still selects the physical-line splitter. Group counts always
// apply to whole runs of equal keys, independent of the field format.
fn csv_blocks(opts: &InputOptions) -> bool {
    opts.csv && opts.group_by.is_none() && (opts.max_args.is_some() || opts.max_lines.is_none())
}

impl Boundary {
    fn new(opts: &InputOptions) -> Result<Self> {
        if opts.csv {
            return Ok(Self::Csv);
        }
        if opts.group_by.is_some() {
            return Ok(Self::Literal {
                marker: vec![b'\n'],
                end_len: 1,
            });
        }
        let (end, start) = (&opts.recend, &opts.recstart);
        if end.is_empty() && start.is_empty() {
            return Ok(Self::Raw);
        }
        if opts.regexp {
            let end = std::str::from_utf8(end)?;
            let start = std::str::from_utf8(start)?;
            let marker = RegexBuilder::new(&format!("({end})(?:{start})"))
                .multi_line(true)
                .unicode(false)
                .build()
                .context("Invalid record separator")?;
            return Ok(Self::Pattern {
                marker,
                start: RegexBuilder::new(&format!(r"\A(?:{start})"))
                    .unicode(false)
                    .build()?,
                end: RegexBuilder::new(&format!(r"(?:{end})\z"))
                    .unicode(false)
                    .build()?,
            });
        }
        Ok(Self::Literal {
            marker: [end.as_slice(), start.as_slice()].concat(),
            end_len: end.len(),
        })
    }

    fn split(&self, buf: &[u8], from: usize, at_zero: bool, quoted: &mut bool) -> Option<usize> {
        match self {
            Self::Raw => Some(buf.len()),
            Self::Literal { marker, end_len } => {
                let pos = from.max(usize::from(*end_len == 0 && !at_zero));
                memmem::find(buf.get(pos..)?, marker).map(|n| pos + n + end_len)
            }
            Self::Pattern { marker, .. } => {
                for m in marker.captures_iter(buf) {
                    let end = m.get(1).unwrap().end();
                    if end != 0 || at_zero {
                        return Some(end);
                    }
                    // A real --recstart at offset zero belongs to this record.
                    // A zero-width match there cannot consume a single byte.
                    if m.get(0).unwrap().is_empty() {
                        break;
                    }
                }
                None
            }
            Self::Csv => csv_newlines(&buf[from..], quoted)
                .next()
                .map(|i| from + i + 1),
        }
    }

    fn strip<'a>(&self, data: &'a [u8], first: bool, last: bool) -> &'a [u8] {
        match self {
            Self::Raw => data,
            Self::Literal { marker, end_len } => {
                let (end, start) = marker.split_at(*end_len);
                let data = if first {
                    data.strip_prefix(start).unwrap_or(data)
                } else {
                    data
                };
                if last {
                    data.strip_suffix(end).unwrap_or(data)
                } else {
                    data
                }
            }
            Self::Pattern { start, end, .. } => {
                let data = if first {
                    &data[start.find(data).map_or(0, |m| m.end())..]
                } else {
                    data
                };
                if last {
                    &data[..end.find(data).map_or(data.len(), |m| m.start())]
                } else {
                    data
                }
            }
            Self::Csv if last => data.strip_suffix(b"\n").unwrap_or(data),
            Self::Csv => data,
        }
    }
}

fn payload(out: SpooledTempFile) -> Result<Payload> {
    match out.into_inner() {
        SpooledData::InMemory(cursor) => Ok(Payload::Bytes(Bytes::from(cursor.into_inner()))),
        SpooledData::OnDisk(mut file) => {
            file.rewind()?;
            Ok(Payload::Spool(file))
        }
    }
}

fn parts(
    opts: &InputOptions,
    sources: Vec<Source>,
    jobs: &mut Jobs,
    boundary: &Boundary,
) -> Result<()> {
    validate_part_counts(opts)?;
    let mut files = Vec::new();
    let mut total = 0u64;
    for src in sources {
        let SourceKind::File(path) = src.kind else {
            bail!("--pipe-part requires seekable files supplied with -a or ::::");
        };
        let meta = path
            .metadata()
            .with_context(|| format!("Cannot open {}", path.display()))?;
        ensure!(meta.is_file(), "{} is not a regular file", path.display());
        total = total.saturating_add(meta.len());
        files.push((path, meta.len()));
    }
    let block = if opts.block == 0 || opts.blocks_per_job.is_some() {
        1 + total / opts.jobs.max(1) as u64 / opts.blocks_per_job.unwrap_or(10).max(1) as u64
    } else {
        opts.block as u64
    };
    for (path, size) in files {
        let mut input = BufReader::with_capacity(READ_SIZE, File::open(&path)?);
        let header = header(&mut input, opts)?;
        if opts.group_by.is_some() {
            // Group keys depend on adjacent complete rows, so scan the file
            // in order and use the same bounded spool as streaming input.
            split(
                input,
                opts,
                boundary,
                &header,
                block as usize,
                None,
                |chunk| jobs.send(Vec::new(), Some(chunk)),
            )?;
            if jobs.tx.is_closed() {
                return Ok(());
            }
            continue;
        }
        let mut offset = input.stream_position()?;
        while offset < size {
            let pos = offset.saturating_add(block).min(size);
            let end = if pos == size || matches!(boundary, Boundary::Raw) {
                pos
            } else if matches!(boundary, Boundary::Csv) {
                // Seeking into a quoted field loses quote parity. Scan once
                // from the previous known CSV boundary instead.
                input.seek(SeekFrom::Start(offset))?;
                csv_boundary(&mut input, offset, pos, size)?
            } else {
                input.seek(SeekFrom::Start(pos))?;
                seek_boundary(&mut input, pos, size, boundary)?
            };
            let len = end - offset;
            let chunk = if header.is_empty() {
                Payload::File {
                    path: path.clone(),
                    offset,
                    len,
                }
            } else {
                let mut out = spool(IN_MEMORY, opts.tmpdir.as_deref());
                out.write_all(&header)?;
                input.seek(SeekFrom::Start(offset))?;
                ensure!(
                    io::copy(&mut input.by_ref().take(len), &mut out)? == len,
                    "Input file truncated"
                );
                payload(out)?
            };
            if !jobs.send(Vec::new(), Some(chunk)) {
                return Ok(());
            }
            offset = end;
        }
    }
    Ok(())
}

fn csv_boundary(input: &mut impl BufRead, mut offset: u64, pos: u64, size: u64) -> Result<u64> {
    let mut quoted = false;
    loop {
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return Ok(size);
        }
        if let Some(i) = csv_newlines(bytes, &mut quoted).find(|&i| offset + i as u64 >= pos) {
            return Ok(offset + i as u64 + 1);
        }
        let n = bytes.len();
        offset += n as u64;
        input.consume(n);
    }
}

fn seek_boundary(
    input: &mut impl BufRead,
    mut offset: u64,
    size: u64,
    boundary: &Boundary,
) -> Result<u64> {
    if let Boundary::Literal { marker, end_len } = boundary
        && marker.len() == 1
        && *end_len == 1
    {
        let n = input.skip_until(marker[0])? as u64;
        return Ok((offset + n).min(size));
    }
    let mut buf = Vec::new();
    loop {
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return Ok(size);
        }
        let n = bytes.len();
        buf.extend_from_slice(bytes);
        input.consume(n);
        if let Some(split) = boundary.split(&buf, 0, true, &mut false) {
            return Ok((offset + split as u64).min(size));
        }
        if let Boundary::Literal { marker, .. } = boundary {
            let keep = marker.len() - 1;
            let remove = buf.len().saturating_sub(keep);
            buf.drain(..remove);
            offset += remove as u64;
        }
        ensure!(
            buf.len() <= IN_MEMORY,
            "Oversized --pipe-part regexp record"
        );
    }
}

fn stream<R: Read>(
    mut input: R,
    opts: &InputOptions,
    boundary: &Boundary,
    header: &[u8],
    emit: impl FnMut(Payload) -> bool,
) -> Result<()> {
    if let Some(per_slot) = opts.blocks_per_job {
        // A negative --block needs the total length. Spool even non-seekable
        // input instead of collecting the entire stream in memory.
        let mut tmp = spill_file(opts)?;
        let len =
            io::copy(&mut input, &mut tmp).context("reading all input for a negative --block")?;
        tmp.rewind()?;
        let parts = (per_slot as u64)
            .saturating_mul(opts.jobs.max(1) as u64)
            .max(1);
        // The last part gets all the remainder. If each nominal part would
        // be empty there is just a single nonempty part at the end.
        let parts = if parts > len { 1 } else { parts };
        let block = (len / parts).max(1) as usize;
        split(
            tmp,
            opts,
            boundary,
            header,
            block,
            Some((parts, len % parts)),
            emit,
        )
    } else {
        let block = if opts.block == 0 {
            DEFAULT_BLOCK
        } else {
            opts.block
        };
        split(input, opts, boundary, header, block, None, emit)
    }
}

fn split<R: Read>(
    mut input: R,
    opts: &InputOptions,
    boundary: &Boundary,
    header: &[u8],
    mut block: usize,
    mut parts: Option<(u64, u64)>,
    mut emit: impl FnMut(Payload) -> bool,
) -> Result<()> {
    let mut buf = BytesMut::new();
    let mut eof = false;
    if opts.group_by.is_none()
        && !opts.skip_empty
        && !opts.remove_rec_sep
        && (opts.csv || (opts.max_args.is_none() && !opts.regexp))
    {
        // The usual path transfers ownership of an entire byte block to the
        // consumer. Only a partial record at the end must be carried forward.
        let mut pending_lines = 0;
        let mut quoted = false;
        loop {
            let old = buf.len();
            let target = match parts.as_mut() {
                Some((0, _)) => old,
                Some((left, remainder)) => {
                    *left -= 1;
                    let extra = if *left == 0 { *remainder as usize } else { 0 };
                    old.saturating_add(block).saturating_add(extra)
                }
                // --block-timeout disables adaptive block growth. While a
                // long record is incomplete, read up to the next multiple.
                None => old.saturating_add(block - old % block),
            };
            if target > IN_MEMORY {
                break;
            }
            if target == old {
                eof = true;
            }
            buf.resize(target, 0);
            let mut used = old;
            while used < target {
                match input.read(&mut buf[used..]) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => used += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e)
                        if e.kind() == io::ErrorKind::TimedOut && opts.block_timeout.is_some() =>
                    {
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            buf.truncate(used);
            if buf.is_empty() {
                if eof {
                    return Ok(());
                }
                continue;
            }
            let end = match boundary {
                Boundary::Csv if csv_blocks(opts) => csv_newlines(&buf[old..], &mut quoted)
                    .last()
                    .map_or(0, |i| old + i + 1),
                _ if opts.max_lines.is_some() => {
                    let lines = opts.max_lines.unwrap().max(1);
                    pending_lines += memchr::memchr_iter(b'\n', &buf[old..]).count();
                    if pending_lines < lines {
                        0
                    } else {
                        pending_lines %= lines;
                        memchr::memchr_iter(b'\n', &buf)
                            .nth_back(pending_lines)
                            .map_or(0, |i| i + 1)
                    }
                }
                Boundary::Literal { marker, end_len } if !eof => {
                    // Recheck only the overlap with the previous read. A
                    // long record may take many fixed-size reads.
                    let from = old.saturating_sub(marker.len() - 1);
                    memmem::rfind(&buf[from..], marker).map_or(0, |i| from + i + end_len)
                }
                _ => used,
            };
            if end == 0 && !eof {
                if parts.is_none() && opts.block_timeout.is_none() && used == target {
                    let old_block = block;
                    block = (13 * block).div_ceil(10) + 1;
                    if opts.csv {
                        eprintln!(
                            "parallel: Warning: A record was longer than {old_block}. Increasing to --blocksize {block}."
                        );
                    }
                }
                continue;
            }
            let end = if end == 0 { used } else { end };
            let chunk = buf.split_to(end).freeze();
            let out = if header.is_empty() {
                chunk
            } else {
                Bytes::from([header, chunk.as_ref()].concat())
            };
            if !emit(Payload::Bytes(out)) || (eof && buf.is_empty()) {
                return Ok(());
            }
        }
    }
    if matches!(boundary, Boundary::Raw) {
        let mut src = io::Cursor::new(buf).chain(input);
        loop {
            let mut chunk = spool(IN_MEMORY, opts.tmpdir.as_deref());
            chunk.write_all(header)?;
            let n = match io::copy(&mut src.by_ref().take(block as u64), &mut chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::TimedOut && opts.block_timeout.is_some() => {
                    let n = chunk.stream_position()?.saturating_sub(header.len() as u64);
                    if n == 0 {
                        continue;
                    }
                    n
                }
                Err(e) => return Err(e.into()),
            };
            if n == 0 || !emit(payload(chunk)?) {
                return Ok(());
            }
        }
    }
    let mut reader = Records {
        input,
        boundary,
        buf,
        eof,
    };
    let mut batch = Block::new(header, block, opts, &mut emit);
    if let Some(column) = &opts.group_by {
        return group::collect(opts, column, &mut reader, &mut batch);
    }
    // The fallback path also needs to cut at multiples of -L, including
    // a separate final job for a partial set of physical lines. Apply -r
    // and --remove-rec-sep to the individual lines before joining them.
    let newline;
    let lines = if opts.csv && !csv_blocks(opts) {
        newline = Boundary::Literal {
            marker: vec![b'\n'],
            end_len: 1,
        };
        reader.boundary = &newline;
        opts.max_lines.unwrap_or(1)
    } else {
        1
    };
    while let Some(mut record) = reader.next_with_timeout(opts, || batch.on_timeout())? {
        if lines > 1 {
            record = reader.line_group(opts, record, lines, || batch.on_timeout())?;
        }
        if !batch.push(record)? {
            return Ok(());
        }
    }
    batch.flush()?;
    Ok(())
}

struct Records<'a, R> {
    input: R,
    boundary: &'a Boundary,
    buf: BytesMut,
    eof: bool,
}

struct Record {
    data: Payload,
    len: usize,
    complete: bool,
    preamble: bool,
}

impl Record {
    fn append(self, out: &mut impl Write) -> Result<()> {
        match self.data {
            Payload::Bytes(bytes) => out.write_all(&bytes)?,
            Payload::Spool(mut f) => {
                io::copy(&mut f, out)?;
            }
            Payload::File { .. } => unreachable!(),
        }
        Ok(())
    }
}

impl<R: Read> Records<'_, R> {
    fn line_group(
        &mut self,
        opts: &InputOptions,
        first: Record,
        lines: usize,
        mut on_timeout: impl FnMut() -> Result<bool>,
    ) -> Result<Record> {
        let mut data = spool(IN_MEMORY, opts.tmpdir.as_deref());
        let mut len = first.len;
        first.append(&mut data)?;
        let mut complete = false;
        for i in 1..lines {
            let Some(line) = self.next_with_timeout(opts, &mut on_timeout)? else {
                break;
            };
            len = len.saturating_add(line.len);
            complete = i + 1 == lines && line.complete;
            line.append(&mut data)?;
        }
        Ok(Record {
            data: payload(data)?,
            len,
            complete,
            preamble: false,
        })
    }

    fn next(&mut self, opts: &InputOptions) -> Result<Option<Record>> {
        self.next_with_timeout(opts, || Ok(true))
    }

    fn next_with_timeout(
        &mut self,
        opts: &InputOptions,
        mut on_timeout: impl FnMut() -> Result<bool>,
    ) -> Result<Option<Record>> {
        let mut spill: Option<File> = None;
        let mut spilled = 0;
        let mut from = 0;
        let mut quoted = false;
        loop {
            let split = self.boundary.split(&self.buf, from, false, &mut quoted);
            if split.is_some() || self.eof {
                let n = split.unwrap_or(self.buf.len());
                if n == 0 && spilled == 0 {
                    return Ok(None);
                }
                let mut chunk = self.buf.split_to(n).freeze();
                let mut preamble = false;
                if let Boundary::Pattern { marker, start, .. } = self.boundary {
                    // The leading bytes before --recstart form their own
                    // block, independent of how many records -N requests.
                    preamble = opts.max_args.is_some() && !start.is_match(&chunk);
                    if opts.remove_rec_sep && split.is_none() && marker.is_match(b"") {
                        // A zero-width boundary stopped splitting. Remove
                        // nonempty separators from the final record as well.
                        chunk = Bytes::from(marker.replace_all(&chunk, &b""[..]).into_owned());
                    }
                }
                let bytes = if opts.remove_rec_sep {
                    self.boundary.strip(&chunk, spill.is_none(), true)
                } else {
                    &chunk
                };
                if spill.is_none() && opts.skip_empty && bytes.trim_ascii().is_empty() {
                    from = 0;
                    continue;
                }
                let data = match spill {
                    Some(mut f) => {
                        f.write_all(bytes)?;
                        f.rewind()?;
                        Payload::Spool(f)
                    }
                    None => Payload::Bytes(chunk.slice_ref(bytes)),
                };
                return Ok(Some(Record {
                    data,
                    len: spilled + n,
                    complete: split.is_some(),
                    preamble,
                }));
            }
            let retain = match self.boundary {
                Boundary::Literal { marker, .. } => Some(marker.len()),
                Boundary::Csv => Some(0),
                _ => None,
            };
            if let Some(retain) = retain {
                if self.buf.len() >= IN_MEMORY && self.buf.len() > retain {
                    let chunk = self.buf.split_to(self.buf.len() - retain);
                    let bytes = if opts.remove_rec_sep {
                        self.boundary.strip(&chunk, spilled == 0, false)
                    } else {
                        &chunk
                    };
                    let f = match &mut spill {
                        Some(f) => f,
                        None => spill.insert(spill_file(opts)?),
                    };
                    f.write_all(bytes)?;
                    spilled += chunk.len();
                }
                from = self.buf.len().saturating_sub(retain.saturating_sub(1));
            } else {
                ensure!(self.buf.len() < IN_MEMORY, "Oversized regexp record");
            }
            let old = self.buf.len();
            self.buf.resize(old + READ_SIZE, 0);
            let n = loop {
                match self.input.read(&mut self.buf[old..]) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e)
                        if e.kind() == io::ErrorKind::TimedOut && opts.block_timeout.is_some() =>
                    {
                        if !on_timeout()? {
                            return Ok(None);
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            self.buf.truncate(old + n);
            self.eof = n == 0;
        }
    }
}

struct Block<'a, F> {
    header: &'a [u8],
    tmpdir: Option<&'a Path>,
    limit: usize,
    lines: usize,
    records: Option<usize>,
    csv: bool,
    literal_end: usize,
    len: usize,
    count: usize,
    data: SpooledTempFile,
    emit: &'a mut F,
}

impl<'a, F: FnMut(Payload) -> bool> Block<'a, F> {
    fn on_timeout(&mut self) -> Result<bool> {
        if self.records.is_none() && self.count.is_multiple_of(self.lines) {
            self.flush()
        } else {
            Ok(true)
        }
    }
    fn new(header: &'a [u8], limit: usize, opts: &'a InputOptions, emit: &'a mut F) -> Self {
        let csv = opts.csv && opts.group_by.is_none();
        let lines = if csv {
            1
        } else {
            opts.max_lines.unwrap_or(1).max(1)
        };
        Self {
            header,
            tmpdir: opts.tmpdir.as_deref(),
            limit,
            lines,
            records: opts
                .max_args
                .filter(|_| !csv)
                .map(|n| n.max(1).saturating_mul(lines)),
            csv,
            literal_end: if opts.csv || opts.regexp || opts.group_by.is_some() || opts.skip_empty {
                0
            } else {
                opts.recend.len()
            },
            len: 0,
            count: 0,
            data: spool(IN_MEMORY, opts.tmpdir.as_deref()),
            emit,
        }
    }

    fn push(&mut self, record: Record) -> Result<bool> {
        if self.records.is_none()
            && self.count > 0
            && self.count.is_multiple_of(self.lines)
            && (self.len.saturating_add(record.len) > self.limit
                || ((self.csv || self.lines > 1) && !record.complete))
            && !self.flush()?
        {
            return Ok(false);
        }
        // GNU starts searching for the Nth literal separator at byte one
        // of each fresh batch. A separator at byte zero stays in the data
        // but does not count, even when the batch spans multiple reads.
        let leading = self.records.is_some()
            && self.len == 0
            && record.complete
            && record.len == self.literal_end;
        // A record larger than its block already owns a spill file. Transfer
        // it directly instead of copying the whole file into another spool.
        let oversized = self.records.is_none() && self.lines == 1 && record.len >= self.limit;
        if self.header.is_empty()
            && self.len == 0
            && !leading
            && (self.records == Some(1) || oversized)
        {
            return Ok((self.emit)(record.data));
        }
        if self.len == 0 {
            self.data.write_all(self.header)?;
        }
        self.count += usize::from(!leading);
        self.len = self.len.saturating_add(record.len);
        let preamble = record.preamble;
        record.append(&mut self.data)?;
        if preamble
            || self.records == Some(self.count)
            || (self.records.is_none()
                && self.len >= self.limit
                && self.count.is_multiple_of(self.lines))
        {
            return self.flush();
        }
        Ok(true)
    }

    fn flush(&mut self) -> Result<bool> {
        if self.len == 0 {
            return Ok(true);
        }
        self.count = 0;
        self.len = 0;
        let data = std::mem::replace(&mut self.data, spool(IN_MEMORY, self.tmpdir));
        Ok((self.emit)(payload(data)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nl() -> InputOptions {
        InputOptions {
            pipe: true,
            recend: vec![b'\n'],
            ..Default::default()
        }
    }

    fn chunks(data: &[u8], opts: InputOptions) -> Vec<Vec<u8>> {
        let mut src = io::Cursor::new(data);
        let prefix = header(&mut src, &opts).unwrap();
        let mut out = vec![];
        stream(
            &mut src,
            &opts,
            &Boundary::new(&opts).unwrap(),
            &prefix,
            |chunk| {
                out.push(match chunk {
                    Payload::Bytes(bytes) => bytes.to_vec(),
                    Payload::Spool(mut f) => {
                        let mut b = vec![];
                        f.read_to_end(&mut b).unwrap();
                        b
                    }
                    _ => panic!(),
                });
                true
            },
        )
        .unwrap();
        out
    }
    #[test]
    fn partial_record_kept_with_next_block() {
        let data = b"X1\nX2\nX3\nX4\nX5\nX6\nX7";
        for n in 1..30 {
            assert_eq!(
                chunks(data, InputOptions { block: n, ..nl() }).concat(),
                data
            );
        }
        assert_eq!(
            chunks(data, InputOptions { block: 5, ..nl() }),
            [
                b"X1\n".as_slice(),
                b"X2\n",
                b"X3\n",
                b"X4\n",
                b"X5\n",
                b"X6\n",
                b"X7"
            ]
        );
        assert!(chunks(b"", nl()).is_empty());
    }
    #[test]
    fn counted_and_prefixed_with_header() {
        let opts = InputOptions {
            max_args: Some(2),
            header: Some(":".into()),
            skip_first_line: true,
            ..nl()
        };
        assert_eq!(
            chunks(b"skip\nh\n1\n2\n3\n", opts),
            [b"h\n1\n2\n".as_slice(), b"h\n3\n"]
        );
    }
    #[test]
    fn start_end_delimiters_and_stripping() {
        let opts = InputOptions {
            max_args: Some(1),
            recstart: vec![b'<'],
            recend: vec![b'>'],
            remove_rec_sep: true,
            ..nl()
        };
        assert_eq!(
            chunks(b"<one><two>three<four><five>", opts),
            [b"one".as_slice(), b"two>three<four", b"five"]
        );
        let opts = InputOptions {
            max_args: Some(2),
            recstart: vec![b'X'],
            recend: vec![],
            remove_rec_sep: true,
            ..nl()
        };
        assert_eq!(chunks(b"XaXbXc", opts), [b"ab".as_slice(), b"c"]);
    }
    #[test]
    fn regex_records_and_csv_preserve_bytes() {
        let opts = InputOptions {
            max_args: Some(1),
            recend: br"\r?\n".to_vec(),
            regexp: true,
            remove_rec_sep: true,
            ..nl()
        };
        assert_eq!(chunks(b"x\r\ny\nz", opts), [b"x", b"y", b"z"]);
        let opts = InputOptions {
            csv: true,
            block: 8,
            ..nl()
        };
        assert_eq!(
            chunks(b"\"a\nb\",c\nd,e\n", opts),
            [b"\"a\nb\",c\n".as_slice(), b"d,e\n"]
        );
    }

    #[test]
    fn csv_blocks_override_counts_but_keep_unterminated_tail_separate() {
        let data = b"a,b\nc,d\ne,f\ng,h";
        let opts = InputOptions {
            csv: true,
            max_args: Some(1),
            ..nl()
        };
        for block in [DEFAULT_BLOCK, IN_MEMORY + 1] {
            let opts = InputOptions {
                block,
                ..opts.clone()
            };
            let expected = [b"a,b\nc,d\ne,f\n".as_slice(), b"g,h"];
            assert_eq!(chunks(data, opts.clone()), expected);
            assert_eq!(
                chunks(
                    data,
                    InputOptions {
                        max_lines: Some(2),
                        ..opts
                    }
                ),
                expected
            );
        }
        assert_eq!(
            chunks(
                data,
                InputOptions {
                    max_lines: Some(2),
                    max_args: None,
                    ..opts
                }
            ),
            [b"a,b\nc,d\n".as_slice(), b"e,f\ng,h"]
        );
    }

    #[test]
    fn csv_line_count_is_physical_even_when_spooling() {
        let data = b"1,\"a\nb\"\n2,b\n";
        for (block, skip_empty) in [(DEFAULT_BLOCK, false), (IN_MEMORY + 1, false), (16, true)] {
            let opts = InputOptions {
                block,
                skip_empty,
                csv: true,
                max_lines: Some(2),
                ..nl()
            };
            assert_eq!(
                chunks(data, opts.clone()),
                [b"1,\"a\nb\"\n".as_slice(), b"2,b\n"]
            );
            if skip_empty {
                assert_eq!(chunks(b"1,a\n\n3,x\n", opts), [b"1,a\n3,x\n"]);
            }
        }
    }

    #[test]
    fn csv_keeps_quote_parity_through_carry_and_spill() {
        let opts = InputOptions {
            csv: true,
            max_args: Some(1),
            block: 12,
            ..nl()
        };
        let data = b"a,b\nc,d\n\"ab\"\"\nc\",d\nx,y\n";
        let batches = chunks(data, opts);
        assert_eq!(batches[0], b"a,b\nc,d\n");
        assert!(batches[1].starts_with(b"\"ab\"\"\nc\",d\n"));
        assert_eq!(batches.concat(), data);
        let mut oversized = b"a,b\n\"".to_vec();
        oversized.resize(IN_MEMORY + READ_SIZE, b'x');
        oversized.extend_from_slice(b"\nfield\",z\nu,v");
        let opts = InputOptions {
            csv: true,
            block: IN_MEMORY,
            ..nl()
        };
        let batches = chunks(&oversized, opts);
        assert_eq!(batches[0], b"a,b\n");
        assert!(batches[1].ends_with(b"\nfield\",z\n"));
        assert_eq!(batches.concat(), oversized);
    }
    #[test]
    fn regex_records_cross_read_boundaries_but_have_a_memory_limit() {
        let opts = InputOptions {
            max_args: Some(1),
            recend: br"\r?\n".to_vec(),
            regexp: true,
            remove_rec_sep: true,
            ..nl()
        };
        let mut data = vec![b'x'; READ_SIZE - 1];
        data.extend_from_slice(b"\r\nz\r\n");
        assert_eq!(
            chunks(&data, opts.clone()),
            [vec![b'x'; READ_SIZE - 1], b"z".to_vec()]
        );
        let err = stream(
            io::repeat(b'x').take(IN_MEMORY as u64 + 1),
            &opts,
            &Boundary::new(&opts).unwrap(),
            &[],
            |_| panic!("unterminated data must not become a job"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("Oversized regexp record"));
    }

    #[test]
    fn raw_blocks_and_skip_empty() {
        assert_eq!(
            chunks(
                b"abcdefg",
                InputOptions {
                    block: 3,
                    recend: vec![],
                    ..nl()
                }
            ),
            [b"abc".as_slice(), b"def", b"g"]
        );
        assert_eq!(
            chunks(
                b"a\n \n\nb\n",
                InputOptions {
                    max_args: Some(1),
                    skip_empty: true,
                    ..nl()
                }
            ),
            [b"a\n", b"b\n"]
        );
    }
    #[test]
    fn grouped_records_preserve_runs_count_and_header() {
        let data = b"key,v\na,1\na,2\nb,3\nc,4\nc,5\na,6\n";
        let opts = InputOptions {
            group_by: Some("key".into()),
            colsep: Some(",".into()),
            max_args: Some(1),
            ..nl()
        };
        assert_eq!(
            chunks(data, opts.clone()),
            [
                b"key,v\na,1\na,2\n".as_slice(),
                b"key,v\nb,3\n",
                b"key,v\nc,4\nc,5\n",
                b"key,v\na,6\n"
            ]
        );
        let opts = InputOptions {
            group_by: Some("1".into()),
            max_args: Some(2),
            ..opts
        };
        assert_eq!(
            chunks(data, opts),
            [
                b"key,v\na,1\na,2\n".as_slice(),
                b"b,3\nc,4\nc,5\n",
                b"a,6\n"
            ]
        );
    }

    #[test]
    fn a_group_larger_than_memory_stays_in_one_spool() {
        let mut row = b"a\t".to_vec();
        row.resize(READ_SIZE - 1, b'x');
        row.push(b'\n');
        let data = row.repeat(IN_MEMORY / READ_SIZE + 1);
        let opts = InputOptions {
            group_by: Some("1".into()),
            max_args: Some(1),
            ..nl()
        };
        let mut emitted = 0;
        stream(
            data.as_slice(),
            &opts,
            &Boundary::new(&opts).unwrap(),
            &[],
            |chunk| {
                let Payload::Spool(mut file) = chunk else {
                    panic!("expected a spooled group")
                };
                assert_eq!(file.stream_position().unwrap(), 0);
                assert_eq!(file.metadata().unwrap().len(), data.len() as u64);
                emitted += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(emitted, 1);
    }

    #[test]
    fn small_blocks_do_not_split_a_group() {
        let opts = InputOptions {
            group_by: Some("2".into()),
            block: 2,
            ..nl()
        };
        assert_eq!(
            chunks(b"1\ta\n2\ta\n3\tb\n4\tb", opts),
            [b"1\ta\n2\ta\n".as_slice(), b"3\tb\n4\tb"]
        );
    }

    #[test]
    fn grouped_csv_quotes_and_embedded_newlines() {
        let opts = InputOptions {
            group_by: Some("1".into()),
            csv: true,
            max_args: Some(1),
            ..nl()
        };
        assert_eq!(
            chunks(b"\"a,x\",\"m\nn\"\n\"a,x\",2\n\"a,y\",3\n", opts),
            [b"\"a,x\",\"m\nn\"\n\"a,x\",2\n".as_slice(), b"\"a,y\",3\n"]
        );
    }

    #[test]
    fn invalid_grouping_never_runs_perl() {
        for spec in ["", "0", "1 s/x/y/g", "$_", "col + 1"] {
            assert!(
                validate_group_by(&InputOptions {
                    group_by: Some(spec.to_string()),
                    ..nl()
                })
                .is_err()
            );
        }
        assert!(
            validate_group_by(&InputOptions {
                group_by: Some("name".into()),
                pipepart: true,
                header: Some("0".into()),
                ..nl()
            })
            .is_err()
        );
        let opts = InputOptions {
            group_by: Some("missing".into()),
            ..nl()
        };
        assert!(
            stream(
                &b"x\n"[..],
                &opts,
                &Boundary::new(&opts).unwrap(),
                b"h\n",
                |_| panic!()
            )
            .is_err()
        );
    }

    #[test]
    fn negative_block_retains_partial_records_and_last_remainder() {
        let opts = InputOptions {
            jobs: 2,
            blocks_per_job: Some(1),
            ..nl()
        };
        assert_eq!(
            chunks(b"A\nB\nC\nD\nE\n", opts.clone()),
            [b"A\nB\n".as_slice(), b"C\nD\nE\n"]
        );
        assert_eq!(
            chunks(b"X1\nX2\nX3\nX4\nX5\nX6\nX7", opts),
            [b"X1\nX2\nX3\n".as_slice(), b"X4\nX5\nX6\n", b"X7"]
        );
    }

    #[test]
    fn lines_per_record_keep_incomplete_final_group_separate() {
        let opts = InputOptions {
            max_lines: Some(2),
            ..nl()
        };
        assert_eq!(
            chunks(b"A\nB\nC\nD\nE\n", opts.clone()),
            [b"A\nB\nC\nD\n".as_slice(), b"E\n"]
        );
        assert_eq!(
            chunks(b"A\nB\nC\nD\nE\n", InputOptions { block: 6, ..opts }),
            [b"A\nB\n".as_slice(), b"C\nD\n", b"E\n"]
        );
    }

    #[test]
    fn quoted_csv_spans_spill_boundary() {
        let mut data = vec![b'"'];
        data.resize(IN_MEMORY + 100, b'x');
        data.extend_from_slice(b"\nrest\",field\nlast,line\n");
        let chunks = chunks(
            &data,
            InputOptions {
                max_args: Some(1),
                csv: true,
                // -N1 no longer forces separate CSV jobs; end the block
                // precisely after the oversized first record instead.
                block: data.len() - b"last,line\n".len(),
                ..nl()
            },
        );
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1], b"last,line\n");
        assert_eq!(chunks.concat(), data);
    }

    #[test]
    fn record_over_memory_limit_spills_unchanged() {
        let mut data = vec![b'x'; IN_MEMORY + 123];
        data.extend_from_slice(b"\nend\n");
        let opts = InputOptions {
            max_args: Some(1),
            ..nl()
        };
        let mut i = 0;
        stream(
            data.as_slice(),
            &opts,
            &Boundary::new(&opts).unwrap(),
            &[],
            |chunk| {
                match (i, chunk) {
                    (0, Payload::Spool(mut f)) => {
                        let mut b = vec![];
                        f.read_to_end(&mut b).unwrap();
                        assert_eq!(b, data[..IN_MEMORY + 124]);
                    }
                    (1, Payload::Bytes(bytes)) => assert_eq!(bytes, b"end\n".as_slice()),
                    other => panic!("{other:?}"),
                };
                i += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(i, 2);
    }
}
