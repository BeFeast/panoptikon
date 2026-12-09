//! Durable Gateway change receipts. The apply engine owns generation numbering
//! and decisions. The protocol owns request identity and replay.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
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

const CONTRACT_VERSION: &str = "1.3.0";
/// How long a finished receipt replays, at least (boot-scoped clock).
pub const IDEMPOTENCY_RETENTION_SECONDS: u64 = 86400;
pub const HISTORY_DEFAULT_LIMIT: usize = 50;
pub const HISTORY_MAX_LIMIT: usize = 200;
/// Short-lived lifetime for a server-side dry-run binding ticket.
pub const DRY_RUN_TTL_SECONDS: u64 = 300;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChangeRequest {
    ApplyDesiredState {
        state: Box<DesiredState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_digest: Option<String>,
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
pub(crate) struct Receipt {
    pub(crate) fingerprint: String,
    pub(crate) reply: Option<Reply>,
    /// The change this receipt is about: a submit names its own (random)
    /// change, a confirm or rollback the decided one. Absent in receipts
    /// written before retention existed; such a submit's change is the
    /// receipt's own id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) change_id: Option<String>,
    /// Boot-scoped time of the last write; the only age retention trusts.
    /// Refreshed on every write, so a finished receipt ages from the
    /// publication of its reply, never from its intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) written: Option<crate::retention::BootStamp>,
}

impl Receipt {
    fn new(fingerprint: String, reply: Option<Reply>, change_id: &str) -> Self {
        Receipt {
            fingerprint,
            reply,
            change_id: Some(change_id.to_owned()),
            written: None,
        }
    }
}

/// Every receipt write refreshes its age stamp. Without a readable clock
/// the stamp is left out and retention keeps the receipt.
fn write_receipt(store: &Store, path: PathBuf, mut receipt: Receipt) -> SResult<()> {
    receipt.written = crate::retention::BootStamp::now();
    write(store, path, &receipt)
}

/// A fresh random change id for one submit, so a key reused after its
/// receipt was pruned can never revive an earlier change.
fn random_change_id() -> SResult<String> {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| StoreError::internal(e.into()))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("chg-{hex}"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DryRunTicket {
    plan_digest: String,
    payload_hash: String,
    base_etag: String,
    by: String,
    actor: Option<String>,
    created_at: u64,
    expires_at: u64,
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
                "idempotency_retention_seconds": IDEMPOTENCY_RETENTION_SECONDS,
                "dry_run_ttl_seconds": DRY_RUN_TTL_SECONDS,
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
        "retryable": matches!(error.error.as_str(), "timeout" | "unavailable" | "change_in_progress" | privileged::HELPER_BUSY),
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

fn open_lock(store: &Store) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.dir().join("protocol.lock"))
}

/// The protocol lock if it is free right now; `None` while a write holds
/// it. Retention uses this so a pass never waits behind a decision.
pub(crate) fn try_lock(store: &Store) -> std::io::Result<Option<File>> {
    let file = open_lock(store)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

fn lock(store: &Store) -> SResult<File> {
    std::fs::create_dir_all(store.dir()).map_err(|e| StoreError::internal(e.into()))?;
    store.share_dirs(&store.dir());
    let file = open_lock(store).map_err(|e| StoreError::internal(e.into()))?;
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
            Err(std::fs::TryLockError::WouldBlock) => return Err(change_in_progress()),
            Err(std::fs::TryLockError::Error(e)) => return Err(StoreError::internal(e.into())),
        }
    }
}

/// How long a write waits for the protocol lock before answering 409.
pub(crate) const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn change_in_progress() -> StoreError {
    StoreError::new(
        409,
        "change_in_progress",
        "A gateway write is already in progress.",
    )
}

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

pub(crate) fn change_file(store: &Store, id: &str) -> PathBuf {
    store.dir().join("changes").join(format!("{id}.json"))
}

pub(crate) fn valid_id(id: &str) -> bool {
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
        created: store.load_meta(n).map_or(0, |meta| meta.created),
        deadline,
        by: "cli:local".into(),
        actor: None,
        source: ChangeSource::Cli,
        state_diff: String::new(),
        rendered_diff: String::new(),
    })
}

fn epoch_deadline(engine: &crate::apply::State, now: u64) -> Option<u64> {
    if !engine.is_current_boot() {
        return None;
    }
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
            // The submit receipt is named by its idempotency key, not by
            // the (random) change id; the record names it internally.
            let receipt_id = change["receipt_id"]
                .as_str()
                .filter(|s| valid_id(s))
                .unwrap_or(id)
                .to_owned();
            let receipt_path = receipt_path(store, &receipt_id);
            if let Some(mut receipt) = load_receipt(store, &receipt_id)? {
                // Called under both apply locks, after rollback has been armed
                // and before the generation can become active.
                receipt.reply = Some(accepted(id, change));
                write_receipt(store, receipt_path, receipt)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn receipt_path(store: &Store, id: &str) -> PathBuf {
    store.dir().join("receipts").join(format!("{id}.json"))
}

fn dry_run_dir(store: &Store) -> PathBuf {
    store.dir().join("dry-runs")
}

fn payload_hash(state: &DesiredState) -> String {
    sha256_hex(crate::render::canonical_json(state).as_bytes())
}

fn valid_plan_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn dry_run_id(caller: &store::Caller, plan_digest: &str) -> SResult<String> {
    let key = serde_json::to_vec(&(&caller.by, &caller.actor, plan_digest))
        .map_err(|e| StoreError::internal(e.into()))?;
    Ok(format!("dry-{}", sha256_hex(&key)))
}

fn dry_run_file(store: &Store, id: &str) -> PathBuf {
    dry_run_dir(store).join(format!("{id}.json"))
}

fn load_dry_run_ticket(store: &Store, id: &str) -> SResult<Option<DryRunTicket>> {
    read(dry_run_file(store, id))?
        .map(|value| serde_json::from_value(value).map_err(|e| StoreError::internal(e.into())))
        .transpose()
}

fn prune_expired_dry_runs(store: &Store, now: u64) {
    let Ok(entries) = std::fs::read_dir(dry_run_dir(store)) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(ticket) = serde_json::from_slice::<DryRunTicket>(&bytes) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if now > ticket.expires_at {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Run dry-run validation and record a short-lived server-side ticket bound to
/// `(payload_hash, base_etag, caller.by, caller.actor)` when valid.
pub fn dry_run(
    store: &Store,
    state: DesiredState,
    if_match: Option<&str>,
    caller: &store::Caller,
) -> SResult<store::DryRun> {
    let hash = payload_hash(&state);
    let out = store.dry_run(state, if_match, true)?;
    let now = store::now();
    prune_expired_dry_runs(store, now);
    if out.valid {
        let id = dry_run_id(caller, &out.plan_digest)?;
        let ticket = DryRunTicket {
            plan_digest: out.plan_digest.clone(),
            payload_hash: hash,
            base_etag: out.base_etag.clone(),
            by: caller.by.clone(),
            actor: caller.actor.clone(),
            created_at: now,
            expires_at: now.saturating_add(DRY_RUN_TTL_SECONDS),
        };
        write(store, dry_run_file(store, &id), &ticket)?;
    }
    Ok(out)
}

fn verify_dry_run(
    store: &Store,
    state: &DesiredState,
    if_match: &str,
    plan_digest: Option<&str>,
    caller: &store::Caller,
    now: u64,
) -> SResult<()> {
    let Some(digest) = plan_digest else {
        return Err(StoreError::new(
            428,
            "dry_run_required",
            "Run dry-run before applying a desired state.",
        ));
    };
    if !valid_plan_digest(digest) {
        return Err(StoreError::new(
            409,
            "plan_changed",
            "The configuration changed. Run Check again.",
        ));
    }
    let id = dry_run_id(caller, digest)?;
    let Some(ticket) = load_dry_run_ticket(store, &id)? else {
        return Err(StoreError::new(
            409,
            "plan_changed",
            "No matching dry-run found for this change and actor. Run Check again.",
        ));
    };
    if ticket.plan_digest != digest
        || ticket.by != caller.by
        || ticket.actor != caller.actor
        || ticket.base_etag != if_match
        || ticket.payload_hash != payload_hash(state)
    {
        return Err(StoreError::new(
            409,
            "plan_changed",
            "The configuration changed. Run Check again.",
        ));
    }
    if now > ticket.expires_at {
        let _ = std::fs::remove_file(dry_run_file(store, &id));
        return Err(StoreError::new(
            409,
            "dry_run_expired",
            "The dry-run expired. Run Check again.",
        ));
    }
    Ok(())
}

fn load_receipt(store: &Store, id: &str) -> SResult<Option<Receipt>> {
    read(receipt_path(store, id))?
        .map(|value| serde_json::from_value(value).map_err(|e| StoreError::internal(e.into())))
        .transpose()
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
        // Internal bookkeeping for `stage`; never part of the contract.
        if let Some(object) = change.as_object_mut() {
            object.remove("receipt_id");
        }
        return Ok(change);
    }
    if let Some(p) = visible_pending(store).filter(|p| pending_id(store, p) == id) {
        return Ok(local_change(store, id, &p));
    }
    Err(StoreError::not_found("Unknown change"))
}

fn local_change(store: &Store, id: &str, pending: &store::Pending) -> Value {
    json!({
        "id": id, "operation": "local_recovery", "status": "pending", "source": "local_recovery",
        "generation": pending.generation, "base_generation": store.current_generation(), "decision_scope": "local",
        "server_time": store::now(), "created_at": pending.created, "deadline": pending.deadline, "steps": [],
        "failure": null, "state_diff": pending.state_diff, "rendered_diff": pending.rendered_diff,
    })
}

/// Newest creation time first, preserving the existing ascending ID tie break.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HistoryCursor(Reverse<u64>, String);

impl HistoryCursor {
    pub fn parse(cursor: &str) -> SResult<Self> {
        let invalid = || StoreError::bad_request("invalid before cursor");
        let (created, id) = cursor.split_once('.').ok_or_else(invalid)?;
        let timestamp = created.parse::<u64>().map_err(|_| invalid())?;
        if cursor.len() > 89 || created != timestamp.to_string() || !valid_id(id) {
            return Err(invalid());
        }
        Ok(Self(Reverse(timestamp), id.to_owned()))
    }

    fn encode(&self) -> String {
        let Self(Reverse(created), id) = self;
        format!("{created}.{id}")
    }
}

#[derive(Deserialize)]
struct HistoryRecord {
    #[serde(default)]
    created_at: u64,
}

/// Store writes replace whole files atomically. The scan observes complete
/// records without taking the protocol or apply lock. Only the page's IDs
/// are resolved against live generation state.
pub fn list(store: &Store, limit: usize, before: Option<&HistoryCursor>) -> SResult<Value> {
    let mut keys = BinaryHeap::with_capacity(limit + 1);
    let mut keep = |key| {
        if before.is_none_or(|before| &key > before) {
            keys.push(key);
            if keys.len() > limit + 1 {
                keys.pop();
            }
        }
    };

    match std::fs::read_dir(store.dir().join("changes")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| StoreError::internal(e.into()))?;
                let name = entry.file_name();
                let Some(id) = name
                    .to_str()
                    .and_then(|s| s.strip_suffix(".json"))
                    .filter(|s| valid_id(s))
                else {
                    continue;
                };
                let bytes = match std::fs::read(entry.path()) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(StoreError::internal(e.into())),
                };
                let record: HistoryRecord =
                    serde_json::from_slice(&bytes).map_err(|e| StoreError::internal(e.into()))?;
                keep(HistoryCursor(Reverse(record.created_at), id.to_owned()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(StoreError::internal(e.into())),
    }

    let pending = visible_pending(store);
    let pending_id = pending.as_ref().map(|p| pending_id(store, p));
    let local = pending
        .as_ref()
        .zip(pending_id.as_deref().filter(|id| id.starts_with("local-")));
    if let Some((pending, id)) = local {
        keep(HistoryCursor(Reverse(pending.created), id.to_owned()));
    }

    let keys = keys.into_sorted_vec();
    let mut changes = Vec::with_capacity(keys.len().min(limit));
    for HistoryCursor(_, id) in keys.iter().take(limit) {
        if let Some((pending, _)) = local.filter(|(_, local_id)| id == local_id) {
            changes.push(local_change(store, id, pending));
        } else {
            match get(store, id) {
                Ok(change) => changes.push(change),
                Err(e) if e.status == 404 => continue,
                Err(e) => return Err(e),
            }
        }
    }
    let mut page = json!({"changes": changes, "pending_change_id": pending_id});
    if keys.len() > limit {
        page["next"] = json!(keys[limit - 1].encode());
    }
    Ok(page)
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

fn accepted(id: &str, mut body: Value) -> Reply {
    if let Some(object) = body.as_object_mut() {
        object.remove("receipt_id");
    }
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

/// What a receipt is about: a fresh change per submit, or the change a
/// decision decides.
enum Subject {
    Submit,
    Decide(String),
}

fn once(
    store: &Store,
    caller: &store::Caller,
    key: &str,
    fingerprint: Value,
    subject: Subject,
    execute: impl FnOnce(&str, bool) -> SResult<Reply>,
) -> SResult<Value> {
    let retry_decision = matches!(subject, Subject::Decide(_));
    let receipt_id = key_id(caller, key)?;
    let path = receipt_path(store, &receipt_id);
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
    let (change_id, replay) = if let Some(value) = read(path.clone())? {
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
        // An interrupted submit resumes its own change; a receipt written
        // before change ids were recorded names it by its own id. A
        // decision always names the change it was asked to decide.
        let change_id = match &subject {
            Subject::Decide(target) => target.clone(),
            Subject::Submit => previous
                .change_id
                .clone()
                .unwrap_or_else(|| receipt_id.clone()),
        };
        (change_id, true)
    } else {
        let change_id = match &subject {
            Subject::Decide(target) => target.clone(),
            Subject::Submit => random_change_id()?,
        };
        write_receipt(
            store,
            path.clone(),
            Receipt::new(fingerprint.clone(), None, &change_id),
        )?;
        (change_id, false)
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
    let reply = load_receipt(store, &receipt_id)?
        .and_then(|entry| entry.reply)
        .unwrap_or(result);
    // This write publishes the reply; its stamp starts the retention age.
    write_receipt(
        store,
        path,
        Receipt::new(fingerprint, Some(reply.clone()), &change_id),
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
    let receipt_id = key_id(caller, key)?;
    once(
        store,
        caller,
        key,
        fingerprint,
        Subject::Submit,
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
            if request.modifies_state() {
                store::require_strong_etag(tag.as_deref())?;
            }
            let now = store::now();
            if let ChangeRequest::ApplyDesiredState {
                state, plan_digest, ..
            } = &request
            {
                verify_dry_run(
                    store,
                    state,
                    tag.as_deref().unwrap_or_default(),
                    plan_digest.as_deref(),
                    caller,
                    now,
                )?;
            }
            let mut caller = caller.clone();
            caller.op = "submitChange".into();
            caller.target = Some(id.into());
            let mut change = json!({
                "id": id, "operation": request.name(), "status": "validating", "source": "api",
                "receipt_id": receipt_id,
                "actor": caller.actor, "generation": null, "base_generation": store.current_generation(),
                "decision_scope": if request.modifies_state() { "remote" } else { "none" },
                "server_time": now, "created_at": now, "deadline": null, "steps": [], "failure": null,
            });
            let path = change_file(store, id);
            write(store, path.clone(), &change)?;
            let begin = Instant::now();
            let result = match request {
                ChangeRequest::ApplyDesiredState {
                    state,
                    plan_digest,
                    confirm_timeout_seconds,
                } => store
                    .apply_state(
                        ApplyRequest {
                            state: *state,
                            if_match: tag,
                            plan_digest,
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
    let subject = Subject::Decide(id.to_owned());
    once(store, caller, key, json!([op, id]), subject, |_, replay| {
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_change_ids_are_valid_and_distinct() {
        let a = random_change_id().unwrap();
        let b = random_change_id().unwrap();
        assert!(valid_id(&a) && valid_id(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn epoch_deadline_rejects_previous_or_missing_boot_id() {
        let now = 1_700_000_000;
        let future_uptime = crate::apply::uptime() + 3600.0;

        let previous_boot = crate::apply::State {
            pending: Some(3),
            prev: Some(2),
            deadline: Some(future_uptime),
            boot_id: Some("00000000-0000-0000-0000-previousboot".into()),
            applied: true,
            ..crate::apply::State::default()
        };
        assert_eq!(epoch_deadline(&previous_boot, now), None);

        let missing_boot = crate::apply::State {
            pending: Some(3),
            prev: Some(2),
            deadline: Some(future_uptime),
            boot_id: None,
            applied: true,
            ..crate::apply::State::default()
        };
        assert_eq!(epoch_deadline(&missing_boot, now), None);

        let current_boot = crate::apply::State {
            pending: Some(3),
            prev: Some(2),
            deadline: Some(crate::apply::uptime() + 120.0),
            boot_id: crate::apply::boot_id(),
            applied: true,
            ..crate::apply::State::default()
        };
        let deadline = epoch_deadline(&current_boot, now).expect("same boot should yield deadline");
        assert!(
            deadline >= now + 115 && deadline <= now + 125,
            "unexpected deadline {deadline} for now={now}"
        );
    }
}
