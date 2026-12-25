//! The reconciliation table, section 8.4 of the protocol ADR.

use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::handshake::Principal;
use routerd_protocol::telemetry::{Status, WriteBlock};
use serde::Serialize;

use crate::record::{DeviceRecord, KnownConfig};

/// Who opened a transaction that is not in Core's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    /// Someone on the console of the device.
    Local,
    /// This Core, before it was restored from a backup or lost its database.
    ThisCore,
    /// Another Core.
    Foreign,
}

/// The first row of the table that matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "finding", rename_all = "snake_case")]
pub enum Finding {
    /// Row 1. The device was reset or replaced.
    StoreReplaced { known: Uuid, found: Uuid },
    /// Row 2. The device refuses changes. `below` is the row that matches otherwise.
    WriteBlocked {
        block: WriteBlock,
        below: Box<Finding>,
    },
    /// Row 3. A transaction of this Core is open.
    OwnTransaction { transaction_id: Uuid },
    /// Row 4. A transaction is open that Core does not know.
    UnknownTransaction { transaction_id: Uuid, owner: Owner },
    /// Row 5.
    InSync,
    /// Row 6. The device confirmed something that Core missed.
    DeviceAhead {
        known: Generation,
        confirmed: Generation,
    },
    /// Row 7. The device lost a confirmed generation, or has another one under the
    /// same number.
    Diverged {
        known: Generation,
        confirmed: Generation,
    },
}

impl Finding {
    /// Number of the row in the ADR.
    pub fn row(&self) -> u8 {
        match self {
            Self::StoreReplaced { .. } => 1,
            Self::WriteBlocked { .. } => 2,
            Self::OwnTransaction { .. } => 3,
            Self::UnknownTransaction { .. } => 4,
            Self::InSync => 5,
            Self::DeviceAhead { .. } => 6,
            Self::Diverged { .. } => 7,
        }
    }

    /// The finding without a write block.
    pub fn below_block(&self) -> &Self {
        match self {
            Self::WriteBlocked { below, .. } => below,
            other => other,
        }
    }

    /// The finding that decides about changes. A used-up exposure limit does not end
    /// them: the device still takes a candidate, and an apply with a signed approval.
    /// So the rows below have to be looked at as well.
    pub fn deciding(&self) -> &Self {
        match self {
            Self::WriteBlocked {
                block: WriteBlock::UnconfirmedBudget,
                below,
            } => below,
            other => other,
        }
    }
}

/// Compare what a device reports with what Core has on record. The first match wins.
///
/// A device that is new to Core counts as known at generation 0, so whatever it has
/// confirmed is adopted by row 6 and nothing is pushed to it.
pub fn reconcile(record: &DeviceRecord, core_id: &Uuid, status: &Status) -> Finding {
    let found = KnownConfig::from(&status.revision);
    let known = record.known.clone().unwrap_or_else(|| KnownConfig {
        store_epoch: found.store_epoch.clone(),
        generation: Generation::MIN,
        digest: None,
    });
    if known.store_epoch != found.store_epoch {
        return Finding::StoreReplaced {
            known: known.store_epoch,
            found: found.store_epoch,
        };
    }
    let below = without_block(record, core_id, status, &known, &found);
    match status.write_block {
        Some(block) => Finding::WriteBlocked {
            block,
            below: Box::new(below),
        },
        None => below,
    }
}

fn without_block(
    record: &DeviceRecord,
    core_id: &Uuid,
    status: &Status,
    known: &KnownConfig,
    found: &KnownConfig,
) -> Finding {
    if let Some(open) = &status.open_transaction {
        let transaction_id = open.transaction_id.clone();
        if record.unfinished(&transaction_id).is_some() {
            return Finding::OwnTransaction { transaction_id };
        }
        let owner = if open.principal == Principal::LocalAdmin.to_string() {
            Owner::Local
        } else if open.principal == Principal::Core(core_id.clone()).to_string() {
            Owner::ThisCore
        } else {
            Owner::Foreign
        };
        return Finding::UnknownTransaction {
            transaction_id,
            owner,
        };
    }
    let (from, to) = (known.generation, found.generation);
    if known == found {
        Finding::InSync
    } else if to > from && !record.diverged {
        Finding::DeviceAhead {
            known: from,
            confirmed: to,
        }
    } else {
        Finding::Diverged {
            known: from,
            confirmed: to,
        }
    }
}
