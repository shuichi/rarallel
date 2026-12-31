//! Stream a shared input to concurrent jobs. If all readers cannot be
//! scheduled together, spool once and reopen independently for each job.
use crate::model::{InputOptions, Job, Payload, SourceKind};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    sync::Weak,
};
use tempfile::NamedTempFile;
use tokio::sync::mpsc::{self, Receiver, Sender};

type Work = (Job, Option<Receiver<Payload>>);

/// All readers must fit at once: otherwise a full queue for an unscheduled
/// job would prevent a running job from ever receiving EOF.
pub fn live(o: &crate::cli::Options) -> bool {
    if !o.tee
        || !o.input.pipe
        || o.input.pipepart
        || o.cat
        || o.fifo
        || o.input.round_robin
        || o.fast
        || o.jobs_file.is_some()
        || o.auto_jobs
        || o.memsuspend.is_some()
        || o.memfree.is_some()
        || o.max_load.is_some()
        || o.noswap
        || o.limit.is_some()
        || o.terminal.interactive
        || o.terminal.open_tty
        || o.terminal.tty
        || o.halt.is_some()
        || o.retries != 1
        || o.logs.retry_failed
        || o.input.milestone.is_some()
        || o.input.sources.is_empty()
    {
        return false;
    }
    // Bound the number of jobs before dispatching any of them. Each :::
    // value has an implicit trailing delimiter and can contain extra ones.
    let [sep] = o.input.delimiter.as_deref().unwrap_or(b"\n") else {
        return false;
    };
    let mut product = 1usize;
    let mut group = 0;
    for source in &o.input.sources {
        let SourceKind::Values(values) = &source.kind else {
            return false;
        };
        let rows = values.iter().fold(values.len(), |count, value| {
            // CSV may combine quoted newlines and may split on a lone CR.
            // Count both as boundaries to keep the estimate conservative.
            let extra = if o.input.csv && *sep == b'\n' {
                memchr::memchr2_iter(b'\r', b'\n', value).count()
            } else {
                memchr::memchr_iter(*sep, value).count()
            };
            count.saturating_add(extra)
        });
        // --link cycles to the longest list, :::+ zips to the shortest.
        // A missing dimension may contribute a single empty argument.
        let rows = rows.max(1);
        if o.input.link {
            group = group.max(rows);
        } else if source.linked && group != 0 {
            group = group.min(rows);
        } else {
            product = product.saturating_mul(group.max(1));
            group = rows;
        }
    }
    product.saturating_mul(group) <= o.jobs
}

/// Dispatch every receiver before reading the first byte. Dropping tx
/// signals that the work list is complete, independently of stdin EOF.
pub async fn broadcast(mut jobs: Receiver<Job>, tx: Sender<Work>) -> Result<()> {
    let mut streams = vec![];
    while let Some(mut job) = jobs.recv().await {
        let (send, rx) = mpsc::channel(1);
        job.payload = Some(Payload::Bytes(Bytes::new()));
        if tx.send((job, Some(rx))).await.is_err() {
            return Ok(());
        }
        streams.push(send);
    }
    drop(tx);
    if streams.iter().all(Sender::is_closed) {
        return Ok(());
    }
    let (send, mut chunks) = mpsc::channel(1);
    // A detached OS thread (not Tokio's blocking pool) keeps a pending
    // stdin read from delaying runtime shutdown after cancellation.
    std::thread::Builder::new()
        .name("tee-stdin".into())
        .spawn(move || {
            if let Err(e) = read_input(&send) {
                let _ = send.blocking_send(Err(e));
            }
        })?;

    loop {
        streams.retain(|s| !s.is_closed());
        // Waiting for every stream's closure in sequence is enough. It
        // also works when stdin stays open but every child has exited.
        let bytes = tokio::select! {
            biased;
            _ = async { for s in &streams { s.closed().await; } } => return Ok(()),
            chunk = chunks.recv() => match chunk {
                Some(data) => data.context("reading --tee input")?,
                None => return Ok(()),
            }
        };
        for stream in &streams {
            // Closed workers are intentionally skipped; live workers exert
            // backpressure and share a single allocation for this chunk.
            let _ = stream.send(Payload::Bytes(bytes.clone())).await;
        }
    }
}

fn read_input(tx: &Sender<io::Result<Bytes>>) -> io::Result<()> {
    let mut input = io::stdin();
    while !tx.is_closed() {
        #[cfg(unix)]
        {
            // Periodically observe cancellation even if stdin remains open.
            let mut fd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd is one initialized pollfd, exclusively borrowed for this call.
            match unsafe { libc::poll(&mut fd, 1, 100) } {
                -1 => {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                0 => continue,
                _ => (),
            }
        }
        let mut buf = vec![0; 64 * 1024];
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => buf.truncate(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        if tx.blocking_send(Ok(Bytes::from(buf))).is_err() {
            break;
        }
    }
    Ok(())
}

enum Input {
    Stdin(Weak<NamedTempFile>),
    File(PathBuf, u64),
}

// Only the scheduler owns the directory entry. A thread blocked reading
// stdin must not keep it alive when Ctrl-C ends the run before input EOF.
fn reopen(spool: &Weak<NamedTempFile>) -> Result<File> {
    spool
        .upgrade()
        .context("--tee spool closed")?
        .reopen()
        .context("reopening --tee spool")
}

impl Input {
    fn payload(&self) -> Result<Payload> {
        Ok(match self {
            // try_clone() would share a seek offset between concurrent readers.
            // Reopening also lets each job outlive the spool's directory entry.
            Self::Stdin(file) => Payload::Spool(reopen(file)?),
            Self::File(path, len) => Payload::File {
                path: path.clone(),
                offset: 0,
                len: *len,
            },
        })
    }
}

pub(crate) fn produce(
    opts: InputOptions,
    tx: Sender<Job>,
    spool: Option<Weak<NamedTempFile>>,
) -> Result<()> {
    produce_from(opts, tx, io::stdin(), spool)
}

fn produce_from(
    mut opts: InputOptions,
    tx: Sender<Job>,
    mut stdin: impl Read,
    spool: Option<Weak<NamedTempFile>>,
) -> Result<()> {
    let input = if opts.pipepart {
        let index = opts
            .sources
            .iter()
            .position(|s| matches!(s.kind, SourceKind::File(_)))
            .context("--pipe-part --tee requires a file via -a or ::::")?;
        let SourceKind::File(path) = opts.sources.remove(index).kind else {
            unreachable!()
        };
        let meta = path
            .metadata()
            .with_context(|| format!("opening {}", path.display()))?;
        ensure!(meta.is_file(), "--pipe-part --tee requires a regular file");
        Input::File(path, meta.len())
    } else {
        if opts.sources.is_empty()
            || opts.sources.len() == 1 && matches!(opts.sources[0].kind, SourceKind::Stdin)
        {
            // With stdin reserved for data and no ::: arguments there are no jobs.
            return Ok(());
        }
        ensure!(
            !opts
                .sources
                .iter()
                .any(|s| matches!(s.kind, SourceKind::Stdin)),
            "cannot use stdin for both --tee data and arguments"
        );
        let spool = spool.context("missing --tee spool")?;
        io::copy(&mut stdin, &mut reopen(&spool)?).context("spooling --tee input")?;
        Input::Stdin(spool)
    };
    if tx.is_closed() {
        return Ok(());
    }
    // With --pipe-part the data comes from a file. If removing that file
    // left no argument source, produce() defaults to arguments from stdin.
    opts.pipe = false;
    opts.pipepart = false;
    let (args, mut rx) = mpsc::channel(1);
    let reader = std::thread::Builder::new()
        .name("tee-args".into())
        .spawn(move || crate::input::produce(opts, args))?;
    while let Some(mut job) = rx.blocking_recv() {
        job.payload = Some(input.payload()?);
        if tx.blocking_send(job).is_err() {
            return Ok(());
        }
    }
    reader
        .join()
        .map_err(|_| anyhow::anyhow!("--tee argument reader panicked"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Source;
    use std::sync::Arc;

    fn options() -> InputOptions {
        InputOptions {
            pipe: true,
            sources: vec![Source {
                linked: false,
                kind: SourceKind::Values(vec![b"x".to_vec(), b"y".to_vec()]),
            }],
            ..InputOptions::default()
        }
    }

    #[test]
    fn live_requires_enough_fixed_slots_for_the_whole_input() {
        let mut o = crate::cli::Options {
            tee: true,
            jobs: 2,
            retries: 1,
            input: options(),
            ..Default::default()
        };
        assert!(live(&o));
        o.input.csv = true;
        assert!(live(&o));
        o.input.sources[0].kind = SourceKind::Values(vec![b"x\ry\rz".to_vec()]);
        assert!(!live(&o));
        o.input = options();
        o.jobs = 1;
        assert!(!live(&o));
        o.jobs = 2;
        o.jobs_file = Some("slots".into());
        assert!(!live(&o));
        o.jobs_file = None;
        o.memsuspend = Some(1);
        assert!(!live(&o));
        o.memsuspend = None;
        o.cat = true;
        assert!(!live(&o));
        o.cat = false;
        o.fifo = true;
        assert!(!live(&o));
        o.fifo = false;
        o.input.sources[0].kind = SourceKind::Values(vec![b"x\ny\nz".to_vec()]);
        assert!(!live(&o));
        o.input.delimiter = Some(vec![0]);
        assert!(live(&o));
        o.input.sources[0].kind = SourceKind::File("items".into());
        assert!(!live(&o));
    }

    #[test]
    fn live_bounds_products_and_linked_sources_before_starting_workers() {
        let mut o = crate::cli::Options {
            tee: true,
            jobs: 2,
            retries: 1,
            input: options(),
            ..Default::default()
        };
        o.input.sources.push(Source {
            linked: false,
            kind: SourceKind::Values(vec![b"a\nb\nc".to_vec()]),
        });
        assert!(!live(&o));
        o.jobs = 6;
        assert!(live(&o));
        o.jobs = 2;
        o.input.sources[1].linked = true;
        assert!(live(&o));
        o.input.link = true;
        assert!(!live(&o));
        o.jobs = 3;
        assert!(live(&o));
        o.input.link = false;
        o.input.sources[1].linked = false;
        o.input.sources.push(Source {
            linked: false,
            kind: SourceKind::Values(vec![]),
        });
        assert!(!live(&o));
    }

    #[test]
    fn stdin_readers_have_independent_offsets_and_outlive_the_producer() -> Result<()> {
        let (tx, mut jobs) = mpsc::channel(2);
        let spool = Arc::new(NamedTempFile::new()?);
        produce_from(
            options(),
            tx,
            &b"\xffabc\0\n"[..],
            Some(Arc::downgrade(&spool)),
        )?;
        drop(spool);
        let first = jobs.blocking_recv().unwrap();
        let second = jobs.blocking_recv().unwrap();
        assert_eq!(first.args, [b"x"]);
        assert_eq!(second.args, [b"y"]);
        let Some(Payload::Spool(mut a)) = first.payload else {
            panic!()
        };
        let Some(Payload::Spool(mut b)) = second.payload else {
            panic!()
        };
        let mut head = [0; 2];
        a.read_exact(&mut head)?;
        assert_eq!(head, [255, b'a']);
        let mut data = Vec::new();
        b.read_to_end(&mut data)?;
        assert_eq!(data, b"\xffabc\0\n");
        data.clear();
        a.read_to_end(&mut data)?;
        assert_eq!(data, b"bc\0\n");
        Ok(())
    }

    #[test]
    fn pipe_part_reuses_the_file_for_each_argument() -> Result<()> {
        let file = NamedTempFile::new()?;
        file.as_file().set_len(8193)?;
        let mut opts = options();
        opts.pipe = false;
        opts.pipepart = true;
        opts.sources.insert(
            0,
            Source {
                linked: false,
                kind: SourceKind::File(file.path().to_owned()),
            },
        );
        let (tx, mut jobs) = mpsc::channel(2);
        produce_from(opts, tx, io::empty(), None)?;
        for seq in 1..=2 {
            let job = jobs.blocking_recv().unwrap();
            assert_eq!(job.seq, seq);
            assert!(
                matches!(job.payload, Some(Payload::File {path,offset:0,len:8193}) if path==file.path())
            );
        }
        Ok(())
    }
}
