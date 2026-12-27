//! Revert cleanup. Linux reports conntrack start times in CLOCK_REALTIME nanoseconds.
//! Realtime is only used to interpret those timestamps, never for transaction deadlines.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::time::Instant;

use routerd_protocol::common::Uuid;
use routerd_protocol::{ErrorCode, ProtocolError};
use roxmltree::Document;
use serde::{Deserialize, Serialize};

use crate::system::{ProbeError, ReadCommand, SystemFile, SystemProbe};
use crate::write::command::{CommandRunner, ConntrackFamily, WriteCommand};
use crate::write::target::{self, TargetRoot};
use crate::write::STEP_LIMIT;

use super::error;

const RECEIPT: &str = "/run/panoptikon-routerd/firewall/conntrack.json";
/// Allow scheduling jitter between the two clock reads. A larger step invalidates the cutoff.
const CLOCK_TOLERANCE_NS: u64 = 1_000_000;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Stamp {
    realtime: u64,
    boottime: u64,
}

impl Stamp {
    fn sample(system: &impl SystemProbe) -> Option<Self> {
        let (realtime, boottime) = system.conntrack_clock()?;
        Some(Self { realtime, boottime })
    }

    fn continuous_to(self, later: Self) -> bool {
        self.realtime
            .checked_sub(self.boottime)
            .zip(later.realtime.checked_sub(later.boottime))
            .is_some_and(|(before, after)| {
                later.boottime >= self.boottime
                    && later.realtime >= self.realtime
                    && after.abs_diff(before) <= CLOCK_TOLERANCE_NS
            })
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    transaction: Uuid,
    start: Option<Stamp>,
    cleanup: Option<Cleanup>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Cleanup {
    Flush,
    Range { from: u64, through: u64 },
}

impl Cleanup {
    fn range(start: Stamp, end: Stamp) -> Self {
        Self::Range {
            from: start.realtime.saturating_sub(CLOCK_TOLERANCE_NS),
            through: end.realtime.saturating_add(CLOCK_TOLERANCE_NS),
        }
    }
}

enum ReceiptFile {
    Missing,
    Corrupt,
    Valid(Receipt),
}

fn malformed() -> ProtocolError {
    error(
        ErrorCode::ApplyFailed,
        "the conntrack dump is incomplete or malformed",
    )
}

fn child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    tag: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    parent.children().find(|node| node.has_tag_name(tag))
}

fn read(target: &TargetRoot) -> Result<ReceiptFile, ProtocolError> {
    match target::read(&target.at(RECEIPT)) {
        Ok(None) => Ok(ReceiptFile::Missing),
        Ok(Some(text)) => {
            Ok(serde_json::from_str(&text).map_or(ReceiptFile::Corrupt, ReceiptFile::Valid))
        }
        Err(fault)
            if matches!(
                fault.kind(),
                ErrorKind::InvalidData | ErrorKind::FileTooLarge
            ) =>
        {
            Ok(ReceiptFile::Corrupt)
        }
        Err(_) => Err(error(
            ErrorCode::ApplyFailed,
            "the conntrack receipt cannot be read",
        )),
    }
}

fn save(target: &TargetRoot, receipt: &Receipt) -> Result<(), ProtocolError> {
    let text = serde_json::to_string(receipt).map_err(|_| {
        error(
            ErrorCode::Internal,
            "the conntrack receipt cannot be encoded",
        )
    })?;
    target::replace(&target.at(RECEIPT), &text).map_err(|_| {
        error(
            ErrorCode::ApplyFailed,
            "the conntrack receipt cannot be saved",
        )
    })
}

fn clear(target: &TargetRoot) -> Result<(), ProtocolError> {
    target::remove(&target.at(RECEIPT)).map_err(|_| {
        error(
            ErrorCode::ApplyFailed,
            "the conntrack receipt cannot be cleared",
        )
    })
}

pub(super) fn confirmed(target: &TargetRoot, transaction: &Uuid) {
    if matches!(read(target), Ok(ReceiptFile::Valid(receipt)) if receipt.transaction == *transaction)
    {
        let _ = clear(target);
    }
}

fn timestamps(system: &impl SystemProbe) -> Result<bool, ProtocolError> {
    match system.read(SystemFile::ConntrackTimestamp) {
        Ok(text) if text.trim() == "1" => Ok(true),
        Ok(text) if text.trim() == "0" => Ok(false),
        Err(ProbeError::Missing(_)) => Ok(false),
        Ok(_) => Err(malformed()),
        Err(fault) => Err(fault.into()),
    }
}

/// Write before nft starts. A guard that takes over after the kernel committed but before
/// the process returned uses the same receipt. A second step of the transaction cannot
/// move its watermark.
pub(super) fn arm(
    target: &TargetRoot,
    system: &impl SystemProbe,
    transaction: &Uuid,
) -> Result<(), ProtocolError> {
    if matches!(read(target)?, ReceiptFile::Valid(receipt) if receipt.transaction == *transaction) {
        return Ok(());
    }
    let start = timestamps(system)?.then(|| Stamp::sample(system)).flatten();
    save(
        target,
        &Receipt {
            transaction: transaction.clone(),
            start,
            cleanup: None,
        },
    )
}

fn select(text: &str, from: u64, through: u64) -> Result<Option<BTreeSet<u32>>, ProtocolError> {
    let mut ids = BTreeSet::new();
    // conntrack emits no XML at all for an empty dump.
    if text.trim().is_empty() {
        return Ok(Some(ids));
    }
    let listing = Document::parse(text).map_err(|_| malformed())?;
    let root = listing.root_element();
    if !root.has_tag_name("conntrack") {
        return Err(malformed());
    }
    let mut untimed = false;
    for flow in root.children().filter(roxmltree::Node::is_element) {
        if !flow.has_tag_name("flow") {
            return Err(malformed());
        }
        let metadata = flow
            .children()
            .find(|node| {
                node.has_tag_name("meta") && node.attribute("direction") == Some("independent")
            })
            .ok_or_else(malformed)?;
        let id: u32 = child(metadata, "id")
            .and_then(|node| node.text())
            .and_then(|value| value.parse().ok())
            .ok_or_else(malformed)?;
        let start = child(metadata, "timestamp").and_then(|node| child(node, "start"));
        match start {
            None => untimed = true,
            Some(start) => {
                let start: u64 = start
                    .text()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(malformed)?;
                if (from..=through).contains(&start) {
                    ids.insert(id);
                }
            }
        }
    }
    Ok((!untimed).then_some(ids))
}

pub(super) fn cleanup(
    target: &TargetRoot,
    system: &impl SystemProbe,
    runner: &impl CommandRunner,
    transaction: Option<&Uuid>,
) -> Result<(), ProtocolError> {
    let deadline = Instant::now() + STEP_LIMIT;
    let run = |command| {
        runner
            .run(command, deadline.saturating_duration_since(Instant::now()))
            .map_err(|fault| error(ErrorCode::ApplyFailed, fault.describe(None)))
    };
    let mut receipt = match read(target)? {
        ReceiptFile::Missing => return Ok(()),
        ReceiptFile::Corrupt => {
            run(WriteCommand::FlushConntrack)?;
            return clear(target);
        }
        ReceiptFile::Valid(receipt) => receipt,
    };
    if transaction.is_some_and(|transaction| receipt.transaction != *transaction) {
        return Ok(());
    }
    let operation = match (transaction, receipt.cleanup) {
        // With a damaged transaction record there is no safe attribution. A full flush
        // removes flows that could have been admitted by the unconfirmed firewall.
        (None, _) => Cleanup::Flush,
        (Some(_), Some(operation)) => operation,
        (Some(_), None) => {
            let range = receipt
                .start
                .zip(Stamp::sample(system))
                .filter(|(start, end)| start.continuous_to(*end));
            match range {
                Some((start, end)) if timestamps(system)? => Cleanup::range(start, end),
                _ => Cleanup::Flush,
            }
        }
    };
    if receipt.cleanup != Some(operation) {
        receipt.cleanup = Some(operation);
        save(target, &receipt)?;
    }
    let ids = match operation {
        Cleanup::Flush => None,
        Cleanup::Range { from, through } => select_families(system, deadline, from, through)?,
    };
    if let Some(ids) = ids {
        for (family, id) in ids {
            run(WriteCommand::DeleteConntrack(family, id))?;
        }
    } else {
        if !matches!(operation, Cleanup::Flush) {
            receipt.cleanup = Some(Cleanup::Flush);
            save(target, &receipt)?;
        }
        run(WriteCommand::FlushConntrack)?;
    }
    clear(target)
}

type FlowIds = Vec<(ConntrackFamily, u32)>;

fn select_families(
    system: &impl SystemProbe,
    deadline: Instant,
    from: u64,
    through: u64,
) -> Result<Option<FlowIds>, ProtocolError> {
    let ipv6 = match system.read(SystemFile::Ipv6Addresses) {
        Ok(_) => true,
        Err(ProbeError::Missing(_)) => false,
        Err(fault) => return Err(fault.into()),
    };
    let families = [(ConntrackFamily::V4, ReadCommand::ConntrackV4)]
        .into_iter()
        .chain(ipv6.then_some((ConntrackFamily::V6, ReadCommand::ConntrackV6)));
    let mut ids = Vec::new();
    for (family, command) in families {
        let listing = system.run_until(command, deadline)?;
        let Some(selected) = select(&listing, from, through)? else {
            return Ok(None);
        };
        ids.extend(selected.into_iter().map(|id| (family, id)));
    }
    Ok(Some(ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_dump_limits_deletion_to_the_reverted_window() {
        let flow = |id, start| {
            format!(
            "<flow><meta direction=\"independent\"><id>{id}</id><timestamp><start>{start}</start></timestamp></meta></flow>"
        )
        };
        let entries: String = [(1, 99), (2, 100), (3, 149), (4, 150), (5, 151)]
            .into_iter()
            .map(|(id, start)| flow(id, start))
            .collect();
        let dump = format!("<conntrack>{entries}</conntrack>");
        assert_eq!(
            select(&dump, 100, 150).unwrap(),
            Some(BTreeSet::from([2, 3, 4]))
        );
        assert_eq!(select("", 100, 150).unwrap(), Some(BTreeSet::new()));
        assert!(select("<conntrack><flow/></conntrack>", 100, 150).is_err());
        assert!(select("<conntrack>", 100, 150).is_err());
        let untimed =
            "<conntrack><flow><meta direction=\"independent\"><id>1</id></meta></flow></conntrack>";
        assert!(select(untimed, 100, 150).unwrap().is_none());
    }

    #[test]
    fn cutoff_includes_flows_within_clock_tolerance_at_both_ends() {
        let start = Stamp {
            realtime: 10_000_000_000,
            boottime: 1_000_000_000,
        };
        let end = Stamp {
            realtime: 11_000_000_000,
            boottime: 2_000_000_000,
        };
        let lower = start.realtime - CLOCK_TOLERANCE_NS;
        let upper = end.realtime + CLOCK_TOLERANCE_NS;
        let entries: String = [(1, lower - 1), (2, lower), (3, upper), (4, upper + 1)]
            .into_iter()
            .map(|(id, timestamp)| format!(
                "<flow><meta direction=\"independent\"><id>{id}</id><timestamp><start>{timestamp}</start></timestamp></meta></flow>"
            ))
            .collect();
        let Cleanup::Range { from, through } = Cleanup::range(start, end) else {
            panic!("expected a timestamp range");
        };
        let dump = format!("<conntrack>{entries}</conntrack>");
        assert_eq!(
            select(&dump, from, through).unwrap(),
            Some(BTreeSet::from([2, 3]))
        );
    }

    #[test]
    fn a_clock_step_cannot_supply_a_selective_cutoff() {
        let start = Stamp {
            realtime: 10_000_000_000,
            boottime: 1_000_000_000,
        };
        assert!(start.continuous_to(Stamp {
            realtime: 11_000_000_000,
            boottime: 2_000_000_000
        }));
        assert!(!start.continuous_to(Stamp {
            realtime: 9_000_000_000,
            boottime: 2_000_000_000
        }));
        assert!(!start.continuous_to(Stamp {
            realtime: 12_000_000_000,
            boottime: 2_000_000_000
        }));
    }
}
