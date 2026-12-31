#![cfg(unix)]

use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

use rusqlite::Connection;
use serde_json::Value;
use tempfile::tempdir;

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rarallel"));
    command
        .current_dir(dir)
        .env("PARALLEL_HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .stdin(Stdio::null())
        .arg("--plain");
    command
}

fn run(dir: &Path, args: &[&str], status: i32) -> Output {
    let out = command(dir).args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(status), "{args:?}: {out:?}");
    out
}

#[test]
fn joblog_resume_and_retry_replay_only_failed_commands() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let args = [
        "--joblog",
        "jobs.tsv",
        "-k",
        "echo {}; test -f {}",
        ":::",
        "ok",
        "bad",
    ];
    fs::write(d.join("ok"), b"").unwrap();
    assert_eq!(run(d, &args, 1).stdout, b"ok\nbad\n");
    let history = fs::read(d.join("jobs.tsv")).unwrap();
    assert!(history.starts_with(
        b"Seq\tHost\tStarttime\tJobRuntime\tSend\tReceive\tExitval\tSignal\tCommand\n"
    ));
    assert!(
        run(
            d,
            &[
                "--resume", "--joblog", "jobs.tsv", "echo", ":::", "ok", "bad"
            ],
            0
        )
        .stdout
        .is_empty()
    );
    assert_eq!(
        run(
            d,
            &["--retry-failed", "--dry-run", "--joblog", "jobs.tsv"],
            0
        )
        .stdout,
        b"echo bad; test -f bad\n"
    );
    assert_eq!(fs::read(d.join("jobs.tsv")).unwrap(), history);
    fs::write(d.join("bad"), b"").unwrap();
    let replay = run(
        d,
        &[
            "--retry-failed",
            "--joblog",
            "jobs.tsv",
            "echo ignored",
            ":::",
            "ignored",
        ],
        0,
    );
    assert_eq!(replay.stdout, b"bad\n");
    let resumed = run(
        d,
        &[
            "--resume-failed",
            "--joblog",
            "jobs.tsv",
            "echo",
            ":::",
            "ok",
            "bad",
            "new",
        ],
        0,
    );
    assert_eq!(resumed.stdout, b"new\n");
    let updated = fs::read_to_string(d.join("jobs.tsv")).unwrap();
    let seq = updated
        .lines()
        .skip(1)
        .map(|row| row.split('\t').next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(seq, ["1", "2", "2", "3"]);
}

#[test]
fn structured_logs_keep_attempts_and_verify_original_inputs() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let logs = ["--joblog-jsonl", "jobs.jsonl", "--joblog-sqlite", "jobs.db"];
    let task = ["--retries", "2", "echo {}; test -f {}", ":::", "item"];
    let result = run(d, &[&logs[..], &task].concat(), 1);
    assert_eq!(result.stdout, b"item\n");
    let rows = fs::read_to_string(d.join("jobs.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["attempt"], i + 1);
        assert_eq!(row["finished"], i == 1);
        assert_eq!(row["exit"], 1);
        assert_eq!(row["receive"], 5);
        assert_eq!(row["fingerprint"], rows[0]["fingerprint"]);
    }
    fs::write(d.join("item"), b"").unwrap();
    let retry = run(d, &[&logs[..], &["--retry-failed"]].concat(), 0);
    assert_eq!(retry.stdout, b"item\n");
    let db = Connection::open(d.join("jobs.db")).unwrap();
    let counts = db.query_row("SELECT count(*), count(DISTINCT fingerprint), sum(finished), sum(exit=0) FROM rarallel_jobs",[],
        |row| Ok((row.get::<_,i64>(0)?, row.get::<_,i64>(1)?, row.get::<_,i64>(2)?, row.get::<_,i64>(3)?))).unwrap();
    assert_eq!(counts, (3, 1, 2, 1));
    for destination in [&logs[..2], &logs[2..]] {
        let resume = [destination, &["--resume-verified"], &task].concat();
        assert!(run(d, &resume, 0).stdout.is_empty());
        let mut changed = resume;
        *changed.last_mut().unwrap() = "another-item";
        let diff = run(d, &changed, 255);
        assert!(diff.stdout.is_empty());
        assert!(String::from_utf8_lossy(&diff.stderr).contains("changed"));
    }
}

#[test]
fn tui_is_silent_on_pipes_and_summary_only_uses_stderr() {
    let dir = tempdir().unwrap();
    let args = ["--tui", "-k", "echo {}; exit {}", ":::", "0", "2", "2", "4"];
    let normal = run(dir.path(), &args, 3);
    assert_eq!(normal.stdout, b"0\n2\n2\n4\n");
    assert!(normal.stderr.is_empty());
    let summary = run(dir.path(), &[&["--summary"][..], &args].concat(), 3);
    assert_eq!(summary.stdout, normal.stdout);
    let text = String::from_utf8(summary.stderr).unwrap();
    assert!(!text.contains('\x1b'));
    assert!(text.contains("1 succeeded, 3 failed"));
    assert!(text.contains("2  exit 2") && text.contains("1  exit 4"));
    let bar = run(dir.path(), &["--bar", "echo", ":::", "a"], 0);
    assert_eq!(bar.stdout, b"a\n");
    assert!(String::from_utf8_lossy(&bar.stderr).contains("\r100\r"));
}

#[test]
fn result_files_record_both_streams_and_support_resume() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let first = run(
        d,
        &[
            "--results",
            "result",
            "echo {}; echo error >&2",
            ":::",
            "a/b",
        ],
        0,
    );
    assert!(first.stdout.is_empty() && first.stderr.is_empty());
    let root = d.join("result/1/a+zb");
    assert_eq!(fs::read(root.join("stdout")).unwrap(), b"a/b\n");
    assert_eq!(fs::read(root.join("stderr")).unwrap(), b"error\n");
    assert_eq!(fs::read(root.join("seq")).unwrap(), b"1");
    run(
        d,
        &[
            "--resume",
            "--results",
            "result",
            "echo new-{}",
            ":::",
            "a/b",
            "b",
        ],
        0,
    );
    assert_eq!(fs::read(root.join("stdout")).unwrap(), b"a/b\n");
    assert_eq!(fs::read(d.join("result/1/b/stdout")).unwrap(), b"new-b\n");
    let json = run(
        d,
        &[
            "--results",
            "-.json",
            "echo {}; echo error >&2; exit 7",
            ":::",
            "a",
        ],
        1,
    );
    let record: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(record["Exitval"], 7);
    assert_eq!(record["Stdout"], "a\n");
    assert_eq!(record["Stderr"], "error\n");
    assert!(json.stderr.is_empty());
}

#[test]
fn semaphore_uses_foreground_status_and_waits_for_background_release() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let foreground = run(
        d,
        &[
            "--semaphore",
            "--fg",
            "--id",
            "batch",
            "echo {#}:{%}; exit 7",
        ],
        7,
    );
    assert_eq!(foreground.stdout, b"1:1\n");

    // Inheriting capture pipes would make output() wait for the background job.
    // The bounded fallback also guarantees cleanup if an assertion fails.
    let status = command(d)
        .args(["--id", "batch", "--bg",
            "n=0; while [ ! -f release ] && [ $n -lt 200 ]; do sleep 0.02; n=$((n+1)); done; echo done > completed"])
        .stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    assert!(status.success());
    let blocked = run(
        d,
        &[
            "--id",
            "batch",
            "--fg",
            "--semaphore-timeout",
            "-0.01",
            "echo should-not-run",
        ],
        1,
    );
    assert!(blocked.stdout.is_empty());
    assert!(!d.join("completed").exists());
    run(d, &["--id", "other", "--fg", "true"], 0);
    fs::write(d.join("release"), b"").unwrap();
    run(
        d,
        &["--id", "batch", "--wait", "--semaphore-timeout", "-5"],
        0,
    );
    assert_eq!(fs::read(d.join("completed")).unwrap(), b"done\n");
}
