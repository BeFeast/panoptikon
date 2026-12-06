//! Bounded retention of idempotency receipts (`receipts/`) and change records
//! (`changes/`).
//!
//! A pass runs in the root helper on request of the API server's background
//! timer, never on the submit, confirm or rollback path. It is built so that
//! it can only ever keep too much:
//!
//! - The scan (directory listings, every record and receipt) runs without
//!   the protocol lock. Under the lock a pass only re-reads and deletes a
//!   small batch of candidates by path, and it only takes the lock when it is
//!   free (`try_lock`), so a submit, confirm or rollback never waits for it.
//! - Any error (a failed listing, an unreadable or corrupt receipt or record,
//!   no clock) skips the whole pass before anything is deleted. Nothing is
//!   ever called unreferenced from a partial read.
//! - Age comes only from the boot-scoped clock (`CLOCK_BOOTTIME` plus the
//!   kernel boot id) stamped into the receipt on every write. A receipt from
//!   another boot, without a stamp, or stamped "in the future" is kept.
//! - Only finished receipts (with a reply) at least
//!   [`IDEMPOTENCY_RETENTION_SECONDS`] old are deleted. A change record goes
//!   only together with its own submit receipt, when its live status is
//!   final and no other receipt (a confirm or rollback) names it. A submit
//!   receipt whose record has to stay is kept with it.
//! - Generations, their metadata and the confirmed export queue are never
//!   touched; only validated `<id>.json` names in `receipts/` and `changes/`
//!   are removed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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
    let mut outcome = Outcome::default();
    if let Err(reason) = pass(store, now, &mut outcome) {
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

fn read_receipt(store: &Store, id: &str) -> Result<Receipt, String> {
    let bytes = std::fs::read(receipt_path(store, id)).map_err(|e| format!("receipt {id}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("receipt {id}: {e}"))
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

fn pass(store: &Store, now: Option<BootStamp>, outcome: &mut Outcome) -> Result<(), String> {
    let now = now.ok_or("boot clock unavailable")?;

    // ---- Scan, without the protocol lock.
    //
    // Records first: a confirm or rollback writes its receipt (under the
    // protocol lock) before its decision can make the change final. A record
    // seen final here therefore has every receipt that decided it on disk
    // before the receipt listing below starts.
    let mut records = BTreeSet::new();
    let mut final_records = BTreeSet::new();
    for id in list_ids(&store.dir().join("changes"))? {
        if is_final(&live_status(store, &id)?) {
            final_records.insert(id.clone());
        }
        records.insert(id);
    }

    // Receipts: every one must parse, or nothing is deleted.
    let mut referenced_by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unattributed = false;
    let mut old = Vec::new();
    for id in list_ids(&store.dir().join("receipts"))? {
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
            old.push((id, receipt.change_id, receipt.written));
        }
    }

    // A record may go only with its own receipt, when final and named by no
    // other receipt. A receipt whose record has to stay is kept too.
    let record_deletable = |id: &str| {
        !unattributed
            && final_records.contains(id)
            && referenced_by
                .get(id)
                .is_none_or(|by| by.iter().all(|r| r == id))
    };
    let mut candidates = Vec::new();
    for (id, change_id, written) in old {
        let has_record = records.contains(&id);
        if has_record && !record_deletable(&id) {
            continue;
        }
        candidates.push((id, has_record, change_id, written));
    }
    if candidates.is_empty() {
        return Ok(());
    }
    outcome.more = candidates.len() > BATCH;
    candidates.truncate(BATCH);

    // ---- Delete, under the protocol lock, only if it is free right now.
    let Some(_lock) = changes::try_lock(store).map_err(|e| format!("protocol lock: {e}"))? else {
        return Err("a gateway write holds the protocol lock".into());
    };
    for (id, has_record, change_id, written) in candidates {
        // Cheap per-file re-checks: the receipt is unchanged (a rewrite
        // carries a fresh stamp) and still finished and old.
        let receipt = read_receipt(store, &id)?;
        if receipt.change_id != change_id
            || receipt.written != written
            || !finished_and_old(&receipt, &now)
        {
            continue;
        }
        let record = change_file(store, &id);
        if has_record {
            match std::fs::symlink_metadata(&record) {
                Ok(_) => {
                    if !is_final(&live_status(store, &id)?) {
                        continue;
                    }
                    remove(&record)?;
                    outcome.changes_deleted += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("change {id}: {e}")),
            }
        } else if record.symlink_metadata().is_ok() {
            // A record appeared after the scan: decide next pass.
            continue;
        }
        remove(&receipt_path(store, &id))?;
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
