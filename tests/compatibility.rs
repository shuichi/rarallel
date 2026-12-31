//! Explicit reference suite: GNU_PARALLEL=/path/to/parallel cargo test --test compatibility -- --ignored
#![cfg(unix)]
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn invoke(program: &Path, args: &[&str], data: &[u8], dir: &Path) -> Output {
    let mut invocation = Command::new(program);
    let csv = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/Text-CSV-2.06/lib");
    if program != Path::new(BIN) && csv.is_dir() {
        invocation.env("PERL5LIB", csv);
    }
    if program != Path::new(BIN) && program.is_absolute() {
        // --fast invokes another parallel by name. Pin the inner process too.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = program.parent().into_iter().map(Path::to_path_buf);
        invocation.env(
            "PATH",
            std::env::join_paths(dirs.chain(std::env::split_paths(&path))).unwrap(),
        );
    }
    let mut child = invocation
        .args(["--plain", "--will-cite"])
        .args(args)
        .current_dir(dir)
        .env_remove("PARALLEL")
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{}: {e}", program.display()));
    child.stdin.take().unwrap().write_all(data).unwrap();
    child.wait_with_output().unwrap()
}

fn reference() -> std::path::PathBuf {
    std::env::var_os("GNU_PARALLEL")
        .unwrap_or_else(|| "parallel".into())
        .into()
}
const BIN: &str = env!("CARGO_BIN_EXE_rarallel");

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_local() {
    let gnu = reference();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let version = invoke(&gnu, &["--version"], b"", dir);
    assert!(version.stdout.starts_with(b"GNU parallel 20261222"));
    std::fs::write(dir.join("source.txt"), b"1\n2\n").unwrap();
    std::fs::write(dir.join("table.txt"), b"line {} id {#} file {/}\n").unwrap();
    std::fs::write(dir.join("second.txt"), b"A\nB\nC\n").unwrap();
    let cases: &[(&[&str], &[u8])] = &[
        (&["--dry", "echo", "{}", ":::", "a b"], b""),
        (
            &["--KEEP", "--colse=,", "echo", "{2}", ":::", "x,y", "a,b"],
            b"",
        ),
        (
            &[
                "--match",
                r"(?<=:)([a-z]+)(?=\.)",
                "echo",
                "{1.1}",
                ":::",
                "file:abc.ext",
            ],
            b"",
        ),
        (
            &["--match", r"^([a-z]+)-\1$", "echo", "{1.1}", ":::", "aa-aa"],
            b"",
        ),
        (&["--timeout", "1M", "echo", ":::", "ok"], b""),
        (&["--timeout", "2H1M2S", "echo", ":::", "ok"], b""),
        (&["--timeout", ".5", "echo", ":::", "ok"], b""),
        (&["--timeout", "20ms", "echo", ":::", "ok"], b""),
        (&["--timeout", "bad", "echo", ":::", "ok"], b""),
        (&["--cat", "--fifo", "cat"], b""),
        (&["--pipe", "--round-robin", "--retries", "2", "cat"], b""),
        (&["--pipe", "--tee", "--retries", "1", "cat"], b""),
        (&["--pipe", "--bar", "cat"], b""),
        (&["--pipe", "--eta", "cat"], b""),
        (&["--pipe", "--shuf", "cat"], b""),
        (&["-j1", "--fast", "--tag", "echo", ":::", "a", "b"], b""),
        (
            &[
                "-j1",
                "--fast",
                "--tagstring",
                "t{#}",
                "echo {}; false",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--fast",
                "--tag",
                "--halt",
                "never",
                "echo {}; false",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--fast",
                "--joblog",
                "fast.tsv",
                "echo {}; false",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--halt",
                "soon,fail=1",
                "echo {} >&2; exit 7",
                ":::",
                "first",
                "second",
            ],
            b"",
        ),
        (&["--tagstring", r"ID\t{#}\nX", "echo", ":::", "hello"], b""),
        (&["--ctag-string", r"{#}\t", "echo", ":::", "hello"], b""),
        (&["--tagstring", "X-{#}", "--tag", "echo", ":::", "ok"], b""),
        (&["-I", "XX", "--tag", "echo", "XX", ":::", "hi"], b""),
        (
            &["--jobs", "2auto", "-k", "echo", ":::", "a", "b", "c"],
            b"",
        ),
        (
            &[
                "--retries",
                "{1}",
                "-kj1",
                "echo {}; false",
                ":::",
                "1",
                "2",
            ],
            b"",
        ),
        (
            &[
                "-k",
                r#"test -n "$PARALLEL_TMP" && test ! -e "$PARALLEL_TMP" && echo {} > "$PARALLEL_TMP" && cat "$PARALLEL_TMP""#,
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &["-k", "--cat", r#"test "$PARALLEL_TMP" = {} && cat {}"#],
            b"cat data\n",
        ),
        (&["--gnu", "echo", ":::", "a"], b""),
        (&["--min-version", "0"], b""),
        (&["--min-version", "20261222"], b""),
        (&["--minversion", "20991231"], b""),
        (&["--max-line-length-allowed"], b""),
        (&["--show-limits", "echo", ":::", "ok"], b""),
        (&["--group", "--ungroup", "echo", ":::", "no"], b""),
        (&["--line-buffer", "--group"], b""),
        (&["--line-buffer", "--ungroup"], b""),
        (
            &["-s", "32K", "-n2", "-k", "echo", ":::", "a", "b", "c"],
            b"",
        ),
        (&["--unsafe", "echo", ":::", "local"], b""),
        (&["--env", "_", "echo", ":::", "local"], b""),
        (
            &[
                "--linkinputsource",
                "0",
                "--linkinputsource",
                "1",
                "-k",
                "echo",
                ":::",
                "a",
                "b",
                ":::",
                "x",
                "y",
                "z",
            ],
            b"",
        ),
        (
            &[
                "--xapplyinputsource",
                "0",
                "--xapplyinputsource",
                "1",
                "-k",
                "echo",
                "::::",
                "source.txt",
                "second.txt",
            ],
            b"",
        ),
        (
            &["-k", "-a", "source.txt", "-a", "+second.txt", "echo"],
            b"",
        ),
        (&["-k", "echo", "::::", "source.txt", "+second.txt"], b""),
        (
            &[
                "--filter", "{} > 2", "-k", "echo", "{#}", "{}", ":::", "1", "2", "3", "4",
            ],
            b"",
        ),
        (
            &[
                "--filter",
                "{} % 2 == 0",
                "--filter",
                "{} < 4",
                "-k",
                "echo",
                "{#}",
                "{}",
                ":::",
                "1",
                "2",
                "3",
                "4",
            ],
            b"",
        ),
        (
            &[
                "--filter",
                "'{1}' eq 'ok'",
                "-k",
                "echo",
                "{1}",
                "{2}",
                ":::",
                "ok",
                "bad",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &[
                "--filter",
                "'{}' =~ /^ok/i",
                "-k",
                "echo",
                ":::",
                "OK",
                "ok1",
                "bad",
            ],
            b"",
        ),
        (
            &[
                "--template",
                "table.txt=out-{#}",
                "-kj1",
                "cat",
                "out-{#}",
                ":::",
                "a b",
                "test/file",
            ],
            b"",
        ),
        (
            &[
                "--tmpl",
                "table.txt=data-{#}",
                "--cleanup",
                "-kj1",
                "cat",
                "data-{#}",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &["--template", "missing-source=file", "echo", ":::", "empty"],
            b"",
        ),
        (&["--limit", "true", "-kj1", "echo", ":::", "a", "b"], b""),
        (
            &["--limit", "test \"$SSHLOGIN\" = :", "echo", ":::", "x"],
            b"",
        ),
        (&["--memsuspend", "1", "-kj1", "echo", ":::", "done"], b""),
        (&["--timeout", "300%", "-j1", "echo", ":::", "normal"], b""),
        (
            &["--timeout", "200%", "-j1", "sleep {}", ":::", "0.15", "2"],
            b"",
        ),
        (&["--recordenv"], b""),
        (&["--env", "_", "echo", ":::", "recorded"], b""),
        (&["-j2", "-k", "echo", ":::", "foo", "bar", "foo"], b""),
        (
            &[
                "-k",
                "echo",
                "{#}",
                "{}",
                "{.}",
                "{/}",
                "{//}",
                "{/.}",
                ":::",
                "a/b.tar.gz",
                "abc",
                "./xy z",
            ],
            b"",
        ),
        (
            &[
                "-k", "echo", "{1}-{2}", ":::", "a", "b", ":::", "1", "2", "3",
            ],
            b"",
        ),
        (
            &[
                "-k", "--link", "echo", "{1}:{2}", ":::", "a", "b", ":::", "1", "2", "3",
            ],
            b"",
        ),
        (
            &[
                "-k", "echo", "{1}:{2}", ":::", "a", "b", ":::+", "1", "2", "3",
            ],
            b"",
        ),
        (
            &[
                "-k",
                "echo",
                "{1}:{2}",
                ":::",
                "a",
                "b",
                "::::",
                "source.txt",
            ],
            b"",
        ),
        (&["-k", "-a", "source.txt", "echo"], b""),
        (
            &["-k", "-0", "printf '<%s>\\n' {}"],
            b"\xff\0with space\0x'y\0$HOME\0x;y\0",
        ),
        (&["-k", "-d,", "echo"], b"one,two,three"),
        (&["-k", "-r", "echo", "{}"], b"one\n\ntwo\n"),
        (&["-k", "--tag", "echo", ":::", "a", "b"], b""),
        (
            &[
                "-k",
                "--tagstring",
                "{#}",
                "printf 'a\\nb\\n'",
                ":::",
                "x",
                "y",
            ],
            b"",
        ),
        (
            &["-k", "--colsep", ",", "echo", "{2}", "{1}"],
            b"a,b\nc,d\n",
        ),
        (
            &["-k", "--header", ":", "echo", "{y}", "{x}"],
            b"x\ty\na\tb\n",
        ),
        (
            &["-k", "-N2", "echo", "{1}", "{2}", ":::", "a", "b", "c"],
            b"",
        ),
        (&["-k", "-n2", "echo", ":::", "one", "two", "three"], b""),
        (&["-k", "-IXX", "echo", "aXXb", ":::", "1", "2"], b""),
        (
            &[
                "-k", "--plus", "echo", "{seq-1}", "{..}", "{+.}", ":::", "a.b.c", "d.e.f",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "echo",
                "{#}",
                "{%}",
                "$PARALLEL_SEQ",
                "$PARALLEL_JOBSLOT",
                ":::",
                "x",
                "y",
            ],
            b"",
        ),
        (
            &[
                "-k",
                "--dry-run",
                "echo",
                "{}",
                ":::",
                "a b",
                "x'y",
                "foo",
                "$x",
            ],
            b"",
        ),
        (&["-k", "cat", ":::", "source.txt"], b""),
        (&["-k", "echo {} >&2; exit 2", ":::", "a", "b", "c"], b""),
        (
            &["-k", "--pipe", "--block", "10", "cat"],
            b"alpha\nbeta\ngamma\n",
        ),
        (&["-k"], b"echo hello\necho world\n"),
        (&["-k", "echo"], b""),
        (
            &[
                "-j1",
                "--halt",
                "soon,fail=50%",
                "test {} != 1",
                ":::",
                "1",
                "2",
                "3",
                "4",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--halt",
                "now,fail=25%",
                "exit {}",
                ":::",
                "7",
                "0",
                "1",
                "2",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--halt",
                "soon,success=1",
                "exit {}",
                ":::",
                "0",
                "2",
            ],
            b"",
        ),
        (
            &[
                "-j1",
                "--halt",
                "now,done=2",
                "echo {}",
                ":::",
                "one",
                "two",
                "three",
            ],
            b"",
        ),
        (
            &["-j1", "--retries", "2", "echo {}; false", ":::", "item"],
            b"",
        ),
        (&["-j1", "--timeout", "0.2", "sleep {}", ":::", "2"], b""),
        (
            &["-j2", "-k", "-X", "echo", "x{}", ":::", "a", "b", "c", "d"],
            b"",
        ),
        (
            &[
                "-j2", "-k", "--xargs", "echo", "x{}", ":::", "a", "b", "c", "d",
            ],
            b"",
        ),
        (
            &["-j2", "-k", "-m", "echo", "x{}", ":::", "a", "b", "c", "d"],
            b"",
        ),
        (&["-k", "-L2", "echo", "x{}"], b"1\n2\n3\n4\n"),
        (
            &[
                "-k",
                "--dry-run",
                "--quote",
                "echo",
                "hello {}",
                ":::",
                "a b",
                "x;y",
            ],
            b"",
        ),
        (
            &["-k", "--shell-quote", "echo", "{}", ":::", "a b", "a'b"],
            b"",
        ),
        (
            &[
                "-k",
                "--tag",
                "--line-buffer",
                "echo",
                "{}",
                ":::",
                "one",
                "two",
            ],
            b"",
        ),
        (
            &[
                "-k",
                "--plus",
                "echo",
                "{0#}/{##}",
                "{}",
                ":::",
                "a",
                "b",
                "c",
            ],
            b"",
        ),
        (
            &[
                "-k",
                "--match",
                r"(\w+)=(\w+)",
                "echo",
                "{1.2}",
                "{1.1}",
                ":::",
                "x=foo",
                "y=bar",
            ],
            b"",
        ),
        (
            &["-k", "--trim", "lr", "echo", "x{}y"],
            b"  a b \n  d e  \n",
        ),
        (&["-k", "--skip-first-line", "echo"], b"head\nval1\nval2\n"),
        (&["-k", "-E", "STOP", "echo"], b"a\nSTOP\nb\n"),
        (&["-k", "--csv", "echo", "{2}:{1}"], b"\"a,b\",c\nd,e\n"),
        (
            &["-k", "--csv", "--header", ":", "echo", "{b}:{a}"],
            b"a,b\n1,2\n3,4\n",
        ),
        (
            &[
                "-k",
                "--pipepart",
                "--block",
                "2",
                "-a",
                "source.txt",
                "cat",
            ],
            b"",
        ),
        (&["-k", "-j2", "--round-robin", "echo"], b"a\nb\nc\nd\n"),
        (
            &[
                "-k",
                "-j2",
                "--pipe",
                "--round-robin",
                "--block",
                "2",
                "cat",
            ],
            b"a\nb\nc\nd\n",
        ),
        (&["-k", "--pipe", "-N2", "cat"], b"1\n2\n3\n4\n"),
        (&["-k", "--fast", "echo", "{}", ":::", "a b", "c"], b""),
        (&["-k", "--fast", "false", ":::", "a", "b"], b""),
        (
            &["-k", "--fast", "--halt", "never", "false", ":::", "a", "b"],
            b"",
        ),
        (
            &["-k", "--arg-sep", "@@", "echo", "{}", "@@", "a", "b"],
            b"",
        ),
        (
            &[
                "-k",
                "--dry-run",
                "--seqreplace",
                "ZZ",
                "echo",
                "ZZ",
                "{}",
                ":::",
                "a",
                "b",
            ],
            b"",
        ),
        (
            &[
                "-k", "--plus", "echo", "{uniq}", ":::", "a", "b", ":::", "a", "b",
            ],
            b"",
        ),
        (
            &[
                "-k",
                "--plus",
                "echo",
                "{choose_k}",
                ":::",
                "a",
                "b",
                "c",
                ":::",
                "a",
                "b",
                "c",
            ],
            b"",
        ),
        (
            &[
                "-k", "--plus", "echo", "{#}", "{-1}", "{1/.}", ":::", "file.tar", ":::", "a", "b",
            ],
            b"",
        ),
        (&["-k", "--cat", "cat {}"], b"alpha\nbeta\n"),
        (&["-k", "--fifo", "cat {}"], b"alpha\nbeta\n"),
        (
            &[
                "-j2",
                "-k",
                "--pipe",
                "--tee",
                "echo {}; cat",
                ":::",
                "a",
                "b",
            ],
            b"one\ntwo\n",
        ),
        (
            &[
                "-k",
                "--pipe",
                "--group-by",
                "1",
                "-N1",
                "--colsep",
                ",",
                "echo {#}; cat",
            ],
            b"a,1\na,2\nb,3\n",
        ),
    ];
    eprintln!("Comparing {} reference cases", cases.len());
    let mut diffs = Vec::new();
    for (args, data) in cases {
        let a = invoke(&gnu, args, data, dir);
        let b = invoke(Path::new(BIN), args, data, dir);
        if a != b {
            diffs.push(format!("{args:?}\nGNU {a:?}\nours {b:?}"));
        }
    }
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn joblog_interop() {
    let gnu = reference();
    for (writer, reader) in [
        (gnu.as_path(), Path::new(BIN)),
        (Path::new(BIN), gnu.as_path()),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let a = invoke(
            writer,
            &[
                "-k",
                "--joblog",
                "jobs.tsv",
                "test {} = ok",
                ":::",
                "ok",
                "bad",
            ],
            b"",
            tmp.path(),
        );
        assert_eq!(a.status.code(), Some(1), "{a:?}");
        let b = invoke(
            reader,
            &[
                "-k",
                "--joblog",
                "jobs.tsv",
                "--resume-failed",
                "echo",
                ":::",
                "ok",
                "bad",
                "new",
            ],
            b"",
            tmp.path(),
        );
        assert!(b.status.success(), "{b:?}");
        assert_eq!(b.stdout, b"bad\nnew\n");
    }
}
