//! Input record boundaries and the sequence numbers persisted in job logs.
#![cfg(unix)]

#[path = "common/bounded.rs"]
mod bounded;

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::tempdir;
use tokio::io::AsyncWriteExt;

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const CSV: &[u8] = b"one,two\n\nthree,four\n";

fn command(program: &Path, dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    let csv = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/Text-CSV-2.06/lib");
    if program != Path::new(BIN) && csv.is_dir() {
        command.env("PERL5LIB", csv);
    }
    command
        .args(["--plain", "-j1"])
        .args(args)
        .env_remove("PARALLEL")
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .env("LC_ALL", "C")
        .current_dir(dir);
    command
}

fn invoke(program: &Path, dir: &Path, args: &[&str], data: &[u8]) -> Output {
    bounded::run(command(program, dir, args), data)
}

fn gnu() -> PathBuf {
    let path: PathBuf = std::env::var_os("GNU_PARALLEL")
        .unwrap_or_else(|| "parallel".into())
        .into();
    let dir = tempdir().unwrap();
    let version = invoke(&path, dir.path(), &["--version"], b"");
    assert!(version.stdout.starts_with(b"GNU parallel 20261222"));
    path
}

fn resume(writer: &Path, reader: &Path) {
    let dir = tempdir().unwrap();
    // Only the blank row fails. The third job must not be replayed when
    // appending a new, fourth row, regardless of which runner wrote the TSV.
    let first = invoke(
        writer,
        dir.path(),
        &["--csv", "--joblog", "jobs.tsv", "test -n {1}"],
        CSV,
    );
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let next = invoke(
        reader,
        dir.path(),
        &[
            "--csv",
            "--joblog",
            "jobs.tsv",
            "--resume-failed",
            "echo",
            "{#}:{1}:{2}",
        ],
        &[CSV, b"five,six\n"].concat(),
    );
    assert!(next.status.success(), "{next:?}");
    assert_eq!(next.stdout, b"2::\n4:five:six\n");

    // With the second row already successful, dropping it would turn the
    // third row into a false success. Only the third record should run.
    let first = invoke(
        writer,
        dir.path(),
        &["--csv", "--joblog", "last.tsv", "test x{1} != xthree"],
        CSV,
    );
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let next = invoke(
        reader,
        dir.path(),
        &[
            "--csv",
            "--joblog",
            "last.tsv",
            "--resume-failed",
            "echo",
            "{#}:{1}:{2}",
        ],
        CSV,
    );
    assert!(next.status.success(), "{next:?}");
    assert_eq!(next.stdout, b"3:three:four\n");
}

#[test]
fn csv_blank_row_keeps_its_sequence_on_resume() {
    resume(Path::new(BIN), Path::new(BIN));
}

#[test]
fn malformed_csv_stops_before_running_an_invalid_row() {
    let dir = tempdir().unwrap();
    for bad in [
        &b"\"quoted\"suffix,b\n"[..],
        b"a,un\"closed\nnext,record\n",
        b"a,\"unfinished\n",
        b"a,\"unterminated",
    ] {
        let out = invoke(
            Path::new(BIN),
            dir.path(),
            &["--csv", "echo", "{#}:{1}:{2}"],
            &[b"first,ok\n", bad].concat(),
        );
        assert_eq!(out.status.code(), Some(255), "{out:?}");
        assert_eq!(out.stdout, b"1:first:ok\n");
        assert!(String::from_utf8_lossy(&out.stderr).contains("CSV"));
    }
}

#[test]
fn link_rejects_a_missing_source_before_running_any_job() {
    let dir = tempdir().unwrap();
    for args in [
        ["--link", "echo", ":::", "a", ":::"],
        ["--link", "echo", ":::", ":::", "a"],
    ] {
        let out = invoke(Path::new(BIN), dir.path(), &args, b"");
        assert_eq!(out.status.code(), Some(255), "{out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("empty input"));
    }
}

#[test]
fn linked_milestones_do_not_discard_data_when_a_shorter_list_cycles() {
    // GNU 20261222 recycles an implicit end marker with A,B, silently
    // dropping the third and sixth pair. Only explicit markers are barriers here.
    let dir = tempdir().unwrap();
    let out = invoke(
        Path::new(BIN),
        dir.path(),
        &[
            "--link",
            "--milestone",
            "===",
            "echo",
            "{1}:{2}",
            ":::",
            "A",
            "B",
            ":::",
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
        ],
        b"",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"A:1\nB:2\nA:3\nB:4\nA:5\nB:6\n");
}

#[test]
fn invalid_input_syntax_is_rejected_before_opening_outputs() {
    let dir = tempdir().unwrap();
    let table = dir.path().join("results.tsv");
    std::fs::write(&table, b"saved\n").unwrap();
    for opts in [
        &["--csv", "-Cxyz"][..],
        &["--csv", "-d", "::"],
        &["--pipe", "--regexp", "--recend", "["],
        &["--pipe-part", "--header", "[", "-a", "data"],
        &["--pipe-part", "-N1", "-a", "data"],
        &["--pipe-part"],
        &["--pipe-part", "--tee"],
        &["--pipe", "-a", "-", "-a", "data"],
    ] {
        for prefix in [&["--check"][..], &[]] {
            let args = [prefix, opts, &["--results", "results.tsv", "cat"]].concat();
            let out = invoke(Path::new(BIN), dir.path(), &args, b"");
            assert_eq!(out.status.code(), Some(255), "{args:?}: {out:?}");
            assert_eq!(std::fs::read(&table).unwrap(), b"saved\n", "{args:?}");
        }
    }
    // Syntax checking does not require the input file to exist.
    let valid = invoke(
        Path::new(BIN),
        dir.path(),
        &["--check", "--pipe-part", "-a", "data", "cat"],
        b"",
    );
    assert!(valid.status.success(), "{valid:?}");
}

fn with_tmpdir(program: &Path, args: &[&str], data: &[u8]) -> Output {
    let dir = tempdir().unwrap();
    let args = [&["--tmpdir", dir.path().to_str().unwrap()][..], args].concat();
    let mut cmd = command(program, dir.path(), &args);
    cmd.env("TMPDIR", dir.path().join("absent"));
    bounded::run(cmd, data)
}

fn paused_input(program: &Path) -> Output {
    let dir = tempdir().unwrap();
    let cmd = command(
        program,
        dir.path(),
        &["--pipe", "--bt", "1", "--block", "-1", "cat"],
    );
    bounded::with_input(cmd, bounded::LIMIT, async |mut input| {
        input.write_all(b"start\n").await?;
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        let _ = input.write_all(b"end\n").await;
        Ok(())
    })
}

#[test]
fn negative_block_waits_for_the_complete_input() {
    let out = paused_input(Path::new(BIN));
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"start\nend\n");
}

#[test]
fn input_spills_respect_tmpdir() {
    let out = with_tmpdir(
        Path::new(BIN),
        &["--pipe", "--block", "-1", "cat"],
        b"one\ntwo\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"one\ntwo\n");
    let mut row = vec![b'x'; (8 << 20) + 1];
    row[..2].copy_from_slice(b"1,");
    row.push(b'\n');
    for opts in [&[][..], &["--group-by", "1", "-C,"], &["--bin", "1"]] {
        let args = [&["--pipe"][..], opts, &["wc -c"]].concat();
        let out = with_tmpdir(Path::new(BIN), &args, &row);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            row.len().to_string()
        );
    }
    let rows = [vec![b'x'; 32 << 10], vec![b'\n']].concat().repeat(34);
    for args in [
        &["--dry-run", "--shuf", "echo", "{#}"][..],
        &["--dry-run", "--plus", "echo", "{#}/{##}"],
        &["--dry-run", "--link", "-a", "-", "echo", "{#}", ":::", "x"],
    ] {
        let out = with_tmpdir(Path::new(BIN), args, &rows);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(out.stdout.iter().filter(|&&c| c == b'\n').count(), 34);
    }
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_negative_block_spooling() {
    let reference = gnu();
    let args = ["--pipe", "--block", "-1", "cat"];
    let data = b"one\ntwo\n";
    assert_eq!(
        with_tmpdir(Path::new(BIN), &args, data),
        with_tmpdir(&reference, &args, data)
    );
    let actual = paused_input(Path::new(BIN));
    let expected = paused_input(&reference);
    // GNU 20261222 can hit its internal read error if the alarm fires
    // while it is still measuring the input. Never lose the delayed suffix.
    if expected.status.code() == Some(255)
        && expected.stdout.is_empty()
        && expected
            .stderr
            .split(|&b| b == b'\n')
            .any(|line| line == b"* The bugid: Read block from pipe failed")
    {
        eprintln!("GNU 20261222 hit the known negative-block read error");
        assert!(
            actual.status.success() && actual.stderr.is_empty(),
            "{actual:?}"
        );
        assert_eq!(actual.stdout, b"start\nend\n");
    } else {
        assert_eq!(actual, expected);
    }
}

fn tee_arguments(reference: Option<&Path>) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("data"), b"key\nvalue\n").unwrap();
    let cases: &[(&[&str], &[u8], &[u8])] = &[
        (
            &[
                "-kj2",
                "--pipe",
                "--tee",
                "--header",
                ":",
                "echo {}; cat",
                ":::",
                "A",
                "B",
            ],
            b"key\nvalue\n",
            b"A\nkey\nvalue\nB\nkey\nvalue\n",
        ),
        (
            &["-kj2", "--pipe-part", "--tee", "-a", "data", "echo {}; cat"],
            b"A\nB\n",
            b"A\nkey\nvalue\nB\nkey\nvalue\n",
        ),
        (
            &[
                "-kj2",
                "--pipe-part",
                "--tee",
                "-a",
                "data",
                "--header",
                ":",
                "echo {}; cat",
                ":::",
                "A",
                "B",
            ],
            b"",
            b"B\nkey\nvalue\n",
        ),
    ];
    for &(args, data, expected) in cases {
        let actual = invoke(Path::new(BIN), dir.path(), args, data);
        assert!(actual.status.success(), "{args:?}: {actual:?}");
        assert_eq!(actual.stdout, expected, "{args:?}");
        if let Some(program) = reference {
            assert_eq!(actual, invoke(program, dir.path(), args, data), "{args:?}");
        }
    }
}

#[test]
fn tee_separates_payload_from_argument_sources() {
    tee_arguments(None);
    // GNU can hang with too few slots to start both jobs at once. Our
    // replay path must preserve the same arguments as live broadcast.
    let dir = tempdir().unwrap();
    let out = invoke(
        Path::new(BIN),
        dir.path(),
        &[
            "--pipe",
            "--tee",
            "--header",
            ":",
            "echo {}; cat",
            ":::",
            "A",
            "B",
        ],
        b"key\nvalue\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"A\nkey\nvalue\nB\nkey\nvalue\n");
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_tee_argument_sources() {
    tee_arguments(Some(&gnu()));
}

#[test]
#[ignore = "requires GNU Parallel 20261222 and Text::CSV"]
fn gnu_csv_joblog_interop() {
    let reference = gnu();
    resume(&reference, Path::new(BIN));
    resume(Path::new(BIN), &reference);
}

#[test]
#[ignore = "requires GNU Parallel 20261222 and Text::CSV"]
fn gnu_input_records() {
    let reference = gnu();
    let dir = tempdir().unwrap();
    let cases: &[(&[&str], &[u8])] = &[
        (&["--csv", "echo", "{#}:{1}:{2}"], CSV),
        (&["--csv", "echo", "{#}:{1}:{2}"], b"\n\n,\n\n\n"),
        (
            &["--csv", "-r", "echo", "{#}:{1}:{2}"],
            b"\n\"\"\n,\n  \n\" \"\n",
        ),
        (
            &["--csv", "-E", "END", "echo", "{#}:{1}"],
            b"\n\"END\"\nEND\nx\n",
        ),
        (
            &["--csv", "--header", ":", "echo", "{#}:{a}:{b}"],
            b"a,b\n\n\"x\n\ny\",z\n\nend,q",
        ),
        (&["--csv", "-0", "echo", "{#}:{1}:{2}"], b"a,b\0\0c,d\0"),
        (&["--csv", "-n2", "echo", "{#}:{1}:{2}:{3}"], CSV),
        (
            &["--csv", "-r", "--skip-first-line", "echo", "{#}:{1}"],
            b"\na,b\nx,y\n",
        ),
        (
            &["--csv", "-r", "--header", ":", "echo", "{#}:{1}"],
            b"\na,b\nx,y\n",
        ),
        (
            &["--csv", "--header", ":", "echo", r#"{#}:{a}:{"a"}:{"b"}"#],
            b"\"a\",\"b\"\nx,y\n",
        ),
        (&["--csv", "-E", "", "echo", "{#}:{1}"], CSV),
        (
            &["--csv", "--colsep", "[", "echo", "{#}:{1}:{2}"],
            b"a[b\n\nc[d\n",
        ),
        (
            &[
                "--csv",
                "--link",
                "echo",
                "{#}:{1}:{2}:{3}",
                ":::",
                "a,b",
                "",
                "x,y",
                ":::",
                "A",
                "B",
            ],
            b"",
        ),
        (
            &["--colsep", "(,)", "echo", "{1}:{2}:{3}"],
            b"a,b\n,c\n d , e \n",
        ),
        (
            &["--colsep", "(,)|(;)", "echo", "{1}:{2}:{3}:{4}:{5}:{6}:{7}"],
            b"a,b;c\n,;b\n",
        ),
        (&["--colsep", "()", "echo", "{1}:{2}:{3}"], b"ab\n"),
        (
            &["--colsep", r"\d+", "echo", "{1}:{2}"],
            "Ａ２Ｂ\nＡ2Ｂ\n".as_bytes(),
        ),
        (&["--colsep", r"\W", "echo", "{1}:{2}"], b"A\xffB\n"),
        (
            &["--csv", "--colsep", ";", "echo", "{#}:{1}:{2}"],
            b"x;\"a\n\"\"b\"\"\nc\"\n\"\"\"\";end",
        ),
        (
            &["--colsep", "(?<=a),", "echo", "{1}:{2}"],
            b"a,b,c\nz,a,b\n",
        ),
        (
            &["--colsep", "(?=,)", "echo", "{1}:{2}:{3}"],
            b"a,b,c\n,b\n",
        ),
        (&["--colsep", "(,)(?=b)", "echo", "{1}:{2}:{3}"], b"a,b,c\n"),
        (
            &["--colsep", r"([,;])\1", "echo", "{1}:{2}:{3}"],
            b"a,,b\nc;;d\n",
        ),
        (
            &["--colsep", "(,)", "--header", ":", "echo", "{a}:{2}:{b}"],
            b"a,b\nx,y\n",
        ),
        (&["--link", "echo", ":::", ":::"], b""),
        (
            &[
                "--link",
                "echo",
                "{#}:{1}:{2}:{3}",
                ":::",
                "a",
                "b",
                ":::+",
                "x",
                ":::",
                "1",
                "2",
                "3",
                "4",
                "5",
            ],
            b"",
        ),
        (
            &[
                "--link", "-n2", "echo", "{#}:{}", ":::", "a", "b", ":::", "x", "y", "z",
            ],
            b"",
        ),
        (&["echo", ":::", ":::"], b""),
        (&["echo", "{1}:{2}", ":::", "a", ":::+"], b""),
    ];
    eprintln!("Comparing {} input cases", cases.len());
    for &(args, data) in cases {
        let expected = invoke(&reference, dir.path(), args, data);
        assert!(expected.status.success(), "{args:?}: {expected:?}");
        assert_eq!(
            invoke(Path::new(BIN), dir.path(), args, data),
            expected,
            "{args:?}"
        );
    }
}
