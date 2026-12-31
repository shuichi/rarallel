//! GNU --fast amortizes the cost of starting a shell across short commands.
//! Keep this path opt-in: commands in the same batch may share shell state.
use crate::{
    cli::Options,
    model::{Job, Payload},
    platform, raw, template,
};
use anyhow::{Result, ensure};
use std::{ffi::OsStr, path::Path, sync::Arc};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

// A shell batch is opaque to the scheduler. Use ordinary jobs when we need
// per-job confirmation, streams or TSV rows, retaining --fast's exit policy.
pub fn batched(o: &Options) -> bool {
    o.fast && !o.terminal.interactive && o.tag.is_none() && o.logs.joblog.is_none()
}

pub fn validate(o: &Options) -> Result<()> {
    let shell = Path::new(&o.template.shell)
        .file_stem()
        .and_then(|s| s.to_str());
    ensure!(
        platform::is_pwsh(&o.template.shell)
            || matches!(shell, Some("sh" | "bash" | "zsh" | "dash" | "ksh")),
        "--fast requires pwsh or a POSIX-style shell"
    );
    ensure!(
        !o.input.pipe
            && !o.input.pipepart
            && !o.template.exec
            && !o.semaphore.enabled
            && o.logs.jsonl.is_none()
            && o.logs.sqlite.is_none()
            && o.results.is_none()
            && o.files.is_none()
            && o.pools.is_empty()
            && !o.tui
            && !o.summary
            && o.progress.is_none()
            && !o.trace
            && !o.verbose
            && o.workdir.is_none()
            && o.retries == 1
            && o.halt.is_none()
            && o.timeout.is_none()
            && o.timeout_factor.is_none()
            && o.templates.is_empty()
            && o.filters.is_empty()
            && o.limit.is_none()
            && o.memsuspend.is_none()
            && o.delay.is_zero(),
        "--fast supports basic shell batches only. Omit --fast for job-level options"
    );
    Ok(())
}

pub fn command(shell: &OsStr) -> Command {
    if platform::is_pwsh(shell) {
        let driver = OsStr::new(include_str!("fast.ps1"));
        return Command::from(platform::shell_command(shell, driver));
    }
    let mut cmd = Command::new(shell);
    cmd.arg("-s");
    cmd
}

type Source = (mpsc::Receiver<Job>, oneshot::Receiver<Result<()>>);
pub fn batches(o: &Options, (rx, done): Source) -> Source {
    let (tx, replay) = mpsc::channel(2);
    let (result, finish) = oneshot::channel();
    let template = o.template.clone();
    let propagate = o.propagate;
    tokio::spawn(async move {
        let _ = result.send(write_batches(template, propagate, rx, tx, done).await);
    });
    (replay, finish)
}

async fn write_batches(
    template: crate::model::TemplateOptions,
    propagate: bool,
    mut rx: mpsc::Receiver<Job>,
    tx: mpsc::Sender<Job>,
    done: oneshot::Receiver<Result<()>>,
) -> Result<()> {
    let pwsh = platform::is_pwsh(&template.shell);
    let count_in_sh = propagate && !pwsh;
    let mut size = 300;
    let mut seq = 0;
    loop {
        let mut script = Vec::new();
        if count_in_sh {
            script.extend_from_slice(b"_rarallel_failures=0\n")
        }
        let mut n = 0;
        while n < size && script.len() < 256 * 1024 {
            let Some(job) = rx.recv().await else { break };
            if template::skip(&template, &job) {
                continue;
            }
            let line = template::render(&template, &job, 1, &Default::default())?;
            let line = raw(&line[0]);
            if pwsh {
                // Pass whole commands, including embedded newlines, to the
                // PowerShell driver. It also handles exit status collection.
                std::str::from_utf8(&line)?;
                ensure!(!line.contains(&0), "NUL in pwsh command");
                if n > 0 {
                    script.push(0);
                }
                script.extend_from_slice(&line);
            } else if count_in_sh {
                script.extend_from_slice(b"(\n");
                script.extend_from_slice(&line);
                script.extend_from_slice(b"\n) || _rarallel_failures=$((_rarallel_failures+1))\n");
            } else {
                script.extend_from_slice(&line);
                script.push(b'\n');
            }
            n += 1;
        }
        if n == 0 {
            break;
        }
        if count_in_sh {
            script.extend_from_slice(b"if [ \"$_rarallel_failures\" -gt 100 ]; then exit 101; fi\nexit \"$_rarallel_failures\"\n");
        } else if !pwsh {
            script.extend_from_slice(b"exit 0\n")
        }
        seq += 1;
        let job = Job {
            seq,
            args: vec![],
            headers: Arc::default(),
            payload: Some(Payload::Bytes(script.into())),
        };
        if tx.send(job).await.is_err() {
            return Ok(());
        }
        size = (size + size / 2).min(1000);
    }
    done.await?
}
