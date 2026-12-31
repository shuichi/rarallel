//! GNU 20261222 pipe boundaries, read timers and fixed-worker routing.
#![cfg(unix)]
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");
const PRINT: &str = r"printf '{#}:'; tr '\n' .; echo";
const PAIR: &str = r"printf '{1}/{2}:'; tr '\n' .; echo";
const LONG: &[u8] = b"0123456789\nab\ncd\ne\nf\ng";
const DATA: &[u8] = b"1,x\n2,y\n";
const COUNTED: &[&str] = &["--pipe", "-j1", "--block", "4K", "-N1", "cat; echo END"];
const STRIPPED: &[&str] = &[
    "--pipe",
    "-j1",
    "--block",
    "2",
    "--remove-rec-sep",
    "echo {#}:{}; cat",
    ":::",
    "a",
    "b",
    "c",
];

fn reference() -> PathBuf {
    let path = PathBuf::from(env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into()));
    if path.components().count() > 1 {
        path.canonicalize().unwrap()
    } else {
        path
    }
}

fn command(program: &Path, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(dir)
        .env_remove("PARALLEL")
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env("PARALLEL_SHELL", "/bin/sh")
        .env("LC_ALL", "C")
        .args(["--plain", "--will-cite", "-kj2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let csv = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/Text-CSV-2.06/lib");
    if program != Path::new(BIN) && csv.is_dir() {
        command.env("PERL5LIB", csv);
    }
    // GNU starts another parallel process for --bin and --shard.
    if program.is_absolute() && program != Path::new(BIN) {
        let path = env::var_os("PATH").unwrap_or_default();
        let paths =
            std::iter::once(program.parent().unwrap().to_owned()).chain(env::split_paths(&path));
        command.env("PATH", env::join_paths(paths).unwrap());
    }
    command
}

fn run(program: &Path, args: &[&str], data: &[u8]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    if args.contains(&"--pipe-part") {
        fs::write(tmp.path().join("input"), data).unwrap();
    }
    let mut child = command(program, tmp.path()).args(args).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(data));
        let result = child.wait_with_output().unwrap();
        if result.status.success() {
            writer.join().unwrap().unwrap();
        }
        result
    })
}

fn success(output: Output) -> Vec<u8> {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    output.stdout
}

#[test]
fn named_file_groups_preserve_the_first_header_and_all_runs() {
    let data = b"v,key\r\n1,a\r\n2,a\r\n3,b\r\n4,a";
    let output = run(
        Path::new(BIN),
        &[
            "--pipe-part",
            "-a",
            "input",
            "-C",
            ",",
            "--group-by",
            "key",
            "-N1",
            "echo {#}; cat",
        ],
        data,
    );
    assert_eq!(
        success(output),
        b"1\nv,key\r\n1,a\r\n2,a\r\n2\n3,b\r\n3\n4,a"
    );
    let output = run(
        Path::new(BIN),
        &[
            "--pipe-part",
            "-a",
            "input",
            "-C",
            ",",
            "--group-by",
            "missing",
            "cat",
        ],
        data,
    );
    assert_eq!(output.status.code(), Some(255));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Column 'missing' not found"));
}

#[test]
fn counted_literal_batches_keep_a_leading_empty_record_with_the_next() {
    let output = run(Path::new(BIN), COUNTED, b"one\n\ntwo\n");
    assert_eq!(success(output), b"one\nEND\n\ntwo\nEND\n");
}

#[test]
fn stripped_empty_blocks_consume_numbers_and_arguments_without_running() {
    assert_eq!(
        success(run(Path::new(BIN), STRIPPED, b"a\n\nb\n")),
        b"1:a\na3:c\nb"
    );
    assert_eq!(success(run(Path::new(BIN), STRIPPED, b"\n\n")), b"");
}

#[test]
fn fixed_blocks_keep_their_alignment_after_an_oversized_record() {
    let args = ["--pipe", "--bt", "1", "--block", "5", PRINT];
    let output = run(Path::new(BIN), &args, LONG);
    assert_eq!(success(output), b"1:0123456789.ab.\n2:cd.e.\n3:f.g\n");
}

#[test]
fn timed_tee_and_bin_preserve_binary_data_larger_than_memory_spools() {
    let mut data = vec![b'1', b','];
    data.resize((8 << 20) + 33, 0xff);
    data.extend_from_slice(b"\0\n2,y\n");
    let tee = ["--pipe", "--tee", "--bt", "1", "cat", ":::", "x", "y"];
    let bytes = success(run(Path::new(BIN), &tee, &data));
    assert_eq!(bytes.len(), 2 * data.len());
    assert!(bytes.chunks(data.len()).all(|chunk| chunk == data));
    let bin = ["--pipe", "--bin", "1", "--blocktimeout", "1", "cat"];
    assert!(success(run(Path::new(BIN), &bin, &data)) == data);
}

#[test]
fn late_keys_in_spilled_rows_preserve_the_entire_record() {
    let mut data = vec![b'x'; (8 << 20) + 43];
    data.extend_from_slice(b"\t2\r\nshort\t2\n");
    let group_size = data.len();
    data.extend_from_slice(b"end\t1");
    let count = "wc -c | tr -d ' '";
    let group = ["--pipe", "--group-by", "2", "-N1", count];
    let grouped = success(run(Path::new(BIN), &group, &data));
    assert_eq!(grouped, format!("{group_size}\n5\n").as_bytes());
    let bin = ["--pipe", "--bin", "2", "--colsep", r"\t", "cat"];
    let routed = success(run(Path::new(BIN), &bin, &data));
    data.rotate_left(group_size);
    assert!(routed == data);
}

#[test]
fn spilled_csv_can_use_a_complete_key_before_an_oversized_field() {
    let mut data = b"\"x,y\",\"".to_vec();
    data.resize((8 << 20) + 17, b'a');
    data.extend_from_slice(b"\nmore\"\r\n\"x,y\",last\r\n");
    let group_size = data.len();
    data.extend_from_slice(b"z,end");
    let count = "wc -c | tr -d ' '";
    let group = ["--pipe", "--csv", "--group-by", "1", "-N1", count];
    assert_eq!(
        success(run(Path::new(BIN), &group, &data)),
        format!("{group_size}\n5\n").as_bytes()
    );
    let partial = ["--pipe", "--csv", "--group-by", "2", "-N1", count];
    let out = run(Path::new(BIN), &partial, &data);
    assert_eq!(out.status.code(), Some(255));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("CSV grouping key"));
}

fn live_tee(program: &Path) -> Vec<u8> {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = command(program, tmp.path())
        .args([
            "--pipe",
            "--tee",
            "--bt",
            "1",
            r#"read line && echo "$line" > ready-{1}; printf '{1}/{2}:'; cat"#,
            ":::",
            "a",
            "b",
            ":::+",
            "x",
            "y",
        ])
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"first\n").unwrap();
    let started = Instant::now();
    let ready = || {
        ["ready-a", "ready-b"]
            .iter()
            .all(|name| fs::read(tmp.path().join(name)).is_ok_and(|bytes| bytes == b"first\n"))
    };
    while !ready()
        && started.elapsed() < Duration::from_secs(8)
        && child.try_wait().unwrap().is_none()
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    let streamed = ready();
    let _ = input.write_all(b"second\n");
    drop(input);
    let output = success(child.wait_with_output().unwrap());
    assert!(streamed, "{} waited for EOF", program.display());
    output
}

#[test]
fn tee_linked_sources_start_reading_before_eof() {
    assert_eq!(live_tee(Path::new(BIN)), b"a/x:second\nb/y:second\n");
}

fn sharded(program: &Path) {
    let args = ["--pipe", "--shard", "key", "--bt", "1", "-C,", PRINT];
    let data = b"key,v\nx,1\ny,2\nx,3\nz,4\ny,5\n";
    let output = String::from_utf8(success(run(program, &args, data))).unwrap();
    let mut rows = Vec::new();
    let mut slots = std::collections::BTreeMap::new();
    assert_eq!(output.lines().count(), 2);
    for line in output.lines() {
        let (worker, records) = line.split_once(':').unwrap();
        for record in records.split_terminator('.') {
            let key = record.split_once(',').unwrap().0;
            assert_eq!(*slots.entry(key).or_insert(worker), worker);
            rows.push(record);
        }
    }
    rows.sort_unstable();
    assert_eq!(rows, ["x,1", "x,3", "y,2", "y,5", "z,4"]);
}

#[test]
fn timed_shard_keeps_keys_together_and_consumes_the_header_once() {
    sharded(Path::new(BIN));
}

#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_pipe_combinations() {
    let gnu = reference();
    let cases: &[(&[&str], &[u8])] = &[
        (
            &[
                "--pipe-part",
                "-a",
                "input",
                "--group-by",
                "key",
                "-C",
                ",",
                "-n2",
                PRINT,
            ],
            b"key,v\na,1\na,2\nb,3\nb,4\nc,5\nd,6\n",
        ),
        (
            &[
                "--pipe-part",
                "-a",
                "input",
                "--group-by",
                "key",
                "-C",
                ",",
                "--header",
                ":",
                "-n2",
                PRINT,
            ],
            b"key,v\na,1\na,2\nb,3\nb,4\nc,5\nd,6\n",
        ),
        (
            &[
                "--pipe-part",
                "-a",
                "input",
                "--group-by",
                "key",
                "-C",
                ",",
                "--block",
                "1K",
                PRINT,
            ],
            b"v,key,more\n1,a,x\n2,a,y\n3,b,z\n",
        ),
        (&["--pipe", "--csv", "-N1", PRINT], b"a,b\nc,d\n"),
        (&["--pipe", "--csv", "-n2", PRINT], b"a,b\nc,d\ne,f\n"),
        (
            &["--pipe", "--csv", "-N1", "-L2", PRINT],
            b"a,b\nc,d\ne,f\n",
        ),
        (&["--pipe", "--csv", "-L2", PRINT], b"a,b\nc,d\ne,f\n"),
        (
            &["--pipe", "--csv", "-L2", "--block", "16M", PRINT],
            b"1,\"a\nb\"\n2,b\n",
        ),
        (
            &["--pipe", "--csv", "-L2", "-r", PRINT],
            b"1,\"a\nb\"\n2,b\n",
        ),
        (
            &["--pipe", "--csv", "-L2", "--rrs", PRINT],
            b"1,\"a\nb\"\n2,b\n",
        ),
        (
            &["--pipe", "--csv", "--block", "5", "-N1", PRINT],
            b"a,\"b\nc\"\nd,e\nf,g\n",
        ),
        (
            &["--pipe", "--csv", "--block", "8", "-N1", PRINT],
            b"a,b\nc,d\ne,f",
        ),
        (STRIPPED, b"a\n\nb\n"),
        (STRIPPED, b"\nx\n"),
        (STRIPPED, b"\n\nx\n"),
        (
            &[
                "--pipe",
                "-j1",
                "-N1",
                "--regexp",
                "--recend",
                r"\n",
                "--remove-rec-sep",
                PRINT,
            ],
            b"\na\nb\n",
        ),
        (COUNTED, b"one\n\ntwo\n"),
        (COUNTED, b"\n\n\nx\n\n"),
        (&["--pipe", "-N2", PRINT], b"a\n\nb\n\nc\n"),
        (
            &["--pipe", "-N2", "--remove-rec-sep", PRINT],
            b"\na\nb\nc\n",
        ),
        (&["--pipe", "-N1", "--recend", ";", PRINT], b"one;;two;"),
        (&["--pipe", "-N1", "--regexp", PRINT], b"one\n\ntwo\n"),
        (
            &["--pipe", "-N2", "--regexp", "--recend", "", PRINT],
            b"ab\n\xff\0CD",
        ),
        (
            &["--pipe", "-N1", "--regexp", "--recend", r"\s*", PRINT],
            b"a b\nc d\n",
        ),
        (
            &[
                "--pipe",
                "-N2",
                "--regexp",
                "--recend",
                "x*",
                "--remove-rec-sep",
                PRINT,
            ],
            b"a xx\nbc xx\n",
        ),
        (
            &["--pipe", "-N2", "--regexp", "--recstart", "^>", PRINT],
            b"text\n>A\n>B\n>C\n",
        ),
        (
            &[
                "--pipe",
                "-N2",
                "--regexp",
                "--recstart",
                "^>",
                "--remove-rec-sep",
                PRINT,
            ],
            b"text\n>A\n>B\n>C\n",
        ),
        (
            &["--pipe", "-N1", "--group-by", "2", "-C(,)", PRINT],
            b"a,1\nb,2\nc,1\n",
        ),
        (
            &["--pipe", "-N1", "--group-by", "key", "-C(,)", PRINT],
            b"name,key,x\na,1,1\nb,1,2\nc,2,2\n",
        ),
        (
            &["--pipe", "-N1", "--group-by", "2", "-C(?<=A),", PRINT],
            b"A,1\nB,2\nC,1\n",
        ),
        (
            &["--pipe", "--bin", "3", "-C(,)", PRINT],
            b"A,2,1\nB,1,2\nC,2,1\n",
        ),
        (
            &["--pipe", "--bin", "key", "-C(,)", PRINT],
            b"name,key,x\nA,2,1\nB,1,2\nC,2,1\n",
        ),
        (
            &["--pipe", "--bin", "1", PRINT],
            b"1e1\n1.5e1\n-1.1e1\n-1abc\n2.5\n1e-2\n03\n\n",
        ),
        (&["--block-timeout", "1", "echo", ":::", "ok"], b""),
        (&["--pipe", "--bt", "0.5", "--tee", "cat", ":::", "a"], b""),
        (
            &["--pipe", "--blocktimeout", "1", "--block", "-1", PRINT],
            DATA,
        ),
        (&["--pipe", "--bt", "1", "--block", "5", PRINT], LONG),
        (&["--pipe", "--bt", "1", "--block", "5", "-L2", PRINT], LONG),
        (
            &[
                "--pipe", "--bt", "1", "--block", "4", "--recend", "::", PRINT,
            ],
            b"0123456789::ab::cd::e::f::g",
        ),
        (
            &[
                "--pipe-part",
                "--bt",
                "1",
                "-a",
                "input",
                "--block",
                "3",
                PRINT,
            ],
            DATA,
        ),
        (
            &[
                "--pipe-part",
                "--tee",
                "--bt",
                "1",
                "-a",
                "input",
                PRINT,
                ":::",
                "a",
                "b",
            ],
            DATA,
        ),
        (
            &[
                "--pipe",
                "--tee",
                "--block-timeout",
                "1",
                PRINT,
                ":::",
                "a",
                "b",
            ],
            DATA,
        ),
        (
            &[
                "--pipe", "--tee", "--bt", "1", "-j4", PAIR, ":::", "a", "b", ":::", "c", "d",
            ],
            DATA,
        ),
        (
            &[
                "--pipe", "--tee", "--bt", "1", "--link", PAIR, ":::", "a", "b", ":::", "x",
            ],
            DATA,
        ),
        (
            &["--pipe", "--bin", "1", "--block-timeout", "1", PRINT],
            b"1,a\n2,b\n3,c",
        ),
        (
            &["--pipe", "--bin", "key", "--bt", "1", "-C,", PRINT],
            b"key,v\n1,a\n2,b\n",
        ),
        (
            &["--pipe", "--bin", "1", "--bt", "1", "-r", PRINT],
            b"1,a\n\n2,b\n",
        ),
        (
            &[
                "--pipe",
                "--bin",
                "1",
                "--bt",
                "1",
                "--recend",
                ";",
                "--remove-rec-sep",
                PRINT,
            ],
            b"1,a;2,b\n2,x;3,y\n",
        ),
    ];
    eprintln!(
        "Comparing {} pipe combinations, live tee and shard routing",
        cases.len()
    );
    for &(args, input) in cases {
        assert_eq!(
            run(Path::new(BIN), args, input),
            run(&gnu, args, input),
            "{args:?}"
        );
    }
    assert_eq!(live_tee(Path::new(BIN)), live_tee(&gnu));
    sharded(&gnu);
    sharded(Path::new(BIN));
}
