//! Admission limits, command budgets and barriers. Each program gets a
//! fresh directory, including its own jobs file and semaphore storage.
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");

fn run(program: &Path, args: &[&str], data: &[u8]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("jobs"), "1\n").unwrap();
    let mut cmd = Command::new(program);
    #[cfg(unix)]
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/sh")
        .env("TMPDIR", dir)
        .env("PARALLEL_SHELL", "/bin/sh");
    #[cfg(windows)]
    cmd.env("PARALLEL_SHELL", "cmd.exe");
    let mut child = cmd
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .args(["--plain", "--will-cite", "-k", "-j1"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn milestones_keep_partial_batches_and_ignore_adjacent_markers() {
    // GNU can drop entire partial batches here. We deliberately retain
    // every user record, with barriers outside the job sequence.
    let out = run(
        Path::new(BIN),
        &["--dry-run", "--milestone", "STOP", "-n2", "echo", "{#}:{}"],
        b"STOP\na\nSTOP\nSTOP\nx\ny\nz\nSTOP\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"echo 1:a\necho 2:x y\necho 3:z\n");
}

#[cfg(unix)]
#[test]
fn dynamic_job_file_survives_partial_rewrites_and_reloads_auto_limits() {
    // Job one waits for job two. That job can only start after the cap is
    // raised. The timeout bounds failures even if the reload is broken.
    let out = run(
        Path::new(BIN),
        &[
            "--jobs",
            "jobsauto",
            r#"
        if test {#} = 1; then
            : > jobs
            sleep 0.4
            test ! -e second || exit 8
            echo 2auto > jobs
            i=0
            while test ! -e second; do
                i=$((i+1))
                test "$i" -lt 200 || exit 9
                sleep 0.025
            done
        else
            : > second
        fi
        echo {#}
    "#,
        ],
        b"a\nb\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"1\n2\n");
}

#[cfg(windows)]
#[test]
fn windows_limits_match_shell_and_use_utf16() {
    let run = |args: &[&str]| run(Path::new(BIN), args, b"");
    assert_eq!(run(&["--max-line-length-allowed"]).stdout, b"8191\n");
    assert_eq!(
        run(&["--exec", "--max-line-length-allowed"]).stdout,
        b"32767\n"
    );
    let test = |n: &str| run(&["--dry-run", "--exec", "-s", n, "echo", ":::", "猫🦀"]);
    assert!(test("9").status.success());
    assert_eq!(test("8").status.code(), Some(255));
    for args in [
        ["--memfree", "1K"],
        ["--limit", "mem 1M"],
        ["--limit", "load 1"],
    ] {
        let out = run(&["--check", args[0], args[1], "echo"]);
        assert_eq!(out.status.code(), Some(255), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("requires Linux or macOS"));
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_time_sizes_and_milestones() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let mut count = 0;
    let mut compare = |args: &[&str], data: &[u8]| {
        let reference = run(Path::new(&gnu), args, data);
        let ours = run(Path::new(BIN), args, data);
        assert_eq!(ours, reference, "{args:?}");
        count += 1;
    };
    // Completing the first job must update the second one's deadline
    // while it is already running, including the diagnostic and status.
    compare(
        &["-j2", "--timeout", "200%", "sleep {}", ":::", "0.1", "2"],
        b"",
    );
    for value in ["1M", "1H20M", "1.99", "0.5s", "-1s", "bad"] {
        compare(&["--pipe", "--block-timeout", value, "cat"], b"ok\n");
    }
    for value in ["-1s", "+1M", "1H20M", "-0.25S"] {
        compare(
            &[
                "--semaphore",
                "--fg",
                "--id",
                "time",
                "--semaphore-timeout",
                value,
                "echo ok",
            ],
            b"",
        );
    }
    for value in ["0", "1K", "1k", "1Ki", "9999999"] {
        compare(
            &["--show-limits", "--max-chars", value, "echo", ":::", "ok"],
            b"",
        );
    }
    for value in ["1K", "1k", "1Ki"] {
        compare(
            &["--pipe", "--block", value, "wc -c | tr -d ' '"],
            &b"1234567\n".repeat(206),
        );
    }
    for flags in [
        ["--retries", "2"],
        ["--jobs", "jobsauto"],
        ["--jobs", "1auto"],
    ] {
        compare(
            &["--milestone", "//", flags[0], flags[1], "echo", "{#}:{}"],
            b"//\na\nb\n//\n//\nx\ny\nz\n//\n",
        );
    }
    eprintln!("Compared {count} time, size and milestone cases");
}
