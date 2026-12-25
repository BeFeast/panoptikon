use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::ensure;
use clap::{Parser, ValueEnum};
use routerd::guard_process::{
    check, existing_store, net, new_or_existing_store, run, settle, Refused,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Step {
    /// Boot, first: select the last-known-good configuration and close an open change
    Settle,
    /// Boot, second: load what was selected. Refused with exit code 4 on a running device
    /// with an open change, a newer last-known-good configuration or a store in doubt
    Net,
    /// Watch the open change and revert it when it is due. Does not end
    Run,
    /// Do once what `run` does, in case it is not running
    Check,
}

/// The device runs, so `net` has changed nothing. 1 is any other error, and 2 a wrong argument.
const REFUSED: u8 = 4;

/// Revert guard of `panoptikon-routerd`. It restores the simulated device only and does not
/// change the network of this host.
#[derive(Debug, Parser)]
#[command(name = "panoptikon-guard", version)]
struct Cli {
    #[arg(value_enum)]
    step: Step,

    /// State directory of routerd, with the store
    #[arg(long, value_name = "DIR")]
    state_dir: PathBuf,

    /// Runtime directory that is shared with routerd, on tmpfs
    #[arg(long, value_name = "DIR")]
    runtime_dir: PathBuf,
}

fn start(cli: Cli) -> anyhow::Result<()> {
    let (state, runtime) = (cli.state_dir, cli.runtime_dir);
    ensure!(
        state != runtime,
        "the state directory cannot be the runtime directory"
    );
    match cli.step {
        Step::Settle => settle(new_or_existing_store(state), &runtime),
        Step::Net => net(existing_store(state), &runtime),
        Step::Run => run(existing_store(state), &runtime),
        Step::Check => check(existing_store(state), &runtime),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match start(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            if error.is::<Refused>() {
                ExitCode::from(REFUSED)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
