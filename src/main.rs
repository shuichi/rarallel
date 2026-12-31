use anyhow::Result;
use rarallel::{cli, scheduler};
use std::io::{self, Write};

fn run() -> Result<i32> {
    let opts = cli::parse(std::env::args_os().skip(1).collect())?;
    if let Some(action) = &opts.action {
        return rarallel::compat::run(action, &opts);
    }
    if opts.show_limits && !opts.check {
        rarallel::compat::show_limits(&opts)?;
    }
    if let Some(info) = opts.info {
        writeln!(io::stdout(), "{info}")?;
        return Ok(0);
    }
    if opts.semaphore.enabled {
        return rarallel::semaphore::run(&opts, &opts.semaphore);
    }
    if opts.check {
        return Ok(0);
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(
            std::thread::available_parallelism()
                .map_or(2, usize::from)
                .clamp(2, 4),
        )
        .enable_all()
        .build()?
        .block_on(scheduler::run(opts))
}
fn main() -> std::process::ExitCode {
    let status = run().unwrap_or_else(|e| {
        if e.downcast_ref::<io::Error>()
            .is_some_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
        {
            return 141;
        }
        if let Some(err) = e.downcast_ref::<rarallel::compat::Diagnostic>() {
            let _ = writeln!(io::stderr(), "{err}");
        } else {
            let _ = writeln!(io::stderr(), "rarallel: Error: {e:#}");
        }
        255
    });
    std::process::ExitCode::from(status as u8)
}
