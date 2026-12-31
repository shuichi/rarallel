//! Child groups are signalled together so a shell pipeline is not orphaned.
use std::{ffi::OsStr, io, path::Path};
use tokio::process::{Child, Command};

/// The caller supplies one already rendered shell program. Keep invocation
/// quoting identical for synchronous and asynchronous subprocesses.
pub(crate) fn shell_command(shell: &OsStr, program: &OsStr) -> std::process::Command {
    let mut cmd = std::process::Command::new(shell);
    let stem = Path::new(shell)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    match stem.to_ascii_lowercase().as_str() {
        "cmd" => {
            cmd.args(["/D", "/S", "/C"]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // cmd /S removes one outer quote pair. Standard argv escaping
                // would insert backslashes before quotes in the program.
                let mut line = std::ffi::OsString::from("\"");
                line.push(program);
                line.push("\"");
                cmd.raw_arg(line);
            }
            #[cfg(not(windows))]
            cmd.arg(program);
        }
        "powershell" | "pwsh" => {
            cmd.args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(program);
        }
        _ => {
            cmd.arg("-c").arg(program);
        }
    }
    cmd
}

#[cfg(unix)]
pub fn configure(cmd: &mut Command) {
    cmd.process_group(0);
}
#[cfg(windows)]
pub fn configure(_cmd: &mut Command) {}

#[cfg(unix)]
pub struct Group(i32);
#[cfg(unix)]
impl Group {
    pub fn attach(child: &Child) -> io::Result<Self> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("missing child PID"))? as i32;
        // TTY jobs share our foreground process group so terminal reads do not
        // receive SIGTTIN. Never send a signal to that shared process group.
        // SAFETY: getpgid only queries the PID of our just-spawned child.
        let grouped = unsafe { libc::getpgid(pid) } == pid;
        Ok(Self(if grouped { -pid } else { pid }))
    }
    pub fn terminate(&self, signal: i32) {
        // SAFETY: the target is our child or its dedicated process group.
        unsafe {
            libc::kill(self.0, signal);
        }
    }
}

#[cfg(windows)]
pub struct Group(isize);
#[cfg(windows)]
impl Group {
    pub fn attach(child: &Child) -> io::Result<Self> {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW},
        };
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("missing process handle"))?;
        // SAFETY: create a private unnamed job. The borrowed child handle
        // remains valid for the duration of the assignment.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            if AssignProcessToJobObject(handle, process) == 0 {
                let err = io::Error::last_os_error();
                CloseHandle(handle);
                return Err(err);
            }
            Ok(Self(handle as isize))
        }
    }
    pub fn terminate(&self, _signal: i32) {
        // SAFETY: the owned handle remains live until drop.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0 as _, 1);
        }
    }
}
#[cfg(windows)]
impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: Group has unique ownership of this handle.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}

#[cfg(unix)]
pub fn signal(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.signal().unwrap_or(0)
}
#[cfg(windows)]
pub fn signal(_: std::process::ExitStatus) -> i32 {
    0
}

#[cfg(unix)]
pub async fn interrupt() -> io::Result<i32> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut stop = signal(SignalKind::interrupt())?;
    tokio::select! {
        _=stop.recv()=>Ok(130),
        _=term.recv()=>Ok(143),
        _=hup.recv()=>Ok(129),
    }
}
#[cfg(windows)]
pub async fn interrupt() -> io::Result<i32> {
    tokio::signal::ctrl_c().await?;
    Ok(130)
}

pub fn term_sequence(spec: &str) -> anyhow::Result<Vec<(i32, std::time::Duration)>> {
    let mut words = spec.split(',');
    let mut steps = Vec::new();
    while let Some(word) = words.next() {
        let sig = match word.trim_start_matches("SIG") {
            "KILL" => 9,
            "TERM" => 15,
            "INT" => 2,
            "HUP" => 1,
            "QUIT" => 3,
            #[cfg(unix)]
            "USR1" => libc::SIGUSR1,
            #[cfg(unix)]
            "USR2" => libc::SIGUSR2,
            #[cfg(unix)]
            "CONT" => libc::SIGCONT,
            #[cfg(unix)]
            "STOP" => libc::SIGSTOP,
            _ => word.parse()?,
        };
        anyhow::ensure!((1..=64).contains(&sig), "invalid termination signal");
        let millis = words.next().unwrap_or("0").parse::<u64>()?;
        steps.push((sig, std::time::Duration::from_millis(millis)));
    }
    Ok(steps)
}
