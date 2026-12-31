//! GNU-compatible control actions and diagnostics.  Keep the identity of our
//! own executable distinct from the version of the CLI we emulate.
use crate::{cli::Options, raw};
use anyhow::{Context, Result};
use std::{
    env,
    ffi::OsString,
    fmt, fs,
    io::{self, Write},
    path::PathBuf,
};

pub const REFERENCE: i64 = 20261222;

#[derive(Debug)]
pub struct Diagnostic(pub String);
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, line) in self.0.lines().enumerate() {
            if idx != 0 {
                writeln!(f)?;
            }
            write!(f, "parallel: Error: {line}")?;
        }
        Ok(())
    }
}
impl std::error::Error for Diagnostic {}

#[derive(Debug)]
pub enum Action {
    MinVersion(i64),
    MaxLength,
    RecordEnv,
    Citation,
    Embed,
    Combine(PathBuf, Vec<OsString>),
}

fn ignored_vars() -> Result<PathBuf> {
    let home = env::home_dir();
    let dir = env::var_os("PARALLEL_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_CONFIG_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| h.join(".config")))
                .map(|x| x.join("parallel"))
                .filter(|p| p.is_dir())
        })
        .or_else(|| home.map(|h| h.join(".parallel")))
        .context("cannot find the Parallel configuration directory")?;
    Ok(dir.join("ignored_vars"))
}

pub fn require_record() -> Result<()> {
    if !ignored_vars()?.is_file() {
        return Err(
            Diagnostic("Run 'parallel --record-env' in a clean environment first.".into()).into(),
        );
    }
    Ok(())
}

fn record_env() -> Result<()> {
    let dest = ignored_vars()?;
    let dir = dest.parent().unwrap();
    fs::create_dir_all(dir)?;
    // Never record variable values. Replace atomically, including when
    // multiple invocations share a configuration directory.
    let mut names: Vec<_> = env::vars_os().map(|(k, _)| raw(&k)).collect();
    names.sort_unstable();
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    for k in names {
        f.write_all(&k)?;
        f.write_all(b"\n")?;
    }
    f.persist(dest)?;
    Ok(())
}

#[cfg(unix)]
pub fn max_length() -> usize {
    // Probe with a single argument, using the same coarse search intervals
    // as GNU's Limits::Command. Never invoke a user-provided shell here.
    use std::process::{Command, Stdio};
    let fits = |len: usize| {
        Command::new("/bin/echo")
            .env_clear()
            .arg("c".repeat(len.saturating_sub(10)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let mut low = 324usize;
    let mut high = low * 16;
    while high < 100_000_000 && fits(high) {
        low = high;
        high *= 16;
    }
    while high - low > 1 && low * 100 <= high * 99 {
        let mid = low + (high - low) / 2;
        if fits(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

fn command_limits(_o: &Options) -> (usize, usize) {
    #[cfg(unix)]
    {
        let max = max_length();
        (max, max.saturating_sub(3000) / 2)
    }
    #[cfg(windows)]
    crate::input::length::windows_limits(&_o.template)
}

pub fn show_limits(o: &Options) -> Result<()> {
    let (max, usable) = command_limits(o);
    let usable = usable.min(o.input.max_chars.unwrap_or(usize::MAX));
    writeln!(
        io::stdout(),
        "Maximal size of command: {max}\nMaximal usable size of command: {usable}\n\nExecution will continue now, and it will try to read its input\nand run commands; if this is not what you wanted to happen, please\npress CTRL-D or CTRL-C"
    )?;
    Ok(())
}

pub fn run(action: &Action, o: &Options) -> Result<i32> {
    if o.check {
        return Ok(0);
    }
    match action {
        Action::MinVersion(version) => {
            writeln!(io::stdout(), "{REFERENCE}")?;
            if *version > REFERENCE {
                return Ok(255);
            }
        }
        Action::MaxLength => writeln!(io::stdout(), "{}", command_limits(o).0)?,
        Action::RecordEnv => record_env()?,
        Action::Citation => {
            writeln!(
                io::stderr(),
                "rarallel {} (local parallel runner)\nGNU Parallel reference implementation:\n@software{{tange_2026_25784212,\n  author = {{Tange, Ole}},\n  title = {{GNU Parallel 20261222 ('TRACE')}},\n  year = {{2026}},\n  doi = {{10.5281/zenodo.25784212}}\n}}",
                env!("CARGO_PKG_VERSION")
            )?;
        }
        Action::Embed => crate::bundle::embed()?,
        Action::Combine(dest, flags) => crate::bundle::combine(dest, flags, o)?,
    }
    Ok(0)
}

pub fn check_environment() {
    for name in [
        "TMPDIR",
        "PARALLEL_HOME",
        "XDG_CONFIG_DIRS",
        "PARALLEL_REMOTE_TMPDIR",
        "XDG_CACHE_HOME",
        "PWD",
        "OLDPWD",
    ] {
        let Some(value) = env::var_os(name) else {
            continue;
        };
        if !safe_value(&value) {
            eprintln!(
                r"parallel: Warning: ${name} can only contain [-\p{{L}}\p{{N}}\p{{M}}_+,.%@:/=() ].
parallel: Warning: Use '--unsafe' to ignore this."
            );
        }
    }
}

// Fast path for ordinary ASCII paths. GNU also accepts Unicode letters,
// numbers and combining marks. Do not warn about Windows separators.
fn safe_value(value: &std::ffi::OsStr) -> bool {
    static UNICODE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}\p{M}]*$").unwrap());
    let Some(text) = value.to_str() else {
        return false;
    };
    text.split(|c: char| {
        c.is_ascii_alphanumeric() || "-_+,.%@:/=() ".contains(c) || (cfg!(windows) && c == '\\')
    })
    .all(|part| part.is_empty() || UNICODE.is_match(part))
}
