//! What the store and the live state say, for a person at the device.
//!
//! This only reads and takes no lock, so it works next to routerd and the guard. What cannot
//! be read is named in [`Inspection::unknown`] and never left out silently.

use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{EndReason, EvidenceType, Phase, TransactionState};
use serde::Serialize;

use crate::adapter::Adapter;
use crate::confirm::ConfirmRules;
use crate::host::{File, StoreFault};
use crate::store::{millis, BootOk, Event, Image, Lkg, Store, Taint, TxRecord};

/// Version of the JSON form. A new field does not change it.
const FORMAT: u32 = 1;
/// Outcomes that are shown.
const OUTCOMES: usize = 5;
/// How often to look for two equal readings.
const ATTEMPTS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inspection {
    pub format: u32,
    /// The last-known-good generation.
    pub lkg: Option<LkgInfo>,
    pub running: Option<Running>,
    pub open_transaction: Option<OpenTransaction>,
    /// The last ones, oldest first.
    pub outcomes: Vec<Outcome>,
    /// Why no change can start now.
    pub write_block: Option<Block>,
    /// Somebody has to decide between the store and the live state.
    pub taint: Option<TaintInfo>,
    /// What could not be read. A field above that is empty then means nothing.
    pub unknown: Vec<Unknown>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LkgInfo {
    pub generation: Generation,
    pub confirmed_by: Option<EvidenceType>,
    /// The other record is damaged. It may have been the newer one.
    pub other_record_damaged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Running {
    /// The generation that the device runs, as far as it manages the device. Only the open
    /// candidate, the LKG and the one before it are compared. `None` if it is none of them.
    pub generation: Option<Generation>,
    pub is_lkg: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenTransaction {
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub base_generation: Generation,
    pub state: TransactionState,
    pub phase: Option<Phase>,
    /// `None` if the window has not started or belongs to another boot.
    pub remaining_ms: Option<u64>,
    pub reason: Option<EndReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub seq: u64,
    pub wall_unix_ms: Option<i64>,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Block {
    pub code: WriteBlock,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaintInfo {
    /// `None` if the marker is damaged.
    pub transaction_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unknown {
    pub what: &'static str,
    pub reason: String,
}

/// Read everything. Other processes go on meanwhile, so it is read until two readings in a
/// row are the same.
pub fn inspect<A: Adapter>(adapter: &A, store: &Store, rules: &ConfirmRules) -> Inspection {
    let without_time = |seen: &Inspection| {
        let mut seen = seen.clone();
        if let Some(open) = &mut seen.open_transaction {
            open.remaining_ms = None;
        }
        seen
    };
    let mut last = read(adapter, store, rules);
    for _ in 1..ATTEMPTS {
        if !last.unknown.is_empty() {
            return last;
        }
        let next = read(adapter, store, rules);
        if without_time(&next) == without_time(&last) {
            return next;
        }
        last = next;
    }
    last.unknown.push(Unknown {
        what: "consistency",
        reason: "the device changed while it was read".to_owned(),
    });
    last
}

fn read<A: Adapter>(adapter: &A, store: &Store, rules: &ConfirmRules) -> Inspection {
    let mut unknown = Vec::new();
    let mut cannot_tell = |what: &'static str, reason: String| {
        unknown.push(Unknown { what, reason });
    };

    let taint = match store.read::<Taint>(File::Taint) {
        Ok(None) => None,
        Ok(Some(taint)) => Some(TaintInfo {
            transaction_id: Some(taint.transaction_id),
        }),
        Err(StoreFault::Corrupt) => Some(TaintInfo {
            transaction_id: None,
        }),
        Err(fault) => {
            cannot_tell("taint", fault.to_string());
            None
        }
    };
    if let Err(fault) = store.read::<BootOk>(File::BootOk) {
        cannot_tell("boot", fault.to_string());
    }
    // The device boots without it, and no change can be made.
    if let Err(fault) = store.epoch() {
        cannot_tell("head", fault.to_string());
    }
    let lkg = match store.lkg() {
        Ok(Some(lkg)) => Some(lkg),
        Ok(None) => {
            cannot_tell("lkg", "there is no usable record of it".to_owned());
            None
        }
        Err(fault) => {
            cannot_tell("lkg", fault.to_string());
            None
        }
    };
    let tx = store.tx();
    if let Err(fault) = &tx {
        cannot_tell("open_transaction", fault.to_string());
    }
    let tx_fault = tx.as_ref().err().copied();
    let tx = tx.ok().flatten();

    let mut open_transaction = tx.as_ref().map(|tx| open(store, tx));
    let mut outcomes = Vec::new();
    match store.journal() {
        Ok(journal) => {
            if !journal.is_complete() {
                cannot_tell(
                    "outcomes",
                    "the journal has gaps or damaged entries".to_owned(),
                );
            }
            if open_transaction.is_none() {
                open_transaction = journal.undecided().map(|staged| OpenTransaction {
                    transaction_id: staged.transaction_id.clone(),
                    generation: staged.generation,
                    base_generation: staged.base_generation,
                    state: staged.state,
                    phase: None,
                    remaining_ms: None,
                    reason: None,
                });
            }
            let entries = journal.entries.into_iter().rev();
            outcomes = entries
                .filter(|entry| entry.event.is_outcome())
                .take(OUTCOMES)
                .map(|entry| Outcome {
                    seq: entry.seq,
                    wall_unix_ms: entry.wall_unix_ms,
                    event: entry.event,
                })
                .collect();
            outcomes.reverse();
        }
        Err(fault) => cannot_tell("outcomes", fault.to_string()),
    }

    let running = match adapter.observe() {
        Ok(live) => match &lkg {
            Some(lkg) => match running(store, tx.as_ref(), lkg, &live) {
                Ok((running, None)) => Some(running),
                Ok((running, Some(fault))) => {
                    cannot_tell(
                        "running",
                        format!("the generation before the last-known-good one: {fault}"),
                    );
                    Some(running)
                }
                Err(fault) => {
                    cannot_tell("running", fault.to_string());
                    None
                }
            },
            None => {
                let reason = "there is nothing to compare the live state with";
                cannot_tell("running", reason.to_owned());
                None
            }
        },
        Err(error) => {
            cannot_tell("running", error.message);
            None
        }
    };

    // An open change is no fault. routerd takes the next one when it is decided.
    let is_open = tx.as_ref().is_some_and(|tx| !tx.failed);
    let write_block = store.write_block(is_open, rules).map(|code| Block {
        code,
        reason: why(code, taint.is_some(), tx_fault),
    });
    Inspection {
        format: FORMAT,
        lkg: lkg.map(|lkg| LkgInfo {
            generation: lkg.record.generation,
            confirmed_by: lkg.record.evidence,
            other_record_damaged: lkg.other_damaged,
        }),
        running,
        open_transaction,
        outcomes,
        write_block,
        taint,
        unknown,
    }
}

fn open(store: &Store, tx: &TxRecord) -> OpenTransaction {
    let same_boot = store.host().boot_id() == tx.boot_id;
    let now = store.host().boottime().filter(|_| same_boot);
    OpenTransaction {
        transaction_id: tx.transaction_id.clone(),
        generation: tx.generation,
        base_generation: tx.base_generation,
        state: if tx.failed {
            TransactionState::Failed
        } else {
            TransactionState::AppliedPending
        },
        phase: Some(tx.phase),
        remaining_ms: now.map(|now| tx.deadline_ms.saturating_sub(millis(now))),
        reason: tx.reason,
    }
}

/// Which stored generation runs. The fault says why the one before the LKG was not compared.
fn running(
    store: &Store,
    tx: Option<&TxRecord>,
    lkg: &Lkg,
    live: &Resources,
) -> Result<(Running, Option<StoreFault>), StoreFault> {
    let runs = |image: &Image| image.differences(live).is_ok_and(|d| d.is_empty());
    let own = lkg.record.generation;
    let is_lkg = runs(&store.artifact(lkg)?);
    if let Some(tx) = tx.filter(|tx| tx.generation != own) {
        let candidate = Image::managed(&store.document(tx.generation)?.resources);
        if runs(&candidate) {
            let generation = Some(tx.generation);
            return Ok((Running { generation, is_lkg }, None));
        }
    }
    let (generation, fault) = if is_lkg {
        (Some(own), None)
    } else {
        match store.before(own) {
            Ok((before, document)) => {
                let image = Image::managed(&document.resources);
                (runs(&image).then_some(before), None)
            }
            Err(fault) => (None, Some(fault)),
        }
    };
    Ok((Running { generation, is_lkg }, fault))
}

fn why(code: WriteBlock, tainted: bool, tx: Option<StoreFault>) -> String {
    match code {
        WriteBlock::StoreUnavailable if tainted => {
            "the store did not answer in a change, and the guard restored the live state \
             without it"
        }
        WriteBlock::StoreUnavailable => {
            let fault = tx.map_or("the store changed".to_owned(), |fault| fault.to_string());
            return format!("nobody can tell whether a change is open: {fault}");
        }
        WriteBlock::RestoreFailed => {
            "the last-known-good configuration is not verified yet, the guard keeps trying"
        }
        WriteBlock::RecoveryProfile => {
            "the recovery profile is active, or this boot has not selected a configuration"
        }
        WriteBlock::UnconfirmedBudget => {
            "too many changes were not confirmed, the next apply needs a signed approval"
        }
        WriteBlock::NotAdopted => "the platform configuration was not adopted",
        WriteBlock::LkgSchemaUnsupported => "this version cannot read the stored configuration",
        WriteBlock::CoreInstanceConflict => "two copies of Core connect to the device",
    }
    .to_owned()
}
