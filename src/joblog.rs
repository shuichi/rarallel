//! GNU joblogs contain one row per completed job. Structured logs retain
//! intermediate attempts as well, without changing the meaning of --resume.
use crate::model::{Attempt, LogOptions};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::UNIX_EPOCH,
};

const HEADER: &[u8] =
    b"Seq\tHost\tStarttime\tJobRuntime\tSend\tReceive\tExitval\tSignal\tCommand\n";

#[derive(Default)]
pub struct Resume {
    // A sparse bitset keeps both densely numbered and very sparse logs small.
    done: HashMap<usize, u64>,
    failed: Option<BTreeMap<usize, Vec<u8>>>,
    fingerprints: Option<HashMap<usize, String>>,
    retry_digests: HashMap<usize, String>,
    skip_failures: bool,
}

impl Resume {
    pub fn retries(&mut self) -> Option<Vec<(usize, Vec<u8>)>> {
        self.failed.take().map(|jobs| jobs.into_iter().collect())
    }

    fn contains(&self, seq: usize) -> bool {
        self.done
            .get(&(seq / 64))
            .is_some_and(|bits| bits & (1 << (seq % 64)) != 0)
    }

    pub fn skip(&self, seq: usize, fingerprint: Option<&str>) -> Result<bool> {
        if let Some(old) = self.fingerprints.as_ref().and_then(|map| map.get(&seq)) {
            ensure!(
                Some(old.as_str()) == fingerprint,
                "job {seq} changed since the previous run"
            );
        }
        Ok(self.contains(seq))
    }

    fn observe(
        &mut self,
        seq: usize,
        success: bool,
        finished: bool,
        digest: Option<String>,
        command: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<()> {
        ensure!(seq > 0, "invalid job sequence number");
        if let Some(map) = &mut self.fingerprints {
            let digest = digest
                .as_ref()
                .context("missing job fingerprint in structured log")?;
            if let Some(old) = map.get(&seq) {
                ensure!(old == digest, "conflicting fingerprints for job {seq}");
            } else {
                map.insert(seq, digest.clone());
            }
        }
        if !finished || self.contains(seq) {
            return Ok(());
        }
        // A successful attempt at any point supersedes earlier failures, even
        // if another failed attempt has subsequently been appended to the log.
        if success || self.skip_failures {
            *self.done.entry(seq / 64).or_default() |= 1 << (seq % 64);
            if let Some(map) = &mut self.failed {
                map.remove(&seq);
                self.retry_digests.remove(&seq);
            }
        } else if let Some(map) = &mut self.failed {
            map.insert(seq, command()?);
            if let Some(digest) = digest {
                self.retry_digests.insert(seq, digest);
            }
        }
        Ok(())
    }

    fn read_tsv(&mut self, line: &[u8], unterminated: bool) -> Result<()> {
        // Commands can contain literal tabs. GNU encodes only newlines as NUL.
        let mut cols = line.splitn(9, |&b| b == b'\t');
        let seq = str::from_utf8(cols.next().unwrap())?.parse()?;
        if unterminated {
            // A log copied without the final newline is usable, but a partial
            // record must never become a success or a command to replay.
            ensure!(
                !cols.next().context("missing Host")?.is_empty(),
                "empty Host"
            );
            for name in ["Starttime", "JobRuntime", "Send", "Receive"] {
                let field = str::from_utf8(cols.next().context(name)?)?.trim();
                ensure!(field.parse::<f64>()?.is_finite(), "invalid {name}");
            }
        } else {
            cols.nth(4).context("missing Receive")?;
        }
        let exit: i32 = str::from_utf8(cols.next().context("missing Exitval")?)?.parse()?;
        let signal: i32 = str::from_utf8(cols.next().context("missing Signal")?)?.parse()?;
        let command = cols.next().context("missing Command")?;
        ensure!(!unterminated || !command.is_empty(), "incomplete Command");
        self.observe(seq, exit == 0 && signal == 0, true, None, || {
            Ok(command
                .iter()
                .map(|&b| if b == 0 { b'\n' } else { b })
                .collect())
        })
    }

    fn read_log(&mut self, path: &Path, opts: &LogOptions) -> Result<bool> {
        if Some(path) == opts.sqlite.as_deref() {
            let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            self.read_db(&reader)?;
            return Ok(false);
        }
        self.read_file(path, Some(path) == opts.jsonl.as_deref())
    }

    fn read_file(&mut self, path: &Path, json: bool) -> Result<bool> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        let mut n = 0;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            n += 1;
            let unterminated = !line.ends_with(b"\n");
            ensure!(!unterminated || !json, "incomplete log line {n}");
            if !unterminated {
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            }
            if !json && n == 1 {
                ensure!(
                    line.starts_with(b"Seq\t")
                        && line.ends_with(b"\tCommand")
                        && line.split(|b| *b == b'\t').count() == 9,
                    "invalid joblog header"
                );
                if unterminated {
                    return Ok(true);
                }
                continue;
            }
            let result = if json {
                self.read_json(&line)
            } else {
                self.read_tsv(&line, unterminated)
            };
            result.with_context(|| format!("invalid log line {n}"))?;
            if unterminated {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn read_json(&mut self, line: &[u8]) -> Result<()> {
        let row: Row = serde_json::from_slice(line)?;
        self.observe(
            row.seq,
            row.exit == 0 && row.signal == 0,
            row.finished,
            row.fingerprint,
            || {
                Ok(row
                    .command_bytes
                    .unwrap_or_else(|| row.command.into_bytes()))
            },
        )
    }

    fn read_db(&mut self, db: &Connection) -> Result<()> {
        // Do not read large command strings or resource maps for ordinary resumes.
        let sql = if self.failed.is_some() {
            "SELECT seq, exit=0 AND signal=0, finished, fingerprint,
                    COALESCE(command_bytes, CAST(command AS BLOB)) FROM rarallel_jobs ORDER BY id"
        } else if self.fingerprints.is_some() {
            "SELECT seq, exit=0 AND signal=0, finished, fingerprint FROM rarallel_jobs"
        } else if self.skip_failures {
            "SELECT seq, 1, 1, NULL FROM rarallel_jobs WHERE finished=1"
        } else {
            "SELECT seq, 1, 1, NULL FROM rarallel_jobs WHERE finished=1 AND exit=0 AND signal=0"
        };
        let mut statement = db.prepare(sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            self.observe(
                usize::try_from(row.get::<_, i64>(0)?)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                || Ok(row.get(4)?),
            )?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Row {
    seq: usize,
    slot: usize,
    attempt: usize,
    command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_bytes: Option<Vec<u8>>,
    start_time: f64,
    runtime: f64,
    send: u64,
    receive: u64,
    exit: i32,
    signal: i32,
    reason: Option<String>,
    resources: BTreeMap<String, String>,
    fingerprint: Option<String>,
    finished: bool,
}

impl Row {
    fn new(a: Attempt, start_time: f64) -> Self {
        let (command, command_bytes) = match String::from_utf8(a.command) {
            Ok(s) => (s, None),
            Err(e) => (
                String::from_utf8_lossy(e.as_bytes()).into_owned(),
                Some(e.into_bytes()),
            ),
        };
        Self {
            seq: a.seq,
            slot: a.slot,
            attempt: a.attempt,
            command,
            command_bytes,
            start_time,
            runtime: a.runtime.as_secs_f64(),
            send: a.send,
            receive: a.receive,
            exit: a.exit,
            signal: a.signal,
            reason: a.reason,
            resources: a.resources,
            fingerprint: a.fingerprint,
            finished: a.finished,
        }
    }

    fn insert(&self, db: &Connection) -> Result<()> {
        db.prepare_cached(
            "INSERT INTO rarallel_jobs (seq, slot, attempt, command, command_bytes,
             start_time, runtime, send, receive, exit, signal, reason, resources, fingerprint, finished)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )?.execute(params![
            i64::try_from(self.seq)?, i64::try_from(self.slot)?, i64::try_from(self.attempt)?, self.command, self.command_bytes,
            self.start_time, self.runtime, i64::try_from(self.send)?, i64::try_from(self.receive)?, self.exit, self.signal,
            self.reason, serde_json::to_string(&self.resources)?, self.fingerprint, self.finished,
        ])?;
        Ok(())
    }
}

/// SQLite normalizes paths (and interprets file: URIs) before opening the
/// database and its sidecars. Use one resolved filename for checks and I/O.
pub(crate) fn sqlite_path(path: &Path) -> Result<PathBuf> {
    ensure!(path != Path::new("-"), "SQLite requires a file");
    if path.as_os_str() == ":memory:" {
        return Ok(path.to_owned());
    }
    let name = path.file_name().context("missing SQLite joblog filename")?;
    ensure!(
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes()),
        "SQLite joblog must be a file"
    );
    if path.is_symlink() || path.try_exists()? {
        return path
            .canonicalize()
            .with_context(|| format!("cannot resolve SQLite joblog {}", path.display()));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent
        .canonicalize()
        .with_context(|| {
            format!(
                "cannot resolve SQLite joblog directory {}",
                parent.display()
            )
        })?
        .join(name))
}

fn open_db(path: &Path, append: bool) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS rarallel_jobs (
            id INTEGER PRIMARY KEY, seq INTEGER NOT NULL, slot INTEGER NOT NULL,
            attempt INTEGER NOT NULL, command TEXT NOT NULL, command_bytes BLOB,
            start_time REAL NOT NULL, runtime REAL NOT NULL, send INTEGER NOT NULL,
            receive INTEGER NOT NULL, exit INTEGER NOT NULL, signal INTEGER NOT NULL,
            reason TEXT, resources TEXT NOT NULL, fingerprint TEXT, finished INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS rarallel_resume ON rarallel_jobs(finished,exit,signal,seq);",
    )?;
    if !append {
        db.execute("DELETE FROM rarallel_jobs", [])?;
    }
    Ok(db)
}

type Output = Box<dyn Write + Send>;

fn output(path: &Path, append: bool) -> Result<Output> {
    if path == Path::new("-") {
        return Ok(Box::new(io::stdout()));
    }
    Ok(Box::new(
        OpenOptions::new()
            .write(true)
            .create(true)
            .append(append)
            .truncate(!append)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?,
    ))
}

struct Destinations {
    retry_digests: HashMap<usize, String>,
    tsv: Option<Output>,
    tsv_separator: bool,
    json: Option<Output>,
    db: Option<Connection>,
}

impl Destinations {
    fn write(&mut self, a: Attempt) -> Result<()> {
        let start = a.start.duration_since(UNIX_EPOCH)?.as_secs_f64();
        if a.finished
            && let Some(out) = &mut self.tsv
        {
            // Repair a missing record separator only if a row is appended.
            let separator = if self.tsv_separator { "\n" } else { "" };
            self.tsv_separator = false;
            let mut line = format!(
                "{separator}{}\t:\t{start:.3}\t{:10.3}\t{}\t{}\t{}\t{}\t",
                a.seq,
                a.runtime.as_secs_f64(),
                a.send,
                a.receive,
                a.exit,
                a.signal
            )
            .into_bytes();
            line.extend(a.command.iter().map(|&b| if b == b'\n' { 0 } else { b }));
            line.push(b'\n');
            out.write_all(&line).context("writing GNU joblog")?;
            out.flush()?;
        }
        if self.json.is_some() || self.db.is_some() {
            let mut row = Row::new(a, start);
            // --retry-failed executes an already expanded command. Rehashing it
            // would lose the original template and input needed for verification.
            if let Some(digest) = self.retry_digests.get(&row.seq) {
                row.fingerprint = Some(digest.clone());
            }
            if let Some(out) = &mut self.json {
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                out.write_all(&line).context("writing JSONL joblog")?;
                out.flush()?;
            }
            if let Some(db) = &self.db {
                row.insert(db).context("writing SQLite joblog")?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Logger {
    sender: Option<SyncSender<Attempt>>,
    ack: Option<Receiver<()>>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Logger {
    fn spawn(mut destinations: Destinations, stdout: bool) -> Result<Self> {
        let (sender, queue) = mpsc::sync_channel(16);
        // For --joblog - the next job's output must not overtake this row.
        let (written, ack) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("joblog".into())
            .spawn(move || {
                for attempt in queue {
                    destinations.write(attempt)?;
                    if stdout {
                        written.send(())?;
                    }
                }
                Ok(())
            })?;
        Ok(Self {
            sender: Some(sender),
            ack: stdout.then_some(ack),
            thread: Some(worker),
        })
    }

    pub(crate) fn writes_stdout(&self) -> bool {
        self.ack.is_some()
    }

    pub fn record(&mut self, attempt: &Attempt) -> Result<()> {
        if let Some(tx) = &self.sender
            && (tx.send(attempt.clone()).is_err()
                || self.ack.as_ref().is_some_and(|ack| ack.recv().is_err()))
        {
            self.close()?;
            bail!("joblog writer stopped");
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        self.sender.take();
        if let Some(worker) = self.thread.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("joblog writer panicked"))??;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.close()
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub(crate) fn tsv_path(path: &Path) -> (PathBuf, bool) {
    if let Some(name) = crate::raw(path.as_os_str()).strip_prefix(b"+") {
        (PathBuf::from(crate::os(name)), true)
    } else {
        (path.to_owned(), false)
    }
}

pub fn open(opts: &LogOptions) -> Result<(Resume, Logger)> {
    let continuing = opts.resume || opts.resume_failed || opts.retry_failed || opts.verified;
    let mut resume = Resume {
        skip_failures: opts.resume && !opts.resume_failed && !opts.verified && !opts.retry_failed,
        fingerprints: opts.verified.then(HashMap::new),
        failed: opts.retry_failed.then(BTreeMap::new),
        ..Resume::default()
    };
    let (tsv, plus) = opts.joblog.as_deref().map(tsv_path).unzip();
    let mut tsv_separator = false;
    let stdout = Path::new("-");
    let json = opts.jsonl.as_deref();
    let db = opts.sqlite.as_deref();
    let tsv = tsv.as_deref();
    ensure!(db != Some(stdout), "SQLite requires a file");
    ensure!(
        !opts.verified || db.is_some() || json.is_some(),
        "--resume-verified requires a structured log"
    );
    ensure!(
        !(opts.verified && opts.retry_failed),
        "--resume-verified requires the original input"
    );
    ensure!(
        !(tsv.is_some() && (tsv == json || tsv == db) || json.is_some() && json == db),
        "log formats require separate files"
    );
    if tsv.is_none() && json.is_none() && db.is_none() {
        ensure!(!continuing, "resume requires a joblog");
        return Ok((resume, Logger::default()));
    }

    if continuing {
        let mut sources = tsv
            .filter(|&p| !opts.verified && p != stdout)
            .into_iter()
            .chain(db)
            .chain(json);
        if let Some(path) = sources.next() {
            ensure!(path != stdout, "resume requires a readable log");
            if path.try_exists()? && path.metadata()?.len() > 0 {
                tsv_separator = resume
                    .read_log(path, opts)
                    .with_context(|| format!("reading {}", path.display()))?;
            }
        }
        // A verified resume reads its state from the structured log. The TSV
        // still needs a complete final row and possibly a separator on append.
        if opts.verified
            && let Some(path) = tsv.filter(|&p| p != stdout)
            && path.try_exists()?
        {
            tsv_separator = Resume::default()
                .read_file(path, false)
                .with_context(|| format!("reading {}", path.display()))?;
        }
        // TSV determines which commands to retry, but only a structured log
        // can supply the original fingerprints. Check all existing histories
        // before opening any of them for append.
        if opts.retry_failed {
            for path in sources {
                if path == stdout || !path.try_exists()? || path.metadata()?.len() == 0 {
                    continue;
                }
                let mut other = Resume {
                    failed: Some(BTreeMap::new()),
                    ..Resume::default()
                };
                other
                    .read_log(path, opts)
                    .with_context(|| format!("reading {}", path.display()))?;
                ensure!(
                    resume.failed == other.failed,
                    "conflicting failed commands in {}",
                    path.display()
                );
                for (seq, digest) in other.retry_digests {
                    if let Some(old) = resume.retry_digests.get(&seq) {
                        ensure!(old == &digest, "conflicting fingerprints for job {seq}");
                    } else {
                        resume.retry_digests.insert(seq, digest);
                    }
                }
            }
        }
    }
    if opts.dry_run {
        return Ok((resume, Logger::default()));
    }
    let destinations = Destinations {
        retry_digests: std::mem::take(&mut resume.retry_digests),
        tsv_separator,
        db: db.map(|p| open_db(p, continuing)).transpose()?,
        json: json.map(|p| output(p, continuing)).transpose()?,
        tsv: tsv
            .map(|p| {
                let append = plus.unwrap_or_default()
                    || (continuing && p != stdout && p.try_exists()? && p.metadata()?.len() > 0);
                let mut out = output(p, append)?;
                if !append {
                    out.write_all(HEADER)?;
                    out.flush()?;
                }
                Ok::<_, anyhow::Error>(out)
            })
            .transpose()?,
    };
    let logger = Logger::spawn(destinations, tsv == Some(stdout) || json == Some(stdout))?;
    Ok((resume, logger))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};
    use tempfile::tempdir;

    fn attempt(seq: usize, exit: i32) -> Attempt {
        Attempt {
            seq,
            original_slot: 2,
            slot: 2,
            attempt: 1,
            command: b"echo a\tb\n\xff".to_vec(),
            start: UNIX_EPOCH + Duration::from_millis(123456),
            runtime: Duration::from_millis(125),
            send: 3,
            receive: 7,
            exit,
            signal: 0,
            reason: None,
            resources: BTreeMap::from([("gpu".into(), "0".into())]),
            fingerprint: Some(format!("input{seq}")),
            finished: true,
        }
    }

    fn write_attempts(opts: &LogOptions, rows: &[Attempt]) -> Result<()> {
        let (_, mut writer) = open(opts)?;
        for a in rows {
            writer.record(a)?;
        }
        writer.finish()
    }

    #[test]
    fn gnu_tsv_is_byte_exact_and_omits_intermediate_failures() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("joblog");
        let mut opts = LogOptions {
            joblog: Some(path.clone()),
            ..LogOptions::default()
        };
        let mut first = attempt(1, 1);
        first.finished = false;
        write_attempts(&opts, &[first, attempt(1, 3)])?;
        let expected = [
            HEADER,
            b"1\t:\t123.456\t     0.125\t3\t7\t3\t0\techo a\tb\0\xff\n",
        ]
        .concat();
        assert_eq!(fs::read(&path)?, expected);

        opts.retry_failed = true;
        opts.dry_run = true;
        let (mut state, _) = open(&opts)?;
        assert_eq!(state.retries(), Some(vec![(1, attempt(1, 3).command)]));
        assert_eq!(fs::read(&path)?, expected);

        opts.retry_failed = false;
        opts.dry_run = false;
        opts.joblog = Some(PathBuf::from(format!("+{}", path.display())));
        write_attempts(&opts, &[attempt(2, 0)])?;
        let log = fs::read(path)?;
        assert!(log.starts_with(&expected));
        assert!(log[expected.len()..].starts_with(b"2\t:"));
        Ok(())
    }

    #[test]
    fn resumes_and_retries_in_sequence_order_across_all_formats() -> Result<()> {
        let dir = tempdir()?;
        let mut options = LogOptions {
            joblog: Some(dir.path().join("gnu")),
            jsonl: Some(dir.path().join("joblog.jsonl")),
            sqlite: Some(dir.path().join("joblog.sqlite")),
            ..LogOptions::default()
        };
        let mut killed = attempt(65, 0);
        killed.signal = 9;
        let mut previous = attempt(3, 1);
        previous.command = b"false".to_vec();
        write_attempts(
            &options,
            &[killed, previous, attempt(64, 2), attempt(63, 0)],
        )?;
        options.resume_failed = true;
        write_attempts(&options, &[attempt(3, 1), attempt(64, 0)])?;
        for i in 0..3 {
            let mut opts = LogOptions {
                joblog: if i == 0 { options.joblog.clone() } else { None },
                jsonl: if i == 1 { options.jsonl.clone() } else { None },
                sqlite: if i == 2 { options.sqlite.clone() } else { None },
                resume: true,
                dry_run: true,
                ..LogOptions::default()
            };
            let (state, _) = open(&opts)?;
            assert!(state.skip(3, None)?);
            assert!(!state.skip(2, None)?);
            opts.resume = false;
            opts.resume_failed = true;
            let (state, _) = open(&opts)?;
            assert!(state.skip(63, None)?);
            assert!(state.skip(64, None)?);
            assert!(!state.skip(65, None)?);
            assert!(!state.skip(3, None)?);
            opts.resume_failed = false;
            opts.retry_failed = true;
            let (mut state, _) = open(&opts)?;
            assert_eq!(
                state.retries(),
                Some(vec![
                    (3, attempt(3, 1).command),
                    (65, attempt(65, 0).command)
                ])
            );
        }
        Ok(())
    }

    #[test]
    fn verified_checks_failed_unfinished_and_completed_inputs() -> Result<()> {
        let dir = tempdir()?;
        let mut opts = LogOptions {
            joblog: Some(dir.path().join("gnu")),
            jsonl: Some(dir.path().join("json")),
            sqlite: Some(dir.path().join("sqlite")),
            ..LogOptions::default()
        };
        let mut unfinished = attempt(3, 1);
        unfinished.finished = false;
        write_attempts(&opts, &[attempt(1, 0), attempt(2, 1), unfinished])?;
        opts.verified = true;
        opts.dry_run = true;
        for _ in 0..2 {
            let (state, _) = open(&opts)?;
            assert!(state.skip(1, Some("input1"))?);
            assert!(!state.skip(2, Some("input2"))?);
            assert!(!state.skip(3, Some("input3"))?);
            assert!(!state.skip(4, Some("new"))?);
            for seq in 1..=3 {
                assert!(state.skip(seq, Some("different")).is_err());
            }
            opts.sqlite = None;
        }
        opts.jsonl = None;
        assert!(open(&opts).is_err());
        Ok(())
    }

    #[test]
    fn retry_preserves_verified_input_identity() -> Result<()> {
        let dir = tempdir()?;
        let mut opts = LogOptions {
            sqlite: Some(dir.path().join("jobs.sqlite")),
            ..LogOptions::default()
        };
        write_attempts(&opts, &[attempt(1, 7)])?;
        opts.retry_failed = true;
        let mut replay = attempt(1, 0);
        replay.fingerprint = Some("replay command".into());
        write_attempts(&opts, &[replay])?;
        opts.retry_failed = false;
        opts.verified = true;
        let (state, _) = open(&opts)?;
        assert!(state.skip(1, Some("input1"))?);
        Ok(())
    }

    #[test]
    fn refuses_corrupt_history_without_modifying_it() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("joblog");
        let opts = LogOptions {
            joblog: Some(path.clone()),
            resume_failed: true,
            ..LogOptions::default()
        };
        for bad in [b"bad\n".as_slice(), b"truncated"] {
            let bytes = [HEADER, bad].concat();
            fs::write(&path, &bytes)?;
            assert!(open(&opts).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn writer_errors_are_not_lost_at_shutdown() -> Result<()> {
        struct Fails;
        impl Write for Fails {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("disk full"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let output = Destinations {
            retry_digests: HashMap::new(),
            tsv_separator: false,
            tsv: Some(Box::new(Fails)),
            db: None,
            json: None,
        };
        let mut logger = Logger::spawn(output, false)?;
        logger.record(&attempt(1, 0))?;
        assert!(format!("{:#}", logger.finish().unwrap_err()).contains("disk full"));
        Ok(())
    }
}
