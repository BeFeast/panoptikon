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

/// Seconds a write stays replayable after its receipt was last written
/// (advertised as `idempotency_retention_seconds`). Receipts and the change
/// records they point at are pruned only after this. Measured on the store
/// clock ([`elapsed`]), never on the wall clock.
pub const IDEMPOTENCY_RETENTION_SECS: u64 = 86_400;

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
    /// The change a submit created. Fresh for every receipt, so a key used
    /// again after its receipt was pruned never gets an old change id.
    /// Absent in receipts written before ids were per receipt: the change
    /// id was then the receipt id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change_id: Option<String>,
    /// Store clock ([`elapsed`]) of the last write of this receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written: Option<f64>,
}

/// Persisted state of the store clock.
#[derive(Serialize, Deserialize)]
struct Clock {
    boot_id: Option<String>,
    uptime: f64,
    elapsed: f64,
}

fn clock_path(store: &Store) -> PathBuf {
    store.dir().join("clock.json")
}

/// Store clock: seconds of gateway uptime this store has seen, summed over
/// boots. It is built on `/proc/uptime` and the boot id, so a wall-clock
/// jump never moves it, and it never runs backwards. Time while the
/// gateway is down is not counted, which only makes retention longer.
/// Callers hold the protocol lock.
fn elapsed(store: &Store) -> SResult<f64> {
    elapsed_at(store, crate::apply::boot_id(), crate::apply::uptime())
}

fn elapsed_at(store: &Store, boot_id: Option<String>, uptime: f64) -> SResult<f64> {
    let prev: Option<Clock> = read(clock_path(store))?.and_then(|v| serde_json::from_value(v).ok());
    let elapsed = match &prev {
        Some(c) if boot_id.is_some() && c.boot_id == boot_id => {
            c.elapsed + (uptime - c.uptime).max(0.0)
        }
        // Another boot (or no boot id): the downtime is unknown, count none.
        Some(c) => c.elapsed,
        None => 0.0,
    };
    let next = Clock {
        boot_id,
        uptime,
        elapsed,
    };
    write(store, clock_path(store), &next)?;
    Ok(elapsed)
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
            if let Some((receipt_id, mut receipt)) = receipt_of(store, id)? {
                // Called under both apply locks, after rollback has been armed
                // and before the generation can become active.
                receipt.reply = Some(accepted(id, change));
                save_receipt(store, &receipt_id, receipt)?;
            }
        }
    }
    Ok(())
}

fn receipt_path(store: &Store, id: &str) -> PathBuf {
    store.dir().join("receipts").join(format!("{id}.json"))
}

fn load_receipt(store: &Store, id: &str) -> SResult<Option<Receipt>> {
    read(receipt_path(store, id))?
        .map(|value| serde_json::from_value(value).map_err(|e| StoreError::internal(e.into())))
        .transpose()
}

/// Write a receipt and stamp it with the store clock. Callers hold the
/// protocol lock.
fn save_receipt(store: &Store, id: &str, mut receipt: Receipt) -> SResult<()> {
    receipt.written = Some(elapsed(store)?);
    write(store, receipt_path(store, id), &receipt)
}

/// The change a receipt stands for: its own id in receipts written before
/// change ids were per receipt.
fn receipt_change(id: &str, receipt: &Receipt) -> String {
    receipt.change_id.clone().unwrap_or_else(|| id.to_string())
}

/// The receipt (id and content) of the submit that created change `id`.
/// Applies are rare, so a scan of the retained receipts is cheap enough.
fn receipt_of(store: &Store, id: &str) -> SResult<Option<(String, Receipt)>> {
    if let Some(receipt) = load_receipt(store, id)?.filter(|r| r.change_id.is_none()) {
        return Ok(Some((id.to_string(), receipt)));
    }
    for (receipt_id, _) in records(store.dir().join("receipts"))? {
        if let Some(receipt) = load_receipt(store, &receipt_id)? {
            if receipt.change_id.as_deref() == Some(id) {
                return Ok(Some((receipt_id, receipt)));
            }
        }
    }
    Ok(None)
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
    Ok(load_receipt(store, &id)?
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

/// Next value of the change sequence (`sequence` of a change record):
/// strictly increasing on this gateway, so changes created in the same
/// second keep their order. Callers hold the protocol lock.
fn next_sequence(store: &Store) -> SResult<u64> {
    let path = store.dir().join("change-sequence.json");
    let next = read(path.clone())?
        .and_then(|v| v["next"].as_u64())
        .unwrap_or(1);
    write(store, path, &json!({ "next": next + 1 }))?;
    Ok(next)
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
    pub fn parse(raw: &str) -> SResult<Cursor> {
        let bad = || StoreError::bad_request("cursor is not a next_cursor of this gateway");
        let mut parts = raw.splitn(3, '.');
        let created_at = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let sequence = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let id = parts.next().ok_or_else(bad)?;
        if id.is_empty() || id.len() > 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        Ok(Cursor {
            created_at,
            sequence,
            id: id.to_ascii_lowercase(),
        })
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

/// Drop receipts and change records nobody can need any more. Callers hold
/// the protocol lock. A receipt goes once its last write is more than
/// [`IDEMPOTENCY_RETENTION_SECS`] old on the store clock ([`elapsed`]; a
/// wall-clock jump does not age it) and its change is no longer in flight.
/// Receipts without a stamp (older versions) are stamped now and kept. A
/// change record goes once it is outside the newest [`RETAINED_CHANGES`],
/// finished, and no remaining receipt refers to it. Change ids are never
/// reused ([`fresh_change_id`]), so a pruned record cannot come back as a
/// different change. Returns the number of removed files.
pub fn prune(store: &Store) -> SResult<usize> {
    let mut removed = 0;
    let gone = |path: &std::path::Path| match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(StoreError::internal(e.into())),
    };
    let now = elapsed(store)?;
    let mut referenced = std::collections::BTreeSet::new();
    for (id, path) in records(store.dir().join("receipts"))? {
        let receipt = match load_receipt(store, &id) {
            Ok(Some(receipt)) => receipt,
            Ok(None) => continue,
            // Unreadable: keep it, and keep its change.
            Err(_) => {
                referenced.insert(id);
                continue;
            }
        };
        let change = receipt_change(&id, &receipt);
        match receipt.written {
            None => {
                save_receipt(store, &id, receipt)?;
                referenced.insert(change);
            }
            Some(written)
                if now - written > IDEMPOTENCY_RETENTION_SECS as f64
                    && !in_flight(store, &change) =>
            {
                if gone(&path)? {
                    removed += 1;
                }
            }
            Some(_) => {
                referenced.insert(change);
            }
        }
    }
    let mut changes = Vec::new();
    for (id, path) in records(store.dir().join("changes"))? {
        // Unreadable records sort as oldest; they are pruned like others.
        if let Some(at) = head(&path, &id).unwrap_or_else(|_| Some(Cursor::of(0, 0, &id))) {
            changes.push((at, id, path));
        }
    }
    changes.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, id, path) in changes.into_iter().skip(RETAINED_CHANGES) {
        if !referenced.contains(&id) && !in_flight(store, &id) && gone(&path)? {
            removed += 1;
        }
    }
    Ok(removed)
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

/// Run `execute` at most once per idempotency key and replay its reply.
/// `execute` gets the change id and whether this is the replay of an
/// interrupted attempt. A submit (`creates_change`) gets a fresh change id
/// with its receipt; a decision gets the receipt id (unused).
fn once(
    store: &Store,
    caller: &store::Caller,
    key: &str,
    fingerprint: Value,
    retry_decision: bool,
    creates_change: bool,
    execute: impl FnOnce(&str, bool) -> SResult<Reply>,
) -> SResult<Value> {
    let id = key_id(caller, key)?;
    let path = receipt_path(store, &id);
    let fingerprint = sha256_hex(fingerprint.to_string().as_bytes());
    // Receipts are written atomically (temp file + rename), so they can be read
    // without the protocol lock. Answer key reuse and finished replays before
    // waiting for the lock: a different request under a used key is always an
    // idempotency conflict, even while another write holds the lock.
    if let Some(value) = read(path.clone())? {
        let previous: Receipt =
            serde_json::from_value(value).map_err(|e| StoreError::internal(e.into()))?;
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
    let _lock = lock(store)?;
    // Housekeeping under the lock; it never blocks the write itself.
    if let Err(error) = prune(store) {
        eprintln!("panoptikon-gw: pruning change receipts failed: {error}");
    }
    let (replay, change_id) = if let Some(value) = read(path.clone())? {
        let previous: Receipt =
            serde_json::from_value(value).map_err(|e| StoreError::internal(e.into()))?;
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
        let change_id = if creates_change {
            Some(fresh_change_id(store, &id)?)
        } else {
            None
        };
        save_receipt(
            store,
            &id,
            Receipt {
                fingerprint: fingerprint.clone(),
                reply: None,
                change_id: change_id.clone(),
                written: None,
            },
        )?;
        (false, change_id.unwrap_or_else(|| id.clone()))
    };
    let result = match execute(&change_id, replay) {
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
    save_receipt(
        store,
        &id,
        Receipt {
            fingerprint,
            reply: Some(reply.clone()),
            change_id: stored.and_then(|entry| entry.change_id),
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
        true,
        |id, replay| {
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
        false,
        |_, replay| {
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

    /// A receipt last written `ago` store-clock seconds before now (`None`:
    /// an unstamped receipt of an older version).
    fn put_receipt(store: &Store, id: &str, change: Option<&str>, ago: Option<f64>) {
        let path = receipt_path(store, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let now = elapsed(store).unwrap();
        let receipt = Receipt {
            fingerprint: "x".into(),
            reply: None,
            change_id: change.map(str::to_string),
            written: ago.map(|ago| now - ago),
        };
        std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        age(&path, 10 * IDEMPOTENCY_RETENTION_SECS);
    }

    /// Let `secs` of real (uptime) time pass on the store clock.
    fn advance(store: &Store, secs: f64) {
        let mut clock: Clock =
            serde_json::from_slice(&std::fs::read(clock_path(store)).unwrap()).unwrap();
        clock.elapsed += secs;
        std::fs::write(clock_path(store), serde_json::to_vec(&clock).unwrap()).unwrap();
    }

    const OLD: Option<f64> = Some(IDEMPOTENCY_RETENTION_SECS as f64 + 60.0);

    #[test]
    fn prune_keeps_the_replay_window_and_open_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        let extra = 10;
        // Finished records without a receipt, oldest = smallest created_at.
        for n in 0..RETAINED_CHANGES + extra {
            put_change(&store, n, 1_000 + n as u64, "confirmed");
        }
        // Beyond the cap but kept: in flight, or referred to by a receipt.
        put_change(&store, 9_002, 2, "pending");
        put_change(&store, 9_003, 3, "applying");
        put_change(&store, 9_004, 4, "confirmed");
        put_receipt(&store, &chg(7_004), Some(&chg(9_004)), Some(10.0));
        put_change(&store, 9_005, 5, "confirmed");
        put_receipt(&store, &chg(9_005), None, None);
        // Receipts: an expired one goes, a recent one, an unstamped one and
        // one of an open change stay. A decision receipt has no change.
        put_receipt(&store, &chg(8_001), None, OLD);
        put_receipt(&store, &chg(8_002), None, Some(10.0));
        put_receipt(&store, &chg(7_002), Some(&chg(9_002)), OLD);

        let removed = prune(&store).unwrap();
        assert_eq!(removed, extra + 1);
        for n in 0..extra {
            assert!(!change_file(&store, &chg(n)).exists(), "{n} kept");
        }
        for n in extra..RETAINED_CHANGES + extra {
            assert!(change_file(&store, &chg(n)).exists(), "{n} pruned");
        }
        for n in [9_002, 9_003, 9_004, 9_005] {
            assert!(change_file(&store, &chg(n)).exists(), "{n} pruned");
        }
        assert!(!receipt_path(&store, &chg(8_001)).exists());
        for n in [8_002, 7_002, 7_004, 9_005] {
            assert!(receipt_path(&store, &chg(n)).exists(), "{n} pruned");
        }
        // The unstamped receipt was stamped now; a second pass has nothing
        // left to do.
        assert!(load_receipt(&store, &chg(9_005))
            .unwrap()
            .unwrap()
            .written
            .is_some());
        assert_eq!(prune(&store).unwrap(), 0);
        // A day of uptime later the unstamped receipt and its change go.
        advance(&store, IDEMPOTENCY_RETENTION_SECS as f64 + 1.0);
        prune(&store).unwrap();
        assert!(!receipt_path(&store, &chg(9_005)).exists());
        assert!(!change_file(&store, &chg(9_005)).exists());
    }

    /// Review #963: a wall-clock jump forward made every receipt look a day
    /// old (mtime) and pruned it. The store clock does not move with it.
    #[test]
    fn a_wall_clock_jump_does_not_shorten_the_replay_window() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        // Written a minute ago (store clock); mtime ten days back.
        put_receipt(&store, &chg(1), None, Some(60.0));
        put_receipt(&store, &chg(2), None, None);
        assert_eq!(prune(&store).unwrap(), 0);
        assert!(receipt_path(&store, &chg(1)).exists());
        assert!(receipt_path(&store, &chg(2)).exists());
        advance(&store, IDEMPOTENCY_RETENTION_SECS as f64 + 1.0);
        assert_eq!(prune(&store).unwrap(), 2);
    }

    #[test]
    fn the_store_clock_counts_uptime_and_never_runs_back() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        let boot = |b: &str| Some(b.to_string());
        assert_eq!(elapsed_at(&store, boot("a"), 100.0).unwrap(), 0.0);
        assert_eq!(elapsed_at(&store, boot("a"), 160.0).unwrap(), 60.0);
        // Reboot: the downtime is not counted, nothing is lost.
        assert_eq!(elapsed_at(&store, boot("b"), 5.0).unwrap(), 60.0);
        assert_eq!(elapsed_at(&store, boot("b"), 35.0).unwrap(), 90.0);
        // Uptime cannot go back within a boot; if it seems to, no progress.
        assert_eq!(elapsed_at(&store, boot("b"), 30.0).unwrap(), 90.0);
        assert_eq!(elapsed_at(&store, boot("b"), 40.0).unwrap(), 100.0);
        // Without a boot id nothing is counted.
        assert_eq!(elapsed_at(&store, None, 1_000.0).unwrap(), 100.0);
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
        assert_eq!(next_sequence(&store).unwrap(), 1);
        assert_eq!(next_sequence(&store).unwrap(), 2);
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
