//! Template and result files are writes, including during --dry-run.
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

fn runner(binary: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("PARALLEL_HOME", dir)
        .env_remove("PARALLEL")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .args(["--plain", "-k", "-j1"]);
    #[cfg(unix)]
    cmd.env("PARALLEL_SHELL", "/bin/sh");
    cmd
}

fn run(dir: &Path, opts: &[&str], status: i32) -> Output {
    let out = runner(Path::new(BIN), dir)
        .args(opts)
        .args(["--exec", BIN, "--version", "{}"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(status), "{opts:?} {out:?}");
    out
}

#[test]
fn fixed_paths_are_checked_before_opening_logs_or_tables() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("template"), b"hello {}").unwrap();
    fs::write(root.join("data.tsv"), b"1\n").unwrap();
    fs::hard_link(root.join("data.tsv"), root.join("alias")).unwrap();

    for opts in [
        &["--template", "template=data.tsv", "--joblog", "+./data.tsv"][..],
        &["--template", "template=alias", "--results", "data.tsv"],
        &["--template", "data.tsv=new", "--results", "data.tsv"],
        &["--template", "data.tsv=new", "--joblog", "alias"],
        &["--template", "template=alias", "-a", "data.tsv"],
        &["--template", "template=alias", "-j", "data.tsv"],
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        &["--template", "template=alias", "--load", "data.tsv"],
        &["--joblog", "data.tsv", "-a", "alias"],
    ] {
        let out = run(root, opts, 255);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("output"),
            "{out:?}"
        );
        assert_eq!(fs::read(root.join("data.tsv")).unwrap(), b"1\n");
        assert!(!root.join("new").exists());
    }
}

#[test]
fn sqlite_sidecars_cannot_alias_inputs_or_other_logs() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let db = ["--joblog-sqlite", "jobs.db"];
    for name in ["jobs.db-wal", "jobs.db-shm", "jobs.db-journal"] {
        let path = root.join(name);
        // Reject even if neither the other log nor the database exists yet.
        let out = run(root, &[&db[..], &["--joblog", name]].concat(), 255);
        assert!(String::from_utf8_lossy(&out.stderr).contains("conflicting output"));
        assert!(!path.exists());
        fs::write(&path, b"keep\n").unwrap();
        let out = run(root, &[&db[..], &["-a", name]].concat(), 255);
        assert!(String::from_utf8_lossy(&out.stderr).contains("overwrite input"));
        assert_eq!(fs::read(&path).unwrap(), b"keep\n");
        assert!(!root.join("jobs.db").exists());
    }
}

#[cfg(unix)]
#[test]
fn sqlite_cannot_normalize_an_unchecked_path_onto_an_input() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("db-wal"), b"keep\n").unwrap();
    for db in ["db/", "db/.", "absent/../db", "./db"] {
        run(root, &["--joblog-sqlite", db, "-a", "db-wal"], 255);
        assert_eq!(fs::read(root.join("db-wal")).unwrap(), b"keep\n");
        assert!(!root.join("db").exists());
    }
    fs::write(root.join(":memory:-wal"), b"keep\n").unwrap();
    run(
        root,
        &["--joblog-sqlite", ":memory:/", "-a", ":memory:-wal"],
        255,
    );
    assert_eq!(fs::read(root.join(":memory:-wal")).unwrap(), b"keep\n");
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn new_log_cannot_alias_future_sqlite_sidecar_by_case() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    run(root, &["--joblog-sqlite", "db", "--joblog", "DB-WAL"], 255);
    assert!(!root.join("db").exists());
    assert!(!root.join("DB-WAL").exists());
}

#[cfg(unix)]
#[test]
fn dangling_output_links_cannot_become_aliases_of_sqlite_sidecars() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::os::unix::fs::symlink("db-wal", root.join("out.tsv")).unwrap();
    for dest in ["--joblog", "--joblog-jsonl", "--results"] {
        run(root, &["--joblog-sqlite", "db", dest, "out.tsv"], 255);
        assert!(!root.join("db").exists());
        assert!(!root.join("db-wal").exists());
        assert!(root.join("out.tsv").is_symlink());
    }
}

#[cfg(unix)]
#[test]
fn sqlite_sidecars_follow_the_validated_path() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let input = root.join("db-wal");
    fs::write(&input, b"keep\n").unwrap();
    std::os::unix::fs::symlink("db", root.join("link")).unwrap();
    for exists in [false, true] {
        if exists {
            fs::File::create(root.join("db")).unwrap();
        }
        run(root, &["--joblog-sqlite", "link", "-a", "db-wal"], 255);
        assert_eq!(root.join("db").exists(), exists);
        assert_eq!(fs::read(&input).unwrap(), b"keep\n");
    }
    // A Unix path starting with file: must not silently open another DB.
    let logs = ["--joblog-sqlite", "file:db", "-a", "db-wal"];
    run(root, &logs, 0);
    let replay = run(root, &[&logs[..], &["--resume"]].concat(), 0);
    assert!(replay.stdout.is_empty());
    assert!(root.join("file:db").is_file());
    assert!(fs::read(root.join("db")).unwrap().is_empty());
    assert_eq!(fs::read(&input).unwrap(), b"keep\n");
}

#[test]
fn expanded_template_and_results_paths_are_checked_before_launch() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("body"), b"hello {}").unwrap();
    fs::write(root.join("args"), b"body\n").unwrap();
    for opts in [
        &["--dry-run", "--template", "body={}", "-a", "args"][..],
        &["--template", "body={}", "-a", "args"],
        &[
            "--template",
            "body=result-{#}.seq",
            "--results",
            "result-{#}",
            "-a",
            "args",
        ],
        &[
            "--template",
            "body=result-{#}/stderr",
            "--results",
            "result-{#}/",
            "-a",
            "args",
        ],
        &[
            "--template",
            "body=log-{#}",
            "--joblog-jsonl",
            "log-1",
            "-a",
            "args",
        ],
        &[
            "--template",
            "body={#}.cfg",
            "--template",
            "body=./1.cfg",
            "-a",
            "args",
        ],
        &["--template", "body=new", "--results", "{}", "-a", "args"],
    ] {
        let out = run(root, opts, 255);
        assert!(out.stdout.is_empty(), "{opts:?} {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("output"),
            "{opts:?} {out:?}"
        );
        assert_eq!(fs::read(root.join("body")).unwrap(), b"hello {}");
        for path in ["1.cfg", "new", "result-1", "result-1.seq"] {
            assert!(!root.join(path).exists());
        }
    }
}

#[test]
fn cleanup_refuses_existing_targets_and_unwinds_partial_generation() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("body"), b"hello {}").unwrap();
    fs::write(root.join("args"), b"1\n").unwrap();
    fs::write(root.join("old"), b"precious").unwrap();
    let args = [
        "--template",
        "body=new-{#}",
        "--template",
        "body=old",
        "-a",
        "args",
    ];
    for mode in [&["--cleanup"][..], &["--cleanup", "--dry-run"]] {
        let out = run(root, &[mode, &args].concat(), 255);
        assert!(String::from_utf8_lossy(&out.stderr).contains("--cleanup"));
        assert_eq!(fs::read(root.join("old")).unwrap(), b"precious");
        assert!(!root.join("new-1").exists());
    }
    run(root, &[&["--dry-run"][..], &args].concat(), 0);
    assert_eq!(fs::read(root.join("old")).unwrap(), b"hello 1");
}

#[cfg(unix)]
#[test]
fn result_paths_are_checked_again_before_publication() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("source/args"), b"args\n").unwrap();
    let out = runner(Path::new(BIN), root)
        .args([
            "--results",
            "dest/{}",
            "ln -s source dest && echo {}",
            "::::",
            "source/args",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("overwrite input"));
    assert_eq!(fs::read(root.join("source/args")).unwrap(), b"args\n");
    assert!(!root.join("source/args.seq").exists());
    assert!(!root.join("source/args.err").exists());
}

#[cfg(unix)]
#[test]
fn cleanup_preserves_replaced_files_and_cleans_up_failed_commands() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("body"), b"hello {}").unwrap();
    let out = runner(Path::new(BIN), root)
        .args([
            "--template",
            "body=file-{#}",
            "--cleanup",
            "if [ {} = replacement ]; then echo result > tmp && mv tmp file-{#}; else exit 7; fi",
            ":::",
            "replacement",
            "failure",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(fs::read(root.join("file-1")).unwrap(), b"result\n");
    assert!(!root.join("file-2").exists());
}

#[cfg(unix)]
#[test]
fn simultaneous_jobs_cannot_overwrite_one_anothers_templates() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("body"), b"hello {}").unwrap();
    fs::write(root.join("original"), b"old").unwrap();
    fs::hard_link(root.join("original"), root.join("alias")).unwrap();
    for (first, second) in [("out", "./out"), ("original", "alias")] {
        let out = runner(Path::new(BIN), root)
            .args([
                "-j2",
                "--template",
                "body={}",
                "sleep 2; echo {}",
                ":::",
                first,
                second,
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(255), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("output"),
            "{out:?}"
        );
        assert!(out.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn template_must_not_follow_an_unresolved_symlink() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("body"), b"item = {}\n").unwrap();
    fs::write(root.join("args"), b"alias\n").unwrap();
    std::os::unix::fs::symlink("missing", root.join("alias")).unwrap();
    run(root, &["--template", "body={}", "-a", "args"], 255);
    assert!(!root.join("missing").exists());
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_templates_and_result_files() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    for (dry, results) in [(false, true), (true, false), (true, true)] {
        for cleanup in [false, true] {
            let invoke = |binary: &Path| {
                let dir = tempdir().unwrap();
                let root = dir.path();
                fs::write(root.join("body"), b"item = {}\n").unwrap();
                let mut cmd = runner(binary, root);
                cmd.args(["--template", "body=config-{#}"]);
                if results {
                    cmd.args(["--results", "result-{#}"]);
                }
                if dry && results {
                    fs::write(root.join("result-1"), b"keep").unwrap();
                }
                if cleanup {
                    cmd.arg("--cleanup");
                }
                if dry {
                    cmd.arg("--dry-run");
                }
                cmd.args(["cat", "config-{#}", ":::", "one", "two"]);
                let out = bounded::run(cmd, b"");
                assert!(out.status.success(), "{out:?}");
                let files = [
                    "config-1",
                    "config-2",
                    "result-1",
                    "result-2",
                    "result-1.seq",
                    "result-2.seq",
                    "result-1.err",
                    "result-2.err",
                ]
                .map(|name| fs::read(root.join(name)).ok());
                (out.stdout, out.stderr, files)
            };
            let expected = invoke(Path::new(&gnu));
            let actual = invoke(Path::new(BIN));
            if dry && results {
                // GNU unlinks prior stdout and writes sidecars here. Keep
                // non-table results untouched even if templates are enabled.
                assert!(expected.0.is_empty());
                assert_eq!(expected.2[2], None);
                assert!(expected.2[4..].iter().all(Option::is_some));
                assert_eq!(actual.0, b"cat config-1\ncat config-2\n");
                assert_eq!(actual.2[2].as_deref(), Some(&b"keep"[..]));
                assert!(actual.2[3..].iter().all(Option::is_none));
                assert_eq!(&expected.2[..2], &actual.2[..2]);
                assert_eq!(expected.1, actual.1);
            } else {
                assert_eq!(expected, actual, "dry={dry} cleanup={cleanup}");
            }
        }
    }
}
