//! Estimate the local exec budget without launching a process. GNU allows
//! half the probed length after reserving room for a command wrapper.
use crate::model::TemplateOptions;

#[cfg(unix)]
fn probe_floor(cap: usize) -> usize {
    if cap < 324 {
        return cap;
    }
    let mut low = 324;
    while low * 16 <= cap && low < 100_000_000 {
        low *= 16;
    }
    let mut high = low * 16;
    while high - low > 1 && (low as u64) * 100 <= (high as u64) * 99 {
        let mid = low + (high - low) / 2;
        if mid <= cap {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

#[cfg(unix)]
fn usable() -> usize {
    // SAFETY: sysconf accepts these constant selectors and has no pointer arguments.
    let max = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).unwrap_or(131072);
    #[cfg(target_os = "linux")]
    let max = {
        // A whole shell command is passed as *one* argument to -c, subject
        // to Linux MAX_ARG_STRLEN even when ARG_MAX allows a larger argv.
        // SAFETY: as above, no pointers or mutable state are passed.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
        let env = std::env::vars_os()
            .map(|(k, v)| k.len() + v.len() + 2 + size_of::<usize>())
            .sum::<usize>();
        max.saturating_sub(env).min(32 * page)
    };
    probe_floor(max).saturating_sub(3000) / 2
}

// cmd.exe has a lower ceiling than CreateProcessW. Keep the executable,
// wrapper switches and quotes out of the payload budget. The splitter
// rejects equality, leaving one UTF-16 unit for the trailing NUL.
#[cfg(any(windows, test))]
pub(crate) fn windows_limits(template: &TemplateOptions) -> (usize, usize) {
    const PROCESS: usize = 32767;
    if template.exec {
        return (PROCESS, PROCESS - 2);
    }
    let shell = std::path::Path::new(&template.shell);
    let name = shell.file_stem().unwrap_or_default();
    let (max, switches) = if name.eq_ignore_ascii_case("cmd") {
        (8191, " /D /S /C ")
    } else if name.eq_ignore_ascii_case("powershell") || name.eq_ignore_ascii_case("pwsh") {
        (PROCESS, " -NoProfile -NonInteractive -Command ")
    } else {
        (PROCESS, " -c ")
    };
    let reserved = template.shell.to_string_lossy().encode_utf16().count() + switches.len() + 4;
    (max, max.saturating_sub(reserved))
}

#[cfg(target_os = "macos")]
fn environment() -> usize {
    use std::{collections::HashMap, env, ffi::OsString};
    // Include names GNU initializes (even when empty) before measuring
    // Darwin's environment. Never mutate the application's environment.
    let mut vars: HashMap<_, _> = env::vars_os().collect();
    for (name, default) in [
        ("TMPDIR", "/tmp"),
        ("PARALLEL_REMOTE_TMPDIR", "/tmp"),
        ("PARALLEL_RSYNC_OPTS", "-rlDzR"),
        ("HOME", "/tmp"),
        ("PARALLEL_HOME", ""),
        ("XDG_CONFIG_DIRS", ""),
        ("XDG_CACHE_HOME", ""),
    ] {
        let value = vars.entry(OsString::from(name)).or_default();
        if value.is_empty() {
            value.push(default);
        }
    }
    let pwd = vars.entry("PWD".into()).or_default().clone();
    vars.insert("OLDPWD".into(), pwd);
    146 + vars
        .into_iter()
        .map(|(k, v)| k.len() + v.len() + 10)
        .sum::<usize>()
}

pub(super) fn limit(requested: Option<usize>, _template: &TemplateOptions) -> isize {
    #[cfg(unix)]
    let max = usable();
    #[cfg(windows)]
    let max = windows_limits(_template).1;
    let size = match requested {
        Some(n) if n > max => {
            eprintln!("parallel: Warning: Value for option -s should be < {max}.");
            max
        }
        Some(n) if n != 0 => n,
        _ => max,
    } as isize;
    #[cfg(target_os = "macos")]
    let size = size - environment() as isize;
    size
}

#[test]
fn windows_command_budget_depends_on_the_launcher() {
    let mut t = TemplateOptions {
        shell: "cmd.exe".into(),
        ..Default::default()
    };
    let (max, usable) = windows_limits(&t);
    assert_eq!(max, 8191);
    assert_eq!(usable, max - r#""cmd.exe" /D /S /C """#.len());
    t.shell = "pwsh.exe".into();
    assert!(windows_limits(&t).1 > 32000);
    t.exec = true;
    assert_eq!(windows_limits(&t), (32767, 32765));
}

#[cfg(all(test, unix))]
#[test]
fn matches_probe_intervals_without_starting_children() {
    assert_eq!(probe_floor(131072), 130329);
    assert_eq!(probe_floor(1048576), 1045224);
}
