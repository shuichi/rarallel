//! --results has three layouts. Plain names select per-input directories,
//! expanded names select files or directories, and table suffixes select one
//! shared output stream. The output thread serializes all calls to save().
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, ensure};
use same_file::Handle;
use tempfile::NamedTempFile;

use crate::{
    cli::Options,
    model::{Attempt, InputOptions, Job, SourceKind},
    os,
};

enum Table {
    Json,
    Delimited(u8),
}

fn table(name: &OsStr) -> Option<Table> {
    let bytes = name.as_encoded_bytes();
    let suffix = &bytes[memchr::memrchr(b'.', bytes)? + 1..];
    if suffix.eq_ignore_ascii_case(b"json") {
        Some(Table::Json)
    } else if suffix.eq_ignore_ascii_case(b"csv") {
        Some(Table::Delimited(b','))
    } else if suffix.eq_ignore_ascii_case(b"tsv") {
        Some(Table::Delimited(b'\t'))
    } else {
        None
    }
}

pub fn is_table(name: &OsStr) -> bool {
    table(name).is_some()
}

pub(crate) fn stdout_table(name: &OsStr) -> bool {
    matches!(name.as_encoded_bytes(), b"-.json" | b"-.csv" | b"-.tsv")
}

// Resolve equivalent spellings even before the destination exists. The
// original path is always used for I/O, including on Windows.
fn key(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().ok().or_else(|| {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Some(parent.canonicalize().ok()?.join(path.file_name()?))
    });
    let mut key = resolved.unwrap_or_else(|| path.to_owned());
    if cfg!(windows) {
        key.as_mut_os_string().make_ascii_lowercase();
    }
    key
}

fn same_path(a: &Path, b: &Path) -> bool {
    let (left, right) = (key(a), key(b));
    a == b || left == right
        // There is no file ID for a future output, e.g. a SQLite WAL.
        // Reserve case variants together on default macOS volumes.
        || cfg!(target_os = "macos")
            && left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
            && !a.exists() && !b.exists()
        // Hard links have unrelated canonical paths. Never open a pipe or
        // device to compare identities.
        || a.is_file() && b.is_file() && same_file::is_same_file(a, b).unwrap_or(false)
}

fn fixed_outputs(o: &Options) -> Vec<PathBuf> {
    let mut files = [
        o.logs
            .joblog
            .as_deref()
            .map(|p| crate::joblog::tsv_path(p).0),
        o.logs.jsonl.clone(),
        o.logs.sqlite.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|p| p != Path::new("-"))
    .collect::<Vec<_>>();
    if let Some(db) = &o.logs.sqlite {
        // SQLite can create, overwrite and unlink these files when opening
        // the database, even before the first job has read its arguments.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = db.as_os_str().to_owned();
            sidecar.push(suffix);
            files.push(sidecar.into());
        }
    }
    if let Some(table) = o
        .results
        .as_deref()
        .filter(|n| is_table(n) && !stdout_table(n))
    {
        files.push(table.into());
    }
    files
}

// Unix outputs can be writable without being readable. Comparing metadata
// avoids opening a write-only file just to check it against redirected stdin.
#[cfg(unix)]
fn same_stdin(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let input = Handle::stdin()?.as_file().metadata()?;
    let output = path.metadata()?;
    Ok(input.dev() == output.dev() && input.ino() == output.ino())
}

#[cfg(not(unix))]
fn same_stdin(path: &Path) -> io::Result<bool> {
    Ok(Handle::stdin()? == Handle::from_path(path)?)
}

fn validate_paths(o: &Options, outputs: &[PathBuf], fixed: &[PathBuf]) -> Result<()> {
    for (index, path) in outputs.iter().enumerate() {
        let other = fixed.iter().chain(&outputs[..index]);
        for file in other {
            ensure!(
                !same_path(path, file),
                "conflicting output paths: {} and {}",
                path.display(),
                file.display()
            );
        }
        let sources = o
            .input
            .sources
            .iter()
            .filter_map(|src| match &src.kind {
                SourceKind::File(p) => Some(p),
                _ => None,
            })
            .chain(&o.template_sources)
            .chain(&o.jobs_file)
            .chain(&o.load_file);
        for source in sources {
            ensure!(
                !same_path(path, source),
                "output {} would overwrite input {}",
                path.display(),
                source.display()
            );
        }
        // Explicit argument sources can leave stdin for the first child.
        if path.is_file() {
            ensure!(
                !same_stdin(path)?,
                "output {} would overwrite standard input",
                path.display()
            );
        }
    }
    Ok(())
}

// Check literal names before opening a log or truncating a table. Recheck
// expanded paths separately, once each job's arguments and slot are known.
pub(crate) fn validate(o: &Options) -> Result<()> {
    if let Some(name) = o
        .results
        .as_deref()
        .filter(|n| is_table(n) && !stdout_table(n))
        && let Ok(metadata) = Path::new(name).metadata()
    {
        ensure!(
            metadata.is_file(),
            "--results requires a regular file or -.csv, -.tsv, -.json"
        );
    }
    let mut outputs = fixed_outputs(o);
    // Opening one destination could create the target of another dangling
    // link, e.g. a TSV symlink pointing at a not-yet-created SQLite WAL.
    for path in &outputs {
        ensure!(
            !path.is_symlink() || path.try_exists()?,
            "cannot resolve output symlink {}",
            path.display()
        );
    }
    outputs.extend(o.templates.iter().map(|(name, _)| PathBuf::from(name)));
    validate_paths(o, &outputs, &[])
}

pub(crate) struct Reservation<'a> {
    options: &'a Options,
    keys: Vec<PathBuf>,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut active = self.options.active_outputs.lock().unwrap();
        for key in &self.keys {
            active.remove(key);
        }
    }
}

pub(crate) fn reserve<'a>(
    o: &'a Options,
    job: &Job,
    attempt: &Attempt,
    mut outputs: Vec<PathBuf>,
) -> Result<Reservation<'a>> {
    for dest in &outputs {
        if let Ok(metadata) = dest.symlink_metadata() {
            ensure!(
                metadata.is_file(),
                "template output {} must be a regular file",
                dest.display()
            );
        }
    }
    let mut exclusive = !o.templates.is_empty();
    if let Some(name) = o
        .results
        .as_deref()
        .filter(|n| !is_table(n) && !o.logs.dry_run)
    {
        let expanded = crate::template::expand(
            &o.template,
            job,
            attempt.original_slot,
            &attempt.resources,
            name,
        )?;
        let layout = Layout::for_job(o, expanded != name, None);
        // --results DIR accepts duplicate input values. Publication in a
        // plain directory is already serialized by the output writer.
        exclusive |= layout.pattern;
        let files = paths(&expanded, &layout, job);
        outputs.extend([files.stdout, files.stderr, files.seq]);
    }
    let mut fixed = fixed_outputs(o);
    if !exclusive {
        validate_paths(o, &outputs, &fixed)?;
        return Ok(Reservation {
            options: o,
            keys: vec![],
        });
    }
    let keys: Vec<_> = outputs.iter().map(|path| key(path)).collect();
    let existing = outputs.iter().any(|p| p.is_file());
    // Reserve as a group. No filesystem calls or waiting for child jobs
    // under this mutex, and at most one set of paths per active attempt.
    let mut active = o.active_outputs.lock().unwrap();
    for (path, key) in outputs.iter().zip(&keys) {
        ensure!(
            !active.contains(key),
            "output {} is already in use by another job",
            path.display()
        );
    }
    // Existing outputs can be hard links to a file reserved under a
    // different name. Compare identities outside the lock.
    if existing {
        fixed.extend(active.iter().cloned());
    }
    active.extend(keys.iter().cloned());
    drop(active);
    let reservation = Reservation { options: o, keys };
    validate_paths(o, &outputs, &fixed)?;
    Ok(reservation)
}

// Open once, after validating resume history but before launching any jobs.
// An empty run must still replace a stale table, without writing a header.
pub struct TableWriter {
    kind: Table,
    writer: BufWriter<Box<dyn Write + Send>>,
    first: bool,
    warn_resume: bool,
}

impl TableWriter {
    pub(crate) fn open(name: Option<&OsStr>, warn_resume: bool) -> Result<Option<Self>> {
        let Some((name, kind)) = name.and_then(|n| table(n).map(|kind| (n, kind))) else {
            return Ok(None);
        };
        let writer: Box<dyn Write + Send> = if stdout_table(name) {
            Box::new(io::stdout())
        } else {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NONBLOCK);
            }
            let file = options
                .open(name)
                .with_context(|| format!("cannot open result {}", Path::new(name).display()))?;
            ensure!(
                file.metadata()?.is_file(),
                "--results requires a regular file or -.csv, -.tsv, -.json"
            );
            file.set_len(0)?;
            Box::new(file)
        };
        Ok(Some(Self {
            kind,
            writer: BufWriter::new(writer),
            first: true,
            warn_resume,
        }))
    }
}

pub struct Layout<'a> {
    pattern: bool,
    columns: usize,
    tag: Option<&'a [u8]>,
    tmpdir: Option<&'a Path>,
    temporary_arg: bool,
}

impl<'a> Layout<'a> {
    pub fn new(input: &InputOptions, pattern: bool, tag: Option<&'a [u8]>) -> Self {
        // In grouped jobs, the column numbering of ordinary input sources
        // restarts for each record. Split records instead use their headers.
        let columns = if input.csv || input.colsep.is_some() || input.header.is_some() {
            0
        } else {
            input.sources.len().max(1)
        };
        Self {
            pattern,
            columns,
            tag,
            tmpdir: None,
            temporary_arg: false,
        }
    }

    pub(crate) fn for_job(o: &'a Options, pattern: bool, tag: Option<&'a [u8]>) -> Self {
        Self {
            tmpdir: Some(&o.tmpdir),
            temporary_arg: o.cat || o.fifo,
            ..Self::new(&o.input, pattern, tag)
        }
    }
}

struct Files {
    stdout: PathBuf,
    stderr: PathBuf,
    seq: PathBuf,
}

// Only generated directory components need escaping. A leading '+' in
// the input was already doubled, so these spellings cannot alias literals.
fn escape_windows_component(name: &mut Vec<u8>) {
    let stem = name.split(|&b| b == b'.').next().unwrap().trim_ascii_end();
    let device = [
        b"CON".as_slice(),
        b"NUL",
        b"PRN",
        b"AUX",
        b"CONIN$",
        b"CONOUT$",
    ]
    .iter()
    .any(|s| stem.eq_ignore_ascii_case(s))
        || stem
            .get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"COM") || s.eq_ignore_ascii_case(b"LPT"))
            && matches!(
                &stem[3..],
                [b'1'..=b'9'] | b"\xc2\xb9" | b"\xc2\xb2" | b"\xc2\xb3"
            );
    if device {
        name.splice(..0, *b"+w");
    }
    if let Some(&last @ (b'.' | b' ')) = name.last() {
        name.pop();
        name.extend_from_slice(if last == b'.' { b"+2e" } else { b"+20" });
    }
}

// Slashes and pluses in input must not create additional path components.
// Reserve distinct names for the empty string and the two special directories.
fn component(input: &[u8]) -> OsString {
    match input {
        b"" => return "+m".into(),
        b"." => return "+_".into(),
        b".." => return "+__".into(),
        _ => {}
    }
    let mut out = Vec::with_capacity(input.len());
    for &b in input {
        match b {
            b'/' => out.extend_from_slice(b"+z"),
            b'+' => out.extend_from_slice(b"++"),
            b'\\' if cfg!(windows) => out.extend_from_slice(b"+b"),
            b':' if cfg!(windows) => out.extend_from_slice(b"+k"),
            b'?' if cfg!(windows) => out.extend_from_slice(b"+y"),
            b'"' if cfg!(windows) => out.extend_from_slice(b"+d"),
            b'*' if cfg!(windows) => out.extend_from_slice(b"+a"),
            b'<' if cfg!(windows) => out.extend_from_slice(b"+l"),
            b'>' if cfg!(windows) => out.extend_from_slice(b"+g"),
            b'|' if cfg!(windows) => out.extend_from_slice(b"+p"),
            0..=31 if cfg!(windows) => out.extend_from_slice(format!("+{b:02x}").as_bytes()),
            _ => out.push(b),
        }
    }
    if cfg!(windows) {
        escape_windows_component(&mut out);
    }
    os(&out)
}

fn column_name(job: &Job, n: usize, default_prefix: &str) -> String {
    job.headers
        .iter()
        .find_map(|(name, &index)| (index == n).then(|| name.clone()))
        .unwrap_or_else(|| format!("{default_prefix}{n}"))
}

fn paths(name: &OsStr, layout: &Layout<'_>, job: &Job) -> Files {
    let mut path = PathBuf::from(name);
    if !layout.pattern && job.payload.is_some() && (job.args.is_empty() || layout.temporary_arg) {
        // A pipe block without arguments has no column path. The temporary
        // names supplied by --cat and --fifo also change on every run.
        path.push(job.seq.to_string());
    } else if !layout.pattern {
        let width = layout.columns.max(job.headers.len());
        let width = if width == 0 {
            job.args.len().max(1)
        } else {
            width
        };
        for record in job.args.chunks(width) {
            let mut columns = record
                .iter()
                .enumerate()
                .map(|(i, arg)| (column_name(job, i + 1, ""), arg))
                .collect::<Vec<_>>();
            if !job.headers.is_empty() {
                columns.sort_by_cached_key(|(name, _)| {
                    let len = name.bytes().take_while(u8::is_ascii_digit).count();
                    (name[..len].parse::<usize>().unwrap_or(0), name.clone())
                });
            }
            for (name, value) in columns {
                path.push(component(name.as_bytes()));
                path.push(component(value));
            }
        }
    } else if !name.as_encoded_bytes().ends_with(b"/")
        && !(cfg!(windows) && name.as_encoded_bytes().ends_with(b"\\"))
    {
        return Files {
            stdout: path.clone(),
            stderr: path.with_added_extension("err"),
            seq: path.with_added_extension("seq"),
        };
    }
    Files {
        stdout: path.join("stdout"),
        stderr: path.join("stderr"),
        seq: path.join("seq"),
    }
}

pub fn completed(name: &OsStr, layout: Layout<'_>, job: &Job) -> bool {
    (layout.pattern || !is_table(name)) && paths(name, &layout, job).stdout.is_file()
}

fn write_file(path: &Path, input: &mut dyn Read) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    io::copy(input, &mut tmp)?;
    tmp.persist(path)
        .with_context(|| format!("cannot write result {}", path.display()))?;
    Ok(())
}

pub fn save(
    name: &OsStr,
    layout: Layout<'_>,
    job: &Job,
    attempt: &Attempt,
    stdout: &mut dyn Read,
    stderr: &mut dyn Read,
    output: Option<&mut TableWriter>,
) -> Result<()> {
    if let Some(output) = output {
        let writer = &mut output.writer;
        if output.first && output.warn_resume {
            eprintln!(
                "parallel: Warning: --resume --results .csv/.tsv/.json is not supported yet\n"
            );
        }
        let tag = layout.tag.map(|s| [s, b"\t"].concat()).unwrap_or_default();
        let mut stdout = Tagged::new(stdout, &tag);
        let mut stderr = Tagged::new(stderr, &tag);
        let row = Row {
            job,
            attempt,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        match output.kind {
            Table::Json => row.json(writer)?,
            Table::Delimited(sep) => row.delimited(writer, sep, output.first, layout.tmpdir)?,
        }
        writer.flush()?;
        output.first = false;
    } else {
        let files = paths(name, &layout, job);
        // Publish stdout last. Its existence marks completion for --resume.
        write_file(&files.stderr, stderr)?;
        write_file(&files.seq, &mut job.seq.to_string().as_bytes())?;
        write_file(&files.stdout, stdout)?;
    }
    Ok(())
}

/// GNU stores tags inside tabular stdout/stderr fields, but directory and
/// per-file results contain raw bytes. Never buffer a complete line.
struct Tagged<'a> {
    input: BufReader<&'a mut dyn Read>,
    prefix: &'a [u8],
    pending: &'a [u8],
}

impl<'a> Tagged<'a> {
    fn new(input: &'a mut dyn Read, prefix: &'a [u8]) -> Self {
        Self {
            input: BufReader::new(input),
            prefix,
            pending: prefix,
        }
    }
}

impl Read for Tagged<'_> {
    fn read(&mut self, mut buf: &mut [u8]) -> io::Result<usize> {
        if self.prefix.is_empty() {
            return self.input.read(buf);
        }
        let original = buf.len();
        while !buf.is_empty() {
            let data = self.input.fill_buf()?;
            if data.is_empty() {
                break;
            }
            if !self.pending.is_empty() {
                let n = self.pending.read(buf)?;
                buf = &mut buf[n..];
                continue;
            }
            let data = &data[..buf.len().min(data.len())];
            let n = if let Some(i) = memchr::memchr2(b'\r', b'\n', data) {
                self.pending = self.prefix;
                i + 1
            } else {
                data.len()
            };
            buf[..n].copy_from_slice(&data[..n]);
            self.input.consume(n);
            buf = &mut buf[n..];
        }
        Ok(original - buf.len())
    }
}

struct Row<'a> {
    job: &'a Job,
    attempt: &'a Attempt,
    stdout: &'a mut dyn Read,
    stderr: &'a mut dyn Read,
}

impl Row<'_> {
    fn start(&self) -> f64 {
        self.attempt
            .start
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    fn json(self, out: &mut dyn Write) -> io::Result<()> {
        let a = self.attempt;
        write!(
            out,
            concat!(
                "{{ \"Seq\": {}, \"Host\": \":\", \"Starttime\": {:.3}, \"JobRuntime\": {:.3}, ",
                "\"Send\": {}, \"Receive\": {}, \"Exitval\": {}, \"Signal\": {}, \"Command\": "
            ),
            a.seq,
            self.start(),
            a.runtime.as_secs_f64(),
            a.send,
            a.receive,
            a.exit,
            a.signal
        )?;
        json_string(out, &mut &a.command[..])?;
        out.write_all(b", \"V\": [ ")?;
        for (i, arg) in self.job.args.iter().enumerate() {
            if i > 0 {
                out.write_all(b", ")?;
            }
            json_string(out, &mut &arg[..])?;
        }
        out.write_all(b" ], \"Stdout\": ")?;
        json_string(out, self.stdout)?;
        out.write_all(b", \"Stderr\": ")?;
        json_string(out, self.stderr)?;
        out.write_all(b" }\n")
    }

    fn delimited(
        self,
        out: &mut dyn Write,
        sep: u8,
        first: bool,
        tmpdir: Option<&Path>,
    ) -> io::Result<()> {
        if first {
            let mut names = [
                "Seq",
                "Host",
                "Starttime",
                "JobRuntime",
                "Send",
                "Receive",
                "Exitval",
                "Signal",
                "Command",
            ]
            .map(String::from)
            .to_vec();
            names.extend((1..=self.job.args.len()).map(|n| column_name(self.job, n, "V")));
            names.extend(["Stdout".to_string(), "Stderr".to_string()]);
            for (i, name) in names.iter().enumerate() {
                if i > 0 {
                    out.write_all(&[sep])?;
                }
                delimited_field(out, sep, name.as_bytes())?;
            }
            out.write_all(b"\n")?;
        }
        let a = self.attempt;
        let s = char::from(sep);
        write!(
            out,
            "{}{s}:{s}{:.3}{s}{:.3}{s}{}{s}{}{s}{}{s}{}{s}",
            a.seq,
            self.start(),
            a.runtime.as_secs_f64(),
            a.send,
            a.receive,
            a.exit,
            a.signal
        )?;
        delimited_field(out, sep, &a.command)?;
        for arg in &self.job.args {
            out.write_all(&[sep])?;
            delimited_field(out, sep, arg)?;
        }
        for stream in [self.stdout, self.stderr] {
            out.write_all(&[sep])?;
            delimited_stream(out, sep, stream, tmpdir)?;
        }
        out.write_all(b"\n")
    }
}

fn json_string(out: &mut dyn Write, input: &mut dyn Read) -> io::Result<()> {
    out.write_all(b"\"")?;
    let mut buf = [0; 16384];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut start = 0;
        for (i, &b) in buf[..n].iter().enumerate() {
            if b == b'\\' || b == b'"' || b < 32 {
                out.write_all(&buf[start..i])?;
                if b < 32 {
                    write!(out, "\\u{b:04x}")?;
                } else {
                    out.write_all(&[b'\\', b])?;
                }
                start = i + 1;
            }
        }
        out.write_all(&buf[start..n])?;
    }
    out.write_all(b"\"")
}

fn needs_quotes(data: &[u8], sep: u8) -> bool {
    data.iter()
        .any(|&b| b == sep || b == b'"' || b == 0 || b.is_ascii_whitespace())
}

fn escape_quotes(out: &mut dyn Write, data: &[u8]) -> io::Result<()> {
    let mut start = 0;
    for i in memchr::memchr_iter(b'"', data) {
        out.write_all(&data[start..=i])?;
        out.write_all(b"\"")?;
        start = i + 1;
    }
    out.write_all(&data[start..])
}

fn delimited_field(out: &mut dyn Write, sep: u8, value: &[u8]) -> io::Result<()> {
    if needs_quotes(value, sep) {
        out.write_all(b"\"")?;
        escape_quotes(out, value)?;
        out.write_all(b"\"")
    } else {
        out.write_all(value)
    }
}

// Quoting can be decided by the last byte of a very large output. Keep only
// the undecided prefix, with a bounded in-memory budget, then stream the rest.
fn delimited_stream(
    out: &mut dyn Write,
    sep: u8,
    input: &mut dyn Read,
    tmpdir: Option<&Path>,
) -> io::Result<()> {
    let mut prefix = crate::input::spool(64 * 1024, tmpdir);
    let mut chunk = [0; 16384];
    let mut quoted = false;
    loop {
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let data = &chunk[..n];
        if !quoted {
            if !needs_quotes(data, sep) {
                prefix.write_all(data)?;
                continue;
            }
            out.write_all(b"\"")?;
            prefix.rewind()?;
            io::copy(&mut prefix, out)?;
            quoted = true;
        }
        escape_quotes(out, data)?;
    }
    if quoted {
        out.write_all(b"\"")
    } else {
        prefix.rewind()?;
        io::copy(&mut prefix, out)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    fn layout(pattern: bool) -> Layout<'static> {
        Layout::new(&InputOptions::default(), pattern, None)
    }

    #[test]
    fn windows_result_components_are_not_device_or_trimmed_names() {
        for (value, expected) in [
            ("nul", "+wnul"),
            ("cOn.tsv", "+wcOn.tsv"),
            ("COM1", "+wCOM1"),
            ("lpt².txt", "+wlpt².txt"),
            ("AUX .", "+wAUX +2e"),
            ("name ", "name+20"),
            ("file.", "file+2e"),
            ("CONSOLE", "CONSOLE"),
            ("COM10.log", "COM10.log"),
            ("ordinary.txt", "ordinary.txt"),
        ] {
            let mut component = value.as_bytes().to_vec();
            escape_windows_component(&mut component);
            assert_eq!(component, expected.as_bytes());
        }
    }

    #[test]
    fn grouped_inputs_have_repeated_column_numbers() {
        let mut job = job();
        job.args = vec![b"a".to_vec(), b"b".to_vec()];
        assert_eq!(
            paths(OsStr::new("dir"), &layout(false), &job).stdout,
            Path::new("dir/1/a/1/b/stdout")
        );
    }

    #[test]
    fn multiline_tags_are_streamed() -> Result<()> {
        let mut data = &b"a\nb\nc"[..];
        let mut input = Tagged::new(&mut data, b"xyz\t");
        let mut out = Vec::new();
        let mut buf = [0; 2];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, b"xyz\ta\nxyz\tb\nxyz\tc");
        Ok(())
    }

    fn job() -> Job {
        Job {
            seq: 1,
            args: vec![b"x y".to_vec()],
            headers: Arc::default(),
            payload: None,
        }
    }

    fn attempt() -> Attempt {
        Attempt {
            seq: 1,
            slot: 1,
            original_slot: 1,
            attempt: 1,
            command: b"echo 'x y'".to_vec(),
            start: UNIX_EPOCH + Duration::from_millis(3210),
            runtime: Duration::from_millis(12),
            send: 0,
            receive: 4,
            exit: 0,
            signal: 0,
            reason: None,
            resources: Default::default(),
            fingerprint: None,
            finished: true,
        }
    }

    #[test]
    fn directory_names_and_resume() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let name = tmp.path().as_os_str();
        let mut job = job();
        job.args = vec![b"file/test+".to_vec(), b"..".to_vec()];
        job.headers = Arc::new([("z".to_string(), 1), ("a".to_string(), 2)].into());
        assert!(!completed(name, layout(false), &job));
        save(
            name,
            layout(false),
            &job,
            &attempt(),
            &mut &b"ok\n"[..],
            &mut &b"warning"[..],
            None,
        )?;
        assert!(completed(name, layout(false), &job));
        let dir = tmp.path().join("a/+__/z/file+ztest++");
        assert_eq!(fs::read(dir.join("stdout"))?, b"ok\n");
        assert_eq!(fs::read(dir.join("stderr"))?, b"warning");
        assert_eq!(fs::read(dir.join("seq"))?, b"1");
        assert_eq!(component(b""), "+m");
        assert_eq!(component(b"."), "+_");
        Ok(())
    }

    #[test]
    fn expanded_directory_and_file_names() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("foo.data");
        let job = job();
        save(
            path.as_os_str(),
            layout(true),
            &job,
            &attempt(),
            &mut &b"ok"[..],
            &mut io::empty(),
            None,
        )?;
        assert!(completed(path.as_os_str(), layout(true), &job));
        assert_eq!(fs::read(&path)?, b"ok");
        assert_eq!(fs::read(tmp.path().join("foo.data.seq"))?, b"1");
        assert!(tmp.path().join("foo.data.err").is_file());
        let dir = tmp.path().join("out/");
        save(
            dir.as_os_str(),
            layout(true),
            &job,
            &attempt(),
            &mut io::empty(),
            &mut io::empty(),
            None,
        )?;
        assert!(dir.join("stdout").is_file());
        assert!(dir.join("seq").is_file());
        Ok(())
    }

    #[test]
    fn delimited_output_and_single_header() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for (suffix, sep) in [("csv", ','), ("tsv", '\t')] {
            let path = tmp.path().join(format!("table.{suffix}"));
            let mut output = TableWriter::open(Some(path.as_os_str()), false)?;
            for _ in 0..2 {
                save(
                    path.as_os_str(),
                    layout(false),
                    &job(),
                    &attempt(),
                    &mut &b"x y\n"[..],
                    &mut io::empty(),
                    output.as_mut(),
                )?;
            }
            let header = "Seq,Host,Starttime,JobRuntime,Send,Receive,Exitval,Signal,Command,V1,Stdout,Stderr\n";
            let record = "1,:,3.210,0.012,0,4,0,0,\"echo 'x y'\",\"x y\",\"x y\n\",\n";
            let expected = format!("{header}{record}{record}").replace(',', &sep.to_string());
            assert_eq!(fs::read_to_string(&path)?, expected);
            assert!(!completed(path.as_os_str(), layout(false), &job()));
        }
        Ok(())
    }

    #[test]
    fn large_fields_with_late_quoting() -> Result<()> {
        let mut data = vec![b'x'; 1024 * 128];
        data.extend_from_slice(b"\"quote\"\n");
        let mut output = Vec::new();
        delimited_stream(&mut output, b',', &mut &data[..], None)?;
        assert_eq!(output[0], b'"');
        assert_eq!(&output[1..1 + 1024 * 128], &data[..1024 * 128]);
        assert!(output.ends_with(b"\"\"quote\"\"\n\""));
        Ok(())
    }

    #[test]
    fn json_lines_have_gnu_names_and_escape_controls() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("output.json");
        assert!(is_table(path.as_os_str()));
        assert!(!is_table(OsStr::new("json")));
        assert!(!is_table(OsStr::new("test.csv/")));
        save(
            path.as_os_str(),
            layout(false),
            &job(),
            &attempt(),
            &mut &b"x y\n"[..],
            &mut &b"\"\\\0"[..],
            TableWriter::open(Some(path.as_os_str()), false)?.as_mut(),
        )?;
        let text = fs::read_to_string(path)?;
        assert!(text.contains("\\u000a"));
        let obj: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(obj["V"][0], "x y");
        assert_eq!(obj["Seq"], 1);
        assert_eq!(obj["Command"], "echo 'x y'");
        assert_eq!(obj["Stdout"], "x y\n");
        assert_eq!(obj["Stderr"], "\"\\\0");
        Ok(())
    }
}
