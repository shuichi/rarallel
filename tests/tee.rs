//! Live --tee must deliver a prefix before EOF and stop reading when all
//! consumers leave. Keep stdin open in the tests that exercise each case.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(8);

fn start(dir: &Path, jobs: &str, command: &str, args: &[&str]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_rarallel"))
        .current_dir(dir)
        .env("HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .args([
            "--plain",
            "--will-cite",
            "-k",
            "--pipe",
            "--tee",
            jobs,
            command,
            ":::",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn finish(mut child: Child) -> Output {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() >= WAIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("--tee stopped making progress");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn both_workers_receive_the_prefix_while_input_is_open() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = start(
        tmp.path(),
        "-j2",
        "IFS= read -r line; printf '%s' \"$line\" > seen.{}; cat > tail.{}",
        &["a", "b"],
    );
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"prefix\n").unwrap();
    let start = Instant::now();
    let received = loop {
        if ["seen.a", "seen.b"]
            .iter()
            .all(|name| fs::read(tmp.path().join(name)).is_ok_and(|v| v == b"prefix"))
        {
            break true;
        }
        if start.elapsed() >= WAIT || child.try_wait().unwrap().is_some() {
            break false;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let suffix = b"\x00\xffraw\n";
    stdin.write_all(suffix).unwrap();
    drop(stdin);
    finish(child);
    assert!(
        received,
        "a consumer received its first record only after EOF"
    );
    for name in ["tail.a", "tail.b"] {
        assert_eq!(fs::read(tmp.path().join(name)).unwrap(), suffix);
    }
}

#[test]
fn all_workers_can_exit_without_upstream_eof() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = start(tmp.path(), "-j2", "printf '{}:'; head -n 1", &["a", "b"]);
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"one\n").unwrap();
    let out = finish(child);
    drop(stdin);
    assert_eq!(out.stdout, b"a:one\nb:one\n");
}

#[test]
fn ordered_early_exit_does_not_block_the_remaining_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = start(
        tmp.path(),
        "-j2",
        "if [ {} = full ]; then cat > full; else head -c 1 > first; fi",
        &["full", "first"],
    );
    let mut stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        let data: Vec<u8> = (0..=255).cycle().take(2 * 1024 * 1024).collect();
        stdin.write_all(&data).unwrap();
        data
    });
    finish(child);
    assert_eq!(
        fs::read(tmp.path().join("full")).unwrap(),
        writer.join().unwrap()
    );
    assert_eq!(fs::read(tmp.path().join("first")).unwrap(), [0]);
}

#[test]
fn more_jobs_than_slots_are_replayed_from_spool() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = start(tmp.path(), "-j1", "cat > {}", &["one\ntwo"]);
    let mut stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        let data = vec![b'x'; 1024 * 1024];
        stdin.write_all(&data).unwrap();
        data
    });
    finish(child);
    let data = writer.join().unwrap();
    for name in ["one", "two"] {
        assert_eq!(fs::read(tmp.path().join(name)).unwrap(), data);
    }
}
