use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
fn cmd(dir: &Path) -> Command {
    let mut c = Command::new(BIN);
    c.current_dir(dir)
        .arg("--plain")
        // Windows short paths can contain '~', which triggers diagnostics.
        // Both paths already refer to the child's private working directory.
        .env("PARALLEL_HOME", ".")
        .env("TMPDIR", ".")
        .env("HOME", dir)
        .env_remove("PARALLEL")
        .env("TEST_NAME_ONLY", "secret-not-for-the-log")
        .stdin(Stdio::null());
    #[cfg(unix)]
    c.env("PARALLEL_SHELL", "/bin/sh");
    #[cfg(windows)]
    c.env("PARALLEL_SHELL", "pwsh.exe");
    c
}
fn run(dir: &Path, args: &[&str], code: i32) -> Output {
    let out = cmd(dir).args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
    out
}

#[test]
fn environment_records_names_only_and_check_has_no_effects() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let file = dir.join("ignored_vars");
    run(dir, &["--check", "--record-env"], 0);
    assert!(!file.exists());
    run(dir, &["--env", "_", "--dry-run", "echo", ":::", "x"], 255);
    run(dir, &["--record-env"], 0);
    let names = fs::read_to_string(file).unwrap();
    assert!(names.lines().any(|k| k == "TEST_NAME_ONLY"));
    assert!(!names.contains("secret-not-for-the-log"));
    run(dir, &["--env", "_", "--dry-run", "echo", ":::", "x"], 0);
}

#[test]
fn environment_diagnostics_accept_combining_marks_and_respect_unsafe() {
    let tmp = tempdir().unwrap();
    for (value, quiet, warns) in [
        ("学習/e\u{301}", false, false),
        ("🍣", false, true),
        ("🍣", true, false),
    ] {
        let mut command = cmd(tmp.path());
        command.env("XDG_CACHE_HOME", value);
        if quiet {
            command.arg("--unsafe");
        }
        let out = command
            .args(["--dry-run", "--exec", "echo", ":::", "x"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).contains("$XDG_CACHE_HOME"),
            warns,
            "{out:?}"
        );
    }
}

#[test]
fn progress_keeps_job_output_separate() {
    let tmp = tempdir().unwrap();
    for option in ["--bar", "--progress", "--eta"] {
        let out = run(
            tmp.path(),
            &[
                option,
                "--dry-run",
                "--exec",
                "private-command",
                ":::",
                "entry",
            ],
            0,
        );
        assert_eq!(out.stdout, b"private-command entry\n");
        let diag = String::from_utf8_lossy(&out.stderr);
        assert!(!diag.contains("private-command"));
        match option {
            "--bar" => assert!(diag.contains("entry") && diag.contains("100%"), "{diag:?}"),
            "--eta" => assert!(diag.contains("ETA:"), "{diag:?}"),
            _ => assert!(diag.contains("jobs completed"), "{diag:?}"),
        }
    }
}

#[test]
fn silent_overrides_only_stdout_command_echo() {
    let tmp = tempfile::Builder::new()
        .prefix("silent~")
        .tempdir()
        .unwrap();
    let echo = |flags: &[&str]| {
        let args = [flags, &["echo", ":::", "ok"]].concat();
        run(tmp.path(), &args, 0)
    };
    // The shell's own line ending differs between pwsh.exe and /bin/sh.
    let normal = echo(&[]);
    assert!(
        !normal.stdout.is_empty() && normal.stderr.is_empty(),
        "{normal:?}"
    );
    #[cfg(unix)]
    let command = b"echo ok\n";
    #[cfg(windows)]
    let command = b"echo 'ok'\n";
    assert_eq!(
        echo(&["-v"]).stdout,
        [command.as_slice(), &normal.stdout].concat()
    );
    for flags in [
        &["-v", "--silent"][..],
        &["--silent", "-v"],
        &["-v", "--silent", "-v"],
        &["--silent", "-vv"],
    ] {
        assert_eq!(echo(flags), normal, "{flags:?}");
    }
    for trace in ["-t", "--verbose"] {
        let out = echo(&["--silent", "-v", trace]);
        assert_eq!(out.stdout, normal.stdout);
        assert_eq!(out.stderr, command);
    }
    let dry = echo(&["--silent", "-v", "--dry-run"]);
    assert_eq!(dry.stdout, command);
    assert!(dry.stderr.is_empty());

    // Deliberately trigger the path warning: --silent must leave it intact.
    let warned = cmd(tmp.path())
        .env("PARALLEL_HOME", tmp.path())
        .args(["--silent", "-v", "echo", ":::", "ok"])
        .output()
        .unwrap();
    assert!(warned.status.success(), "{warned:?}");
    assert_eq!(warned.stdout, normal.stdout);
    assert!(String::from_utf8_lossy(&warned.stderr).contains("$PARALLEL_HOME"));
}

#[test]
fn removed_options_are_unknown_before_creating_files() {
    let tmp = tempdir().unwrap();
    let check = |flags: &[&str]| {
        let args = [&["--joblog", "bad"][..], flags, &["echo", ":::", "x"]].concat();
        let output = run(tmp.path(), &args, 255);
        let name = flags[0].trim_start_matches('-');
        assert!(output.stdout.is_empty(), "{flags:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("rarallel: Error: unknown option '{name}'\n"),
            "{flags:?}"
        );
        assert!(!tmp.path().join("bad").exists(), "{flags:?}");
    };
    for flag in [
        "-B",
        "-H",
        "-T",
        "-U",
        "-W",
        "-Y",
        "-g",
        "--ctrl-c",
        "--ctrlc",
        "--no-ctrl-c",
        "--no-ctrlc",
        "--noctrlc",
        "--sql",
        "--tollef",
        "--gnu",
        "--exit",
        "-x",
        "--session",
        "--citation",
        "--bibtex",
        "--will-cite",
        "--willcite",
        "--nn",
        "--nonotice",
        "--no-notice",
    ] {
        check(&[flag]);
    }
    check(&["--tollef", "--gnu"]);
}

#[test]
fn load_and_job_limit_files_are_read_as_data() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("jobs"), "").unwrap();
    fs::write(dir.join("load"), "80%\n").unwrap();
    let out = run(dir, &["--check", "--jobs", "jobs", "echo", ":::", "a"], 0);
    assert!(String::from_utf8_lossy(&out.stderr).contains("Treated as 100%"));
    let args = [
        "--check", "--jobs", "jobs", "--load", "load", "echo", ":::", "a",
    ];
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        run(dir, &args, 0);
    } else {
        let out = run(dir, &args, 255);
        assert!(String::from_utf8_lossy(&out.stderr).contains("--load requires"));
    }
    fs::write(dir.join("load"), "NaN").unwrap();
    run(dir, &args, 255);
}

#[test]
fn fast_dry_run_uses_the_selected_shell_without_launching_it() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for shell in ["pwsh", "missing directory/PwSh.EXE"] {
        let args = [
            "--shell",
            shell,
            "--fast",
            "--dry-run",
            "echo",
            ":::",
            "a b",
            "a&b",
        ];
        let out = run(dir, &args, 0);
        assert_eq!(out.stdout, b"echo 'a b'\necho 'a&b'\n");
        assert!(out.stderr.is_empty());
        run(
            dir,
            &["--shell", shell, "--fast", "--check", "--exec", "echo"],
            255,
        );
    }
    for shell in ["fish", "cmd.exe", "powershell.exe"] {
        run(dir, &["--shell", shell, "--fast", "--check", "echo"], 255);
    }
}

#[cfg(windows)]
#[test]
fn windows_shell_selection_is_validated_before_opening_logs() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for shell in ["cmd.exe", "PowerShell.EXE", "sh", "pwsh.cmd"] {
        let out = run(
            dir,
            &["--shell", shell, "--joblog", "jobs", "echo", ":::", "x"],
            255,
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("pwsh"),
            "{out:?}"
        );
        assert!(!dir.join("jobs").exists());
    }
    let invoke = |args: &[&str]| {
        cmd(dir)
            .env("PARALLEL_SHELL", "cmd.exe")
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(invoke(&["--check", "echo"]).status.code(), Some(255));
    // --exec bypasses the shell for jobs, but not for an external probe.
    let probe = invoke(&["--exec", "--limit", "exit 0", "--check", BIN]);
    assert_eq!(probe.status.code(), Some(255), "{probe:?}");
    let checked = invoke(&["--shell", "pwsh", "--check", "echo"]);
    assert!(checked.status.success(), "{checked:?}");
    let direct = invoke(&["--exec", BIN, "--version", ":::", "x"]);
    assert!(direct.status.success(), "{direct:?}");
    assert!(direct.stdout.starts_with(b"rarallel "));
}

#[cfg(unix)]
#[test]
fn fast_records_individual_commands_and_preserves_failure_policy() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let args = [
        "-kj1",
        "--fast",
        "--joblog",
        "fast.tsv",
        "--tag",
        "echo {}; exit 7",
        ":::",
        "a",
        "b",
    ];
    let first = run(dir, &args, 0);
    assert_eq!(first.stdout, b"a\ta\nb\tb\n");
    let rows = fs::read_to_string(dir.join("fast.tsv")).unwrap();
    let data = rows
        .lines()
        .skip(1)
        .map(|s| s.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(data.len(), 2);
    assert_eq!(&data[0][4..], ["0", "0", "7", "0", "echo a; exit 7"]);
    assert_eq!(&data[1][4..], ["0", "0", "7", "0", "echo b; exit 7"]);
    run(dir, &[&["--halt", "never"][..], &args].concat(), 2);
}

#[cfg(unix)]
#[test]
fn shuffled_milestones_do_not_create_or_drop_jobs() {
    let tmp = tempdir().unwrap();
    let out = run(
        tmp.path(),
        &[
            "-k",
            "--milestone",
            "STOP",
            "--shuf",
            "echo",
            "{#}",
            "{}",
            ":::",
            "a",
            "b",
            "STOP",
            "c",
        ],
        0,
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut names = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let (seq, name) = line.split_once(' ').unwrap();
        assert_eq!(seq.parse::<usize>().unwrap(), i + 1);
        names.push(name);
    }
    names.sort();
    assert_eq!(names, ["a", "b", "c"]);
}

#[test]
fn template_is_literal_and_dry_run_materializes_only_accepted_jobs() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("in"), b"{}:{#}:{/}\n").unwrap();
    let args = [
        "--template",
        "in=out-{#}",
        "--filter",
        "'{1}' ne 'no'",
        "echo",
        ":::",
        "a b",
        "no",
    ];
    run(dir, &[&["--check"][..], &args].concat(), 0);
    assert!(!dir.join("out-1").exists());
    run(dir, &[&["--dry-run"][..], &args].concat(), 0);
    assert_eq!(fs::read(dir.join("out-1")).unwrap(), b"a b:1:a b\n");
    assert!(!dir.join("out-2").exists());
    run(
        dir,
        &["--filter", "system('exit 1')", "echo", ":::", "x"],
        255,
    );
}

#[cfg(unix)]
#[test]
fn deadlines_apply_to_jobs_already_in_flight() {
    let tmp = tempdir().unwrap();
    let out = run(
        tmp.path(),
        &["-j2", "--timeout", "200%", "sleep {}", ":::", "0.1", "2"],
        1,
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("timed out"));
}

#[cfg(unix)]
#[test]
fn command_limit_defers_admission_and_can_stop_the_youngest_job() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let out = run(
        dir,
        &[
            "--limit",
            "if test ! -f seen; then touch seen; exit 1; fi; test \"$SSHLOGIN\" = :",
            "echo",
            ":::",
            "ready",
        ],
        0,
    );
    assert_eq!(out.stdout, b"ready\n");
    let out = run(
        dir,
        &[
            "--limit",
            "if test -f busy; then exit 2; fi",
            "touch busy; sleep 2; echo {}",
            ":::",
            "unexpected",
        ],
        1,
    );
    assert!(out.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn shebang_handles_bundled_and_separate_arguments() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("test file"), "#!fake\na b\nc\n").unwrap();
    for args in [
        &["--shebang -k echo '{#}' '{}'", "test file"][..],
        &["--hashbang", "-k", "echo", "{#}", "{}", "test file"],
    ] {
        let out = Command::new(BIN)
            .args(args)
            .current_dir(dir)
            .env_remove("PARALLEL")
            .env("PARALLEL_HOME", dir)
            .env("HOME", dir)
            .env("PARALLEL_SHELL", "/bin/sh")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"1 a b\n2 c\n");
    }
}

#[cfg(unix)]
#[test]
fn standalone_combined_file_and_embed_roundtrip() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("input");
    fs::write(&input, "#!/bin/sh\nprintf '<%s>\\n' \"$@\"\n").unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o700)).unwrap();
    run(
        dir,
        &[
            "--combineexec",
            "joined",
            "--exec",
            "-k",
            "./input",
            "x'y",
            "{}",
            ":::",
            "a b",
            "c",
        ],
        0,
    );
    fs::remove_file(input).unwrap();
    let out = Command::new(dir.join("joined"))
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"<x'y>\n<a b>\n<x'y>\n<c>\n");
    let script = dir.join("embedded.sh");
    let status = cmd(dir)
        .arg("--embed")
        .stdout(fs::File::create(&script).unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    let out = Command::new("/bin/sh")
        .current_dir(dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .args([
            "-c",
            ". ./embedded.sh; parallel --plain -k echo ::: one two",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"one\ntwo\n");
}

#[test]
fn filter_keeps_integer_precision_and_quoted_operands() {
    let tmp = tempdir().unwrap();
    for (expr, inputs, expected) in [
        (
            "{} == 9007199254740993",
            &["9007199254740992", "9007199254740993"][..],
            &["9007199254740993"][..],
        ),
        ("{} % -2 == -1", &["-1", "0", "1", "2"], &["-1", "1"]),
        ("{} == 8", &["010", "8", "08", "10"], &["010", "8"]),
        ("'{}' == 8", &["010", "8", "10"], &["8"]),
        (
            r"'{}' =~ /(?<=a)(.)\1/i",
            &["abb", "bba", "Azz"],
            &["abb", "Azz"],
        ),
    ] {
        let args = [
            &["--dry-run", "--exec", "--filter", expr, "echo", "{}", ":::"][..],
            inputs,
        ]
        .concat();
        let out = run(tmp.path(), &args, 0);
        let expected = expected
            .iter()
            .map(|v| format!("echo {v}\n"))
            .collect::<String>();
        assert_eq!(out.stdout, expected.as_bytes(), "{expr:?}");
    }
}

#[test]
fn plus_total_outside_command_and_explicit_override() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("body"), "{#}/{##} {}").unwrap();
    let out = run(
        root,
        &[
            "--dry-run",
            "--plus",
            "--template",
            "body=row-{0#}",
            "echo",
            "{}",
            ":::",
            "a",
            "b",
        ],
        0,
    );
    #[cfg(unix)]
    let (first, second) = (b"echo a\n", b"echo b\n");
    #[cfg(windows)]
    let (first, second) = (b"echo 'a'\n", b"echo 'b'\n");
    assert_eq!(out.stdout, [first.as_slice(), second].concat());
    assert_eq!(fs::read(root.join("row-2")).unwrap(), b"2/2 b");
    for (flags, expected) in [
        (&["--filter", "{#} == {##}"][..], second),
        (&["--total-jobs", "1", "--filter", "{#} == {##}"], first),
    ] {
        let args = [
            &["--dry-run", "--plus"][..],
            flags,
            &["echo", "{}", ":::", "a", "b"],
        ]
        .concat();
        assert_eq!(run(root, &args, 0).stdout, expected);
    }
}
