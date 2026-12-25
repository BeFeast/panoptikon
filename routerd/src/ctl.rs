//! `panoptikon-routerd ctl --offline`: look at a device and decide about it without routerd.
//!
//! ```text
//! ctl --offline --state-dir DIR --runtime-dir DIR status [--json]
//! ctl --offline --state-dir DIR --runtime-dir DIR resolve --keep lkg|running
//! ```
//!
//! `status` only reads, takes no lock and works next to routerd and the guard. `resolve` is
//! for the marker that a restore without the store leaves, see [`routerd_engine::taint`]. It
//! works on the [simulated device](crate::shared_device) only, like everything here.
//!
//! It runs as the user of routerd, because the store takes no files of another user.
//!
//! # Storage that hangs
//!
//! Store I/O is given up after a time, see [`store_io`](crate::store_io). A thread in `D`
//! state still keeps its process from ending, and whoever waits for it hangs too. So a second
//! process does the work, and the first one only waits for its answer.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use routerd_engine::confirm::ConfirmRules;
use routerd_engine::inspect::{inspect, Inspection};
use routerd_engine::store::{Event, TaintDecision};
use routerd_engine::taint::{self, Keep, Refusal};
use routerd_engine::Store;
use serde_json::{json, Value};

use crate::device::simulated_adapter;
use crate::process_host::ProcessHost;
use crate::shared_device::SharedDevice;
use crate::state::{open_store, StateDir};
use crate::store_io::{Budget, OpenStore, Patience, StoreFiles};

pub const STATUS_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(5),
    total: Duration::from_secs(10),
};
/// A decision needs about 20 durable writes, also on a slow disk.
pub const RESOLVE_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(10),
    total: Duration::from_secs(60),
};
/// How long the guard may need the engine lock for a look at the store.
const LOCK_PATIENCE: Duration = Duration::from_secs(3);

/// Refused, or it did not work.
const FAILED: u8 = 1;
/// `status` could not read everything.
const INCOMPLETE: u8 = 3;

const HIDDEN: &str = "--answer-to-parent";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Side {
    /// The confirmed configuration in the store. It is loaded now, as a reboot would do
    Lkg,
    /// The configuration that the device runs. It becomes the last-known-good one under a new
    /// generation number, and the live state does not change
    Running,
}

impl From<Side> for Keep {
    fn from(side: Side) -> Self {
        match side {
            Side::Lkg => Self::Lkg,
            Side::Running => Self::Running,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Show the last-known-good generation, an open change, the last outcomes and why changes
    /// are blocked. Changes nothing. Exit code 3 if something could not be read
    Status {
        /// Machine-readable, in a stable form
        #[arg(long)]
        json: bool,
    },
    /// Decide which configuration is right after a store that hung, so that changes are
    /// accepted again. routerd has to be stopped. The guard can go on
    Resolve {
        /// The side that is right. There is no default
        #[arg(long, value_enum)]
        keep: Side,
    },
}

/// Work on a device without routerd. It knows the simulated device only and does not change
/// the network of this host.
#[derive(Debug, Parser)]
#[command(name = "panoptikon-routerd ctl", version)]
struct Cli {
    /// Work on the files directly. The way through a running routerd is planned, so this is
    /// needed
    #[arg(long)]
    offline: bool,

    /// State directory of routerd, with the store
    #[arg(long, value_name = "DIR")]
    state_dir: PathBuf,

    /// Runtime directory that routerd shares with `panoptikon-guard`
    #[arg(long, value_name = "DIR")]
    runtime_dir: PathBuf,

    #[arg(long, hide = true)]
    answer_to_parent: bool,

    #[command(subcommand)]
    action: Action,
}

/// What to print, and the exit code.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub output: String,
    pub errors: String,
    pub code: u8,
}

/// Why the store could not be opened. The I/O thread has no other way to say it.
#[derive(Clone, Default)]
struct Notes(Arc<Mutex<Option<String>>>);

impl Notes {
    fn keep(&self, error: &anyhow::Error) -> io::Error {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *last = Some(format!("{error:#}"));
        io::Error::other("the store cannot be opened")
    }

    fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

fn opener(state: PathBuf, alone: bool, notes: Notes) -> OpenStore {
    Box::new(move || {
        let store = open_store(&state)
            .context("cannot open the store")
            .and_then(|store| {
                // Also finds a routerd that has its guard inside. This is asked after the
                // engine lock was taken, and a routerd that starts later waits for that.
                if alone {
                    StateDir::open(&state)?;
                }
                Ok(store)
            })
            .map_err(|error| notes.keep(&error))?;
        Ok(Box::new(store) as Box<dyn StoreFiles>)
    })
}

/// Look at a device.
pub fn status(open: OpenStore, runtime: &Path, json: bool) -> Result<Answer> {
    let host = ProcessHost::check(open, Budget::new(STATUS_PATIENCE), runtime)?;
    let routerd_running = host.routerd_is_running();
    let device = SharedDevice::open(simulated_adapter()?, runtime)?;
    let store = Store::new(Box::new(host));
    let found = inspect(&device, &store, &ConfirmRules::default());
    let code = if found.unknown.is_empty() {
        0
    } else {
        INCOMPLETE
    };
    let output = if json {
        let mut full = serde_json::to_value(&found)?;
        full["routerd_running"] = json!(routerd_running);
        format!("{full:#}\n")
    } else {
        text(&found, routerd_running)?
    };
    Ok(Answer {
        output,
        errors: String::new(),
        code,
    })
}

/// Decide about a tainted device.
pub fn resolve(open: OpenStore, runtime: &Path, keep: Keep) -> Result<Answer> {
    let mut host = ProcessHost::check(open, Budget::new(RESOLVE_PATIENCE), runtime)?;
    ensure!(host.wait_for_lock(LOCK_PATIENCE), Refusal::Busy);
    // It has the generations in memory and would not learn of a new one.
    ensure!(
        !host.routerd_is_running(),
        "routerd is running, stop it first"
    );
    let device = SharedDevice::open(simulated_adapter()?, runtime)?;
    let resolved = taint::resolve(device, Box::new(host), keep)?;
    let generation = resolved.generation;
    ensure!(
        resolved.finished,
        "decided for generation {generation}, but it is not verified yet: the guard goes on, \
         see `ctl --offline status`"
    );
    Ok(Answer {
        output: format!(
            "Generation {generation} is the last-known-good configuration and the device runs \
             it. Changes are accepted again.\n"
        ),
        ..Answer::default()
    })
}

/// The name that a value has on the wire.
fn name(value: Value) -> String {
    match value {
        Value::String(name) => name,
        other => other.to_string(),
    }
}

fn describe(event: &Event) -> Result<String> {
    let side = |decision: &TaintDecision| {
        let keep = name(json!(decision.keep));
        format!("{keep}, generation {}", decision.generation)
    };
    Ok(match event {
        Event::Decided(decision) => {
            let mut text = format!(
                "generation {} {}",
                decision.generation,
                name(json!(decision.state))
            );
            if let Some(reason) = decision.reason {
                write!(text, " ({})", name(json!(reason)))?;
            }
            write!(text, ", change {}", decision.transaction_id)?;
            text
        }
        Event::Restored { transaction_id } => {
            format!("restored after the failed change {transaction_id}")
        }
        Event::ExposureReset => "exposure limit reset by an operator".to_owned(),
        Event::TaintCleared => "difference accepted by an operator".to_owned(),
        Event::TaintDecided(decision) => format!("operator chose {}", side(decision)),
        Event::TaintResolved(decision) => {
            format!("store and device agree again: {}", side(decision))
        }
        other => name(json!(other)),
    })
}

fn text(found: &Inspection, routerd_running: bool) -> Result<String> {
    let cannot = |what: &str| {
        let unknown = found.unknown.iter().find(|unknown| unknown.what == what);
        unknown.map(|unknown| format!("cannot tell: {}", unknown.reason))
    };
    let otherwise = |what: &str, none: &str| cannot(what).unwrap_or_else(|| none.to_owned());
    let mut out = String::new();

    let lkg = match &found.lkg {
        Some(lkg) => {
            let by = match lkg.confirmed_by {
                Some(kind) => format!(", confirmed by {}", name(json!(kind))),
                None => String::new(),
            };
            let damaged = if lkg.other_record_damaged {
                ", the other record is damaged and may have been newer"
            } else {
                ""
            };
            format!("generation {}{by}{damaged}", lkg.generation)
        }
        None => otherwise("lkg", "none"),
    };
    writeln!(out, "Last known good:  {lkg}")?;

    let running = match found.running {
        Some(running) => match running.generation {
            Some(generation) if running.is_lkg => format!("generation {generation}"),
            Some(generation) => {
                format!("generation {generation}, which is NOT the last-known-good one")
            }
            None => "NOT the last-known-good generation or the one before it".to_owned(),
        },
        None => otherwise("running", "unknown"),
    };
    writeln!(out, "Device runs:      {running}")?;

    let open = match &found.open_transaction {
        Some(open) => {
            let mut text = format!(
                "{} for generation {}, {}",
                open.transaction_id,
                open.generation,
                name(json!(open.state))
            );
            if let Some(phase) = open.phase {
                write!(text, ", phase {}", name(json!(phase)))?;
            }
            match open.remaining_ms {
                Some(0) => text.push_str(", its time is over"),
                Some(left) => write!(text, ", {} s left", left.div_ceil(1000))?,
                None if open.phase.is_some() => text.push_str(", time left unknown"),
                None => {}
            }
            text
        }
        None => otherwise("open_transaction", "none"),
    };
    writeln!(out, "Open change:      {open}")?;

    let block = match &found.write_block {
        Some(block) => format!("blocked, {}: {}", name(json!(block.code)), block.reason),
        None => "accepted".to_owned(),
    };
    writeln!(out, "Changes:          {block}")?;

    let taint = match &found.taint {
        Some(taint) => match &taint.transaction_id {
            Some(id) => format!("yes, by change {id}"),
            None => "yes, and the marker is damaged".to_owned(),
        },
        None => otherwise("taint", "no"),
    };
    writeln!(out, "Tainted:          {taint}")?;
    let routerd = if routerd_running {
        "running"
    } else {
        "stopped"
    };
    writeln!(out, "routerd:          {routerd}")?;

    writeln!(out, "Last outcomes:")?;
    if let Some(cannot) = cannot("outcomes") {
        writeln!(out, "  {cannot}")?;
    } else if found.outcomes.is_empty() {
        writeln!(out, "  none")?;
    }
    for outcome in &found.outcomes {
        writeln!(out, "  #{} {}", outcome.seq, describe(&outcome.event)?)?;
    }
    if let Some(cannot) = cannot("consistency") {
        writeln!(out, "\nThis may not fit together, {cannot}.")?;
    }

    if found.taint.is_some() {
        if found.open_transaction.is_some() || !found.unknown.is_empty() {
            writeln!(
                out,
                "\nA decision is needed later. It is possible when the store answers and no \
                 change is open."
            )?;
        } else {
            writeln!(
                out,
                "\nDecide which configuration is right. Stop routerd first, then use one of:\n  \
                 ctl --offline ... resolve --keep lkg      load the last-known-good generation\n  \
                 ctl --offline ... resolve --keep running  keep what the device runs"
            )?;
        }
    }
    Ok(out)
}

fn act(cli: Cli) -> Answer {
    let notes = Notes::default();
    let open = |alone| opener(cli.state_dir.clone(), alone, notes.clone());
    let result = match cli.action {
        Action::Status { json } => status(open(false), &cli.runtime_dir, json),
        Action::Resolve { keep } => resolve(open(true), &cli.runtime_dir, keep.into()),
    };
    let mut answer = result.unwrap_or_else(|error| Answer {
        errors: format!("{error:#}\n"),
        code: FAILED,
        ..Answer::default()
    });
    if let Some(note) = notes.take() {
        answer.errors.push_str(&note);
        answer.errors.push('\n');
    }
    answer
}

/// Send an answer to the process that waits for it: two texts, each with a zero byte after
/// it, and the exit code.
fn send(answer: &Answer) -> io::Result<()> {
    let mut frame = Vec::new();
    for text in [&answer.output, &answer.errors] {
        frame.extend(text.bytes().filter(|byte| *byte != 0));
        frame.push(0);
    }
    frame.push(answer.code);
    let mut to = io::stdout().lock();
    to.write_all(&frame)?;
    to.flush()
}

/// Start a process and wait for its answer, but not for its end.
fn receive(command: &mut Command) -> Result<Answer> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // An open handle would let the reader of a pipe wait for the end after all.
        .stderr(Stdio::null())
        .spawn()
        .context("cannot start the process that reads the store")?;
    let from = child.stdout.take().context("there is no pipe")?;
    let mut from = BufReader::new(from);
    let mut texts = Vec::new();
    for _ in 0..2 {
        let mut text = Vec::new();
        from.read_until(0, &mut text)?;
        if text.pop() != Some(0) {
            bail!("the process that reads the store has ended without an answer");
        }
        texts.push(String::from_utf8(text)?);
    }
    let mut code = [0];
    from.read_exact(&mut code)?;
    let errors = texts.pop().unwrap_or_default();
    let output = texts.pop().unwrap_or_default();
    Ok(Answer {
        output,
        errors,
        code: code[0],
    })
}

/// Run the command line after `panoptikon-routerd ctl`.
pub fn main(arguments: Vec<OsString>) -> ExitCode {
    let own = OsString::from("panoptikon-routerd ctl");
    let cli = Cli::parse_from(std::iter::once(&own).chain(&arguments));
    if cli.answer_to_parent {
        return match send(&act(cli)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let result = if !cli.offline {
        Err(anyhow::anyhow!(
            "only --offline works, the way through a running routerd is planned"
        ))
    } else if cli.state_dir == cli.runtime_dir {
        Err(anyhow::anyhow!(
            "the state directory cannot be the runtime directory"
        ))
    } else {
        // Not the path, which can be another program by now.
        let mut command = Command::new("/proc/self/exe");
        receive(command.arg("ctl").arg(HIDDEN).args(&arguments))
    };
    let answer = result.unwrap_or_else(|error| Answer {
        errors: format!("{error:#}\n"),
        code: FAILED,
        ..Answer::default()
    });
    // A closed pipe is no reason for another exit code.
    let _ = io::stdout().write_all(answer.output.as_bytes());
    let _ = io::stderr().write_all(answer.errors.as_bytes());
    ExitCode::from(answer.code)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn parse(arguments: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("ctl").chain(arguments.split_whitespace()))
    }

    #[test]
    fn a_decision_has_no_default_side() {
        let base = "--offline --state-dir /s --runtime-dir /r";
        for refused in [
            "resolve",
            "resolve --keep",
            "resolve --keep yes",
            "resolve lkg",
            "",
        ] {
            assert!(parse(&format!("{base} {refused}")).is_err(), "{refused}");
        }
        for (text, side) in [("lkg", Side::Lkg), ("running", Side::Running)] {
            let cli = parse(&format!("{base} resolve --keep {text}")).unwrap();
            assert!(matches!(cli.action, Action::Resolve { keep } if keep == side));
        }
        assert!(
            parse(&format!("{base} {HIDDEN} status --json"))
                .unwrap()
                .answer_to_parent
        );
        assert!(parse("--offline status").is_err());
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    /// A process whose thread hangs in the kernel does not end after its answer.
    #[test]
    fn an_answer_does_not_wait_for_the_end_of_the_process() {
        let begin = Instant::now();
        let script = r"printf 'a\nb\n\000why\000\003'; exec sleep 300";
        let answer = receive(&mut shell(script)).unwrap();
        assert!(begin.elapsed() < Duration::from_secs(120));
        assert_eq!(
            answer,
            Answer {
                output: "a\nb\n".into(),
                errors: "why".into(),
                code: INCOMPLETE,
            }
        );
        for cut in [
            "exit 0",
            "printf text",
            r"printf 'a\000b'",
            r"printf '\000\000'",
        ] {
            assert!(receive(&mut shell(cut)).is_err(), "{cut}");
        }
    }
}
