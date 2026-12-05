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
/// records they point at are pruned only after this.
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
            let receipt_path = receipt_path(store, id);
            if let Some(mut receipt) = load_receipt(store, id)? {
                // Called under both apply locks, after rollback has been armed
                // and before the generation can become active.
                receipt.reply = Some(accepted(id, change));
                write(store, receipt_path, &receipt)?;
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

/// Stored record files in `dir` named `<valid id>.json`: (id, path, seconds
/// since the last write).
fn records(dir: PathBuf) -> SResult<Vec<(String, PathBuf, u64)>> {
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StoreError::internal(e.into())),
    };
    let now = std::time::SystemTime::now();
    let mut out = Vec::new();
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
        let age = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| now.duration_since(m).ok())
            .map_or(0, |d| d.as_secs());
        out.push((id.to_string(), entry.path(), age));
    }
    Ok(out)
}

/// Creation time of a stored change record, without resolving its status.
fn created_at(path: &std::path::Path) -> SResult<u64> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        created_at: u64,
    }
    let raw = std::fs::read(path).map_err(|e| StoreError::internal(e.into()))?;
    let head: Head = serde_json::from_slice(&raw).map_err(|e| StoreError::internal(e.into()))?;
    Ok(head.created_at)
}

/// Newest first. Only the returned page is resolved against the generation
/// metadata; the rest is ordered by `created_at` alone. Pruning keeps the
/// directory near [`RETAINED_CHANGES`] records plus the retention window.
pub fn list(store: &Store, limit: usize) -> SResult<Value> {
    let mut heads = Vec::new();
    for (id, path, _) in records(store.dir().join("changes"))? {
        heads.push((created_at(&path)?, id, None));
    }
    let pending = visible_pending(store).map(|p| pending_id(store, &p));
    if let Some(id) = pending.as_deref().filter(|s| s.starts_with("local-")) {
        let change = get(store, id)?;
        heads.push((
            change["created_at"].as_u64().unwrap_or(0),
            id.to_string(),
            Some(change),
        ));
    }
    heads.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    heads.truncate(limit);
    let changes = heads
        .into_iter()
        .map(|(_, id, change)| change.map_or_else(|| get(store, &id), Ok))
        .collect::<SResult<Vec<_>>>()?;
    Ok(json!({"changes": changes, "pending_change_id": pending}))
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
/// the protocol lock. A receipt goes once its last write is older than
/// [`IDEMPOTENCY_RETENTION_SECS`] and its change is no longer in flight. A
/// change record goes once it is outside the newest [`RETAINED_CHANGES`],
/// older than the retention window, finished, and without a receipt.
/// Returns the number of removed files.
pub fn prune(store: &Store) -> SResult<usize> {
    let mut removed = 0;
    let gone = |path: &std::path::Path| match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(StoreError::internal(e.into())),
    };
    for (id, path, age) in records(store.dir().join("receipts"))? {
        if age > IDEMPOTENCY_RETENTION_SECS && !in_flight(store, &id) && gone(&path)? {
            removed += 1;
        }
    }
    let mut changes = Vec::new();
    for (id, path, age) in records(store.dir().join("changes"))? {
        changes.push((created_at(&path).unwrap_or(0), id, path, age));
    }
    changes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, id, path, age) in changes.into_iter().skip(RETAINED_CHANGES) {
        if age > IDEMPOTENCY_RETENTION_SECS
            && !receipt_path(store, &id).exists()
            && !in_flight(store, &id)
            && gone(&path)?
        {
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

fn once(
    store: &Store,
    caller: &store::Caller,
    key: &str,
    fingerprint: Value,
    retry_decision: bool,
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
    let replay = if let Some(value) = read(path.clone())? {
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
        true
    } else {
        write(
            store,
            path.clone(),
            &Receipt {
                fingerprint: fingerprint.clone(),
                reply: None,
            },
        )?;
        false
    };
    let result = match execute(&id, replay) {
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
    let reply = load_receipt(store, &id)?
        .and_then(|entry| entry.reply)
        .unwrap_or(result);
    write(
        store,
        path,
        &Receipt {
            fingerprint,
            reply: Some(reply.clone()),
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
    once(store, caller, key, fingerprint, false, |id, replay| {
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
            "server_time": now, "created_at": now, "deadline": null, "steps": [], "failure": null,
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
            ChangeRequest::UpdateDdns => privileged::ddns_update(store, &caller).map(|output| {
                change["result"] = output;
                None
            }),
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
                if change["result"]["exit_code"] != 0 || change["result"]["timed_out"] == true =>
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
    })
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
    once(store, caller, key, json!([op, id]), true, |_, replay| {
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
    use std::time::{Duration, SystemTime};

    fn chg(n: usize) -> String {
        format!("chg-{n:064x}")
    }

    fn age(path: &std::path::Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    fn put_change(store: &Store, n: usize, created: u64, status: &str, old: bool) {
        let path = change_file(store, &chg(n));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({"id": chg(n), "operation": "restart_service", "status": status,
                "generation": null, "created_at": created, "steps": []})
            .to_string(),
        )
        .unwrap();
        if old {
            age(&path, IDEMPOTENCY_RETENTION_SECS + 60);
        }
    }

    fn put_receipt(store: &Store, id: &str, old: bool) {
        let path = receipt_path(store, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"fingerprint":"x","reply":null}"#).unwrap();
        if old {
            age(&path, IDEMPOTENCY_RETENTION_SECS + 60);
        }
    }

    #[test]
    fn prune_keeps_the_replay_window_and_open_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        let extra = 10;
        // Finished records older than the window, oldest = smallest created_at.
        for n in 0..RETAINED_CHANGES + extra {
            put_change(&store, n, 1_000 + n as u64, "confirmed", true);
        }
        // Beyond the cap but kept: recent, in flight, or with a receipt.
        put_change(&store, 9_001, 1, "confirmed", false);
        put_change(&store, 9_002, 2, "pending", true);
        put_change(&store, 9_003, 3, "applying", true);
        put_change(&store, 9_004, 4, "confirmed", true);
        put_receipt(&store, &chg(9_004), false);
        // Receipts: an expired one goes, a recent one and one of an open
        // change stay. A decision receipt has no change record of its own.
        put_receipt(&store, &chg(8_001), true);
        put_receipt(&store, &chg(8_002), false);
        put_receipt(&store, &chg(9_002), true);

        let removed = prune(&store).unwrap();
        assert_eq!(removed, extra + 1);
        for n in 0..extra {
            assert!(!change_file(&store, &chg(n)).exists(), "{n} kept");
        }
        for n in extra..RETAINED_CHANGES + extra {
            assert!(change_file(&store, &chg(n)).exists(), "{n} pruned");
        }
        for n in [9_001, 9_002, 9_003, 9_004] {
            assert!(change_file(&store, &chg(n)).exists(), "{n} pruned");
        }
        assert!(!receipt_path(&store, &chg(8_001)).exists());
        assert!(receipt_path(&store, &chg(8_002)).exists());
        assert!(receipt_path(&store, &chg(9_002)).exists());
        assert!(receipt_path(&store, &chg(9_004)).exists());
        // A second pass has nothing left to do.
        assert_eq!(prune(&store).unwrap(), 0);
    }

    #[test]
    fn list_returns_the_newest_page() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        for n in 0..25 {
            put_change(&store, n, 100 + n as u64, "confirmed", false);
        }
        let page = list(&store, 3).unwrap();
        let ids: Vec<_> = page["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, vec![chg(24), chg(23), chg(22)]);
        assert!(
            page["changes"][0]["server_time"].is_u64(),
            "page is resolved"
        );
        assert_eq!(
            list(&store, 500).unwrap()["changes"]
                .as_array()
                .unwrap()
                .len(),
            25
        );
    }
}
