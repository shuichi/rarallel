//! Job-local directory creation must not change the runner's current directory.
#[path = "common/bounded.rs"]
mod bounded;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_rarallel");

fn invoke(root: &Path, program: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    #[cfg(unix)]
    cmd.env("PARALLEL_SHELL", "/bin/sh");
    #[cfg(windows)]
    cmd.env("PARALLEL_SHELL", "pwsh.exe");
    cmd.current_dir(root)
        .env_remove("PARALLEL")
        .env("HOME", root)
        .env("PARALLEL_HOME", root)
        .env("LC_ALL", "C")
        .args(["--plain", "-j1", "-k"])
        .args(args);
    bounded::run(cmd, b"")
}

#[test]
fn workdir_is_created_before_templates_only_for_selected_jobs() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("body"), b"{#} {}").unwrap();
    let args = [
        "--workdir",
        "new dir/試行-{#}",
        "--template",
        "body=new dir/試行-{#}/in",
        "--filter",
        "{#} > 1",
        "--dry-run",
        "echo",
        "{}",
        ":::",
        "a",
        "b",
    ];
    let checked = invoke(root, Path::new(BIN), &[&["--check"][..], &args].concat());
    assert!(checked.status.success(), "{checked:?}");
    assert!(!root.join("new dir").exists());
    let dry = invoke(root, Path::new(BIN), &args);
    assert!(dry.status.success(), "{dry:?}");
    assert_eq!(fs::read(root.join("new dir/試行-2/in")).unwrap(), b"2 b");
    assert!(!root.join("new dir/試行-1").exists());
}

#[test]
fn workdir_cannot_replace_a_file() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("occupied"), b"mine").unwrap();
    let out = invoke(
        root,
        Path::new(BIN),
        &["--wd", "occupied", "echo", ":::", "x"],
    );
    assert_eq!(out.status.code(), Some(255));
    assert!(out.stdout.is_empty());
    assert_eq!(fs::read(root.join("occupied")).unwrap(), b"mine");
}

#[cfg(unix)]
#[test]
fn shared_parents_and_existing_files_are_preserved() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let args = [
        "-j4",
        "--work-dir",
        "jobs/{}",
        "echo {#} > out-{#}",
        ":::",
        "a",
        "b",
        "a",
        "b",
    ];
    let out = invoke(root, Path::new(BIN), &args);
    assert!(out.status.success(), "{out:?}");
    for (n, dir) in [(1, "a"), (2, "b"), (3, "a"), (4, "b")] {
        assert_eq!(
            fs::read_to_string(root.join(format!("jobs/{dir}/out-{n}"))).unwrap(),
            format!("{n}\n")
        );
    }
    let sem = invoke(
        root,
        Path::new(BIN),
        &[
            "--semaphore",
            "--fg",
            "--id",
            "test",
            "--wd",
            "sem/{#}",
            "echo OK > result",
        ],
    );
    assert!(sem.status.success(), "{sem:?}");
    assert_eq!(fs::read(root.join("sem/1/result")).unwrap(), b"OK\n");
}

#[cfg(unix)]
#[test]
fn temporary_workdir_lives_until_exit_and_is_private() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("temp")).unwrap();
    let out = invoke(
        root,
        Path::new(BIN),
        &[
            "-j2",
            "--tmpdir",
            "temp",
            "--workdir",
            "...",
            "test ! -f mark && touch mark && pwd # {}",
            ":::",
            "a",
            "b",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let output = String::from_utf8(out.stdout).unwrap();
    let paths = output.lines().collect::<Vec<_>>();
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    assert!(paths.iter().all(|p| !Path::new(p).exists()));
    assert_eq!(root.join("temp").read_dir().unwrap().count(), 0);

    // A value obtained from input is a regular name, never a request to erase
    // the directory. This also protects an existing directory on a failed job.
    fs::create_dir(root.join("...")).unwrap();
    fs::write(root.join(".../keep"), b"mine").unwrap();
    let failed = invoke(
        root,
        Path::new(BIN),
        &["--wd", "{}", "test ! -f keep # {}", ":::", "..."],
    );
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert_eq!(fs::read(root.join(".../keep")).unwrap(), b"mine");
    let bg = invoke(
        root,
        Path::new(BIN),
        &["--semaphore", "--bg", "--wd", "...", "true"],
    );
    assert_eq!(bg.status.code(), Some(255), "{bg:?}");
}

#[cfg(unix)]
fn retry_with_slot_template(program: &Path) -> Output {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("body"), b"{#} {%}\n").unwrap();
    // Keep slot 1 occupied until both jobs start, then free it before job 2
    // retries. Cleanup prevents a stale first-attempt file masking a mismatch.
    invoke(
        tmp.path(),
        program,
        &[
            "-j2",
            "--retries",
            "2",
            "--template",
            "body=data-{%}",
            "--cleanup",
            "--tagstring",
            "{%}",
            "if test {#} = 1; then \
                for i in 1 2 3 4 5 6 7 8 9 10; do test -d once && break; sleep 0.05; done; \
             elif mkdir once 2>/dev/null; then sleep 0.3; exit 1; fi; cat data-{%}",
            ":::",
            "a",
            "b",
        ],
    )
}

#[cfg(unix)]
#[test]
fn retry_keeps_original_slot_in_template_path_body_and_tag() {
    let out = retry_with_slot_template(Path::new(BIN));
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"1\t1 1\n2\t2 2\n");
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[cfg(unix)]
#[test]
fn retry_keeps_result_and_workdir_names_but_logs_the_current_slot() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let out = invoke(
        root,
        Path::new(BIN),
        &[
            "-j2",
            "--retries",
            "2",
            "--joblog-jsonl",
            "history",
            "--workdir",
            "wd-{%}",
            "--results",
            "out/{#}-{%}/",
            "if test {#} = 1; then \
            for n in 1 2 3 4 5 6 7 8 9 10; do test -d ../once && break; sleep 0.05; done; \
         elif mkdir ../once 2>/dev/null; then sleep 0.3; exit 1; fi; \
         echo {%} \"$PARALLEL_JOBSLOT\"; basename \"$PWD\"",
            ":::",
            "a",
            "b",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let history = fs::read_to_string(root.join("history")).unwrap();
    let slots = history
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["seq"] == 2)
        .map(|row| row["slot"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(slots, [2, 1]);
    assert_eq!(
        fs::read(root.join("out/2-2/stdout")).unwrap(),
        b"2 1\nwd-2\n"
    );
    assert!(!root.join("out/2-1").exists());
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_retry_with_slot_template() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    let reference = retry_with_slot_template(Path::new(&gnu));
    assert!(reference.status.success(), "{reference:?}");
    assert_eq!(retry_with_slot_template(Path::new(BIN)), reference);
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Parallel 20261222"]
fn gnu_workdir() {
    let gnu = std::env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into());
    for options in [&[][..], &["--dry-run"], &["--filter", "{#} == 2"]] {
        let args = [
            options,
            &[
                "--workdir",
                "out/{#}/{}",
                "echo {#} > content",
                ":::",
                "a b",
                "two",
            ],
        ]
        .concat();
        let run = |program: &Path| {
            let tmp = tempdir().unwrap();
            let out = invoke(tmp.path(), program, &args);
            assert!(out.status.success(), "{out:?}");
            let tree = ["out/1/a b", "out/2/two"].map(|name| {
                let p = tmp.path().join(name);
                (p.is_dir(), fs::read(p.join("content")).ok())
            });
            (out, tree)
        };
        assert_eq!(run(Path::new(&gnu)), run(Path::new(BIN)), "{args:?}");
    }
}
