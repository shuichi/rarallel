use crate::{
    cli::{Mode, Options},
    model::*,
    output::{self, Budget, Capture},
    platform, raw, template,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    io,
    process::Stdio,
    sync::Arc,
    time::{Instant, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

pub struct Task {
    pub index: usize,
    pub original_slot: Option<usize>,
    pub temp: Option<tempfile::TempDir>,
    pub job: Job,
    pub attempt: Attempt,
    pub argv: Vec<OsString>,
    pub stream: Option<mpsc::Receiver<Payload>>,
}
pub struct Completed {
    pub task: Task,
    pub stdout: Capture,
    pub stderr: Capture,
}

impl Task {
    /// For --exec, return the end of the quoted executable in the display
    /// command. The UI must not guess argv boundaries by splitting on spaces.
    pub fn prepare(&mut self, o: &Options) -> Result<Option<usize>> {
        let a = &mut self.attempt;
        if o.cat || o.fifo {
            let temp = tokio::task::block_in_place(|| tempfile::tempdir_in(&o.tmpdir))?;
            let path = temp.path().canonicalize()?.join("input");
            self.job.args = vec![raw(path.as_os_str())];
            self.temp = Some(temp);
        }
        if !o.logs.retry_failed && !crate::fast::batched(o) {
            // --cat/--fifo expose the temporary path as an ordinary argument,
            // so the template also applies its usual implicit trailing {}.
            let payload = if o.cat || o.fifo {
                self.job.payload.take()
            } else {
                None
            };
            let original = *self.original_slot.get_or_insert(a.slot);
            self.argv = template::render(&o.template, &self.job, original, &a.resources)?;
            if payload.is_some() {
                self.job.payload = payload;
            }
            ensure!(!self.argv.is_empty(), "empty command");
            let words = self
                .argv
                .iter()
                .map(|s| {
                    if o.template.exec {
                        template::quote(&raw(s), OsStr::new("sh"))
                    } else {
                        Ok(raw(s))
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            a.command = words.join(&b' ');
            return Ok(o.template.exec.then(|| words[0].len()));
        }
        Ok(None)
    }
    fn command(&self, o: &Options) -> Result<Command> {
        let a = &self.attempt;
        let mut cmd = if crate::fast::batched(o) {
            let mut c = Command::new(&o.template.shell);
            c.arg("-s");
            c
        } else if o.template.exec {
            let mut c = Command::new(&self.argv[0]);
            c.args(&self.argv[1..]);
            c
        } else {
            Command::from(platform::shell_command(&o.template.shell, &self.argv[0]))
        };
        cmd.env("PARALLEL_SEQ", a.seq.to_string())
            .env("PARALLEL_JOBSLOT", a.slot.to_string())
            .env("PARALLEL_JOBSLOT0", (a.slot - 1).to_string())
            .env("PARALLEL_PID", std::process::id().to_string())
            .env("PARALLEL_SSHLOGIN", ":")
            .env("PARALLEL_SSHHOST", ":");
        if let Some(dir) = &self.temp {
            cmd.env("PARALLEL_TMP", dir.path().canonicalize()?.join("input"));
        } else if let Some(dir) = &o.scratch {
            cmd.env(
                "PARALLEL_TMP",
                dir.path().join(format!("{}-{}", a.seq, a.attempt)),
            );
        }
        if let Some(var) = &o.slot_var {
            cmd.env(var, (a.slot - 1).to_string());
        }
        for (pool, value) in &a.resources {
            cmd.env(
                format!("RARALLEL_POOL_{}", pool.to_ascii_uppercase()),
                value,
            );
        }
        let stdin = if o.cat || o.fifo {
            Stdio::null()
        } else if self.job.payload.is_some() {
            Stdio::piped()
        } else if a.seq == 1
            && !o
                .input
                .sources
                .iter()
                .any(|s| matches!(s.kind, SourceKind::Stdin))
        {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        cmd.stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        crate::terminal::configure(&mut cmd, &o.terminal, self.job.payload.is_some())?;
        if o.terminal.tty && o.mode == Mode::Ungroup && o.results.is_none() && o.files.is_none() {
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
        #[cfg(unix)]
        if let Some(priority) = o.nice {
            // SAFETY: setpriority is called directly before exec without allocations or locks.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::setpriority(libc::PRIO_PROCESS, 0, priority) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        Ok(cmd)
    }
}

async fn send_payload(
    p: &Payload,
    w: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> io::Result<u64> {
    use std::io::SeekFrom;
    match p {
        Payload::Bytes(b) => {
            w.write_all(b).await?;
            Ok(b.len() as u64)
        }
        Payload::File { path, offset, len } => {
            let mut f = tokio::fs::File::open(path).await?;
            f.seek(SeekFrom::Start(*offset)).await?;
            tokio::io::copy(&mut f.take(*len), w).await
        }
        Payload::Spool(file) => {
            let mut f = tokio::fs::File::from_std(file.try_clone()?);
            f.rewind().await?;
            tokio::io::copy(&mut f, w).await
        }
    }
}
async fn feed(
    stdin: Option<ChildStdin>,
    payload: Option<&Payload>,
    stream: &mut Option<mpsc::Receiver<Payload>>,
) -> Result<u64> {
    let (Some(mut w), Some(first)) = (stdin, payload) else {
        return Ok(0);
    };
    let mut bytes = 0;
    let result: io::Result<()> = async {
        bytes += send_payload(first, &mut w).await?;
        if let Some(rx) = stream {
            while let Some(next) = rx.recv().await {
                bytes += send_payload(&next, &mut w).await?;
            }
        }
        w.shutdown().await
    }
    .await;
    if let Err(e) = result
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e.into());
    }
    Ok(bytes)
}

struct GeneratedFiles<'a> {
    cleanup: Vec<(std::path::PathBuf, same_file::Handle)>,
    _reservation: crate::results::Reservation<'a>,
}

impl Drop for GeneratedFiles<'_> {
    fn drop(&mut self) {
        for (path, original) in self.cleanup.drain(..) {
            // A child may move the generated file and leave its own output
            // under that name. Only remove the original regular file.
            if path.symlink_metadata().is_ok_and(|m| m.is_file())
                && same_file::Handle::from_path(&path).is_ok_and(|current| current == original)
            {
                drop(original);
                if let Err(e) = std::fs::remove_file(&path) {
                    eprintln!("rarallel: Warning: cannot clean up {}: {e}", path.display());
                }
            }
        }
    }
}

async fn materialize<'a>(task: &Task, o: &'a Options) -> Result<Option<GeneratedFiles<'a>>> {
    if o.templates.is_empty() && o.results.as_deref().is_none_or(crate::results::is_table) {
        return Ok(None);
    }
    let expand = |s: &OsString| {
        template::expand(
            &o.template,
            &task.job,
            task.attempt.slot,
            &task.attempt.resources,
            s,
        )
    };
    let paths = o
        .templates
        .iter()
        .map(|(name, _)| expand(name).map(std::path::PathBuf::from))
        .collect::<Result<Vec<_>>>()?;
    let mut files = GeneratedFiles {
        cleanup: Vec::new(),
        _reservation: tokio::task::block_in_place(|| {
            crate::results::reserve(o, &task.job, &task.attempt, paths.clone())
        })?,
    };
    for (dest, (_, body)) in paths.into_iter().zip(&o.templates) {
        let contents = raw(&expand(body)?);
        if o.cleanup {
            let mut file = tokio::fs::File::create_new(&dest).await.with_context(|| {
                format!("--cleanup needs a new template file {}", dest.display())
            })?;
            let original = same_file::Handle::from_path(&dest)?;
            files.cleanup.push((dest, original));
            file.write_all(&contents).await?;
            file.flush().await?;
        } else {
            tokio::fs::write(&dest, contents)
                .await
                .with_context(|| format!("writing template {}", dest.display()))?;
        }
    }
    Ok(Some(files))
}

pub async fn run(
    mut task: Task,
    o: Arc<Options>,
    budget: Budget,
    stop: CancellationToken,
    head: tokio::sync::watch::Receiver<usize>,
    control: Option<tokio::sync::watch::Receiver<crate::control::Decision>>,
) -> Result<Completed> {
    let live_input = task.stream.take();
    let replayable = live_input.is_none();
    let workdir = crate::workdir::prepare(
        &o,
        &task.job,
        task.original_slot.unwrap_or(task.attempt.slot),
        &task.attempt.resources,
    )?;
    let _generated = materialize(&task, &o).await?;
    if o.logs.dry_run {
        let mut text = task.attempt.command.clone();
        for _ in 0..o.shell_quote {
            anyhow::ensure!(text.len() < 1 << 24, "quoted command too large");
            text = template::quote(&text, &o.template.shell)?;
        }
        text.push(b'\n');
        task.attempt.receive = text.len() as u64;
        return Ok(Completed {
            task,
            stdout: Capture::bytes(text),
            stderr: Capture::bytes(vec![]),
        });
    }
    let mut prepared_bytes = 0;
    let file = task.temp.as_ref().map(|d| d.path().join("input"));
    if let (Some(path), Some(payload)) = (&file, &task.job.payload) {
        if o.cat {
            let mut output = tokio::fs::File::create_new(path).await?;
            prepared_bytes = send_payload(payload, &mut output).await?;
            output.flush().await?;
        }
        #[cfg(unix)]
        if o.fifo {
            use std::os::unix::ffi::OsStrExt;
            let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: the path is NUL terminated and inside a new private directory.
            if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
    }
    if stop.is_cancelled() {
        task.attempt.exit = -1;
        task.attempt.reason = Some("cancelled".to_owned());
        task.attempt.finished = true;
        return Ok(Completed {
            task,
            stdout: Capture::bytes(vec![]),
            stderr: Capture::bytes(vec![]),
        });
    }
    let tries = if let Some(expr) = &o.retry_expression {
        let value = template::expand(
            &o.template,
            &task.job,
            task.attempt.slot,
            &task.attempt.resources,
            expr,
        )?;
        crate::cli::retry_count(&value.to_string_lossy())
            .context("invalid expanded --retries count")?
    } else {
        o.retries
    };
    let mut cmd = task.command(&o)?;
    if let Some(dir) = &workdir {
        cmd.current_dir(dir.path());
    }
    let _tmux = crate::terminal::wrap(&mut cmd, &o.terminal, &task.attempt).await?;
    let tag = o
        .tag
        .as_deref()
        .map(|s: &OsStr| {
            template::expand(
                &o.template,
                &task.job,
                task.attempt.slot,
                &task.attempt.resources,
                s,
            )
        })
        .transpose()?
        .map(|s| raw(&s));
    let mode = if o.results.is_some() || o.files.is_some() {
        Mode::Group
    } else {
        o.mode
    };
    let order = (o.keep && mode == Mode::Lines).then_some((task.index, head));
    let a = &mut task.attempt;
    a.start = SystemTime::now();
    let t = Instant::now();
    let mut child = cmd.spawn().with_context(|| {
        format!(
            "cannot launch {}",
            cmd.as_std().get_program().to_string_lossy()
        )
    })?;
    let group = match platform::Group::attach(&child) {
        Ok(g) => g,
        Err(e) => {
            let _ = child.kill().await;
            return Err(e.into());
        }
    };
    let stdin = child.stdin.take();
    let stdout = crate::terminal::reader(child.stdout.take());
    let stderr = crate::terminal::reader(child.stderr.take());
    let mut killed = None;
    let input_done = CancellationToken::new();
    let outcome = {
        let wait = async {
            let wait_child = async {
                let status = child.wait().await;
                input_done.cancel();
                Ok::<_, anyhow::Error>(status?)
            };
            let send = async {
                #[cfg(unix)]
                if o.fifo
                    && let (Some(path), Some(payload)) = (&file, &task.job.payload)
                {
                    loop {
                        match tokio::net::unix::pipe::OpenOptions::new().open_sender(path) {
                            Ok(mut writer) => {
                                return match send_payload(payload, &mut writer).await {
                                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
                                    v => Ok(v?),
                                };
                            }
                            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                                tokio::time::sleep(std::time::Duration::from_millis(2)).await
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
                // Release the receiver as soon as the child stops reading.
                // Ordered display can retain a completed Task indefinitely.
                let mut live_input = live_input;
                feed(stdin, task.job.payload.as_ref(), &mut live_input).await
            };
            let write_input = async {
                tokio::select! {
                    biased;
                    result=send=>result,
                    _=input_done.cancelled()=>Ok(0)
                }
            };
            tokio::try_join!(
                wait_child,
                write_input,
                output::drain(
                    stdout,
                    false,
                    mode,
                    (task.job.seq, tag.as_deref()),
                    &o,
                    budget.clone(),
                    order.clone()
                ),
                output::drain(
                    stderr,
                    true,
                    mode,
                    (task.job.seq, tag.as_deref()),
                    &o,
                    budget.clone(),
                    order.clone()
                )
            )
        };
        tokio::pin!(wait);
        let deadline = crate::control::wait(&group, o.timeout, control);
        let outcome = tokio::select! {
            biased;
            result=&mut wait=>Some(result),
            _=stop.cancelled()=>{killed=Some("cancelled");None},
            reason=deadline=>{killed=Some(reason);None},
        };
        if let Some(result) = outcome {
            result
        } else {
            input_done.cancel();
            let mut stopped = None;
            for &(sig, pause) in &o.term_seq {
                group.terminate(sig);
                if let Ok(result) = tokio::time::timeout(pause, &mut wait).await {
                    stopped = Some(result);
                    break;
                }
            }
            if let Some(done) = stopped {
                done
            } else {
                group.terminate(9);
                wait.await
            }
        }
    };
    let (status, send, out, err) = match outcome {
        Ok(x) => x,
        Err(e) => {
            group.terminate(9);
            let _ = child.wait().await;
            return Err(e);
        }
    };
    a.runtime = t.elapsed();
    a.send = send + prepared_bytes;
    a.receive = out.size;
    a.signal = platform::signal(status);
    a.exit = if killed.is_some() {
        -1
    } else if out.compression_failed || err.compression_failed {
        255
    } else {
        status.code().unwrap_or(0)
    };
    a.reason = killed
        .or(if a.signal != 0 {
            Some("signal")
        } else if a.exit != 0 {
            Some("nonzero_exit")
        } else {
            None
        })
        .map(String::from);
    let pressure_retry = killed == Some("mem") && replayable;
    a.finished =
        a.reason.is_none() || (!pressure_retry && a.attempt >= tries) || stop.is_cancelled();
    Ok(Completed {
        task,
        stdout: out,
        stderr: err,
    })
}
