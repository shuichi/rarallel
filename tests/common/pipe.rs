//! Shared setup for the two pipe comparison suites.
use super::{BIN, bounded, command};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};
use tokio::io::AsyncWriteExt;

pub(super) fn reference() -> PathBuf {
    let path = PathBuf::from(env::var_os("GNU_PARALLEL").unwrap_or_else(|| "parallel".into()));
    if path.components().count() > 1 {
        path.canonicalize().unwrap()
    } else {
        path
    }
}

pub(super) fn is_gnu_distribution(program: &Path, gnu: &Path, args: &[&str]) -> bool {
    // These cases put the routing option immediately after --pipe. Never
    // interpret a worker's arguments as options for the reference runner.
    program == gnu && matches!(args, ["--pipe", "--bin" | "--shard", ..])
}

pub(super) fn run(program: &Path, args: &[&str], data: &[u8]) -> Output {
    if program != Path::new(BIN) && is_gnu_distribution(program, &reference(), args) {
        // GNU Parallel 20261222's embedded parcat can deadlock opening its
        // FIFOs. Replay the reference alone with a fresh HOME and stdin.
        return retry_timeouts(|| {
            let tmp = tempfile::tempdir().unwrap();
            let mut cmd = command(program, tmp.path());
            cmd.args(args);
            bounded::try_with_input(
                cmd,
                bounded::LIMIT,
                Duration::from_secs(1),
                async |mut input| input.write_all(data).await,
            )
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    if args.contains(&"--pipe-part") {
        fs::write(tmp.path().join("input"), data).unwrap();
    }
    let mut cmd = command(program, tmp.path());
    cmd.args(args);
    bounded::run(cmd, data)
}

pub(super) fn retry_timeouts(
    mut attempt: impl FnMut() -> Result<Output, bounded::Timeout>,
) -> Output {
    const RETRIES: usize = 2;
    for retry in 1..=RETRIES {
        match attempt() {
            Ok(output) => return output,
            Err(bounded::Timeout(message)) => {
                eprintln!("GNU Parallel: {message}; retry {retry}/{RETRIES}");
            }
        }
    }
    attempt()
        .unwrap_or_else(|bounded::Timeout(message)| panic!("{message} after {RETRIES} retries"))
}
