use std::{
    io::Write,
    process::{Command, Output, Stdio},
};
const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
fn run(args: &[&str], input: Vec<u8>) -> Output {
    let mut cmd = Command::new(BIN);
    #[cfg(unix)]
    cmd.env("PARALLEL_SHELL", "/bin/sh");
    #[cfg(windows)]
    cmd.env_remove("PARALLEL_SHELL")
        .env("SHELL", "cmd.exe")
        .env("PARALLEL_HOME", ".")
        .env("TMPDIR", ".");
    let mut child = cmd
        .arg("--plain")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let feeder = std::thread::spawn(move || w.write_all(&input));
    let out = child.wait_with_output().unwrap();
    feeder.join().unwrap().unwrap();
    out
}

#[test]
fn version_and_short_alias_print_package_details() {
    let expected = format!(
        "rarallel {}
 © 2027 Shuichi Kurabayashi
 License GPLv3+: GNU GPL version 3 or later https://gnu.org/licenses/gpl.html
 Web site: https://shuichi.github.io/rarallel/
",
        env!("CARGO_PKG_VERSION")
    );
    for flag in ["--version", "-V"] {
        let out = run(&[flag], vec![]);
        assert!(out.status.success(), "{flag}: {out:?}");
        assert!(out.stderr.is_empty(), "{flag}: {out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{flag}");
    }
}

#[test]
fn validation_and_direct_argv() {
    let out = run(
        &["--check", "--pool", "gpu=1,1", "echo", ":::", "x"],
        vec![],
    );
    assert_eq!(out.status.code(), Some(255));
    assert!(out.stdout.is_empty());
    let out = run(
        &["--check", "--joblog", "does-not-exist", "echo", ":::", "x"],
        vec![],
    );
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    let out = run(&["--exec", BIN, "--version", ":::", "x"], vec![]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.starts_with(b"rarallel "));
}

#[cfg(windows)]
#[test]
fn default_shell_is_pwsh_even_with_an_unrelated_shell_environment() {
    let out = run(&["-k", "Write-Output", "{}", ":::", "a'b", "$HOME"], vec![]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"a'b\r\n$HOME\r\n", "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn exec_does_not_interpret_shell_tokens() {
        let out = run(
            &[
                "-k", "--exec", "printf", "<%s>\\n", "{}", ":::", "$HOME", "a b", "; false", "x'y",
            ],
            vec![],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"<$HOME>\n<a b>\n<; false>\n<x'y>\n");
    }
    #[test]
    fn grouped_spill_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            &[
                "-kj4",
                "--memory-limit",
                "50",
                "--buffer-limit",
                "25",
                "--tmpdir",
                dir.path().to_str().unwrap(),
                "sleep {}; printf 'BEGIN{#}\\n'; head -c 70000 /dev/zero; head -c 70000 /dev/zero >&2",
                ":::",
                "0.1",
                "0",
                "0",
                "0",
            ],
            vec![],
        );
        assert!(out.status.success());
        assert_eq!(out.stderr.len(), 4 * 70000);
        for (i, chunk) in out.stdout.chunks(70007).enumerate() {
            assert_eq!(&chunk[..7], format!("BEGIN{}\n", i + 1).as_bytes());
        }
        assert_eq!(out.stdout.len(), 4 * 70007);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
    #[test]
    fn resource_leases_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            &[
                "--workdir",
                dir.path().to_str().unwrap(),
                "-kj8",
                "--pool",
                "gpu=A,B",
                "--pool",
                "port=8001..8002",
                "mkdir lock-{@gpu} && test \"$RARALLEL_POOL_GPU\" = {@gpu} && test \"$RARALLEL_POOL_PORT\" = {@port} && sleep 0.02 && rmdir lock-{@gpu} && echo {}",
                ":::",
                "1",
                "2",
                "3",
                "4",
                "5",
                "6",
            ],
            vec![],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"1\n2\n3\n4\n5\n6\n");
    }
    #[test]
    fn saturated_failure_count_and_halt() {
        let out = run(&["-j4", "false"], b"x\n".repeat(105));
        assert_eq!(out.status.code(), Some(101));
        let out = run(
            &[
                "-j1",
                "--halt",
                "soon,fail=1",
                "echo {}; exit {}",
                ":::",
                "0",
                "23",
                "7",
            ],
            vec![],
        );
        assert_eq!(out.status.code(), Some(23));
        assert_eq!(out.stdout, b"0\n23\n");
    }
    #[test]
    fn pipeline_timeout() {
        let start = Instant::now();
        let out = run(
            &[
                "--timeout",
                "0.15",
                "--term-seq",
                "TERM,30,KILL,30",
                "echo {}; (sleep 6 | cat)",
                ":::",
                "started",
            ],
            vec![],
        );
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(out.stdout, b"started\n");
        assert_eq!(out.status.code(), Some(1));
    }
    #[test]
    fn interrupt_while_stdin_remains_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Command::new(BIN)
            .current_dir(dir.path())
            .env("PARALLEL_SHELL", "/bin/sh")
            .args(["--plain", "-j2", "echo {} > started; sleep 15"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = p.stdin.take().unwrap();
        input.write_all(b"go\n").unwrap();
        let start = Instant::now();
        while !dir.path().join("started").is_file() {
            if start.elapsed() > Duration::from_secs(4) {
                let _ = p.kill();
                let _ = p.wait();
                panic!("job did not start")
            }
            std::thread::sleep(Duration::from_millis(20))
        }
        // SAFETY: signal only the child created above.
        unsafe {
            libc::kill(p.id() as i32, libc::SIGINT);
        }
        loop {
            if let Some(status) = p.try_wait().unwrap() {
                assert_eq!(status.code(), Some(130));
                break;
            }
            if start.elapsed() > Duration::from_secs(7) {
                let _ = p.kill();
                let _ = p.wait();
                panic!("blocked on open stdin")
            }
            std::thread::sleep(Duration::from_millis(20))
        }
        drop(input);
    }
    #[test]
    fn round_robin_and_large_records() {
        let out = run(
            &["-kj2", "--pipe", "--round-robin", "--block", "2", "cat"],
            b"a\nb\nc\nd\n".to_vec(),
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"a\nc\nb\nd\n");
        let data = [vec![0xfe; 9 << 20], b"\nend\n".to_vec()].concat();
        let out = run(&["-kj2", "--pipe", "--block", "1M", "cat"], data.clone());
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), data.len());
        assert!(out.stdout == data);
    }
    #[test]
    fn pipe_part_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("input");
        let data = b"abc\ndefgh\nijk\n".repeat(1000);
        std::fs::write(&file, &data).unwrap();
        let out = run(
            &[
                "-kj2",
                "--pipepart",
                "-a",
                file.to_str().unwrap(),
                "--block",
                "2KiB",
                "cat",
            ],
            vec![],
        );
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), data.len());
        assert!(out.stdout == data)
    }
    #[test]
    fn config_precedence_and_isolation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config"), "--tagstring default\n").unwrap();
        std::fs::write(dir.path().join("named"), "--tagstring 'named value'\n").unwrap();
        let exec = |extra: &[&str]| {
            Command::new(BIN)
                .env("HOME", dir.path())
                .env("PARALLEL_HOME", dir.path())
                .env("PARALLEL_SHELL", "/bin/sh")
                .env_remove("PARALLEL")
                .args(extra)
                .args(["echo", ":::", "ok"])
                .output()
                .unwrap()
                .stdout
        };
        assert_eq!(exec(&[]), b"default\tok\n");
        assert_eq!(exec(&["-J", "named"]), b"named value\tok\n");
        assert_eq!(exec(&["--plain"]), b"ok\n");
    }
}

#[cfg(unix)]
#[test]
fn other_round_robin_readers_survive_early_exit() {
    let out = run(
        &[
            "--pipe",
            "--round-robin",
            "-j2",
            "--block",
            "2",
            "if [ {#} = 1 ]; then exit 0; else cat; fi",
        ],
        b"a\nb\n".repeat(500),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"b\n".repeat(500));
}

#[cfg(unix)]
#[test]
fn verified_resume_detects_reordered_columns() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("job.jsonl");
    let args = [
        "--header",
        ":",
        "--joblog-jsonl",
        file.to_str().unwrap(),
        "echo {x}",
    ];
    let out = run(&args, b"x\ty\n1\t2\n".to_vec());
    assert_eq!(out.stdout, b"1\n");
    let resumed = run(
        &[&["--resume-verified"][..], &args].concat(),
        b"y\tx\n1\t2\n".to_vec(),
    );
    assert_eq!(resumed.status.code(), Some(255), "{resumed:?}");
    assert!(resumed.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn ordered_line_buffer_promotes_waiting_reader() {
    use std::io::{BufRead, BufReader};
    let d = tempfile::tempdir().unwrap();
    let mut p = Command::new(BIN)
        .current_dir(d.path())
        .env("PARALLEL_SHELL", "/bin/sh")
        .args([
            "--plain",
            "--line-buffer",
            "-kj2",
            "--buffer-limit",
            "1",
            "--timeout",
            "3",
            "echo {}; while ! test -e release-{}; do sleep 0.01; done; echo end-{}",
            ":::",
            "one",
            "two",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    for job in ["one", "two"] {
        assert_eq!(lines.next().unwrap().unwrap(), job);
        std::fs::write(d.path().join(format!("release-{job}")), b"").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), format!("end-{job}"));
    }
    assert!(p.wait().unwrap().success());
}
