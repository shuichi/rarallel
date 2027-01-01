//! The optional reference checks use GNU_PARALLEL and a private HOME.
//! GNU --shard picks a fresh hash seed, so compare the routing invariant.
#![cfg(unix)]
#[path = "common/bounded.rs"]
mod bounded;
#[path = "common/pipe.rs"]
mod pipe;

use pipe::{reference, run};
use std::{
    collections::BTreeMap,
    env,
    path::Path,
    process::{Command, Output},
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const PRINT: &str = "printf '{#}/{%}:'; tr '\\n' .; echo";

fn command(program: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .env_remove("PARALLEL")
        .env("LC_ALL", "C")
        .args(["--plain", "-k", "-j2"]);
    // The reference delegates --bin and --shard to another parallel process.
    if program.file_name().is_some_and(|s| s == "parallel")
        && let Some(parent) = program.parent()
        && !parent.as_os_str().is_empty()
    {
        let old = env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(parent.to_owned()).chain(env::split_paths(&old));
        cmd.env("PATH", env::join_paths(path).unwrap());
    }
    cmd
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn bin_starts_empty_workers_and_uses_modulo() {
    let out = success(run(
        Path::new(BIN),
        &["--pipe", "--bin", "1", PRINT],
        b"1,a\n2,b\n3,c\n4,d\n0,x\n-1,y\n",
    ));
    assert_eq!(out, b"1/1:1,a.3,c.-1,y.\n2/2:2,b.4,d.0,x.\n");
    let out = success(run(
        Path::new(BIN),
        &["--pipe", "--bin", "1", PRINT],
        b"1,a\n",
    ));
    assert_eq!(out, b"1/1:1,a.\n2/2:\n");
}

#[test]
fn rejects_expressions_and_invalid_combinations_before_starting() {
    for args in [
        &["--pipe", "--bin", "1 s/x/y/"][..],
        &["--pipe", "--shard", "$_"],
        &["--pipe", "--bin", "1", "--shard", "1"],
        &["--pipe", "--block-timeout", "0.5"],
        &["--pipe", "--milestone", "//"],
    ] {
        let mut argv = args.to_vec();
        argv.push("echo should-not-run");
        let out = run(Path::new(BIN), &argv, b"data\n");
        assert_eq!(out.status.code(), Some(255), "{argv:?}");
        assert!(out.stdout.is_empty());
    }
}

fn shard(program: &Path, data: &[u8]) {
    let out = success(run(
        program,
        &[
            "--pipe",
            "--shard",
            "key",
            "-C,",
            "printf '{#}:'; tr '\\n' ';'; echo",
        ],
        data,
    ));
    let mut seen = BTreeMap::new();
    let mut rows = vec![];
    let output = String::from_utf8(out).unwrap();
    assert_eq!(output.lines().count(), 2);
    for line in output.lines() {
        let (slot, values) = line.split_once(':').unwrap();
        for row in values.split_terminator(';') {
            let (key, _) = row.split_once(',').unwrap();
            assert_eq!(
                *seen.entry(key).or_insert(slot),
                slot,
                "{key} reached two workers"
            );
            rows.push(row);
        }
    }
    rows.sort_unstable();
    let mut expected: Vec<_> = std::str::from_utf8(data).unwrap().lines().skip(1).collect();
    expected.sort_unstable();
    assert_eq!(rows, expected);
}

#[test]
fn shard_keeps_noncontiguous_keys_together_across_read_buffers() {
    let mut data = String::from("key,value\n");
    for i in 0..32000 {
        data.push_str(&format!("k{},{i}\n", i % 97));
    }
    shard(Path::new(BIN), data.as_bytes());
}

#[test]
fn milestone_waits_for_prior_workers_and_is_excluded_from_totals() {
    let script = "case {} in slow) sleep 0.2; touch complete;; after) test -f complete || exit 1;; esac; echo {#}/{##}/{}";
    let out = success(run(
        Path::new(BIN),
        &[
            "--plus",
            "--milestone",
            "//",
            script,
            ":::",
            "slow",
            "fast",
            "//",
            "after",
        ],
        b"",
    ));
    assert_eq!(out, b"1/3/slow\n2/3/fast\n3/3/after\n");
}

fn timed(program: &Path) -> Vec<u8> {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = command(program, tmp.path());
    cmd.args([
        "--pipe",
        "--block-timeout",
        "1",
        "printf '{#}:'; tr '\\n' .; echo; touch ready",
    ]);
    let mut started = false;
    let output = success(bounded::with_input(
        cmd,
        bounded::LIMIT,
        async |mut input| {
            input.write_all(b"alpha\npar").await?;
            let start = Instant::now();
            while !tmp.path().join("ready").exists() && start.elapsed() < Duration::from_secs(8) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            started = tmp.path().join("ready").exists();
            let _ = input.write_all(b"tial\n").await;
            Ok(())
        },
    ));
    assert!(
        started,
        "{} did not release a complete record before EOF",
        program.display()
    );
    output
}

#[test]
fn timeout_flushes_complete_records_but_keeps_partial_bytes() {
    assert_eq!(timed(Path::new(BIN)), b"1:alpha.\n2:partial.\n");
}

#[test]
#[ignore = "requires GNU Parallel 20261222 and parcat"]
fn gnu_distribution_and_milestones() {
    let gnu = reference();
    let cases: &[(&[&str], &[u8])] = &[
        (
            &["--pipe", "--bin", "1", PRINT],
            b"1,a\n2,b\n3,c\n4,d\n0,x\n-1,y\n",
        ),
        (
            &["--pipe", "--bin", "2", "-C:", PRINT],
            b"a:2\nb:3\nc:1\nd:0",
        ),
        (
            &["--pipe", "--bin", "id", "-C,", PRINT],
            b"id,v\n1,a\n3,b\n",
        ),
        (&["--pipe", "--bin", "1", PRINT], b""),
        (
            &[
                "--pipe",
                "--bin",
                "1",
                "printf '{#}/{}:'; tr '\\n' .; echo",
                ":::",
                "A",
                "B",
            ],
            b"1,a\n2,b\n3,c\n",
        ),
        (
            &[
                "--milestone",
                "//",
                "echo",
                "{#}",
                "{}",
                ":::",
                "A",
                "B",
                "//",
                "C",
                "D",
            ],
            b"",
        ),
        (
            &[
                "--milestone",
                "//",
                "echo",
                "{#}",
                "{}",
                ":::",
                "A",
                "//",
                "B",
                ":::",
                "1",
                "2",
            ],
            b"",
        ),
        (&["--ms", "//", "echo", "{#}", "{}"], b"A\nB\n//\nC\n"),
    ];
    for &(args, input) in cases {
        let expected = success(run(&gnu, args, input));
        assert_eq!(
            success(run(Path::new(BIN), args, input)),
            expected,
            "{args:?}"
        );
    }
    let data = b"key,value\nx,1\ny,2\nz,3\nx,4\ny,5\n";
    shard(&gnu, data);
    shard(Path::new(BIN), data);
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_block_timeout() {
    assert_eq!(timed(Path::new(BIN)), timed(&reference()));
}

// Use a fixed, minimal environment: GNU on Darwin subtracts the lengths
// of all variables (including its defaults) even for an explicit -s.
fn sized(program: &Path, dir: &Path, bytes: usize, args: &[&str]) -> Output {
    let overhead = if cfg!(target_os = "macos") {
        // 146 bytes fixed, 11 variables with 10 bytes overhead each,
        // 120 name bytes and 34 value bytes in addition to HOME.
        146 + 11 * 10 + 120 + 34 + dir.as_os_str().len()
    } else {
        0
    };
    let mut cmd = Command::new(program);
    cmd.current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("PATH", "/usr/bin:/bin")
        .env("PARALLEL_SHELL", "/bin/sh")
        // Dry runs also finish out of order in GNU. Isolate size boundaries.
        .args(["--plain", "-j2", "-k", "--dry-run", "-s"])
        .arg((bytes + overhead).to_string())
        .args(args);
    bounded::run(cmd, b"")
}

const PTR: usize = if cfg!(target_os = "macos") { 8 } else { 0 };

#[test]
fn max_chars_includes_command_quoting_replacements_and_implicit_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let run = |n, args: &[&str]| sized(Path::new(BIN), dir.path(), n, args);
    // "echo 'a b'" takes 10 bytes. Equality is an overflow in GNU.
    let quoted = ["echo", ":::", "a b"];
    let bad = run(10 + PTR, &quoted);
    assert_eq!(bad.status.code(), Some(255));
    assert!(bad.stdout.is_empty());
    assert_eq!(success(run(11 + PTR, &quoted)), b"echo 'a b'\n");
    // "echo aa bb" takes 10 bytes. The size limit can split a batch before -n4.
    let args = ["-n4", "echo", "{}", ":::", "aa", "bb", "cc", "dd"];
    assert_eq!(
        success(run(10 + 2 * PTR, &args)),
        b"echo aa\necho bb\necho cc\necho dd\n"
    );
    assert_eq!(
        success(run(11 + 2 * PTR, &args)),
        b"echo aa bb\necho cc dd\n"
    );
    let paths = ["echo", "{/}", "{/}", ":::", "/long/subdirectory/a"];
    assert_eq!(success(run(9 + 2 * PTR, &paths)), b"echo a a\n");
    assert_eq!(run(8 + 2 * PTR, &paths).status.code(), Some(255));
}

#[test]
fn automatic_command_limit_rejects_oversized_jobs_even_in_dry_run() {
    let mut data = vec![b'a'; 2 * 1024 * 1024];
    data.push(b'\n');
    let bad = run(Path::new(BIN), &["--dry-run", "echo"], &data);
    assert_eq!(bad.status.code(), Some(255));
    assert!(bad.stdout.is_empty());
    let err = String::from_utf8(bad.stderr).unwrap();
    assert!(err.contains("Command line too long"), "{err}");
    assert!(err.len() < 300);
    // Only the replacement, not the discarded directory, counts.
    data.pop();
    data.extend_from_slice(b"/file\n");
    assert_eq!(
        success(run(Path::new(BIN), &["--dry-run", "echo", "{/}"], &data)),
        b"echo file\n"
    );
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_max_chars() {
    let gnu = reference();
    let tmp = tempfile::tempdir().unwrap();
    let cases: &[(usize, &[&str])] = &[
        (10 + PTR, &["echo", ":::", "a b"]),
        (11 + PTR, &["echo", ":::", "a b"]),
        (
            11 + 2 * PTR,
            &["-n4", "echo", "{}", ":::", "aa", "bb", "cc", "dd"],
        ),
        (
            10 + 2 * PTR,
            &["-n4", "echo", "{}", ":::", "aa", "bb", "cc", "dd"],
        ),
        (8 + 2 * PTR, &["echo", "{/}", "{/}", ":::", "dir/a"]),
        (1, &["-X", "echo", "foo{}bar{}", ":::", "a", ":::", "b"]),
        (1, &["-q", "echo", "foo{}bar{}", ":::", "a", ":::", "b"]),
        (1, &["echo", "{1}", "{#}", ":::", "a", ":::", "b"]),
        (1, &["echo", ":::", "a"]),
        (1, &["--shell-quote", "echo", ":::", "a"]),
        (1, &["--pipe", "cat", ":::", "unreferenced"]),
        (
            1,
            &[
                "echo",
                ":::",
                "long-string-over-fifty-characters-to-exercise-ellipsis-in-errors",
            ],
        ),
        (1000, &["echo", ":::", "a", "b", "c"]),
    ];
    for &(n, args) in cases {
        let expected = sized(&gnu, tmp.path(), n, args);
        let actual = sized(Path::new(BIN), tmp.path(), n, args);
        assert_eq!(actual.status.code(), expected.status.code(), "{args:?}");
        assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&expected.stderr),
            "{args:?}"
        );
    }
}

#[test]
fn only_gnu_distribution_options_enable_retries() {
    let gnu = Path::new("/test/parallel");
    let eligible = |program: &Path, args: &[&str]| pipe::is_gnu_distribution(program, gnu, args);
    for option in ["--bin", "--shard"] {
        let args = ["--pipe", option, "1", "cat"];
        assert!(eligible(gnu, &args));
        assert!(!eligible(Path::new(BIN), &args));
        assert!(!eligible(gnu, &["--pipe", "echo", option]));
    }
    assert!(!eligible(gnu, &["--pipe", "--tee", "cat"]));
}

#[test]
fn gnu_retries_stop_at_the_first_completed_command_even_on_failure() {
    for timeouts in 0..=2 {
        let mut attempts = 0;
        let output = pipe::retry_timeouts(|| {
            attempts += 1;
            let mut cmd = Command::new("/bin/sh");
            let limit = if attempts <= timeouts {
                cmd.args(["-c", "cat; echo discarded; exec sleep 60"]);
                Duration::from_millis(100)
            } else {
                cmd.args(["-c", "cat; echo diagnostic >&2; exit 7"]);
                bounded::LIMIT
            };
            bounded::try_with_input(cmd, limit, Duration::from_secs(1), async |mut input| {
                input.write_all(b"result").await
            })
        });
        assert_eq!(attempts, timeouts + 1);
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"result");
        assert_eq!(output.stderr, b"diagnostic\n");
    }
}

#[test]
#[should_panic(expected = "timeout on attempt 3 after 2 retries")]
fn gnu_third_timeout_fails_with_the_last_diagnostic() {
    let mut attempts = 0;
    pipe::retry_timeouts(|| {
        attempts += 1;
        Err(bounded::Timeout(format!("timeout on attempt {attempts}")))
    });
}

#[test]
#[should_panic(expected = "stdout=\"ready\" stderr=\"diagnostic\"")]
fn stalled_comparison_reports_both_streams_even_when_stdin_blocks() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf ready; printf diagnostic >&2; sleep 15"]);
    bounded::with_input(cmd, Duration::from_millis(750), async |mut input| {
        input.write_all(&vec![0; 8 << 20]).await
    });
}
