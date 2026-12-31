//! Terminal input and optional display in a private tmux session.
use crate::model::Attempt;
use anyhow::Result;
use std::{
    fs::File,
    io::{self, Read, Write},
};
use tokio::process::Command;

#[derive(Default, Debug)]
pub struct Settings {
    pub tty: bool,
    pub open_tty: bool,
    pub interactive: bool,
    pub tmux: bool,
    pub tmux_pane: bool,
    pub fg: bool,
    #[cfg(unix)]
    session: tokio::sync::OnceCell<tmux::Session>,
}

#[cfg(unix)]
const TTY: &str = "/dev/tty";
#[cfg(not(unix))]
const TTY: &str = "CONIN$";

pub fn confirm(command: &[u8]) -> Result<bool> {
    // The scheduler calls this in block_in_place. A terminal read can be
    // restarted by the kernel after SIGINT, so wait for the signal separately.
    // An unresponsive /dev/tty must not hold up Tokio shutdown on cancellation.
    tokio::runtime::Handle::current().block_on(async {
        tokio::select! {
            biased;
            signal = crate::platform::interrupt() => {
                signal?;
                anyhow::bail!("interactive confirmation interrupted")
            }
            answer = async {
                let (send, receive) = tokio::sync::oneshot::channel();
                write_prompt(command)?;
                std::thread::Builder::new().name("terminal".into()).spawn(move || {
                    let _ = send.send(read_answer());
                })?;
                receive.await?
            } => answer,
        }
    })
}

pub(crate) fn confirm_foreground(command: &[u8]) -> Result<bool> {
    write_prompt(command)?;
    read_answer()
}

fn write_prompt(command: &[u8]) -> Result<()> {
    {
        let mut err = io::stderr().lock();
        err.write_all(command)?;
        err.write_all(b" ?...")?;
        err.flush()?;
    }
    Ok(())
}

fn read_answer() -> Result<bool> {
    let mut tty = File::open(TTY).map_err(|e| {
        let reason = e.to_string();
        let reason = reason.split(" (os error").next().unwrap_or(&reason);
        crate::compat::Diagnostic(format!("Cannot open `{TTY}': {reason}"))
    })?;
    let mut byte = [0];
    let mut first = None;
    // Read one line only. A buffered reader can swallow replies intended for
    // subsequent commands when several responses are typed together.
    while tty.read(&mut byte)? > 0 && byte[0] != b'\n' {
        if !byte[0].is_ascii_whitespace() {
            first.get_or_insert(byte[0]);
        }
    }
    Ok(first.is_some_and(|v| v.eq_ignore_ascii_case(&b'y')))
}

pub fn configure(cmd: &mut Command, opts: &Settings, payload: bool) -> Result<()> {
    if !payload && (opts.tty || opts.open_tty) {
        if let Ok(tty) = File::open(TTY) {
            cmd.stdin(tty);
            return Ok(());
        }
        // A noninteractive invocation has no controlling terminal. Its first
        // job must not accidentally consume piped data from the caller.
        cmd.stdin(std::process::Stdio::null());
    }
    crate::platform::configure(cmd);
    Ok(())
}

#[cfg(unix)]
pub use tmux::wrap;

#[cfg(not(unix))]
pub async fn wrap(_cmd: &mut Command, opts: &Settings, _attempt: &Attempt) -> Result<Option<File>> {
    anyhow::ensure!(!opts.tmux, "tmux requires Unix");
    Ok(None)
}

/// Inherited terminal streams have no pipe. Represent them as immediate EOF
/// so both the streaming and grouped drain paths can stay generic.
pub fn reader<T: tokio::io::AsyncRead + Unpin>(
    pipe: Option<T>,
) -> impl tokio::io::AsyncRead + Unpin {
    struct Reader<T>(Option<T>);
    impl<T: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Reader<T> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            if let Some(pipe) = &mut self.0 {
                std::pin::Pin::new(pipe).poll_read(cx, buf)
            } else {
                std::task::Poll::Ready(Ok(()))
            }
        }
    }
    Reader(pipe)
}

#[cfg(unix)]
mod tmux {
    use super::*;
    use anyhow::{Context, ensure};
    use std::{
        ffi::{OsStr, OsString},
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
        process::Stdio,
    };
    use tempfile::TempDir;

    #[derive(Debug)]
    pub(super) struct Session {
        directory: TempDir,
        program: OsString,
        target: String,
        layout: tokio::sync::Mutex<()>,
        attach: Option<std::process::Child>,
    }

    // Never use an inherited tmux socket or shared user configuration.
    fn client(program: &OsStr, socket: &Path) -> std::process::Command {
        let mut c = std::process::Command::new(program);
        c.env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-f", "/dev/null", "-S"])
            .arg(socket)
            .stdin(Stdio::null());
        c
    }

    async fn checked(mut c: Command) -> Result<String> {
        let result = c
            .kill_on_drop(true)
            .output()
            .await
            .context("launching tmux")?;
        ensure!(
            result.status.success(),
            "tmux: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    }

    fn attach_tty() -> Result<File> {
        // tmux rejects /dev/tty itself. Resolve the actual terminal from one
        // of our standard descriptors, including when stdin supplies the jobs.
        for fd in [libc::STDIN_FILENO, libc::STDERR_FILENO, libc::STDOUT_FILENO] {
            let mut path = [0u8; 1024];
            // SAFETY: ttyname_r writes at most path.len() bytes into this buffer.
            if unsafe { libc::ttyname_r(fd, path.as_mut_ptr().cast(), path.len()) } == 0
                && let Ok(name) = std::ffi::CStr::from_bytes_until_nul(&path)
                && name.to_bytes() != TTY.as_bytes()
            {
                return File::options()
                    .read(true)
                    .write(true)
                    .open(OsStr::from_bytes(name.to_bytes()))
                    .context("opening terminal for tmux");
            }
        }
        anyhow::bail!("--tmux --fg requires a terminal")
    }

    impl Session {
        fn socket(&self) -> PathBuf {
            self.directory.path().join("server")
        }

        fn client(&self) -> std::process::Command {
            client(&self.program, &self.socket())
        }

        async fn create(foreground: bool) -> Result<Self> {
            // UNIX-domain socket paths have a small, platform-specific limit.
            let mut s = Self {
                directory: tempfile::Builder::new()
                    .prefix("rarallel-")
                    .tempdir_in("/tmp")?,
                program: std::env::var_os("PARALLEL_TMUX")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "tmux".into()),
                target: format!("p{}", std::process::id()),
                layout: tokio::sync::Mutex::new(()),
                attach: None,
            };
            let mut start = Command::from(s.client());
            start
                .args([
                    "new-session",
                    "-d",
                    "-s",
                    &s.target,
                    "-n",
                    "rarallel",
                    "-x",
                    "160",
                    "-y",
                    "48",
                    "/bin/sh",
                    "-c",
                    r#"while kill -0 "$1" 2>/dev/null; do sleep 1; done"#,
                    "rarallel",
                ])
                .arg(std::process::id().to_string());
            checked(start).await?;
            writeln!(
                io::stderr(),
                "See output with: {} -S {} attach",
                s.program.to_string_lossy(),
                s.socket().display()
            )?;
            if foreground {
                let tty = attach_tty()?;
                s.attach = Some(
                    s.client()
                        .arg("attach-session")
                        .stdin(tty.try_clone()?)
                        .stdout(tty.try_clone()?)
                        .stderr(tty)
                        .spawn()?,
                );
            }
            Ok(s)
        }

        async fn launch(&self, pane: bool, command: &Command, attempt: &Attempt) -> Result<Job> {
            let directory = tempfile::tempdir_in(self.directory.path())?;
            let path = directory.path().join("run");
            tokio::fs::write(&path, script(command.as_std())).await?;
            // Creating a split and retiling must finish before the next split.
            let _lock = self.layout.lock().await;
            let mut create = Command::from(self.client());
            if pane {
                create.args(["split-window", "-d", "-t", &format!("{}:0", self.target)]);
            } else {
                create.args([
                    "new-window",
                    "-t",
                    &format!("{}:", self.target),
                    "-n",
                    &format!("job {}", attempt.seq),
                ]);
            }
            create
                .args(["-P", "-F", "#{pane_id}", "/bin/sh"])
                .arg(path)
                .arg(directory.path().join("exit"));
            let id = checked(create).await?;
            ensure!(
                id.starts_with('%') && id[1..].parse::<usize>().is_ok(),
                "invalid tmux pane ID"
            );
            let job = Job {
                directory,
                program: self.program.clone(),
                socket: self.socket(),
                id,
            };
            if pane {
                let mut layout = Command::from(self.client());
                layout.args([
                    "select-layout",
                    "-t",
                    &format!("{}:0", self.target),
                    "tiled",
                ]);
                checked(layout).await?;
            }
            Ok(job)
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            if self.socket().exists() {
                let _ = self
                    .client()
                    .arg("kill-server")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            if let Some(mut c) = self.attach.take() {
                let _ = c.wait();
            }
        }
    }

    pub struct Job {
        directory: TempDir,
        program: OsString,
        socket: PathBuf,
        id: String,
    }

    impl Drop for Job {
        fn drop(&mut self) {
            if !self.directory.path().join("exit").exists() {
                // An interrupted job may still be running in the tmux server;
                // signalling its local status reader is insufficient.
                let _ = client(&self.program, &self.socket)
                    .args(["kill-pane", "-t", &self.id])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    // Only fixed, private path arguments pass through the tmux command parser.
    // Preserve exact argv boundaries (including non-UTF-8) and the job-specific
    // environment independently of the shell used by the server.
    fn word(out: &mut Vec<u8>, value: &OsStr) {
        out.extend_from_slice(b" '");
        for &byte in value.as_bytes() {
            if byte == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(byte);
            }
        }
        out.push(b'\'');
    }

    fn script(c: &std::process::Command) -> Vec<u8> {
        let mut out = b"(\n".to_vec();
        if let Some(dir) = c.get_current_dir() {
            out.extend_from_slice(b"cd --");
            word(&mut out, dir.as_os_str());
            out.extend_from_slice(b" || exit 1\n");
        }
        out.extend_from_slice(b"exec /usr/bin/env");
        for (key, value) in c.get_envs() {
            if let Some(value) = value {
                let mut pair = key.to_owned();
                pair.push("=");
                pair.push(value);
                word(&mut out, &pair);
            }
        }
        word(&mut out, c.get_program());
        for arg in c.get_args() {
            word(&mut out, arg);
        }
        out.extend_from_slice(
            br#"
)
status=$?
printf '%d\n' "$status" > "$1"
printf '\nJob finished at: %s (exit %d)\n' "$(date)" "$status"
sleep 10
"#,
        );
        out
    }

    // A closed pane must not leave a waiter blocked forever. Poll the cheap
    // local status file frequently, checking pane liveness just once a second.
    const WAIT: &str = r#"
ticks=0
while [ ! -s "$1" ]; do
    sleep 0.025
    ticks=$((ticks+1))
    if [ "$ticks" -ge 40 ]; then
        ticks=0
        pane=$("$2" -S "$3" display-message -p -t "$4" '#{pane_id}' 2>/dev/null)
        [ "$pane" = "$4" ] || [ -s "$1" ] || exit 1
    fi
done
read -r status < "$1" && exit "$status"
exit 1
"#;

    pub async fn wrap(
        cmd: &mut Command,
        opts: &Settings,
        attempt: &Attempt,
    ) -> Result<Option<Job>> {
        if !opts.tmux {
            return Ok(None);
        }
        let session = opts
            .session
            .get_or_try_init(|| Session::create(opts.fg))
            .await?;
        let job = session.launch(opts.tmux_pane, cmd, attempt).await?;
        let mut wait = Command::new("/bin/sh");
        wait.args(["-c", WAIT, "rarallel-wait"])
            .arg(job.directory.path().join("exit"))
            .arg(&job.program)
            .arg(&job.socket)
            .arg(&job.id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        crate::platform::configure(&mut wait);
        *cmd = wait;
        Ok(Some(job))
    }
}
