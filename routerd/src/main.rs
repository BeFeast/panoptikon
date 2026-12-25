use std::process::ExitCode;

use clap::Parser;
use routerd::cli::Cli;
use tokio::signal::unix::{signal, SignalKind};

async fn run(cli: Cli) -> anyhow::Result<()> {
    // Before anything is opened, so that a signal never skips the cleanup.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stop = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    };
    routerd::server::run(cli.check()?, stop).await
}

fn main() -> ExitCode {
    // It shares no option with the daemon, and it must not start one by accident.
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_some_and(|first| first == "ctl") {
        return routerd::ctl::main(arguments.collect());
    }
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!("cannot start: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
