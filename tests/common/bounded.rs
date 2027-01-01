//! Keep comparison cases finite even if a worker stops reading stdin or a
//! descendant holds a pipe open after its parent exits.
use std::{
    io,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::ChildStdin,
};

pub const LIMIT: Duration = Duration::from_secs(30);

pub fn run(cmd: Command, data: &[u8]) -> Output {
    with_input(cmd, LIMIT, async |mut input| input.write_all(data).await)
}

pub fn with_input(
    cmd: Command,
    limit: Duration,
    feed: impl AsyncFnOnce(ChildStdin) -> io::Result<()>,
) -> Output {
    try_with_input(cmd, limit, Duration::ZERO, feed)
        .unwrap_or_else(|Timeout(message)| panic!("{message}"))
}

pub struct Timeout(pub String);

pub fn try_with_input(
    cmd: Command,
    limit: Duration,
    term_grace: Duration,
    feed: impl AsyncFnOnce(ChildStdin) -> io::Result<()>,
) -> Result<Output, Timeout> {
    let mut cmd = tokio::process::Command::from(cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut child = cmd
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
            let input = child.stdin.take().unwrap();
            let mut out = child.stdout.take().unwrap();
            let mut err = child.stderr.take().unwrap();
            let mut stdout = vec![];
            let mut stderr = vec![];
            let collect = async {
                let (sent, read_out, read_err) = tokio::join!(
                    feed(input),
                    out.read_to_end(&mut stdout),
                    err.read_to_end(&mut stderr)
                );
                let status = child.wait().await.unwrap();
                read_out.unwrap();
                read_err.unwrap();
                if status.success() {
                    sent.unwrap();
                }
                status
            };
            let Ok(status) = tokio::time::timeout(limit, collect).await else {
                if !term_grace.is_zero() {
                    // GNU Parallel handles TERM by stopping its separate job groups.
                    #[cfg(unix)]
                    if let Some(pid) = child.id() {
                        // SAFETY: the unreaped child leads our private process group.
                        unsafe {
                            libc::kill(-(pid as i32), libc::SIGTERM);
                        }
                    }
                    let _ = tokio::time::timeout(term_grace, child.wait()).await;
                }
                #[cfg(unix)]
                if let Some(pid) = child.id() {
                    // SAFETY: the unreaped child leads the private process
                    // group we created for this comparison.
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                }
                let _ = child.kill().await;
                let args = cmd.as_std().get_args().collect::<Vec<_>>();
                let prefix =
                    |s: &[u8]| String::from_utf8_lossy(&s[..s.len().min(4096)]).into_owned();
                return Err(Timeout(format!(
                    "timeout after {limit:?} running {:?} {args:?}, stdout={:?} stderr={:?}",
                    cmd.as_std().get_program(),
                    prefix(&stdout),
                    prefix(&stderr)
                )));
            };
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        })
}
