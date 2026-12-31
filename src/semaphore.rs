//! Local semaphores. A short directory lock serializes admission. Each job
//! owns a separate locked file until it exits, including after --bg returns.
//! No PID polling or stale-owner recovery is required after a process crash.
use crate::{
    cli::Options,
    model::{Job, Payload, SourceKind},
    raw, template,
};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Debug)]
pub struct Settings {
    pub enabled: bool,
    pub name: Option<String>,
    pub wait: bool,
    pub fg: bool,
    pub timeout: Option<f64>,
    pub jobs: Option<usize>,
}

fn default_name() -> String {
    #[cfg(unix)]
    {
        use std::{
            io::IsTerminal,
            os::unix::{fs::MetadataExt, io::AsFd},
        };
        let stdin = io::stdin();
        if stdin.is_terminal()
            && let Ok(fd) = stdin.as_fd().try_clone_to_owned()
            && let Ok(info) = File::from(fd).metadata()
        {
            return format!("tty-{}", info.rdev());
        }
    }
    "not a tty".into()
}

fn directory(name: &str) -> Result<PathBuf> {
    let root = env::var_os("PARALLEL_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_CACHE_HOME")
                .map(|p| PathBuf::from(p).join("parallel"))
                .filter(|p| p.is_dir())
        })
        .or_else(|| env::home_dir().map(|home| home.join(".parallel")))
        .context("cannot locate semaphore cache, set PARALLEL_HOME")?;
    // Names may contain separators, shell metacharacters, and drive prefixes.
    let path = root
        .join("rarallel-semaphores")
        .join(blake3::hash(name.as_bytes()).to_hex().as_str());
    fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
    Ok(path)
}

fn try_lock(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

fn claim(dir: &Path, capacity: usize, force: bool) -> io::Result<Option<File>> {
    let Some(_gate) = try_lock(&dir.join("gate"))? else {
        return Ok(None);
    };
    // Count occupied slots rather than relying on their numbers. A prior
    // invocation may have used a different -j or exceeded it at timeout.
    let mut active = 0;
    let mut spare = None;
    for n in 1usize.. {
        let slot = dir.join(n.to_string());
        if !slot.try_exists()? {
            return match spare {
                Some(file) => Ok(Some(file)),
                None => try_lock(&slot),
            };
        }
        match try_lock(&slot)? {
            Some(file) => {
                spare.get_or_insert(file);
            }
            None => {
                active += 1;
                if !force && active >= capacity {
                    return Ok(None);
                }
            }
        }
    }
    unreachable!()
}

fn acquire(dir: &Path, settings: &Settings) -> Result<Option<File>> {
    let capacity = settings.jobs.unwrap_or(1);
    let timeout = settings.timeout.unwrap_or(0.);
    ensure!(
        timeout.is_finite() && capacity > 0,
        "invalid semaphore timeout or job limit"
    );
    let start = Instant::now();
    let mut backoff = Duration::from_millis(2);
    let mut force = false;
    loop {
        if let Some(file) = claim(dir, capacity, force)? {
            return Ok(Some(file));
        }
        if !force && timeout != 0. && start.elapsed().as_secs_f64() >= timeout.abs() {
            if timeout < 0. {
                eprintln!("parallel: Warning: Semaphore timed out. Exiting.");
                return Ok(None);
            }
            eprintln!("parallel: Warning: Semaphore timed out. Stealing the semaphore.");
            force = true;
            continue;
        }
        thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(60));
    }
}

fn validate(o: &Options) -> Result<()> {
    ensure!(
        o.semaphore.fg || o.semaphore.wait || o.workdir.as_deref() != Some("...".as_ref()),
        "temporary --workdir with --semaphore requires --fg"
    );
    ensure!(
        o.input.sources.len() <= 1 && !o.input.pipe && !o.input.pipepart,
        "--semaphore accepts only a single stdin source or -a file"
    );
    ensure!(
        o.pools.is_empty()
            && o.jobs_file.is_none()
            && o.retries <= 1
            && o.timeout.is_none()
            && o.timeout_factor.is_none()
            && o.templates.is_empty()
            && o.filters.is_empty()
            && o.limit.is_none()
            && o.memsuspend.is_none()
            && o.halt.is_none()
            && o.nice.is_none()
            && o.delay.is_zero(),
        "--semaphore does not support pools, dynamic jobs, or job scheduling options"
    );
    let logs = &o.logs;
    ensure!(
        logs.joblog.is_none()
            && logs.jsonl.is_none()
            && logs.sqlite.is_none()
            && !logs.resume
            && !logs.resume_failed
            && !logs.retry_failed
            && !logs.verified
            && o.files.is_none()
            && o.results.is_none()
            && o.tag.is_none()
            && !o.tui
            && !o.summary
            && o.progress.is_none(),
        "--semaphore does not support job logs, resume or output formatting"
    );
    Ok(())
}

fn command(o: &Options, job: &Job) -> Result<(Command, Vec<u8>)> {
    let pools = Default::default();
    let words = template::render(&o.template, job, 1, &pools)?;
    let mut command = if o.template.exec {
        let mut c = Command::new(&words[0]);
        c.args(&words[1..]);
        c
    } else {
        crate::platform::shell_command(&o.template.shell, &words[0])
    };
    command
        .env("PARALLEL_SEQ", "1")
        .env("PARALLEL_JOBSLOT", "1")
        .env("PARALLEL_JOBSLOT0", "0")
        .env("PARALLEL_PID", std::process::id().to_string())
        .env("PARALLEL_SSHLOGIN", ":")
        .env("PARALLEL_SSHHOST", ":");
    if let Some(var) = &o.slot_var {
        command.env(var, "0");
    }
    Ok((
        command,
        words.iter().map(|w| raw(w)).collect::<Vec<_>>().join(&b' '),
    ))
}

fn launch(mut command: Command, permit: File, foreground: bool) -> Result<i32> {
    if foreground {
        let status = command
            .status()
            .context("starting foreground semaphore job")?;
        return Ok(status
            .code()
            .unwrap_or_else(|| 128 + crate::platform::signal(status)));
    }
    #[cfg(unix)]
    {
        use std::os::unix::{io::AsRawFd, process::CommandExt};
        let fd = permit.as_raw_fd();
        // SAFETY: the descriptor remains owned until spawn completes. Only
        // async-signal-safe fcntl is used between fork and exec in the child.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // The CLI exits immediately. The child now owns the lock and releases
        // it when it exits. Do not wait for this background process here.
        drop(
            command
                .spawn()
                .context("starting background semaphore job")?,
        );
        Ok(0)
    }
    #[cfg(not(unix))]
    {
        drop(permit);
        anyhow::bail!("background semaphores require Unix, use --fg")
    }
}

pub fn run(o: &Options, settings: &Settings) -> Result<i32> {
    validate(o)?;
    if !settings.fg && !settings.wait {
        if o.terminal.interactive {
            return Err(crate::compat::Diagnostic(
                "Jobs running in the background cannot be interactive.".into(),
            )
            .into());
        }
        ensure!(
            cfg!(unix) || o.logs.dry_run,
            "background semaphores require Unix, use --fg"
        );
    }
    let job = Job {
        seq: 1,
        args: Vec::new(),
        headers: Default::default(),
        // Suppress the ordinary implicit {}. The command inherits actual stdin.
        payload: Some(Payload::Bytes(Default::default())),
    };
    let prepared = if settings.wait {
        None
    } else {
        Some(command(o, &job)?)
    };
    if o.check {
        return Ok(0);
    }
    if o.logs.dry_run || o.verbose || o.trace {
        let mut line = prepared
            .as_ref()
            .map_or(b"true".to_vec(), |(_, line)| line.clone());
        line.push(b'\n');
        if o.trace && !o.logs.dry_run {
            io::stderr().write_all(&line)?;
        } else {
            io::stdout().write_all(&line)?;
        }
    }
    if o.logs.dry_run {
        if !settings.wait {
            crate::workdir::prepare(o, &job, 1, &Default::default())?;
        }
        return Ok(0);
    }
    let name = settings.name.clone().unwrap_or_else(default_name);
    let Some(permit) = acquire(&directory(&name)?, settings)? else {
        return Ok(1);
    };
    let Some((mut command, line)) = prepared else {
        return Ok(0);
    };
    if o.terminal.interactive && !crate::terminal::confirm_foreground(&line)? {
        return Ok(1);
    }
    let workdir = crate::workdir::prepare(o, &job, 1, &Default::default())?;
    if let Some(dir) = &workdir {
        command.current_dir(dir.path());
    }
    if let Some(source) = o.input.sources.first()
        && let SourceKind::File(path) = &source.kind
    {
        command.stdin(File::open(path).with_context(|| format!("opening {}", path.display()))?);
    }
    launch(command, permit, settings.fg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_work_across_different_limits_and_forced_admission() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // Another test can be between fork and exec while descriptors are
        // closing. Exercise the actual CLI admission loop with a finite
        // deadline instead of requiring a single non-blocking probe to win.
        let opts = Settings {
            jobs: Some(2),
            timeout: Some(-1.),
            ..Default::default()
        };
        let a = acquire(dir.path(), &opts)?.unwrap();
        let b = acquire(dir.path(), &opts)?.unwrap();
        assert!(claim(dir.path(), 2, false)?.is_none());
        let forced = Settings {
            jobs: Some(2),
            timeout: Some(0.001),
            ..Default::default()
        };
        let c = acquire(dir.path(), &forced)?.unwrap();
        drop(a);
        assert!(claim(dir.path(), 2, false)?.is_none());
        drop(b);
        assert!(claim(dir.path(), 1, false)?.is_none());
        drop(c);
        let single = Settings {
            jobs: Some(1),
            ..opts
        };
        assert!(acquire(dir.path(), &single)?.is_some());
        Ok(())
    }

    #[test]
    fn negative_timeout_declines_a_busy_slot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let _locked = claim(dir.path(), 1, false)?.unwrap();
        let opts = Settings {
            timeout: Some(-0.001),
            ..Settings::default()
        };
        assert!(acquire(dir.path(), &opts)?.is_none());
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn foreground_status_and_background_lifetime() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let opts = Settings {
            timeout: Some(-3.),
            ..Settings::default()
        };
        let permit = acquire(dir.path(), &opts)?.expect("initial slot");
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exit 21"]);
        assert_eq!(launch(cmd, permit, true)?, 21);
        let permit = acquire(dir.path(), &opts)?.expect("foreground job released its slot");
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "n=0; while [ ! -e ready ] && [ $n -lt 100 ]; do sleep 0.02; n=$((n+1)); done",
        ])
        .current_dir(dir.path());
        assert_eq!(launch(cmd, permit, false)?, 0);
        let still_owned = claim(dir.path(), 1, false)?.is_none();
        fs::write(dir.path().join("ready"), b"")?;
        assert!(still_owned);
        assert!(acquire(dir.path(), &opts)?.is_some());
        Ok(())
    }
}
