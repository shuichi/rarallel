//! Self-contained POSIX shell launchers. Store the original binaries and
//! argument boundaries rather than depending on a separate rarallel install.
use crate::{cli::Options, raw};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

fn executable(name: &OsStr) -> Result<PathBuf> {
    if Path::new(name).components().count() > 1 {
        return Ok(name.into());
    }
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .context("executable not found on PATH")
}

fn payload(w: &mut impl Write, name: &str, path: &Path) -> Result<()> {
    let mut file = File::open(path).with_context(|| path.display().to_string())?;
    ensure!(file.metadata()?.is_file(), "expected a regular executable");
    writeln!(
        w,
        "base64 \"$decode\" >\"$dir/{name}\" <<'RARALLEL_END' || exit 1"
    )?;
    let mut block = [0; 57 * 1024];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        // Each non-final base64 segment must end at a multiple of 3 bytes.
        let mut used = n;
        while !used.is_multiple_of(3) {
            let got = file.read(&mut block[used..used + 1])?;
            if got == 0 {
                break;
            }
            used += got;
        }
        for line in STANDARD.encode(&block[..used]).as_bytes().chunks(76) {
            w.write_all(line)?;
            w.write_all(b"\n")?;
        }
    }
    writeln!(w, "RARALLEL_END\nchmod 700 \"$dir/{name}\" || exit 1")?;
    Ok(())
}

fn start(w: &mut impl Write) -> Result<()> {
    w.write_all(
        br#"umask 077
dir=$(mktemp -d /tmp/rarallel.XXXXXXXX) || exit 1
trap 'rm -f "$dir/rarallel" "$dir/job"; rmdir "$dir"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
case "$(uname -s)" in Darwin) decode=-D ;; *) decode=-d ;; esac
"#,
    )?;
    payload(w, "rarallel", &env::current_exe()?)
}

fn word(w: &mut impl Write, value: &OsStr) -> io::Result<()> {
    w.write_all(b" '")?;
    for (idx, part) in raw(value).split(|&c| c == 39).enumerate() {
        if idx > 0 {
            w.write_all(br"'\''")?;
        }
        w.write_all(part)?;
    }
    w.write_all(b"'")
}

pub fn embed() -> Result<()> {
    ensure!(cfg!(unix), "--embed requires a POSIX system");
    let mut w = BufWriter::new(io::stdout().lock());
    writeln!(w, "#!/bin/sh\nparallel() (")?;
    start(&mut w)?;
    writeln!(w, "\"$dir/rarallel\" \"$@\"\n)")?;
    w.flush()?;
    Ok(())
}

pub fn combine(dest: &Path, args: &[OsString], _: &Options) -> Result<()> {
    ensure!(cfg!(unix), "--combineexec requires a POSIX system");
    let (flags, cmd) = crate::cli::bundle_args(args.to_vec())?;
    let (name, params) = cmd
        .split_first()
        .context("--combineexec requires an executable")?;
    let source = executable(name)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut w = BufWriter::new(tmp.as_file_mut());
        writeln!(w, "#!/bin/sh")?;
        start(&mut w)?;
        payload(&mut w, "job", &source)?;
        write!(w, "\"$dir/rarallel\"")?;
        for arg in flags {
            word(&mut w, &arg)?;
        }
        write!(w, " \"$dir/job\"")?;
        for arg in params {
            word(&mut w, arg)?;
        }
        writeln!(w, " \"$@\"")?;
        w.flush()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    tmp.persist_noclobber(dest)
        .context("cannot create combined program")?;
    Ok(())
}
