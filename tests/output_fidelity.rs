//! Regression and GNU reference checks for tables, TSV recovery and semaphores.
#[cfg(unix)]
#[path = "common/bounded.rs"]
mod bounded;

use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const HEADER: &str = "Seq\tHost\tStarttime\tJobRuntime\tSend\tReceive\tExitval\tSignal\tCommand\n";
const LAST: &str = "1\t:\t1.00\t     0.001\t0\t2\t0\t0\techo a";

fn command(program: &Path, dir: &Path) -> Command {
    let mut c = Command::new(program);
    c.current_dir(dir)
        .args(["--plain", "-j1", "-k"])
        .env_remove("PARALLEL")
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    #[cfg(unix)]
    c.env("PARALLEL_SHELL", "/bin/sh");
    c
}

fn run(dir: &Path, args: &[&str], status: i32) -> Output {
    let out = command(Path::new(BIN), dir).args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(status), "{args:?}: {out:?}");
    out
}

#[test]
fn table_is_prepared_even_when_no_job_runs() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for name in ["r.csv", "r.tsv", "r.json"] {
        let path = dir.join(name);
        run(dir, &["--results", name, "echo"], 0);
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::write(&path, "stale").unwrap();
        run(dir, &["--check", "--results", name, "echo"], 0);
        assert_eq!(fs::read(&path).unwrap(), b"stale");
        run(dir, &["--results", name, "echo"], 0);
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::write(dir.join("log"), format!("{HEADER}{LAST}\n")).unwrap();
        fs::write(&path, "stale").unwrap();
        run(
            dir,
            &[
                "--resume",
                "--joblog",
                "log",
                "--results",
                name,
                "echo",
                ":::",
                "a",
            ],
            0,
        );
        assert_eq!(fs::read(path).unwrap(), b"");
    }
    run(dir, &["--results", "-.csv", "echo"], 0);
    assert!(!dir.join("-.csv").exists());
}

#[test]
fn conflicting_destinations_and_bad_history_do_not_overwrite_inputs() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("r.tsv");
    fs::write(&path, "keep\n").unwrap();
    for flags in [
        ["-a", "r.tsv"],
        ["--joblog", "r.tsv"],
        ["--joblog", "+r.tsv"],
    ] {
        run(
            dir,
            &[flags[0], flags[1], "--results", "r.tsv", "echo"],
            255,
        );
        assert_eq!(fs::read(&path).unwrap(), b"keep\n");
    }
    for last in [
        "1\t:\t1",
        "1\t:\tbad\t0.2\t0\t2\t0\t0\tcmd",
        "1\t:\t1\t0.2\t0\t2\t0\t0\t",
    ] {
        let bad = format!("{HEADER}{last}");
        fs::write(dir.join("log"), &bad).unwrap();
        run(
            dir,
            &["--resume", "--joblog", "log", "--results", "r.tsv", "echo"],
            255,
        );
        assert_eq!(fs::read_to_string(dir.join("log")).unwrap(), bad);
        assert_eq!(fs::read(&path).unwrap(), b"keep\n");
    }
}

#[cfg(unix)]
#[test]
fn table_must_not_truncate_redirected_stdin_or_an_aliased_input() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("input");
    fs::write(&input, b"keep\n").unwrap();
    fs::hard_link(&input, dir.join("r.csv")).unwrap();
    run(dir, &["-a", "input", "--results", "r.csv", "echo"], 255);
    let out = command(Path::new(BIN), dir)
        .args(["--results", "r.csv", "echo"])
        .stdin(fs::File::open(&input).unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255), "{out:?}");
    assert_eq!(fs::read(input).unwrap(), b"keep\n");
    std::os::unix::fs::symlink("/dev/null", dir.join("device.tsv")).unwrap();
    run(
        dir,
        &["--joblog", "log", "--results", "device.tsv", "echo"],
        255,
    );
    assert!(!dir.join("log").exists());
}

#[test]
fn explicit_arguments_still_protect_the_first_childs_stdin() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("data");
    fs::write(&input, b"keep\n").unwrap();
    fs::hard_link(&input, dir.join("alias")).unwrap();
    fs::write(dir.join("args"), b"x\n").unwrap();
    for (name, source) in [("data", [":::", "x"]), ("alias", ["::::", "args"])] {
        let out = command(Path::new(BIN), dir)
            .args(["--joblog", name, "--exec", BIN, "--version"])
            .args(source)
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(255), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("overwrite standard input"));
        assert_eq!(fs::read(&input).unwrap(), b"keep\n");
    }
}

#[cfg(unix)]
#[test]
fn unrelated_write_only_tables_can_still_be_used() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("out.tsv");
    fs::write(&path, b"old").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
    run(tmp.path(), &["--results", "out.tsv", "echo", ":::", "a"], 0);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(fs::read(&path).unwrap().starts_with(b"Seq\t"));
}

#[cfg(unix)]
#[test]
fn long_table_fields_spill_under_the_selected_tmpdir() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let data = vec![b'x'; 128 * 1024];
    fs::write(dir.join("data"), &data).unwrap();
    fs::create_dir(dir.join("scratch")).unwrap();
    let out = command(Path::new(BIN), dir)
        .env("TMPDIR", dir.join("missing"))
        .args([
            "--tmpdir",
            "scratch",
            "--pipe",
            "--results",
            "out.tsv",
            "cat",
        ])
        .stdin(fs::File::open(dir.join("data")).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let table = fs::read(dir.join("out.tsv")).unwrap();
    assert_eq!(table.rsplit(|&b| b == b'\t').nth(1), Some(data.as_slice()));
    assert!(dir.join("scratch").read_dir().unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn argumentless_pipe_results_are_saved_and_resumed_by_sequence() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("data");
    let invoke = |extra: &[&str], destination: &str, args: &[&str]| {
        let out = command(Path::new(BIN), dir)
            .args(["--pipe", "-N1", "--results", destination])
            .args(extra)
            .args(args)
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    };
    fs::write(&input, b"one\ntwo\nthree\n").unwrap();
    // GNU 20261222 reuses out/stdout for every block, losing earlier output.
    invoke(&[], "out", &["cat"]);
    assert!(!dir.join("out/stdout").exists());
    for (seq, text) in [("1", "one\n"), ("2", "two\n"), ("3", "three\n")] {
        let block = dir.join("out").join(seq);
        assert_eq!(fs::read_to_string(block.join("stdout")).unwrap(), text);
        assert_eq!(fs::read_to_string(block.join("seq")).unwrap(), seq);
        assert!(fs::read(block.join("stderr")).unwrap().is_empty());
    }
    fs::write(dir.join("out/1/stdout"), b"kept\n").unwrap();
    fs::write(&input, b"one\ntwo\nthree\nfour\n").unwrap();
    invoke(&["--resume"], "out", &["cat"]);
    assert_eq!(fs::read(dir.join("out/1/stdout")).unwrap(), b"kept\n");
    assert_eq!(fs::read(dir.join("out/4/stdout")).unwrap(), b"four\n");

    invoke(&["-j2", "--round-robin"], "workers", &["cat"]);
    assert_eq!(
        fs::read(dir.join("workers/1/stdout")).unwrap(),
        b"one\nthree\n"
    );
    assert_eq!(
        fs::read(dir.join("workers/2/stdout")).unwrap(),
        b"two\nfour\n"
    );

    fs::write(&input, b"one\ntwo\n").unwrap();
    for (flag, dest) in [("--cat", "files"), ("--fifo", "fifos")] {
        invoke(&[flag], dest, &["cat"]);
        let first = dir.join(dest).join("1/stdout");
        assert_eq!(fs::read(&first).unwrap(), b"one\n");
        assert_eq!(fs::read(dir.join(dest).join("2/stdout")).unwrap(), b"two\n");
        fs::write(&first, b"kept\n").unwrap();
        invoke(&[flag, "--resume"], dest, &["cat"]);
        assert_eq!(fs::read(first).unwrap(), b"kept\n");
    }
    invoke(&[], "named", &["cat; : {}", ":::", "a", "b"]);
    assert_eq!(fs::read(dir.join("named/1/a/stdout")).unwrap(), b"one\n");
    assert_eq!(fs::read(dir.join("named/1/b/stdout")).unwrap(), b"two\n");
    invoke(&[], "pattern/{#}/", &["cat"]);
    assert_eq!(fs::read(dir.join("pattern/2/stdout")).unwrap(), b"two\n");
}

#[test]
fn tsv_recovery_appends_exactly_one_separator_and_only_when_needed() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let log = dir.join("log");
    for mode in ["--resume", "--resume-failed"] {
        let original = format!("{HEADER}{LAST}");
        fs::write(&log, &original).unwrap();
        let args = [mode, "--joblog", "log", "echo", ":::", "a"];
        run(dir, &args, 0);
        assert_eq!(fs::read_to_string(&log).unwrap(), original);
        let next = [&args[..], &["b"]].concat();
        run(dir, &[&["--dry-run"][..], &next].concat(), 0);
        assert_eq!(fs::read_to_string(&log).unwrap(), original);
        run(dir, &next, 0);
        let updated = fs::read_to_string(&log).unwrap();
        assert!(
            updated.starts_with(&format!("{original}\n2\t:\t")),
            "{updated}"
        );
        assert_eq!(updated.lines().count(), 3);
        assert!(run(dir, &next, 0).stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_tables_and_tsv_recovery() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    for program in [Path::new(&gnu), Path::new(BIN)] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let invoke = |args: &[&str]| {
            let mut cmd = command(program, dir);
            cmd.args(args);
            let out = bounded::run(cmd, b"");
            assert!(out.status.success(), "{program:?} {args:?}: {out:?}");
            out
        };
        let log = dir.join("log");
        for name in ["r.csv", "r.tsv", "r.json"] {
            fs::write(dir.join(name), "stale").unwrap();
            let out = invoke(&["--results", name, "echo"]);
            assert!(out.stdout.is_empty() && out.stderr.is_empty());
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"");
            fs::write(&log, format!("{HEADER}{LAST}\n")).unwrap();
            fs::write(dir.join(name), "stale").unwrap();
            let out = invoke(&[
                "--resume",
                "--joblog",
                "log",
                "--results",
                name,
                "echo",
                ":::",
                "a",
            ]);
            assert!(out.stdout.is_empty() && out.stderr.is_empty());
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"");
        }
        for mode in ["--resume", "--resume-failed"] {
            fs::write(&log, format!("{HEADER}{LAST}")).unwrap();
            let out = invoke(&[mode, "--joblog", "log", "echo", ":::", "a", "b"]);
            assert_eq!(out.stdout, b"b\n");
            assert!(out.stderr.is_empty());
        }
        let out = invoke(&["--results", "r.json", "--dry-run", "echo", ":::", "a"]);
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        let row: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("r.json")).unwrap()).unwrap();
        assert_eq!(row["Receive"], 7);
        assert_eq!(row["Stdout"], "echo a\n");
        let out = invoke(&["--resume", "--results", "r.csv", "echo", ":::", "a", "b"]);
        assert!(out.stdout.is_empty());
        assert_eq!(
            out.stderr,
            b"parallel: Warning: --resume --results .csv/.tsv/.json is not supported yet\n\n"
        );
    }
}

#[test]
fn semaphore_honors_original_rarallel_slot_files() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    // The original rarallel binary's directory for --id gpu0. Pin its
    // spelling independently of the implementation's choice of hash.
    let slots = dir
        .join("rarallel-semaphores")
        .join("1df3ff6c164a3892b1caf071b2c458d1521c0b1f835a5df0dd21b05506e3e302");
    fs::create_dir_all(&slots).unwrap();
    let slot = fs::File::create(slots.join("1")).unwrap();
    slot.try_lock().unwrap();
    let wait = ["--id", "gpu0", "--wait", "--semaphore-timeout", "-0.1"];
    let blocked = run(dir, &wait, 1);
    assert!(blocked.stdout.is_empty());
    assert!(slots.join("gate").is_file());
    drop(slot);
    run(dir, &wait, 0);
    assert!(!dir.join("semaphores").exists());
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_semaphore_limits_and_wait() {
    use std::{
        thread::sleep,
        time::{Duration, Instant},
    };

    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    for program in [Path::new(&gnu), Path::new(BIN)] {
        for mode in ["--fg", "--bg"] {
            let tmp = tempdir().unwrap();
            let dir = tmp.path();
            let cmd = |args: &[&str]| {
                let mut c = command(program, dir);
                c.args(["--semaphore", "--id", "Mixed name/a+b"]).args(args);
                c
            };
            let holder = cmd(&[
                mode,
                "echo ready > ready; n=0; while [ ! -e release ] && [ $n -lt 500 ]; do sleep 0.02; n=$((n+1)); done; echo done > done",
            ]);
            let running = std::thread::spawn(move || bounded::run(holder, b""));
            let started = Instant::now();
            while !dir.join("ready").exists() {
                assert!(
                    started.elapsed() < Duration::from_secs(8),
                    "did not start: {program:?} {mode}"
                );
                sleep(Duration::from_millis(10));
            }
            let invoke = |args: &[&str]| bounded::run(cmd(args), b"");
            let blocked = invoke(&["--fg", "--semaphore-timeout", "-1", "echo incorrect"]);
            let second_slot = invoke(&["--fg", "-j2", "--semaphore-timeout", "-2", "echo second"]);
            let held = !dir.join("done").exists();
            fs::write(dir.join("release"), b"").unwrap();
            assert!(running.join().unwrap().status.success());
            let resumed = invoke(&["--wait", "--semaphore-timeout", "-5"]);
            assert!(held, "holder {program:?} {mode} stopped too soon");
            assert_eq!(
                blocked.status.code(),
                Some(1),
                "{program:?} {mode}: {blocked:?}"
            );
            assert!(blocked.stdout.is_empty());
            assert_eq!(
                blocked.stderr,
                b"parallel: Warning: Semaphore timed out. Exiting.\n"
            );
            assert!(second_slot.status.success(), "{second_slot:?}");
            assert_eq!(second_slot.stdout, b"second\n");
            assert!(resumed.status.success(), "{resumed:?}");
            assert_eq!(fs::read(dir.join("done")).unwrap(), b"done\n");
        }
    }
}
