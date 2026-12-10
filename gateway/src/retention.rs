//! Bounded retention of idempotency receipts (`receipts/`) and change records
//! (`changes/`).
//!
//! A pass runs in the root helper on request of the API server's background
//! timer, never on the submit, confirm or rollback path, and never through
//! a helper slot a decision could need. It is built so that it can only
//! ever keep too much:
//!
//! - The scan (directory listings, every record and receipt) runs without
//!   the protocol lock. Under the lock a pass only re-reads and deletes a
//!   small batch of candidates by path, and it only takes the lock when it
//!   is free (`try_lock`), so a submit, confirm or rollback never waits
//!   for it. No directory is listed while the lock is held.
//! - The whole batch is re-checked under the lock before anything is
//!   deleted: every candidate receipt and record is re-read by path, the
//!   live status is recomputed, and both directory stamps must match the
//!   scan, so a receipt or record created after the scan (for example a
//!   fresh decision receipt naming a candidate record) aborts the pass.
//!   Any error or mismatch deletes nothing.
//! - Age comes only from the boot-scoped clock (`CLOCK_BOOTTIME` plus the
//!   kernel boot id) stamped into the receipt on every write, most
//!   recently when its reply was published. A receipt from another boot,
//!   without a stamp, or stamped "in the future" is kept. Wall time and
//!   file mtime are never read.
//! - Only finished receipts (with a reply) at least
//!   [`IDEMPOTENCY_RETENTION_SECONDS`] old are deleted. A change record
//!   goes only together with every receipt that names it, when its live
//!   status is final. The record is deleted before its receipts, so an
//!   interrupted pass leaves receipts that still replay.
//! - Generations, their metadata and the confirmed export queue are never
//!   touched; only validated `<id>.json` names in `receipts/` and
//!   `changes/` are removed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::changes::{
    self, change_file, receipt_path, valid_id, Receipt, IDEMPOTENCY_RETENTION_SECONDS,
};
use crate::store::Store;

/// Receipts a pass deletes at most (each with its record, if any).
pub const BATCH: usize = 64;

/// A boot-scoped instant: kernel boot id and whole seconds of
/// `CLOCK_BOOTTIME`. Stamps are rounded up and "now" is rounded down, so a
/// computed age never exceeds the real one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootStamp {
    pub boot_id: String,
    pub seconds: u64,
}

impl BootStamp {
    /// Stamp for a write (rounded up), or `None` without a readable clock.
    pub fn now() -> Option<Self> {
        let (boot_id, secs, nanos) = boot_clock()?;
        Some(BootStamp {
            boot_id,
            seconds: secs.checked_add(u64::from(nanos > 0))?,
        })
    }

    /// "Now" for an age comparison (rounded down).
    pub fn now_floor() -> Option<Self> {
        let (boot_id, seconds, _) = boot_clock()?;
        Some(BootStamp { boot_id, seconds })
    }

    /// Provably at least `seconds` old at `now`: same boot, and the boot
    /// clock advanced by at least that much since the stamp.
    pub fn older_than(&self, now: &BootStamp, seconds: u64) -> bool {
        self.boot_id == now.boot_id
            && now
                .seconds
                .checked_sub(self.seconds)
                .is_some_and(|age| age >= seconds)
    }
}

#[cfg(target_os = "linux")]
fn boot_clock() -> Option<(String, u64, u32)> {
    let boot_id = crate::apply::boot_id()?;
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return None;
    }
    let secs = u64::try_from(ts.tv_sec).ok()?;
    let nanos = u32::try_from(ts.tv_nsec).ok()?;
    Some((boot_id, secs, nanos))
}

#[cfg(not(target_os = "linux"))]
fn boot_clock() -> Option<(String, u64, u32)> {
    None
}

/// Result of one pass. `skipped` names why nothing (more) was deleted.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub receipts_deleted: usize,
    pub changes_deleted: usize,
    /// More candidates were left for the next pass.
    pub more: bool,
    pub skipped: Option<String>,
}

/// One pass with the live boot clock.
pub fn prune(store: &Store) -> Outcome {
    prune_at(store, BootStamp::now_floor())
}

/// One pass at boot-scoped time `now` (`None`: no clock, keep everything).
pub fn prune_at(store: &Store, now: Option<BootStamp>) -> Outcome {
    prune_inner(store, now, &|| {})
}

/// A pass with a hook between the scan and the locked delete, so tests can
/// act out a writer racing the pass.
#[doc(hidden)]
pub fn prune_at_with_hook(store: &Store, now: Option<BootStamp>, hook: &dyn Fn()) -> Outcome {
    prune_inner(store, now, hook)
}

fn prune_inner(store: &Store, now: Option<BootStamp>, hook: &dyn Fn()) -> Outcome {
    let mut outcome = Outcome::default();
    if let Err(reason) = pass(store, now, hook, &mut outcome) {
        outcome.skipped = Some(reason);
    }
    outcome
}

/// Change statuses that no longer move.
fn is_final(status: &str) -> bool {
    matches!(status, "confirmed" | "rolled_back" | "failed" | "no_change")
}

/// `<id>.json` entries of a store directory; a missing directory is empty.
/// Temp files and anything else are ignored.
fn list_ids(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("listing {}: {e}", dir.display())),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("listing {}: {e}", dir.display()))?;
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|s| valid_id(s))
        {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

/// Directory identity without listing it: modification time and length.
/// Creating, renaming or removing an entry changes at least one of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct DirStamp {
    modified: SystemTime,
    len: u64,
}

fn dir_stamp(dir: &Path) -> Result<Option<DirStamp>, String> {
    match std::fs::metadata(dir) {
        Ok(meta) => Ok(Some(DirStamp {
            modified: meta
                .modified()
                .map_err(|e| format!("stat {}: {e}", dir.display()))?,
            len: meta.len(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("stat {}: {e}", dir.display())),
    }
}

fn read_receipt(store: &Store, id: &str) -> Result<Receipt, String> {
    let bytes = std::fs::read(receipt_path(store, id)).map_err(|e| format!("receipt {id}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("receipt {id}: {e}"))
}

fn read_record_bytes(store: &Store, id: &str) -> Result<Vec<u8>, String> {
    std::fs::read(change_file(store, id)).map_err(|e| format!("change {id}: {e}"))
}

/// Live status of a change record, as `getChange` reports it.
fn live_status(store: &Store, id: &str) -> Result<String, String> {
    let change = changes::get(store, id).map_err(|e| format!("change {id}: {}", e.message))?;
    Ok(change["status"].as_str().unwrap_or_default().to_owned())
}

/// Changes a receipt names: its `change_id`, and the `id` of a change in its
/// reply. `None`: an intent written before receipts named their change, so
/// it may refer to any record.
fn references(receipt: &Receipt) -> Option<BTreeSet<String>> {
    let mut refs = BTreeSet::new();
    if let Some(id) = &receipt.change_id {
        refs.insert(id.clone());
    }
    match &receipt.reply {
        Some(reply) => {
            if let Some(id) = reply.body.get("id").and_then(Value::as_str) {
                refs.insert(id.to_owned());
            }
        }
        None if receipt.change_id.is_none() => return None,
        None => {}
    }
    Some(refs)
}

fn finished_and_old(receipt: &Receipt, now: &BootStamp) -> bool {
    receipt.reply.is_some()
        && receipt
            .written
            .as_ref()
            .is_some_and(|w| w.older_than(now, IDEMPOTENCY_RETENTION_SECONDS))
}

struct Candidate {
    receipt_id: String,
    change_id: Option<String>,
    written: Option<BootStamp>,
    /// Record deleted with this batch, if this receipt names one that goes.
    record: Option<String>,
}

fn pass(
    store: &Store,
    now: Option<BootStamp>,
    hook: &dyn Fn(),
    outcome: &mut Outcome,
) -> Result<(), String> {
    let now = now.ok_or("boot clock unavailable")?;
    let receipts_dir = store.dir().join("receipts");
    let changes_dir = store.dir().join("changes");

    // ---- Scan, without the protocol lock.
    let receipts_before = dir_stamp(&receipts_dir)?;
    let changes_before = dir_stamp(&changes_dir)?;

    // Records first: a confirm or rollback writes its receipt (under the
    // protocol lock) before its decision can make the change final. A record
    // seen final here therefore has every receipt that decided it on disk
    // before the receipt listing below starts.
    let mut records = BTreeSet::new();
    let mut final_records = BTreeSet::new();
    let mut record_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for id in list_ids(&changes_dir)? {
        record_bytes.insert(id.clone(), read_record_bytes(store, &id)?);
        if is_final(&live_status(store, &id)?) {
            final_records.insert(id.clone());
        }
        records.insert(id);
    }

    // Receipts: every one must parse, or nothing is deleted.
    let mut referenced_by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unattributed = false;
    let mut eligible: BTreeMap<String, Receipt> = BTreeMap::new();
    for id in list_ids(&receipts_dir)? {
        let receipt = read_receipt(store, &id)?;
        match references(&receipt) {
            Some(refs) => {
                for change in refs {
                    referenced_by.entry(change).or_default().insert(id.clone());
                }
            }
            None => unattributed = true,
        }
        if finished_and_old(&receipt, &now) {
            eligible.insert(id, receipt);
        }
    }

    // Anything created or removed while scanning invalidates the scan.
    if dir_stamp(&receipts_dir)? != receipts_before || dir_stamp(&changes_dir)? != changes_before {
        return Err("store changed during the retention scan".into());
    }

    // A record may go only when final, named by no receipt outside the
    // eligible set, and not possibly named by an unattributed intent.
    let record_deletable = |id: &str| {
        !unattributed
            && final_records.contains(id)
            && referenced_by
                .get(id)
                .is_some_and(|by| !by.is_empty() && by.iter().all(|r| eligible.contains_key(r)))
    };
    let mut candidates: Vec<Candidate> = Vec::new();
    for (id, receipt) in &eligible {
        let refs = references(receipt).unwrap_or_default();
        // A receipt whose record has to stay is kept with it.
        if refs
            .iter()
            .any(|change| records.contains(change) && !record_deletable(change))
        {
            continue;
        }
        candidates.push(Candidate {
            receipt_id: id.clone(),
            change_id: receipt.change_id.clone(),
            written: receipt.written.clone(),
            record: refs
                .into_iter()
                .find(|change| records.contains(change) && record_deletable(change)),
        });
    }
    if candidates.is_empty() {
        return Ok(());
    }
    outcome.more = candidates.len() > BATCH;
    candidates.truncate(BATCH);
    // A record goes only when every receipt naming it is in this batch.
    let in_batch: BTreeSet<&str> = candidates.iter().map(|c| c.receipt_id.as_str()).collect();
    let split: BTreeSet<String> = candidates
        .iter()
        .filter_map(|c| c.record.clone())
        .filter(|record| {
            referenced_by
                .get(record)
                .is_some_and(|by| by.iter().any(|r| !in_batch.contains(r.as_str())))
        })
        .collect();
    if !split.is_empty() {
        candidates.retain(|c| c.record.as_ref().is_none_or(|r| !split.contains(r)));
        if candidates.is_empty() {
            return Ok(());
        }
    }
    let mut records_to_delete: Vec<String> = candidates
        .iter()
        .filter_map(|c| c.record.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    records_to_delete.sort();

    hook();

    // ---- Delete, under the protocol lock, only if it is free right now.
    let Some(_lock) = changes::try_lock(store).map_err(|e| format!("protocol lock: {e}"))? else {
        return Err("a gateway write holds the protocol lock".into());
    };

    // Full re-check of the batch before any delete. No listing here: the
    // directory stamps prove no receipt or record appeared after the scan,
    // and every candidate is re-read by path.
    if dir_stamp(&receipts_dir)? != receipts_before || dir_stamp(&changes_dir)? != changes_before {
        return Err("store changed since the retention scan".into());
    }
    for candidate in &candidates {
        let receipt = read_receipt(store, &candidate.receipt_id)?;
        if receipt.change_id != candidate.change_id
            || receipt.written != candidate.written
            || !finished_and_old(&receipt, &now)
        {
            return Err(format!(
                "receipt {} changed since the retention scan",
                candidate.receipt_id
            ));
        }
    }
    for record in &records_to_delete {
        if read_record_bytes(store, record)? != record_bytes[record]
            || !is_final(&live_status(store, record)?)
        {
            return Err(format!("change {record} changed since the retention scan"));
        }
    }

    // Records first: an interrupted pass leaves receipts that still replay,
    // and the next pass deletes those receipts on their own.
    for record in &records_to_delete {
        remove(&change_file(store, record))?;
        outcome.changes_deleted += 1;
    }
    for candidate in &candidates {
        remove(&receipt_path(store, &candidate.receipt_id))?;
        outcome.receipts_deleted += 1;
    }
    Ok(())
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("removing {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(boot: &str, seconds: u64) -> BootStamp {
        BootStamp {
            boot_id: boot.into(),
            seconds,
        }
    }

    #[test]
    fn age_needs_the_same_boot_and_a_forward_clock() {
        let then = stamp("a", 1000);
        assert!(!then.older_than(&stamp("a", 1000 + 86399), 86400));
        assert!(then.older_than(&stamp("a", 1000 + 86400), 86400));
        assert!(!then.older_than(&stamp("b", u64::MAX), 86400));
        assert!(!then.older_than(&stamp("a", 10), 0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_clock_rounds_conservatively() {
        let floor = BootStamp::now_floor().unwrap();
        let stamp = BootStamp::now().unwrap();
        assert_eq!(floor.boot_id, stamp.boot_id);
        assert!(stamp.seconds >= floor.seconds);
    }
}
