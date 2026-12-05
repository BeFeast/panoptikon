//! Durable Gateway change receipts. The apply engine owns generation numbering
//! and decisions. The protocol owns request identity and replay.

use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::import::sha256_hex;
use crate::model::DesiredState;
use crate::privileged;
use crate::store::{
    self, ApplyRequest, ChangeSource, Decision, GenStatus, SResult, Store, StoreError,
};

const CONTRACT_VERSION: &str = "1.1.0";

/// Seconds a write stays replayable after its original response
/// (advertised as `idempotency_retention_seconds`). See [`prune`] for how
/// receipts are kept at least this long.
pub const IDEMPOTENCY_RETENTION_SECS: u64 = 86_400;

/// Receipts always kept, newest first by creation order, whatever their
/// age. Far above a day of realistic writes on one gateway, so the count
/// alone keeps the replay window; the boot-clock floor in [`prune`] is a
/// second guard.
pub const RETAINED_RECEIPTS: usize = 2_000;

/// Hard cap on stored receipts. Beyond it the oldest finished receipts go
/// even when their age cannot be proven (stamp from an earlier boot, or
/// none), so the directory stays bounded across reboots.
pub const MAX_RECEIPTS: usize = 4 * RETAINED_RECEIPTS;

/// Files one [`prune`] pass removes at most.
pub const PRUNE_BATCH: usize = 64;

/// Change records kept past the retention window, newest first. Older
/// finished records are pruned; generations, their metadata and the
/// confirmed export queue are never touched.
pub const RETAINED_CHANGES: usize = 500;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChangeRequest {
    ApplyDesiredState {
        state: Box<DesiredState>,
        confirm_timeout_seconds: Option<u64>,
    },
    RestoreGeneration {
        generation: u64,
        confirm_timeout_seconds: Option<u64>,
    },
    RestartService {
        service: String,
    },
    UpdateDdns,
}

impl ChangeRequest {
    fn name(&self) -> &'static str {
        match self {
            Self::ApplyDesiredState { .. } => "apply_desired_state",
            Self::RestoreGeneration { .. } => "restore_generation",
            Self::RestartService { .. } => "restart_service",
            Self::UpdateDdns => "update_ddns",
        }
    }

    fn modifies_state(&self) -> bool {
        matches!(
            self,
            Self::ApplyDesiredState { .. } | Self::RestoreGeneration { .. }
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub location: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    fingerprint: String,
    reply: Option<Reply>,
    /// The change this receipt is about: the change a submit created
    /// (fresh for every receipt, so a key used again after its receipt was
    /// pruned never gets an old change id), or the change a decision
    /// targets. Absent in receipts of older versions: a submit's change id
    /// was then the receipt id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change_id: Option<String>,
    /// Creation order ([`next_sequence`]); 0 in receipts of older versions.
    #[serde(default)]
    seq: u64,
    /// Boot clock at the last write; `None` if it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written: Option<BootStamp>,
}

/// A point on the boot clock: `CLOCK_BOOTTIME` seconds (`/proc/uptime`,
/// counts suspend, unaffected by wall-clock changes) within one boot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct BootStamp {
    boot_id: String,
    uptime: f64,
}

/// The boot clock now, or `None` when it cannot be read. Read strictly:
/// no fallback to the wall clock.
fn boot_clock() -> Option<BootStamp> {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let boot_id = boot_id.trim().to_string();
    (!boot_id.is_empty() && uptime.is_finite() && uptime >= 0.0)
        .then_some(BootStamp { boot_id, uptime })
}

/// Whether a receipt last written at `written` is provably older than the
/// retention window: only within the same boot. Anything else is doubt.
fn provably_expired(written: Option<&BootStamp>, now: &BootStamp) -> bool {
    written.is_some_and(|w| {
        w.boot_id == now.boot_id && now.uptime - w.uptime >= IDEMPOTENCY_RETENTION_SECS as f64
    })
}

pub fn capabilities() -> Value {
    json!({
        "contract_version": CONTRACT_VERSION,
        "modules": [{
            "id": "gateway",
            "operations": ["getCapabilities", "getStatus", "getDesiredState", "dryRun",
                "submitChange", "getChange", "listChanges", "confirmChange", "rollbackChange",
                "listGenerations", "getGeneration", "listConfirmedExports", "getAudit",
                "listDnsHosts", "getDnsHost", "listDnsZones", "listDomainOverrides",
                "getDnsSettings", "getDhcpScope", "listDhcpReservations", "listDhcpLeases",
                "listPortForwards", "getOutboundNat", "getRuleset", "getConntrack", "getArp",
                "getDdns", "getLogs", "diagPing", "diagTraceroute", "diagDns",
                "apply_desired_state", "restore_generation", "restart_service", "update_ddns"],
            "limits": {
                "idempotency_retention_seconds": IDEMPOTENCY_RETENTION_SECS,
                "confirm_timeout_min_seconds": store::MIN_CONFIRM_TIMEOUT,
                "confirm_timeout_max_seconds": store::MAX_CONFIRM_TIMEOUT,
                "confirm_timeout_default_seconds": store::DEFAULT_CONFIRM_TIMEOUT,
                "max_concurrent_changes": 1
            }
        }]
    })
}

pub fn error_body(error: &StoreError) -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!(
        "{:x}-{:x}-{:x}",
        store::now(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    json!({
        "code": error.error,
        "error": error.error,
        "message": error.message,
        "details": error.details,
        "source": "gateway",
        "retryable": matches!(error.error.as_str(), "timeout" | "unavailable" | "change_in_progress"),
        "request_id": id
    })
}

fn write(store: &Store, path: PathBuf, data: &impl Serialize) -> SResult<()> {
    store.write(
        &path,
        &serde_json::to_vec(data).map_err(|e| StoreError::internal(e.into()))?,
    )?;
    Ok(())
}

fn read(path: PathBuf) -> SResult<Option<Value>> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(
            serde_json::from_slice(&data).map_err(|e| StoreError::internal(e.into()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StoreError::internal(e.into())),
    }
}

fn lock(store: &Store) -> SResult<File> {
    std::fs::create_dir_all(store.dir()).map_err(|e| StoreError::internal(e.into()))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.dir().join("protocol.lock"))
        .map_err(|e| StoreError::internal(e.into()))?;
    // Writes are short; the previous request often still holds the lock for
    // its receipt and export steps when the next one (e.g. a confirm right
    // after a submit) arrives. Wait briefly before reporting a conflict.
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(StoreError::new(
                    409,
                    "change_in_progress",
                    "A gateway write is already in progress.",
                ))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(StoreError::internal(e.into())),
        }
    }
}

/// How long a write waits for the protocol lock before answering 409.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

fn key_id(caller: &store::Caller, key: &str) -> SResult<String> {
    if !(16..=128).contains(&key.len())
        || !key.as_bytes()[0].is_ascii_alphanumeric()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
    {
        return Err(StoreError::new(
            428,
            "idempotency_key_required",
            "Send a valid Idempotency-Key.",
        ));
    }
    let principal = serde_json::to_vec(&(&caller.by, &caller.actor, key))
        .map_err(|e| StoreError::internal(e.into()))?;
    Ok(format!("chg-{}", sha256_hex(&principal)))
}

fn change_file(store: &Store, id: &str) -> PathBuf {
    store.dir().join("changes").join(format!("{id}.json"))
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("chg-")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        || id
            .strip_prefix("local-")
            .is_some_and(|n| n.parse::<u64>().is_ok())
}

pub fn pending_id(store: &Store, pending: &store::Pending) -> String {
    store
        .load_meta(pending.generation)
        .ok()
        .and_then(|meta| meta.change_id)
        .unwrap_or_else(|| format!("local-{}", pending.generation))
}

pub fn visible_pending(store: &Store) -> Option<store::Pending> {
    let engine = crate::apply::read_state(store.root()).ok()?;
    let n = engine.pending.filter(|_| engine.applied)?;
    let now = store::now();
    let deadline = epoch_deadline(&engine, now)?;
    if let Some(mut pending) = store.pending().filter(|p| p.generation == n) {
        pending.deadline = deadline;
        return Some(pending);
    }
    Some(store::Pending {
        id: n.to_string(),
        generation: n,
        created: now,
        deadline,
        by: "cli:local".into(),
        actor: None,
        source: ChangeSource::Cli,
        state_diff: String::new(),
        rendered_diff: String::new(),
    })
}

fn epoch_deadline(engine: &crate::apply::State, now: u64) -> Option<u64> {
    engine.deadline.map(|deadline| {
        now.saturating_add((deadline - crate::apply::uptime()).ceil().max(0.0) as u64)
    })
}

fn generation_change(store: &Store, id: &str, change: &mut Value) -> SResult<()> {
    let now = store::now();
    let meta = match change["generation"].as_u64() {
        Some(n) => store.load_meta(n).ok(),
        None if matches!(change["status"].as_str(), Some("validating" | "applying")) => {
            store.change_generation(id)
        }
        None => None,
    };
    if let Some(meta) = meta {
        change["generation"] = json!(meta.generation);
        change["status"] = json!(meta.status);
        change["deadline"] = if meta.status == GenStatus::Pending {
            let engine = crate::apply::read_state(store.root())?;
            if engine.pending == Some(meta.generation) {
                if !engine.applied {
                    change["status"] = json!("applying");
                }
                json!(epoch_deadline(&engine, now))
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        if meta.status == GenStatus::Failed && change["failure"].is_null() {
            change["failure"] = error_body(&StoreError::new(
                502,
                "apply_failed",
                "The gateway could not complete the change.",
            ));
        }
        if let Some(pending) = store.pending().filter(|p| p.generation == meta.generation) {
            change["state_diff"] = json!(pending.state_diff);
            change["rendered_diff"] = json!(pending.rendered_diff);
        }
    }
    change["server_time"] = json!(now);
    Ok(())
}

pub fn stage(store: &Store, caller: &store::Caller, pending: &store::Pending) -> SResult<()> {
    if let Some(id) = caller
        .target
        .as_deref()
        .filter(|id| caller.op == "submitChange" && valid_id(id))
    {
        let path = change_file(store, id);
        if let Some(mut change) = read(path.clone())? {
            change["generation"] = json!(pending.generation);
            change["deadline"] = json!(pending.deadline);
            change["state_diff"] = json!(pending.state_diff);
            change["rendered_diff"] = json!(pending.rendered_diff);
            change["status"] = json!("applying");
            change["server_time"] = json!(store::now());
            write(store, path, &change)?;
            // Called under both apply locks, after rollback has been armed
            // and before the generation can become active. Only this
            // submit's own receipt is read (by its path, never a scan), so
            // other receipts cannot fail the apply. An unreadable receipt
            // is quarantined: the apply goes on, only its replay is lost.
            if let Some(receipt_id) = caller.receipt.as_deref() {
                match load_receipt(store, receipt_id) {
                    Ok(Some(mut receipt)) if receipt.change_id.as_deref() == Some(id) => {
                        receipt.reply = Some(accepted(id, change));
                        save_receipt(store, receipt_id, receipt)?;
                    }
                    Ok(_) => {}
                    Err(error) => quarantine(store, receipt_id, &error),
                }
            }
        }
    }
    Ok(())
}

/// Move an unreadable receipt aside (`<id>.json.corrupt`, ignored by every
/// directory walk) and warn.
fn quarantine(store: &Store, id: &str, error: &StoreError) {
    let path = receipt_path(store, id);
    let aside = path.with_extension("json.corrupt");
    match std::fs::rename(&path, &aside) {
        Ok(()) => eprintln!(
            "panoptikon-gw: unreadable receipt moved to {}: {}",
            aside.display(),
            error.message
        ),
        Err(e) => eprintln!(
            "panoptikon-gw: unreadable receipt {} could not be moved aside: {e}",
            path.display()
        ),
    }
}

fn receipt_path(store: &Store, id: &str) -> PathBuf {
    store.dir().join("receipts").join(format!("{id}.json"))
}

fn load_receipt(store: &Store, id: &str) -> SResult<Option<Receipt>> {
    read(receipt_path(store, id))?
        .map(|value| serde_json::from_value(value).map_err(|e| StoreError::internal(e.into())))
        .transpose()
}

/// Write a receipt stamped with the boot clock (no stamp if it cannot be
/// read: such a receipt is only pruned past [`MAX_RECEIPTS`]).
fn save_receipt(store: &Store, id: &str, mut receipt: Receipt) -> SResult<()> {
    receipt.written = boot_clock();
    write(store, receipt_path(store, id), &receipt)
}

/// The change a receipt stands for: its own id in receipts written before
/// change ids were per receipt.
fn receipt_change(id: &str, receipt: &Receipt) -> String {
    receipt.change_id.clone().unwrap_or_else(|| id.to_string())
}

/// A change id never used before on this gateway: random, and checked
/// against the stored records under the protocol lock.
fn fresh_change_id(store: &Store, receipt_id: &str) -> SResult<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let mut nonce = [0u8; 32];
        let random = File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut nonce))
            .is_ok();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seed = json!([
            receipt_id,
            random.then(|| sha256_hex(&nonce)),
            nanos.to_string(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            crate::apply::uptime(),
        ]);
        let id = format!("chg-{}", sha256_hex(seed.to_string().as_bytes()));
        if !change_file(store, &id).exists() && !receipt_path(store, &id).exists() {
            return Ok(id);
        }
    }
}

fn submit_fingerprint(request: &ChangeRequest, tag: &Option<String>) -> Value {
    json!(["submitChange", tag, request])
}

pub fn accepted_submission(
    store: &Store,
    request: &ChangeRequest,
    tag: &Option<String>,
    key: &str,
    caller: &store::Caller,
) -> SResult<Option<Reply>> {
    let id = key_id(caller, key)?;
    let fingerprint = sha256_hex(submit_fingerprint(request, tag).to_string().as_bytes());
    // An unreadable receipt is answered by the helper under the protocol
    // lock (`reconciliation_required`), not here.
    Ok(load_receipt(store, &id)
        .ok()
        .flatten()
        .filter(|entry| entry.fingerprint == fingerprint)
        .and_then(|entry| entry.reply))
}

pub fn get(store: &Store, id: &str) -> SResult<Value> {
    if !valid_id(id) {
        return Err(StoreError::not_found("Unknown change"));
    }
    if let Some(mut change) = read(change_file(store, id))? {
        generation_change(store, id, &mut change)?;
        return Ok(change);
    }
    if let Some(p) = visible_pending(store).filter(|p| pending_id(store, p) == id) {
        return Ok(json!({
            "id": id, "operation": "local_recovery", "status": "pending", "source": "local_recovery",
            "generation": p.generation, "base_generation": store.current_generation(), "decision_scope": "local",
            "server_time": store::now(), "created_at": p.created, "deadline": p.deadline, "steps": [],
            "failure": null, "state_diff": p.state_diff, "rendered_diff": p.rendered_diff,
        }));
    }
    Err(StoreError::not_found("Unknown change"))
}

/// Stored record files in `dir` named `<valid id>.json`: (id, path).
fn records(dir: PathBuf) -> SResult<Vec<(String, PathBuf)>> {
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StoreError::internal(e.into())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(StoreError::internal(e.into())),
        };
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|s| valid_id(s))
        else {
            continue;
        };
        out.push((id.to_string(), entry.path()));
    }
    Ok(out)
}

/// Next value of the store sequence (`sequence` of a change record, `seq`
/// of a receipt): strictly increasing on this gateway, so records created
/// in the same second keep their order. Callers hold the protocol lock. A
/// missing or unreadable counter never blocks a write: it is rebuilt from
/// the highest value in the stored records.
fn next_sequence(store: &Store) -> SResult<u64> {
    let path = store.dir().join("sequence.json");
    let stored = match read(path.clone()) {
        Ok(value) => value.and_then(|v| v["next"].as_u64()),
        Err(error) => {
            eprintln!(
                "panoptikon-gw: sequence counter unreadable, rebuilding it: {}",
                error.message
            );
            None
        }
    };
    let next = stored.unwrap_or_else(|| highest_sequence(store) + 1);
    write(store, path, &json!({ "next": next + 1 }))?;
    Ok(next)
}

/// Highest sequence in the stored receipts and change records; unreadable
/// records count as 0.
fn highest_sequence(store: &Store) -> u64 {
    let mut highest = 0;
    for (kind, field) in [("receipts", "seq"), ("changes", "sequence")] {
        for (_, path) in records(store.dir().join(kind)).unwrap_or_default() {
            if let Ok(Some(value)) = read(path) {
                highest = highest.max(value[field].as_u64().unwrap_or(0));
            }
        }
    }
    highest
}

/// Position of a change in the history, newest first: by `created_at`,
/// then `sequence` (records of older versions have none: 0), then id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    created_at: u64,
    sequence: u64,
    /// The first 32 hex digits of the id.
    id: String,
}

impl Ord for Cursor {
    /// Newest first.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .created_at
            .cmp(&self.created_at)
            .then_with(|| other.sequence.cmp(&self.sequence))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Cursor {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Cursor {
    /// A `next_cursor`: `<created_at>.<sequence>.<id digits>`, short enough
    /// for the Controller's 64-character query limit.
    /// Longest `next_cursor` (the Controller forwards at most 64 bytes).
    pub const MAX_LEN: usize = 64;

    /// Parse a `next_cursor`. Only the canonical form this gateway writes
    /// is accepted: at most [`Cursor::MAX_LEN`] bytes, decimal numbers
    /// without leading zeros, 1..32 lowercase hex digits.
    pub fn parse(raw: &str) -> SResult<Cursor> {
        let bad = || StoreError::bad_request("cursor is not a next_cursor of this gateway");
        if raw.len() > Self::MAX_LEN {
            return Err(bad());
        }
        let mut parts = raw.splitn(3, '.');
        let created_at = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let sequence = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let id = parts.next().ok_or_else(bad)?;
        if id.is_empty()
            || id.len() > 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(bad());
        }
        let cursor = Cursor {
            created_at,
            sequence,
            id: id.to_string(),
        };
        // Rejects leading zeros, signs and other spellings of a number.
        if cursor.encode() != raw {
            return Err(bad());
        }
        Ok(cursor)
    }

    fn of(created_at: u64, sequence: u64, id: &str) -> Cursor {
        let digits = id.rsplit('-').next().unwrap_or(id);
        Cursor {
            created_at,
            sequence,
            id: digits.chars().take(32).collect(),
        }
    }

    fn encode(&self) -> String {
        format!("{}.{}.{}", self.created_at, self.sequence, self.id)
    }
}

/// Where a stored change record sits in the history, without resolving its
/// status. `None` when the record was pruned since the directory was read.
fn head(path: &std::path::Path, id: &str) -> SResult<Option<Cursor>> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        created_at: u64,
        #[serde(default)]
        sequence: u64,
    }
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StoreError::internal(e.into())),
    };
    let head: Head = serde_json::from_slice(&raw).map_err(|e| StoreError::internal(e.into()))?;
    Ok(Some(Cursor::of(head.created_at, head.sequence, id)))
}

/// Newest first, after `cursor` when given. Only the returned page is
/// resolved against the generation metadata; the rest is ordered by
/// `created_at` alone. Records pruned while the page is read are skipped.
/// Pruning keeps the directory near [`RETAINED_CHANGES`] records plus the
/// retention window.
pub fn list(store: &Store, limit: usize, cursor: Option<&Cursor>) -> SResult<Value> {
    let mut heads = Vec::new();
    for (id, path) in records(store.dir().join("changes"))? {
        if let Some(at) = head(&path, &id)? {
            heads.push((at, id, None));
        }
    }
    let pending = visible_pending(store).map(|p| pending_id(store, &p));
    if let Some(id) = pending.as_deref().filter(|s| s.starts_with("local-")) {
        let change = get(store, id)?;
        // Not stored: it sorts by its creation time alone.
        let at = Cursor::of(change["created_at"].as_u64().unwrap_or(0), u64::MAX, id);
        heads.push((at, id.to_string(), Some(change)));
    }
    heads.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(cursor) = cursor {
        heads.retain(|(at, _, _)| at > cursor);
    }
    let mut changes = Vec::new();
    let mut last = None;
    let mut heads = heads.into_iter();
    for (at, id, change) in heads.by_ref() {
        let change = match change.map_or_else(|| get(store, &id), Ok) {
            Ok(change) => change,
            // Pruned since the directory was read.
            Err(e) if e.status == 404 => continue,
            Err(e) => return Err(e),
        };
        changes.push(change);
        last = Some(at);
        if changes.len() == limit {
            break;
        }
    }
    let next = last.filter(|_| heads.next().is_some()).map(|c| c.encode());
    Ok(json!({"changes": changes, "pending_change_id": pending, "next_cursor": next}))
}

fn in_flight(store: &Store, id: &str) -> bool {
    get(store, id).is_ok_and(|change| {
        matches!(
            change["status"].as_str(),
            Some("validating" | "applying" | "pending")
        )
    })
}

/// Limits of one [`prune`] pass (tests use small ones).
#[derive(Clone, Copy, Debug)]
struct Limits {
    receipts: usize,
    max_receipts: usize,
    changes: usize,
    batch: usize,
}

const LIMITS: Limits = Limits {
    receipts: RETAINED_RECEIPTS,
    max_receipts: MAX_RECEIPTS,
    changes: RETAINED_CHANGES,
    batch: PRUNE_BATCH,
};

/// Drop receipts and change records nobody can need any more. Runs on
/// submits only (never on confirm, rollback or the automatic rollback) and
/// removes at most [`PRUNE_BATCH`] files. It never fails a write: problems
/// are logged and pruning is skipped. The directory scan ([`prune_plan`])
/// runs before the protocol lock is taken; under the lock
/// ([`prune_apply`]) each candidate is only re-checked by its own path.
///
/// A receipt is a candidate only outside the newest [`RETAINED_RECEIPTS`]
/// (creation order) and when its change is not in flight. It goes when the
/// boot clock proves it older than [`IDEMPOTENCY_RETENTION_SECS`] (same
/// boot), or when it is outside the newest [`MAX_RECEIPTS`]. If the boot
/// clock cannot be read, nothing is pruned. A change record goes once it
/// is outside the newest [`RETAINED_CHANGES`], finished, and no remaining
/// receipt (submit or decision) refers to it. Change ids are never reused
/// ([`fresh_change_id`]). Returns the number of removed files.
pub fn prune(store: &Store) -> usize {
    prune_with(store, boot_clock(), LIMITS)
}

fn prune_with(store: &Store, now: Option<BootStamp>, limits: Limits) -> usize {
    prune_plan_with(store, now, limits).map_or(0, |plan| prune_apply(store, plan))
}

/// Pruning candidates found without the protocol lock.
#[derive(Debug, Default)]
pub struct PrunePlan {
    now: Option<BootStamp>,
    /// Receipt id, its change, and whether it is beyond the hard cap.
    receipts: Vec<(String, String, bool)>,
    /// Change id and the candidate receipts that still refer to it.
    changes: Vec<(String, Vec<String>)>,
    /// The store sequence when the plan was made: a write since then may
    /// have added a reference, so change records are then left alone.
    sequence: Option<u64>,
}

fn stored_sequence(store: &Store) -> Option<u64> {
    read(store.dir().join("sequence.json"))
        .ok()
        .flatten()
        .and_then(|v| v["next"].as_u64())
}

/// Find pruning candidates. Reads and sorts the directories; call it
/// before taking the protocol lock.
pub fn prune_plan(store: &Store) -> Option<PrunePlan> {
    prune_plan_with(store, boot_clock(), LIMITS)
}

fn prune_plan_with(store: &Store, now: Option<BootStamp>, limits: Limits) -> Option<PrunePlan> {
    let Some(now) = now else {
        eprintln!("panoptikon-gw: boot clock unreadable; not pruning receipts");
        return None;
    };
    let walk = |kind: &str| {
        records(store.dir().join(kind)).unwrap_or_else(|error| {
            eprintln!("panoptikon-gw: listing {kind} failed: {}", error.message);
            Vec::new()
        })
    };
    let sequence = stored_sequence(store);
    // Receipts per change; unreadable receipts are skipped (kept).
    let mut references: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut receipts = Vec::new();
    for (id, _) in walk("receipts") {
        if let Ok(Some(receipt)) = load_receipt(store, &id) {
            let change = receipt_change(&id, &receipt);
            references
                .entry(change.clone())
                .or_default()
                .push(id.clone());
            receipts.push((receipt.seq, id, change, receipt.written));
        }
    }
    receipts.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut plan = PrunePlan {
        sequence,
        ..Default::default()
    };
    let mut gone = std::collections::BTreeSet::new();
    for (n, (_, id, change, written)) in receipts.iter().enumerate().skip(limits.receipts) {
        if plan.receipts.len() >= limits.batch {
            break;
        }
        let capped = n >= limits.max_receipts;
        if capped || provably_expired(written.as_ref(), &now) {
            plan.receipts.push((id.clone(), change.clone(), capped));
            gone.insert(id.clone());
        }
    }
    let mut changes = Vec::new();
    for (id, path) in walk("changes") {
        // Unreadable records sort as oldest; they are pruned like others.
        if let Some(at) = head(&path, &id).unwrap_or_else(|_| Some(Cursor::of(0, 0, &id))) {
            changes.push((at, id));
        }
    }
    changes.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, id) in changes.into_iter().skip(limits.changes) {
        if plan.receipts.len() + plan.changes.len() >= limits.batch {
            break;
        }
        let refs = references.get(&id).cloned().unwrap_or_default();
        if refs.iter().all(|r| gone.contains(r)) {
            plan.changes.push((id, refs));
        }
    }
    plan.now = Some(now);
    Some(plan)
}

/// Delete the planned candidates that still qualify. Callers hold the
/// protocol lock. Only per-file reads; no directory is listed.
pub fn prune_apply(store: &Store, plan: PrunePlan) -> usize {
    let Some(now) = plan.now else {
        return 0;
    };
    let gone = |path: &std::path::Path| match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            eprintln!("panoptikon-gw: pruning {} failed: {e}", path.display());
            false
        }
    };
    let mut removed = 0;
    let mut deleted = std::collections::BTreeSet::new();
    for (id, change, capped) in &plan.receipts {
        let Ok(Some(receipt)) = load_receipt(store, id) else {
            continue;
        };
        // Rewritten since the plan (a replay finished): not old any more.
        let expired = *capped || provably_expired(receipt.written.as_ref(), &now);
        if expired && !in_flight(store, change) && gone(&receipt_path(store, id)) {
            removed += 1;
            deleted.insert(id.clone());
        }
    }
    if stored_sequence(store) != plan.sequence {
        // A receipt was written since the plan; it may refer to a planned
        // change record. Leave change records for the next pass.
        return removed;
    }
    for (id, refs) in &plan.changes {
        let unreferenced = refs
            .iter()
            .all(|r| deleted.contains(r) || !receipt_path(store, r).exists());
        if unreferenced && !in_flight(store, id) && gone(&change_file(store, id)) {
            removed += 1;
        }
    }
    removed
}

pub fn step(store: &Store, caller: &store::Caller, name: &str, started: Instant) -> SResult<()> {
    if let Some(id) = caller
        .target
        .as_deref()
        .filter(|id| caller.op == "submitChange" && valid_id(id))
    {
        let path = change_file(store, id);
        if let Some(mut change) = read(path.clone())? {
            if let Some(steps) = change["steps"].as_array_mut() {
                steps.push(json!({"name": name, "status": "succeeded", "duration_ms": started.elapsed().as_millis() as u64}));
            }
            change["status"] = json!("applying");
            write(store, path, &change)?;
        }
    }
    Ok(())
}

fn accepted(id: &str, body: Value) -> Reply {
    Reply {
        status: 202,
        body,
        location: Some(format!("/api/v1/changes/{id}")),
    }
}

fn failure(error: StoreError) -> Reply {
    Reply {
        status: error.status,
        body: error_body(&error),
        location: None,
    }
}

/// What a write is about.
enum Target<'a> {
    /// A submit: it creates a change with a fresh id.
    NewChange,
    /// A decision about this change.
    Change(&'a str),
}

/// Run `execute` at most once per idempotency key and replay its reply.
/// `execute` gets the change id, the receipt id and whether this is the
/// replay of an interrupted attempt. Only submits prune (decisions never
/// wait for housekeeping).
fn once(
    store: &Store,
    caller: &store::Caller,
    key: &str,
    fingerprint: Value,
    retry_decision: bool,
    target: Target,
    execute: impl FnOnce(&str, &str, bool) -> SResult<Reply>,
) -> SResult<Value> {
    let id = key_id(caller, key)?;
    let path = receipt_path(store, &id);
    let fingerprint = sha256_hex(fingerprint.to_string().as_bytes());
    // Receipts are written atomically (temp file + rename), so they can be read
    // without the protocol lock. Answer key reuse and finished replays before
    // waiting for the lock: a different request under a used key is always an
    // idempotency conflict, even while another write holds the lock. An
    // unreadable receipt is settled under the lock below.
    if let Ok(Some(previous)) = load_receipt(store, &id) {
        if previous.fingerprint != fingerprint {
            return Err(StoreError::new(
                409,
                "idempotency_conflict",
                "This key was already used with a different request.",
            ));
        }
        if let Some(reply) = previous.reply {
            return serde_json::to_value(reply).map_err(|e| StoreError::internal(e.into()));
        }
    }
    // Housekeeping (submits only): the directory scan runs before the lock,
    // so a decision waiting for the lock never waits for it.
    let plan = matches!(target, Target::NewChange)
        .then(|| prune_plan(store))
        .flatten();
    let _lock = lock(store)?;
    if let Some(plan) = plan {
        // Bounded, per-file re-checks; it never fails the write.
        prune_apply(store, plan);
    }
    // The receipt of this key cannot be read: its request may have run.
    // Never run it again; the client has to look at the outcome.
    let previous = load_receipt(store, &id).map_err(|error| {
        eprintln!(
            "panoptikon-gw: receipt {} unreadable: {}",
            path.display(),
            error.message
        );
        StoreError::new(
            409,
            "reconciliation_required",
            "The stored outcome of this request cannot be read. Check the change \
             list and the live status; retry only with a new Idempotency-Key.",
        )
    })?;
    let (replay, change_id) = if let Some(previous) = previous {
        if previous.fingerprint != fingerprint {
            return Err(StoreError::new(
                409,
                "idempotency_conflict",
                "This key was already used with a different request.",
            ));
        }
        if let Some(reply) = previous.reply {
            return serde_json::to_value(reply).map_err(|e| StoreError::internal(e.into()));
        }
        (true, receipt_change(&id, &previous))
    } else {
        let change_id = match target {
            Target::NewChange => fresh_change_id(store, &id)?,
            Target::Change(change) => change.to_string(),
        };
        save_receipt(
            store,
            &id,
            Receipt {
                fingerprint: fingerprint.clone(),
                reply: None,
                change_id: Some(change_id.clone()),
                seq: next_sequence(store)?,
                written: None,
            },
        )?;
        (false, change_id)
    };
    let result = match execute(&change_id, &id, replay) {
        Ok(reply) => reply,
        // A decision may have committed before the helper lost its reply.
        // Keep the intent and reconcile it on replay.
        Err(error)
            if retry_decision && (error.status >= 500 || error.error == "change_in_progress") =>
        {
            return Err(error);
        }
        Err(error) => failure(error),
    };
    let stored = load_receipt(store, &id)?;
    let reply = stored
        .as_ref()
        .and_then(|entry| entry.reply.clone())
        .unwrap_or(result);
    let (change_id, seq) =
        stored.map_or((Some(change_id), 0), |entry| (entry.change_id, entry.seq));
    save_receipt(
        store,
        &id,
        Receipt {
            fingerprint,
            reply: Some(reply.clone()),
            change_id,
            seq,
            written: None,
        },
    )?;
    serde_json::to_value(reply).map_err(|e| StoreError::internal(e.into()))
}

pub fn submit(
    store: &Store,
    request: ChangeRequest,
    tag: Option<String>,
    key: &str,
    caller: &store::Caller,
) -> SResult<Value> {
    let fingerprint = submit_fingerprint(&request, &tag);
    once(
        store,
        caller,
        key,
        fingerprint,
        false,
        Target::NewChange,
        |id, receipt, replay| {
            if replay {
                store.sync_locked()?;
                let mut change = get(store, id)?;
                return match change["status"].as_str() {
                    Some("pending" | "confirmed" | "rolled_back") => Ok(accepted(id, change)),
                    _ => {
                        let error = StoreError::new(
                        502,
                        "apply_failed",
                        "The previous request was interrupted. Check the change and live status.",
                    );
                        if matches!(change["status"].as_str(), Some("validating" | "applying")) {
                            change["status"] = json!("failed");
                            change["failure"] = error_body(&error);
                            write(store, change_file(store, id), &change)?;
                        }
                        Err(error)
                    }
                };
            }
            if request.modifies_state()
                && !tag.as_ref().is_some_and(|s| {
                    s.len() > 2
                        && s.starts_with('"')
                        && s.ends_with('"')
                        && !s[1..s.len() - 1].contains(['"', ','])
                })
            {
                return Err(StoreError::new(
                    428,
                    "if_match_required",
                    "Supply one strong ETag from GET /desired-state.",
                ));
            }
            let mut caller = caller.clone();
            caller.op = "submitChange".into();
            caller.target = Some(id.into());
            caller.receipt = Some(receipt.into());
            let now = store::now();
            let mut change = json!({
                "id": id, "operation": request.name(), "status": "validating", "source": "api",
                "actor": caller.actor, "generation": null, "base_generation": store.current_generation(),
                "decision_scope": if request.modifies_state() { "remote" } else { "none" },
                "server_time": now, "created_at": now, "sequence": next_sequence(store)?,
                "deadline": null, "steps": [], "failure": null,
            });
            let path = change_file(store, id);
            write(store, path.clone(), &change)?;
            let begin = Instant::now();
            let result = match request {
                ChangeRequest::ApplyDesiredState {
                    state,
                    confirm_timeout_seconds,
                } => store
                    .apply_state(
                        ApplyRequest {
                            state: *state,
                            if_match: tag,
                            confirm_timeout: confirm_timeout_seconds
                                .unwrap_or(store::DEFAULT_CONFIRM_TIMEOUT),
                            source: ChangeSource::Api,
                            restored_from: None,
                            enforce_protected: true,
                        },
                        &caller,
                    )
                    .map(Some),
                ChangeRequest::RestoreGeneration {
                    generation,
                    confirm_timeout_seconds,
                } => store
                    .restore(
                        generation,
                        tag,
                        confirm_timeout_seconds.unwrap_or(store::DEFAULT_CONFIRM_TIMEOUT),
                        &caller,
                    )
                    .map(Some),
                ChangeRequest::RestartService { service } => {
                    privileged::restart(store, &service, &caller).map(|output| {
                        change["result"] = output;
                        None
                    })
                }
                ChangeRequest::UpdateDdns => {
                    privileged::ddns_update(store, &caller).map(|output| {
                        change["result"] = output;
                        None
                    })
                }
            };
            let command_result = change["result"].take();
            change = read(path.clone())?.unwrap_or(change);
            if !command_result.is_null() {
                change["result"] = command_result;
            }
            change["server_time"] = json!(store::now());
            if let Some(steps) = change["steps"].as_array_mut() {
                steps.push(
                json!({"name": "execute", "status": if result.is_ok() {"succeeded"} else {"failed"},
                "duration_ms": begin.elapsed().as_millis() as u64}),
            );
            }
            match result {
                Ok(Some(outcome)) if outcome.transaction.is_some() => {
                    change["status"] = json!("pending");
                    generation_change(store, id, &mut change)?;
                }
                Ok(None)
                    if change["result"]["exit_code"] != 0
                        || change["result"]["timed_out"] == true =>
                {
                    change["status"] = json!("failed");
                    change["failure"] = error_body(&StoreError::new(
                        502,
                        "command_failed",
                        "The gateway command did not complete successfully.",
                    ));
                }
                Ok(_) => {
                    change["status"] = json!("confirmed");
                    change["decision_scope"] = json!("none");
                }
                Err(error) => {
                    change["status"] = json!("failed");
                    change["failure"] = error_body(&error);
                    write(store, path, &change)?;
                    return Ok(Reply {
                        status: error.status,
                        body: change["failure"].clone(),
                        location: None,
                    });
                }
            }
            write(store, path, &change)?;
            Ok(accepted(id, change))
        },
    )
}

pub fn decide(
    store: &Store,
    id: &str,
    key: &str,
    decision: Decision,
    caller: &store::Caller,
) -> SResult<Value> {
    let op = if decision == Decision::Confirm {
        "confirmChange"
    } else {
        "rollbackChange"
    };
    once(
        store,
        caller,
        key,
        json!([op, id]),
        true,
        Target::Change(id),
        |_, _, replay| {
            store.sync_locked()?;
            let mut change = get(store, id)?;
            if change["decision_scope"] == "local" {
                return Err(StoreError::new(
                    409,
                    "local_transaction",
                    "Decide this change locally on the gateway.",
                ));
            }
            let wanted = if decision == Decision::Confirm {
                "confirmed"
            } else {
                "rolled_back"
            };
            let status = change["status"].as_str();
            // The protocol lock excludes an active submit helper. An applying
            // generation can therefore be rolled back here after it lost its helper.
            let can_decide = status == Some("pending")
                || (decision == Decision::Rollback
                    && status == Some("applying")
                    && change["generation"].is_u64());
            if !can_decide && matches!(status, Some("validating" | "applying")) {
                return Err(StoreError::new(
                    409,
                    "change_in_progress",
                    "The change has not finished applying.",
                ));
            }
            if !(can_decide || replay && status == Some(wanted)) {
                return Err(StoreError::new(
                    409,
                    "transaction_decided",
                    "This change is no longer pending.",
                ));
            }
            if can_decide {
                let generation = change["generation"]
                    .as_u64()
                    .ok_or_else(|| StoreError::bad_request("No apply generation"))?;
                let started = Instant::now();
                store.decide(decision, Some(&generation.to_string()), true, caller)?;
                change = get(store, id)?;
                if let Some(steps) = change["steps"].as_array_mut() {
                    steps.push(json!({"name": if decision == Decision::Confirm {"confirm"} else {"restore"}, "status": "succeeded",
                    "duration_ms": started.elapsed().as_millis() as u64}));
                }
                write(store, change_file(store, id), &change)?;
            }
            Ok(if decision == Decision::Confirm {
                Reply {
                    status: 200,
                    body: change,
                    location: None,
                }
            } else {
                accepted(id, change)
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// Distinct in the first 32 hex digits, as random ids are.
    fn chg(n: usize) -> String {
        format!("chg-{n:032x}{n:032x}")
    }

    /// Move the file's mtime into the past, as a wall-clock jump forward
    /// would make it look.
    fn age(path: &std::path::Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    fn put_change(store: &Store, n: usize, created: u64, status: &str) {
        let path = change_file(store, &chg(n));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({"id": chg(n), "operation": "restart_service", "status": status,
                "generation": null, "created_at": created, "steps": []})
            .to_string(),
        )
        .unwrap();
        age(&path, 10 * IDEMPOTENCY_RETENTION_SECS);
    }

    const NOW: f64 = 1_000_000.0;

    fn now() -> BootStamp {
        BootStamp {
            boot_id: "boot-a".into(),
            uptime: NOW,
        }
    }

    /// Written `ago` seconds before [`now`], in the same boot.
    fn ago(secs: f64) -> Option<BootStamp> {
        Some(BootStamp {
            boot_id: "boot-a".into(),
            uptime: NOW - secs,
        })
    }

    /// Written in an earlier boot: its age cannot be proven.
    fn earlier_boot() -> Option<BootStamp> {
        Some(BootStamp {
            boot_id: "boot-0".into(),
            uptime: 5.0,
        })
    }

    const OLD: f64 = IDEMPOTENCY_RETENTION_SECS as f64 + 60.0;

    fn put_receipt(
        store: &Store,
        id: &str,
        change: Option<&str>,
        seq: u64,
        written: Option<BootStamp>,
    ) {
        let path = receipt_path(store, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let receipt = Receipt {
            fingerprint: "x".into(),
            reply: None,
            change_id: change.map(str::to_string),
            seq,
            written,
        };
        std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        // Make every file look ten days old, as a wall-clock jump would.
        age(&path, 10 * IDEMPOTENCY_RETENTION_SECS);
    }

    const SMALL: Limits = Limits {
        receipts: 3,
        max_receipts: 8,
        changes: 2,
        batch: 100,
    };

    #[test]
    fn prune_keeps_the_replay_window_and_open_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        put_change(&store, 1, 100, "confirmed");
        put_change(&store, 2, 1, "confirmed"); // kept: a decision receipt refers to it
        put_change(&store, 3, 2, "confirmed"); // no receipt: pruned
        put_change(&store, 4, 3, "pending"); // in flight: kept
        put_change(&store, 5, 4, "confirmed"); // only an expired receipt: pruned
        put_change(&store, 6, 200, "confirmed");
        // Newest three by creation order stay whatever their age.
        put_receipt(&store, &chg(110), None, 10, ago(10.0));
        put_receipt(&store, &chg(109), None, 9, ago(OLD));
        put_receipt(&store, &chg(108), None, 8, earlier_boot());
        // Provably expired, change finished: pruned.
        put_receipt(&store, &chg(107), Some(&chg(5)), 7, ago(OLD));
        // Young (a decision of change 2): kept, and keeps change 2.
        put_receipt(&store, &chg(106), Some(&chg(2)), 6, ago(10.0));
        // Expired but its change is open: kept.
        put_receipt(&store, &chg(105), Some(&chg(4)), 5, ago(OLD));
        // Age unknown (earlier boot, no stamp): kept below the hard cap.
        put_receipt(&store, &chg(104), None, 4, earlier_boot());
        put_receipt(&store, &chg(103), None, 3, None);
        // Beyond the hard cap: pruned even without a provable age.
        put_receipt(&store, &chg(102), None, 2, earlier_boot());

        let removed = prune_with(&store, Some(now()), SMALL);
        assert_eq!(removed, 4);
        for n in [107, 102] {
            assert!(!receipt_path(&store, &chg(n)).exists(), "{n} kept");
        }
        for n in [110, 109, 108, 106, 105, 104, 103] {
            assert!(receipt_path(&store, &chg(n)).exists(), "{n} pruned");
        }
        for n in [3, 5] {
            assert!(!change_file(&store, &chg(n)).exists(), "change {n} kept");
        }
        for n in [1, 2, 4, 6] {
            assert!(change_file(&store, &chg(n)).exists(), "change {n} pruned");
        }
        assert_eq!(prune_with(&store, Some(now()), SMALL), 0);
    }

    #[test]
    fn prune_removes_a_bounded_batch() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..20 {
            put_receipt(&store, &chg(n), None, n as u64 + 1, ago(OLD));
        }
        let limits = Limits { batch: 5, ..SMALL };
        assert_eq!(prune_with(&store, Some(now()), limits), 5);
        assert_eq!(prune_with(&store, Some(now()), limits), 5);
    }

    /// Review #963: a wall-clock jump forward made every receipt look a day
    /// old (mtime) and pruned it. Age now comes from the boot clock only.
    #[test]
    fn a_wall_clock_jump_does_not_shorten_the_replay_window() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        // A minute old on the boot clock; mtime ten days back; all outside
        // the retained count.
        for n in 0..6 {
            put_receipt(&store, &chg(n), None, n as u64 + 1, ago(60.0));
        }
        let limits = Limits {
            receipts: 0,
            ..SMALL
        };
        assert_eq!(prune_with(&store, Some(now()), limits), 0);
        assert!(!provably_expired(ago(60.0).as_ref(), &now()));
        assert!(provably_expired(ago(OLD).as_ref(), &now()));
        assert!(!provably_expired(earlier_boot().as_ref(), &now()));
        assert!(!provably_expired(None, &now()));
    }

    /// Review #963: an unreadable boot clock or corrupt records never make
    /// pruning delete early, and never fail a write.
    #[test]
    fn prune_is_safe_without_a_clock_and_with_corrupt_records() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..20 {
            put_receipt(&store, &chg(n), None, n as u64 + 1, ago(OLD));
        }
        put_receipt(&store, &chg(50), None, 50, ago(OLD));
        // The boot clock could not be read: nothing goes.
        assert_eq!(prune_with(&store, None, SMALL), 0);
        assert_eq!(records(store.dir().join("receipts")).unwrap().len(), 21);
        // Corrupt receipt, change record and sequence counter.
        std::fs::write(receipt_path(&store, &chg(60)), b"{not json").unwrap();
        std::fs::create_dir_all(store.dir().join("changes")).unwrap();
        std::fs::write(change_file(&store, &chg(61)), b"\x00\x01").unwrap();
        std::fs::write(store.dir().join("sequence.json"), b"{\"next\":").unwrap();
        let removed = prune_with(&store, Some(now()), SMALL);
        assert!(removed > 0);
        assert!(
            receipt_path(&store, &chg(60)).exists(),
            "corrupt receipt kept"
        );
        assert!(receipt_path(&store, &chg(50)).exists(), "newest kept");
        // The counter is rebuilt from the records instead of failing.
        assert_eq!(next_sequence(&store).unwrap(), 51);
        assert_eq!(next_sequence(&store).unwrap(), 52);
    }

    /// Review #963 (round 3): the protocol lock (which confirm needs) is
    /// never held for a directory scan. The plan is made first; applying it
    /// works with directories that cannot even be listed any more.
    #[test]
    fn pruning_under_the_lock_lists_no_directory() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..30 {
            put_receipt(&store, &chg(n), None, n as u64 + 1, ago(OLD));
        }
        for n in 100..110 {
            put_change(&store, n, n as u64, "confirmed");
        }
        let started = std::time::Instant::now();
        let plan = prune_plan_with(&store, Some(now()), SMALL).unwrap();
        let planned = started.elapsed();
        let dirs = [store.dir().join("receipts"), store.dir().join("changes")];
        let mode = |m| std::fs::Permissions::from_mode(m);
        for dir in &dirs {
            std::fs::set_permissions(dir, mode(0o300)).unwrap();
            assert!(std::fs::read_dir(dir).is_err(), "directory still listable");
        }
        let started = std::time::Instant::now();
        let removed = prune_apply(&store, plan);
        let applied = started.elapsed();
        for dir in &dirs {
            std::fs::set_permissions(dir, mode(0o755)).unwrap();
        }
        // 27 receipts beyond the newest 3, 8 changes beyond the newest 2.
        assert_eq!(removed, 35);
        assert_eq!(records(dirs[0].clone()).unwrap().len(), 3);
        assert_eq!(records(dirs[1].clone()).unwrap().len(), 2);
        eprintln!("plan {planned:?}, apply under the lock {applied:?}");
    }

    /// Review #963 (round 3): an unreadable receipt of a request that may
    /// have run is never run again; the client is told to reconcile.
    #[test]
    fn an_unreadable_receipt_needs_reconciliation_and_never_reruns() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        let caller = store::Caller {
            by: "client-cn".into(),
            op: "submitChange".into(),
            ..Default::default()
        };
        let key = "reconcile-key-00001";
        let receipt = receipt_path(&store, &key_id(&caller, key).unwrap());
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(&receipt, b"{torn").unwrap();
        let e = submit(&store, ChangeRequest::UpdateDdns, None, key, &caller).unwrap_err();
        assert_eq!(
            (e.status, e.error.as_str()),
            (409, "reconciliation_required")
        );
        assert_eq!(error_body(&e)["retryable"], false);
        assert!(records(store.dir().join("changes")).unwrap().is_empty());
        assert!(
            accepted_submission(&store, &ChangeRequest::UpdateDdns, &None, key, &caller)
                .unwrap()
                .is_none()
        );
        let e = decide(&store, &chg(1), key, Decision::Confirm, &caller).unwrap_err();
        assert_eq!(e.error, "reconciliation_required");
        // The receipt is left as it is for the operator.
        assert_eq!(std::fs::read(&receipt).unwrap(), b"{torn");
    }

    fn pending(generation: u64) -> store::Pending {
        store::Pending {
            id: generation.to_string(),
            generation,
            created: 1,
            deadline: 2,
            by: "test".into(),
            actor: None,
            source: ChangeSource::Api,
            state_diff: "diff".into(),
            rendered_diff: String::new(),
        }
    }

    fn submit_caller(change: &str, receipt: &str) -> store::Caller {
        store::Caller {
            by: "test".into(),
            op: "submitChange".into(),
            target: Some(change.into()),
            receipt: Some(receipt.into()),
            ..Default::default()
        }
    }

    /// Review #963: `stage` runs after the rollback guard is armed. A
    /// corrupt receipt of another request must not fail it, and its own
    /// unreadable receipt is moved aside instead of failing the apply.
    #[test]
    fn stage_ignores_foreign_receipts_and_quarantines_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        put_change(&store, 1, 100, "applying");
        put_receipt(&store, &chg(201), Some(&chg(1)), 1, ago(1.0));
        std::fs::write(receipt_path(&store, &chg(999)), b"{broken").unwrap();
        stage(&store, &submit_caller(&chg(1), &chg(201)), &pending(7)).unwrap();
        let own = load_receipt(&store, &chg(201)).unwrap().unwrap();
        assert_eq!(own.reply.unwrap().body["generation"], 7);
        assert_eq!(
            read(change_file(&store, &chg(1))).unwrap().unwrap()["generation"],
            7
        );

        put_change(&store, 2, 101, "applying");
        std::fs::write(receipt_path(&store, &chg(202)), b"{broken").unwrap();
        stage(&store, &submit_caller(&chg(2), &chg(202)), &pending(8)).unwrap();
        assert!(!receipt_path(&store, &chg(202)).exists());
        assert!(receipt_path(&store, &chg(202))
            .with_extension("json.corrupt")
            .exists());
        assert_eq!(
            read(change_file(&store, &chg(2))).unwrap().unwrap()["generation"],
            8
        );
    }

    #[test]
    fn change_ids_are_fresh() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        let a = fresh_change_id(&store, &chg(1)).unwrap();
        let b = fresh_change_id(&store, &chg(1)).unwrap();
        assert_ne!(a, b);
        assert!(valid_id(&a) && valid_id(&b));
    }

    fn ids(page: &Value) -> Vec<String> {
        page["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn list_returns_the_newest_page() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..25 {
            put_change(&store, n, 100 + n as u64, "confirmed");
        }
        let page = list(&store, 3, None).unwrap();
        assert_eq!(ids(&page), vec![chg(24), chg(23), chg(22)]);
        assert!(
            page["changes"][0]["server_time"].is_u64(),
            "page is resolved"
        );
        let all = list(&store, 500, None).unwrap();
        assert_eq!(ids(&all).len(), 25);
        assert!(all["next_cursor"].is_null());
    }

    /// Review #963: clients can page past the 500-entry limit, including
    /// over records created in the same second.
    #[test]
    fn list_pages_with_a_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..23 {
            // Pairs share a created_at second.
            put_change(&store, n, 100 + n as u64 / 2, "confirmed");
        }
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = list(&store, 4, cursor.as_ref()).unwrap();
            seen.extend(ids(&page));
            match page["next_cursor"].as_str() {
                Some(next) => {
                    assert!(next.len() <= 64, "{next}");
                    cursor = Some(Cursor::parse(next).unwrap());
                }
                None => break,
            }
        }
        assert_eq!(seen, ids(&list(&store, 500, None).unwrap()));
        assert_eq!(seen.len(), 23);
        assert!(Cursor::parse("12").is_err());
        assert!(Cursor::parse("12.ab").is_err());
        assert!(Cursor::parse("x.1.ab").is_err());
        assert!(Cursor::parse("12.1.chg-ab").is_err());
        assert!(Cursor::parse("12.1.ab").is_ok());
        // Only the canonical spelling, and never longer than 64 bytes.
        assert!(Cursor::parse("012.1.ab").is_err());
        assert!(Cursor::parse("12.+1.ab").is_err());
        assert!(Cursor::parse("12.1.AB").is_err());
        assert!(Cursor::parse(&format!("12.1.{}", "a".repeat(33))).is_err());
        let long = format!("{}.{}.{}", u64::MAX, u64::MAX, "a".repeat(32));
        assert!(long.len() > Cursor::MAX_LEN && Cursor::parse(&long).is_err());
    }

    #[test]
    fn changes_of_the_same_second_keep_their_order() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        // The later change has the smaller id digits.
        for (n, sequence) in [(2, 7), (1, 8)] {
            let path = change_file(&store, &chg(n));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                json!({"id": chg(n), "status": "confirmed", "generation": null,
                    "created_at": 100, "sequence": sequence, "steps": []})
                .to_string(),
            )
            .unwrap();
        }
        assert_eq!(ids(&list(&store, 10, None).unwrap()), vec![chg(1), chg(2)]);
        // No counter yet: it continues after the highest stored sequence.
        assert_eq!(next_sequence(&store).unwrap(), 9);
        assert_eq!(next_sequence(&store).unwrap(), 10);
    }

    #[test]
    fn records_pruned_meanwhile_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        put_change(&store, 1, 100, "confirmed");
        let path = change_file(&store, &chg(1));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(head(&path, &chg(1)).unwrap(), None);
        assert!(ids(&list(&store, 10, None).unwrap()).is_empty());
    }
}
