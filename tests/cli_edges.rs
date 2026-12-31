//! Edge cases for local CLI defaults and argument coercion.
use std::{
    ffi::OsStr,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const CLEANUP_WARNING: &[u8] =
    b"parallel: Warning: --cleanup ignored as there are no remote --sshlogin.\n";

fn run(program: impl AsRef<OsStr>, shell: &str, args: &[&str]) -> Output {
    // Exercise paths containing '~', as in a Windows short directory name.
    let tmp = tempfile::Builder::new().prefix("cli~").tempdir().unwrap();
    let mut cmd = Command::new(program);
    #[cfg(unix)]
    cmd.env_clear().env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    cmd.current_dir(tmp.path())
        .env_remove("PARALLEL")
        .env("HOME", tmp.path())
        // The child already runs in the private directory. Keep its absolute
        // path out of the environment diagnostics checked on stderr.
        .env("TMPDIR", ".")
        .env("PARALLEL_HOME", ".")
        .env("SHELL", "/bin/sh")
        .env("PARALLEL_SHELL", shell)
        .env("LC_ALL", "C")
        .args(["--plain", "--will-cite", "-k", "-j1"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn dry(args: &[&str]) -> Output {
    let args = [
        &["--dry-run", "--exec"][..],
        args,
        &["echo", "{}", ":::", "0"],
    ]
    .concat();
    run(BIN, "/bin/sh", &args)
}

#[test]
fn tag_precedence_and_escapes_are_decided_before_expansion() {
    for (flags, expected) in [
        (&["--tagstring", ""][..], &b"echo 0\n"[..]),
        (&["--tagstring", "0"], b"echo 0\n"),
        (&["--tagstring", "{}"], b"0\techo 0\n"),
        (&["--tag", "--tagstring", "0"], b"0\techo 0\n"),
        (&["--tagstring", "old", "--tagstring", ""], b"echo 0\n"),
        (&["--tagstring", r"A\12\012\x41"], b"A\x012\nA\techo 0\n"),
        (&["--tagstring", r"\\n\xA!\xZ"], b"\\\n\n!\\xZ\techo 0\n"),
    ] {
        let out = dry(flags);
        assert!(out.status.success(), "{flags:?} {out:?}");
        assert_eq!(out.stdout, expected, "{flags:?}");
    }
}

#[test]
fn numeric_retries_accept_padding_but_never_coerce_invalid_values_to_zero() {
    let with_retries = |count: &str| {
        run(
            BIN,
            "/bin/sh",
            &[
                "--retries",
                count,
                "--exec",
                BIN,
                "--plain",
                "--version",
                ":::",
                " 2 ",
            ],
        )
    };
    for count in [" 2 ", "\t2\r\n", "  {1} ", " +1 "] {
        let out = with_retries(count);
        assert!(out.status.success(), "{count:?} {out:?}");
    }
    for count in ["", " ", "bad", "2.0", "-1", "x{1}"] {
        let out = with_retries(count);
        assert_eq!(out.status.code(), Some(255), "{count:?} {out:?}");
        assert!(out.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_tag_and_retry_edges() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let mut count = 0;
    let mut compare = |args: &[&str]| {
        assert_eq!(
            run(BIN, "/bin/sh", args),
            run(&gnu, "/bin/sh", args),
            "{args:?}"
        );
        count += 1;
    };
    for tag in [
        "", "0", "00", "{}", r"a\12b", r"\012", r"\xA!", r"\x41", r"x\\n", r"\xZ",
    ] {
        compare(&["--tagstring", tag, "echo", ":::", "0"]);
    }
    for flags in [
        &["--tag", "--tagstring", ""][..],
        &["--tagstring", "0", "--ctag-string", "C"],
        &["--ctag-string", "C", "--tagstring", "T"],
        &["--tagstring", "old", "--tagstring", ""],
    ] {
        compare(&[flags, &["echo", ":::", "ok"]].concat());
    }
    for count in [" 2 ", " {1} ", "{1}"] {
        compare(&[
            "--retries",
            count,
            "test -f ready || (touch ready; exit 1) # {}",
            ":::",
            " 2 ",
        ]);
    }
    eprintln!("Compared {count} tag and retry cases");
}

#[test]
fn cleanup_without_a_template_is_an_ignored_local_request() {
    let out = dry(&["--cleanup", "--cleanup"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"echo 0\n");
    assert_eq!(out.stderr, CLEANUP_WARNING);
}

#[test]
fn completion_auto_uses_the_selected_shell_and_never_runs_it() {
    for (path, name) in [
        ("/missing/bash", "bash"),
        ("zsh", "zsh"),
        ("PowerShell.EXE", "powershell"),
        ("pwsh.exe", "pwsh"),
    ] {
        let expected = run(BIN, "/bin/sh", &["--shell-completion", name]);
        assert!(expected.status.success());
        assert_eq!(run(BIN, path, &["--shell-completion", "auto"]), expected);
        assert_eq!(
            run(
                BIN,
                "other",
                &["--shell-completion", "auto", "--shell", path]
            ),
            expected
        );
    }
    let unknown = run(BIN, "/bin/sh", &["--shell-completion", "auto"]);
    assert_eq!(unknown.status.code(), Some(255));
    assert!(unknown.stdout.is_empty());
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_cleanup_and_completion_auto() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    for flags in [
        &["--cleanup"][..],
        &["--cleanup", "--silent"],
        &["--cleanup", "--dry-run"],
    ] {
        let args = [flags, &["echo", ":::", "ok"]].concat();
        assert_eq!(
            run(BIN, "/bin/sh", &args),
            run(&gnu, "/bin/sh", &args),
            "{args:?}"
        );
    }
    let auto = ["--shell-completion", "auto"];
    assert_eq!(run(BIN, "/bin/sh", &auto), run(&gnu, "/bin/sh", &auto));
    // Candidate sets differ. Each program should generate its own
    // explicitly requested shell script when the same shell is inferred.
    let fixture = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh"] {
        let mut path = std::path::Path::new("/bin").join(shell);
        if !path.is_file() {
            // GNU checks for an executable even when only selecting a
            // completion generator. This test never executes that shell.
            path = fixture.path().join(shell);
            std::os::unix::fs::symlink("/bin/sh", &path).unwrap();
        }
        let path = path.to_str().unwrap();
        for program in [gnu.as_os_str(), OsStr::new(BIN)] {
            let script = run(program, path, &auto);
            assert!(script.status.success() && !script.stdout.is_empty());
            assert_eq!(script, run(program, path, &["--shell-completion", shell]));
        }
    }
    eprintln!("Compared 4 cleanup/unsupported shell cases and 2 auto selections");
}
