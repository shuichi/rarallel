//! A restricted grammar for numeric operators. No evaluation of input as code.
use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");

fn run(program: &Path, args: &[&str]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    let mut command = Command::new(program);
    #[cfg(unix)]
    command.env("PARALLEL_SHELL", "/bin/sh");
    command
        .current_dir(tmp.path())
        .env("HOME", tmp.path())
        .env("PARALLEL_HOME", tmp.path())
        .env_remove("PARALLEL")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .args(["--plain", "--will-cite", "-j1", "-k"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn plus_allows_one_arithmetic_operation_per_counter() {
    let out = run(
        Path::new(BIN),
        &[
            "--exec",
            "--dry-run",
            "--plus",
            "echo",
            "{seq*2}",
            "{slot * -3}",
            "{seq / 2}",
            "{seq%-2}",
            "{seq*3:%03d}",
            ":::",
            "x",
            "y",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"echo 2 -3 0.5 -1 003\necho 4 -3 1 0 006\n");
    for invalid in ["{seq/0}", "{slot%0}", "{seq*2+1}", "{slot+system(1)}"] {
        let out = run(
            Path::new(BIN),
            &["--check", "--plus", "echo", invalid, ":::", "x"],
        );
        assert_eq!(out.status.code(), Some(255), "{invalid}: {out:?}");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_numeric_and_literal_replacements() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let mut count = 0;
    let mut compare = |args: &[&str]| {
        let reference = run(Path::new(&gnu), args);
        assert!(reference.status.success(), "{args:?}: {reference:?}");
        assert_eq!(run(Path::new(BIN), args), reference, "{args:?}");
        count += 1;
    };
    for op in [
        "{seq*2}",
        "{seq / 3}",
        "{slot*-2}",
        "{slot/2}",
        "{seq%2}",
        "{seq%-3}",
        "{seq*3:%04d}",
        "{seq+010}",
        "{/(a)/$1}",
        "{//a/$$}",
        "{/#a/$0}",
        "{/%c/$1}",
    ] {
        compare(&["--plus", "echo", op, ":::", "abc", "aaa", "x", "0"]);
    }
    for expression in [
        "{} == 2e0",
        "2E+0 == {}",
        "{} > -1E+1",
        "+2.0 <= {}",
        "{} < .5",
        "{} == -2.",
        "{} == +010",
        "{} == .0e-1",
        "{} % +2 == 0",
        "{} eq 2.0",
        "'{}' eq 2e0",
        "{} =~ /^2$/",
        "0E-1",
    ] {
        compare(&[
            "--filter", expression, "echo", "{}", ":::", "-2", "0", "0.5", "2", "2.0", "+2e0",
            "010",
        ]);
    }
    eprintln!("Compared {count} numeric and literal replacements");
}

#[test]
fn filters_distinguish_numeric_literals_from_quoted_values() {
    for (expression, expected) in [
        ("{} == +2.0e0", "echo 2\necho 2e0\n"),
        ("{} eq +2E+0", "echo 2\necho 2e0\n"),
        ("'{}' eq +2E+0", "echo 2\n"),
        ("{} < .5", "echo 0\n"),
        ("{} == 8", "echo +010\n"),
    ] {
        let out = run(
            Path::new(BIN),
            &[
                "--exec",
                "--dry-run",
                "--filter",
                expression,
                "echo",
                "{}",
                ":::",
                "2",
                "2e0",
                "0",
                "+010",
            ],
        );
        assert!(out.status.success(), "{expression}: {out:?}");
        assert_eq!(out.stdout, expected.as_bytes(), "{expression}");
    }
}
