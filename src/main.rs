use anyhow::Result;
use rarallel::{cli, compat, scheduler};
use std::env;
use std::io::{self, IsTerminal, Write};

fn print_banner() -> io::Result<()> {
    let color = env::var_os("NO_COLOR").is_none_or(|s| s.is_empty())
        && env::var_os("TERM").is_none_or(|s| s != "dumb");
    #[cfg(windows)]
    let color = color && crossterm::ansi_support::supports_ansi();
    let icon = if color {
        "\x1b[1;38;2;253;80;27m///\x1b[0m"
    } else {
        "///"
    };
    let mut out = io::stdout().lock();
    writeln!(out, "\n  {icon}  rarallel {}\n", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "  Local parallel command runner written in Rust.")?;
    writeln!(
        out,
        "  GNU Parallel {} compatible (experimental)\n",
        compat::REFERENCE
    )?;
    writeln!(out, "  Run 'rarallel --help' for usage.\n")
}

fn run() -> Result<i32> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.is_empty() && io::stdin().is_terminal() && io::stdout().is_terminal() {
        print_banner()?;
        return Ok(0);
    }
    let opts = cli::parse(args)?;
    if let Some(action) = &opts.action {
        return compat::run(action, &opts);
    }
    if opts.show_limits && !opts.check {
        compat::show_limits(&opts)?;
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
        if let Some(err) = e.downcast_ref::<compat::Diagnostic>() {
            let _ = writeln!(io::stderr(), "{err}");
        } else {
            let _ = writeln!(io::stderr(), "rarallel: Error: {e:#}");
        }
        255
    });
    std::process::ExitCode::from(status as u8)
}
