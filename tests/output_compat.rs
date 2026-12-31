//! Output modes and explicit reference tests against GNU Parallel 20261222.
#![cfg(unix)]

use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const J1: &str = "\x1b[48;5;178;38;5;000m\x1b[K";
const J2: &str = "\x1b[48;5;039;38;5;231m\x1b[K";
const FAIL: &str = "\x1b[48;5;196;38;5;231m\x1b[K";
const RESET: &str = "\x1b[m";

fn run(program: impl AsRef<Path>, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(program.as_ref())
        .current_dir(dir.path())
        .env_remove("PARALLEL")
        .env("TERM", "dumb")
        .env("COLUMNS", "80")
        .env("LINES", "24")
        .env("HOME", dir.path())
        .env("PARALLEL_HOME", dir.path())
        .env("PARALLEL_SHELL", "/bin/sh")
        .env("LC_ALL", "C")
        .env("TMPDIR", dir.path())
        .args(["--plain", "--will-cite", "-j1"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn ctag_colors_both_streams_and_failed_jobs_override_sequence() {
    let output = run(
        BIN,
        &[
            "--ctag-string",
            "job-{#}",
            "--color-failed",
            "echo out; printf err >&2; exit {}",
            ":::",
            "0",
            "1",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    for (bytes, text) in [(output.stdout, "out"), (output.stderr, "err")] {
        assert_eq!(
            bytes,
            format!("{J1}job-1\t{text}{RESET}\n{FAIL}job-2\t{text}{RESET}\n").as_bytes()
        );
    }
}

#[test]
fn tags_survive_spilling_and_split_records() {
    let output = run(
        BIN,
        &[
            "--ctag",
            "--buffer-limit",
            "1",
            "dd if=/dev/zero bs=65536 count=2 2>/dev/null; printf '\\ra\\n\\n'; : {}",
            ":::",
            "v",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let mut expected = format!("{J1}v\t").into_bytes();
    expected.resize(expected.len() + 131072, 0);
    expected.extend_from_slice(format!("{RESET}\r{J1}v\ta{RESET}\n{J1}v\t{RESET}\n").as_bytes());
    assert_eq!(output.stdout.len(), expected.len());
    assert!(output.stdout == expected);
}

#[test]
fn live_line_color_excludes_partial_tail_and_ungroup_is_raw() {
    let line = run(
        BIN,
        &[
            "--line-buffer",
            "--color",
            "echo A{};printf tail",
            ":::",
            "a",
            "b",
        ],
    );
    assert!(line.status.success(), "{line:?}");
    assert_eq!(
        line.stdout,
        format!("{J1}Aa{RESET}\ntail{J2}Ab{RESET}\ntail").as_bytes()
    );
    let raw = run(BIN, &["-u", "--ctag", "echo", ":::", "a", "b"]);
    assert_eq!(raw.stdout, b"a\nb\n");
}

#[test]
fn ordered_partial_lines_are_uncolored_even_if_spilled_before_promotion() {
    let output = run(
        BIN,
        &[
            "-kj2",
            "--ctag",
            "--line-buffer",
            "--buffer-limit",
            "64",
            "if test {} = a; then sleep 0.1; fi; printf '%080d\\npartial' 0",
            ":::",
            "a",
            "b",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let zeros = "0".repeat(80);
    let expected = format!("{J1}a\t{zeros}{RESET}\na\tpartial{J2}b\t{zeros}{RESET}\nb\tpartial");
    assert_eq!(output.stdout, expected.as_bytes());
}

#[test]
fn latest_line_emits_final_visible_text_once_per_redirected_job() {
    let output = run(
        BIN,
        &[
            "--latest-line",
            "--tag",
            "-k",
            "printf 'old\\nignored\\rfinal-{}' >&2",
            ":::",
            "a",
            "b",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"\r\x1b[Ka       final-a \n\r\x1b[Kb       final-b \n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn custom_compressor_is_applied_to_both_streams_and_ordered_output() {
    for mode in ["--group", "--line-buffer"] {
        let output = run(
            BIN,
            &[
                mode,
                "-kj2",
                "--use-compress-program",
                "tr a-z A-Z",
                "--use-decompress-program",
                "cat",
                "echo x{}; echo e{} >&2",
                ":::",
                "a",
                "b",
            ],
        );
        assert!(output.status.success(), "{mode} {output:?}");
        assert_eq!(output.stdout, b"XA\nXB\n");
        assert_eq!(output.stderr, b"EA\nEB\n");
    }
}

#[test]
fn compression_round_trips_binary_streams_larger_than_pipe_capacity() {
    for mode in ["--group", "--line-buffer"] {
        let output = run(
            BIN,
            &[
                mode,
                "--compress",
                "--buffer-limit",
                "1",
                "--timeout",
                "10",
                "dd if=/dev/zero bs=65536 count=4 2>/dev/null; : {}",
                ":::",
                "a",
            ],
        );
        assert!(output.status.success(), "{mode}: {:?}", output.stderr);
        assert_eq!(output.stdout.len(), 262144);
        assert!(output.stdout.iter().all(|&b| b == 0));
    }
}

#[test]
fn failed_compressor_is_a_job_failure_and_bad_decoding_never_succeeds() {
    for (encoder, decoder) in [("false", "cat"), ("cat", "false")] {
        let output = run(
            BIN,
            &[
                "--use-compress-program",
                encoder,
                "--use-decompress-program",
                decoder,
                "echo",
                ":::",
                "a",
            ],
        );
        assert!(!output.status.success(), "{output:?}");
        if encoder == "false" {
            assert_eq!(output.status.code(), Some(1));
        }
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("false failed."),
            "{output:?}"
        );
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn compressed_json_keeps_captured_output() {
    let row = compressed_json(Path::new(BIN));
    assert_eq!(row["Stdout"], "abc\n");
    assert_eq!(row["Receive"], 4);
}

fn compressed_json(program: &Path) -> serde_json::Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.json");
    let out = run(
        program,
        &[
            "--use-compress-program",
            "cat",
            "--use-decompress-program",
            "cat",
            "--results",
            path.to_str().unwrap(),
            "echo",
            ":::",
            "abc",
        ],
    );
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_compression_output_loss_is_intentionally_not_reproduced() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let reference = compressed_json(Path::new(&gnu));
    let ours = compressed_json(Path::new(BIN));
    assert_eq!(reference["Stdout"], "");
    assert_eq!(ours["Stdout"], "abc\n");

    let args = [
        "--use-compress-program",
        "cat",
        "--use-decompress-program",
        "false",
        "echo",
        ":::",
        "abc",
    ];
    let reference = run(Path::new(&gnu), &args);
    let ours = run(BIN, &args);
    assert!(
        reference.status.success() && reference.stdout.is_empty(),
        "{reference:?}"
    );
    assert_eq!(ours.status.code(), Some(255), "{ours:?}");
    assert!(String::from_utf8_lossy(&ours.stderr).contains("false failed."));
}

#[test]
fn files_are_kept_encoded_and_only_the_tagged_path_is_printed() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        BIN,
        &[
            "--tmpdir",
            dir.path().to_str().unwrap(),
            "--files",
            "--tag",
            "--use-compress-program",
            "tr a-z A-Z",
            "--use-decompress-program",
            "false",
            "echo {}; echo diagnostic >&2",
            ":::",
            "hello",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let name = std::str::from_utf8(&output.stdout)
        .unwrap()
        .trim_end()
        .strip_prefix("hello\t")
        .unwrap();
    assert_eq!(std::fs::read(name).unwrap(), b"HELLO\n");
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_output_modes() {
    let reference = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let gnu = std::fs::canonicalize(&reference).unwrap_or_else(|_| reference.into());
    assert!(
        run(&gnu, &["--version"])
            .stdout
            .starts_with(b"GNU parallel 20261222")
    );
    let cases: &[&[&str]] = &[
        &[
            "--color",
            "echo A{};printf tail; echo E >&2",
            ":::",
            "a",
            "b",
        ],
        &[
            "--color-failed",
            "echo A{};printf E >&2;exit {}",
            ":::",
            "0",
            "1",
        ],
        &[
            "--color",
            "--color-failed",
            "printf A{};exit {}",
            ":::",
            "0",
            "1",
        ],
        &[
            "--ctag",
            "echo A{};printf 'a\\rb\\n\\nc';echo E >&2",
            ":::",
            "a",
            "b",
        ],
        &[
            "--ctag-string",
            "J{#}",
            "printf 'a\\n\\nb\\nc'; : {}",
            ":::",
            "a",
            "b",
        ],
        &[
            "--color",
            "--line-buffer",
            "echo A{};printf tail;printf E >&2",
            ":::",
            "a",
            "b",
        ],
        &["--ctag", "-u", "echo A{};echo E >&2", ":::", "a", "b"],
        &["--compress", "echo A{};printf E >&2", ":::", "a", "b"],
        &[
            "--use-compress-program",
            "gzip",
            "echo A{};printf E >&2",
            ":::",
            "a",
            "b",
        ],
        &[
            "--use-compress-program",
            "tr a-z A-Z",
            "--use-decompress-program",
            "cat",
            "echo x{};echo e >&2",
            ":::",
            "a",
            "b",
        ],
        &[
            "--line-buffer",
            "--use-compress-program",
            "tr a-z A-Z",
            "--use-decompress-program",
            "cat",
            "echo x{}; echo e >&2",
            ":::",
            "a",
            "b",
        ],
        &[
            "--use-compress-program",
            "false",
            "--use-decompress-program",
            "cat",
            "echo x{}",
            ":::",
            "a",
            "b",
        ],
    ];
    for args in cases {
        let ours = run(BIN, args);
        let expected = run(&gnu, args);
        assert_eq!(ours.status.code(), expected.status.code(), "{args:?}");
        assert_eq!(ours.stdout, expected.stdout, "stdout {args:?}");
        assert_eq!(ours.stderr, expected.stderr, "stderr {args:?}");
    }
    // GNU redraws each row a timing-dependent number of times. Compare
    // the final visible strings independently of cursor movement and padding.
    let args = [
        "--latest-line",
        "-k",
        "printf 'a\\nb\\nend-{}\\n'",
        ":::",
        "x",
        "y",
    ];
    let visible = |o: Output| {
        assert!(o.status.success());
        let mut rows = String::from_utf8(o.stdout)
            .unwrap()
            .split('\n')
            .filter_map(|line| line.strip_prefix("\r\x1b[K"))
            .map(|line| line.trim_end().to_owned())
            .collect::<Vec<_>>();
        rows.dedup();
        rows
    };
    assert_eq!(visible(run(BIN, &args)), visible(run(&gnu, &args)));
}
