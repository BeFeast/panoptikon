//! Ingress (Caddy reverse proxy) changes through the shared change workflow:
//! plan (dry run: per-field diff and Caddy JSON diff) → apply to SQLite →
//! load into Caddy → read back → probe → pending until Confirm. The
//! before-state of every touched host is stored with the change; rollback
//! writes it back and loads the previous config into Caddy.
//!
//! The direct `/caddy/proxy-hosts` endpoints stay for automation and import;
//! the UI goes through `POST /ingress/changes`.

use std::collections::{BTreeSet, HashMap};

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::info;

use super::caddy::{
    create_access_list_inner, create_host, delete_access_list_inner, delete_host,
    fetch_access_list_record, fetch_host_by_id, load_access_lists, load_hosts, restore_access_list,
    to_generator_row, toggle_host, update_access_list_inner, update_host,
    validate_access_list_request, validate_request, AccessListRecord, AccessListRequest,
    CaddyProxyHost, CaddyProxyHostRequest,
};
use super::caddy_admin::{
    json_diff, neutral_config, read_back, routes_by_host, sync_to_caddy, CaddySettings,
    SyncOptions, SyncTrigger,
};
use super::changes::{
    self, human_secs, Change, ChangeStep, FieldChange, NewChange, STATUS_FAILED, STATUS_PENDING,
};
use super::{AppError, AppState};
use crate::caddy::{ConfigError, ProxyHostRow, HTTP_SERVER, PROXY_SERVER};

/// Owner decision 2026-12-04: Ingress changes roll back after 2 minutes.
pub const CONFIRM_SECS: i64 = 120;
/// Bounds for `confirm_timeout_secs` (automation and tests only; the UI
/// never sends it).
pub const MIN_CONFIRM_SECS: i64 = 5;
pub const MAX_CONFIRM_SECS: i64 = 600;
const ACTOR: &str = "change";
const MAX_PROBES: usize = 3;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IngressOp {
    Create {
        host: CaddyProxyHostRequest,
    },
    Update {
        id: String,
        host: CaddyProxyHostRequest,
    },
    Delete {
        ids: Vec<String>,
    },
    Toggle {
        ids: Vec<String>,
        enabled: bool,
    },
    AccessListCreate {
        access_list: AccessListRequest,
    },
    AccessListUpdate {
        id: String,
        access_list: AccessListRequest,
    },
    AccessListDelete {
        ids: Vec<String>,
    },
}

impl IngressOp {
    fn name(&self) -> &'static str {
        match self {
            IngressOp::Create { .. } => "create",
            IngressOp::Update { .. } => "update",
            IngressOp::Delete { .. } => "delete",
            IngressOp::Toggle { enabled: true, .. } => "enable",
            IngressOp::Toggle { enabled: false, .. } => "disable",
            IngressOp::AccessListCreate { .. } => "access_list_create",
            IngressOp::AccessListUpdate { .. } => "access_list_update",
            IngressOp::AccessListDelete { .. } => "access_list_delete",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct IngressChangeRequest {
    #[serde(flatten)]
    pub op: IngressOp,
    /// Plan only: nothing is written.
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub confirm_timeout_secs: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct IngressPlan {
    pub title: String,
    pub summary: String,
    pub host_ids: Vec<String>,
    pub fields: Vec<FieldChange>,
    /// Unified diff of the Caddy routes that change (live → planned).
    pub diff: String,
    pub routes_changed: usize,
    pub confirm_timeout_secs: i64,
}

#[derive(Debug, Serialize)]
pub struct IngressChangeResponse {
    pub plan: IngressPlan,
    pub change: Option<Change>,
}

/// Before-state of one host (None = the change created it) or, when
/// `is_acl`, of one access list (`acl: None` = the change created it).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub host: Option<CaddyProxyHost>,
    #[serde(default)]
    pub is_acl: bool,
    #[serde(default)]
    pub acl: Option<AccessListRecord>,
}

impl Snapshot {
    fn host(id: String, host: Option<CaddyProxyHost>) -> Self {
        Self {
            id,
            host,
            is_acl: false,
            acl: None,
        }
    }
    fn acl(id: String, acl: Option<AccessListRecord>) -> Self {
        Self {
            id,
            host: None,
            is_acl: true,
            acl,
        }
    }
}

// ─── Field diff ─────────────────────────────────────────────

fn norm(field: &str, v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Value::Null
            } else if field == "domain" {
                Value::String(t.trim_end_matches('.').to_ascii_lowercase())
            } else {
                Value::String(t.to_string())
            }
        }
        Value::Array(a) if a.is_empty() => Value::Null,
        Value::Object(o) if o.is_empty() => Value::Null,
        other => other.clone(),
    }
}

const SKIP_CREATE_FIELDS: &[&str] = &["needs_review"];

/// Fields `body` changes on `before`.
pub fn field_diff(before: &CaddyProxyHost, body: &CaddyProxyHostRequest) -> Vec<FieldChange> {
    let b = serde_json::to_value(before).unwrap_or(Value::Null);
    let a = serde_json::to_value(body).unwrap_or(Value::Null);
    let mut out = Vec::new();
    for (k, av) in a.as_object().into_iter().flatten() {
        // `needs_review: None` means "leave unchanged" (see `caddy::update_host`).
        if k == "needs_review" && av.is_null() {
            continue;
        }
        let bv = b.get(k).cloned().unwrap_or(Value::Null);
        if norm(k, &bv) != norm(k, av) {
            out.push(FieldChange {
                host: before.domain.clone(),
                field: k.clone(),
                before: norm(k, &bv),
                after: norm(k, av),
            });
        }
    }
    out
}

/// Fields of a new host that differ from the defaults (domain and upstream
/// always).
pub fn create_fields(body: &CaddyProxyHostRequest) -> Vec<FieldChange> {
    let default: CaddyProxyHostRequest =
        serde_json::from_value(json!({ "domain": "" })).expect("default request");
    let d = serde_json::to_value(default).unwrap_or(Value::Null);
    let a = serde_json::to_value(body).unwrap_or(Value::Null);
    let domain = norm("domain", &json!(body.domain))
        .as_str()
        .unwrap_or_default()
        .to_string();
    let always = ["domain", "forward_scheme", "forward_host", "forward_port"];
    let mut out = Vec::new();
    for (k, av) in a.as_object().into_iter().flatten() {
        if SKIP_CREATE_FIELDS.contains(&k.as_str()) {
            continue;
        }
        let dv = d.get(k).cloned().unwrap_or(Value::Null);
        if always.contains(&k.as_str()) || norm(k, &dv) != norm(k, av) {
            let after = norm(k, av);
            if after.is_null() && !always.contains(&k.as_str()) {
                continue;
            }
            out.push(FieldChange {
                host: domain.clone(),
                field: k.clone(),
                before: Value::Null,
                after,
            });
        }
    }
    out
}

fn acl_view(
    name: &str,
    allow: &[String],
    deny: &[String],
    users: &[String],
    satisfy_any: bool,
) -> Value {
    json!({ "name": name, "allow_cidrs": allow, "deny_cidrs": deny, "users": users, "satisfy_any": satisfy_any })
}

pub fn acl_field_diff(before: &AccessListRecord, body: &AccessListRequest) -> Vec<FieldChange> {
    let planned = AccessListRecord::planned(&before.id, body, Some(before));
    let b = acl_view(
        &before.name,
        &before.allow_cidrs,
        &before.deny_cidrs,
        &before.usernames(),
        before.satisfy_any,
    );
    let a = acl_view(
        &planned.name,
        &planned.allow_cidrs,
        &planned.deny_cidrs,
        &planned.usernames(),
        planned.satisfy_any,
    );
    let mut out = Vec::new();
    for (k, av) in a.as_object().into_iter().flatten() {
        let bv = b.get(k).cloned().unwrap_or(Value::Null);
        if norm(k, &bv) != norm(k, av) {
            out.push(FieldChange {
                host: before.name.clone(),
                field: k.clone(),
                before: norm(k, &bv),
                after: norm(k, av),
            });
        }
    }
    // Password-only change: same usernames, but a new password was supplied.
    if out.iter().all(|f| f.field != "users")
        && body.users.iter().any(|u| !u.password.is_empty())
        && body
            .users
            .iter()
            .map(|u| u.username.trim())
            .collect::<Vec<_>>()
            == before
                .usernames()
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
    {
        out.push(FieldChange {
            host: before.name.clone(),
            field: "users".into(),
            before: json!(before.usernames()),
            after: json!(planned.usernames()),
        });
    }
    out
}

pub fn acl_create_fields(body: &AccessListRequest) -> Vec<FieldChange> {
    let planned = AccessListRecord::planned("", body, None);
    let a = acl_view(
        &planned.name,
        &planned.allow_cidrs,
        &planned.deny_cidrs,
        &planned.usernames(),
        planned.satisfy_any,
    );
    a.as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !norm("", v).is_null())
        .map(|(k, v)| FieldChange {
            host: planned.name.clone(),
            field: k.clone(),
            before: Value::Null,
            after: norm(k, v),
        })
        .collect()
}

// ─── Route diff ─────────────────────────────────────────────

/// Diff of the routes whose hostnames change between two generated docs.
pub fn route_diff(before: Option<&Value>, after: Option<&Value>) -> (String, usize) {
    let b = before.map(routes_by_host).unwrap_or_default();
    let a = after.map(routes_by_host).unwrap_or_default();
    let names: BTreeSet<&String> = b
        .keys()
        .chain(a.keys())
        .filter(|k| b.get(*k) != a.get(*k))
        .collect();
    let mut bv: Vec<Value> = Vec::new();
    let mut av: Vec<Value> = Vec::new();
    for name in names {
        if let Some(r) = b.get(name) {
            if !bv.contains(r) {
                bv.push(r.clone());
            }
        }
        if let Some(r) = a.get(name) {
            if !av.contains(r) {
                av.push(r.clone());
            }
        }
    }
    if bv.is_empty() && av.is_empty() {
        return (String::new(), 0);
    }
    let n = bv.len().max(av.len());
    let one = |v: Vec<Value>| {
        if v.len() == 1 {
            v.into_iter().next().unwrap_or(Value::Null)
        } else if v.is_empty() {
            Value::Null
        } else {
            Value::Array(v)
        }
    };
    (json_diff(&one(bv), &one(av), "live", "planned"), n)
}

fn route_count(doc: &Value) -> usize {
    [PROXY_SERVER, HTTP_SERVER]
        .iter()
        .filter_map(|n| doc.pointer(&format!("/apps/http/servers/{n}/routes")))
        .filter_map(Value::as_array)
        .map(Vec::len)
        .sum()
}

// ─── Plan ───────────────────────────────────────────────────

fn dedup(ids: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    ids.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}

fn list_names(hosts: &[&CaddyProxyHost]) -> String {
    let mut names: Vec<&str> = hosts.iter().take(4).map(|h| h.domain.as_str()).collect();
    if hosts.len() > 4 {
        names.push("…");
    }
    names.join(", ")
}

/// Plan `op` against SQLite (nothing is written) and return the snapshots a
/// rollback would need.
pub async fn plan(
    state: &AppState,
    op: &IngressOp,
) -> Result<(IngressPlan, Vec<Snapshot>), AppError> {
    let hosts = load_hosts(state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let acls = load_access_lists(state)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let by_id: HashMap<&str, &CaddyProxyHost> = hosts.iter().map(|h| (h.id.as_str(), h)).collect();
    let current: Vec<ProxyHostRow> = hosts
        .iter()
        .filter(|h| h.enabled)
        .map(|h| to_generator_row(h, &acls))
        .collect();
    let find = |id: &str| by_id.get(id).copied().ok_or(AppError::NotFound);

    let mut p = IngressPlan::default();
    let mut snaps = Vec::new();
    let after: Vec<ProxyHostRow> = match op {
        IngressOp::Create { host } => {
            let row = validate_request(state, host, None).await?;
            p.fields = create_fields(host);
            let domain = row.domain.clone();
            p.title = format!("Add {domain}");
            p.summary = format!(
                "{}://{}:{}",
                host.forward_scheme, host.forward_host, host.forward_port
            );
            let mut rows = current.clone();
            rows.push(row);
            rows
        }
        IngressOp::Update { id, host } => {
            let before = find(id)?;
            let row = validate_request(state, host, Some(id)).await?;
            p.fields = field_diff(before, host);
            p.title = format!("Change {}", before.domain);
            p.summary = format!(
                "{} field{}",
                p.fields.len(),
                if p.fields.len() == 1 { "" } else { "s" }
            );
            p.host_ids = vec![id.clone()];
            snaps.push(Snapshot::host(id.clone(), Some(before.clone())));
            let mut rows = current.clone();
            if before.enabled {
                rows.retain(|r| r.id != *id);
                rows.push(row);
            }
            rows
        }
        IngressOp::Delete { ids } => {
            let ids = dedup(ids);
            if ids.is_empty() {
                return Err(AppError::Validation("no hosts selected".into()));
            }
            let targets = ids
                .iter()
                .map(|id| find(id))
                .collect::<Result<Vec<_>, _>>()?;
            for h in &targets {
                p.fields.push(FieldChange {
                    host: h.domain.clone(),
                    field: "host".into(),
                    before: json!(if h.enabled { "enabled" } else { "disabled" }),
                    after: json!("deleted"),
                });
                snaps.push(Snapshot::host(h.id.clone(), Some((*h).clone())));
            }
            p.title = if targets.len() == 1 {
                format!("Delete {}", targets[0].domain)
            } else {
                format!("Delete {} hosts", targets.len())
            };
            p.summary = list_names(&targets);
            p.host_ids = ids.clone();
            current
                .iter()
                .filter(|r| !ids.contains(&r.id))
                .cloned()
                .collect()
        }
        IngressOp::Toggle { ids, enabled } => {
            let ids = dedup(ids);
            if ids.is_empty() {
                return Err(AppError::Validation("no hosts selected".into()));
            }
            let targets = ids
                .iter()
                .map(|id| find(id))
                .collect::<Result<Vec<_>, _>>()?;
            let flips: Vec<&CaddyProxyHost> = targets
                .into_iter()
                .filter(|h| h.enabled != *enabled)
                .collect();
            let mut rows = current.clone();
            for h in &flips {
                if *enabled {
                    super::caddy::guard_enable(state, &h.source).await?;
                    rows.push(to_generator_row(h, &acls));
                } else {
                    rows.retain(|r| r.id != h.id);
                }
                p.fields.push(FieldChange {
                    host: h.domain.clone(),
                    field: "enabled".into(),
                    before: json!(h.enabled),
                    after: json!(enabled),
                });
                snaps.push(Snapshot::host(h.id.clone(), Some((*h).clone())));
            }
            let verb = if *enabled { "Enable" } else { "Disable" };
            p.title = match flips.len() {
                1 => format!("{verb} {}", flips[0].domain),
                n => format!("{verb} {n} hosts"),
            };
            p.summary = list_names(&flips);
            p.host_ids = flips.iter().map(|h| h.id.clone()).collect();
            rows
        }
        IngressOp::AccessListCreate { access_list } => {
            validate_access_list_request(access_list, None)?;
            p.fields = acl_create_fields(access_list);
            p.title = format!("Add access list {}", access_list.name.trim());
            p.summary = format!(
                "{} allowed, {} denied",
                access_list.allow_cidrs.len(),
                access_list.deny_cidrs.len()
            );
            current.clone()
        }
        IngressOp::AccessListUpdate { id, access_list } => {
            let before = fetch_access_list_record(state, id).await?;
            validate_access_list_request(access_list, Some(&before))?;
            p.fields = acl_field_diff(&before, access_list);
            p.title = format!("Change access list {}", before.name);
            p.summary = format!(
                "{} field{}",
                p.fields.len(),
                if p.fields.len() == 1 { "" } else { "s" }
            );
            p.host_ids = hosts
                .iter()
                .filter(|h| h.access_list_id.as_deref() == Some(id.as_str()))
                .map(|h| h.id.clone())
                .collect();
            snaps.push(Snapshot::acl(id.clone(), Some(before.clone())));
            let mut planned_acls = acls.clone();
            planned_acls.insert(
                id.clone(),
                AccessListRecord::planned(id, access_list, Some(&before)).to_generator_row(),
            );
            hosts
                .iter()
                .filter(|h| h.enabled)
                .map(|h| to_generator_row(h, &planned_acls))
                .collect()
        }
        IngressOp::AccessListDelete { ids } => {
            let ids = dedup(ids);
            if ids.is_empty() {
                return Err(AppError::Validation("no access lists selected".into()));
            }
            let mut names = Vec::new();
            for id in &ids {
                let before = fetch_access_list_record(state, id).await?;
                // Same in-use guard as the direct DELETE handler.
                let used = hosts
                    .iter()
                    .filter(|h| h.access_list_id.as_deref() == Some(id.as_str()))
                    .count();
                if used > 0 {
                    return Err(AppError::Conflict(format!(
                        "access list is used by {used} proxy host(s)"
                    )));
                }
                names.push(before.name.clone());
                p.fields.push(FieldChange {
                    host: before.name.clone(),
                    field: "access_list".into(),
                    before: json!(before.name),
                    after: json!("deleted"),
                });
                snaps.push(Snapshot::acl(id.clone(), Some(before)));
            }
            p.title = if names.len() == 1 {
                format!("Delete access list {}", names[0])
            } else {
                format!("Delete {} access lists", names.len())
            };
            p.summary = names.join(", ");
            current.clone()
        }
    };

    let before_doc = neutral_config(state, current).await.ok();
    let after_doc = match neutral_config(state, after).await {
        Ok(d) => Some(d),
        Err(e @ (ConfigError::Host { .. } | ConfigError::ZoneNotAllowed(_))) => {
            return Err(AppError::Validation(e.to_string()))
        }
        Err(_) => None,
    };
    let (diff, n) = route_diff(before_doc.as_ref(), after_doc.as_ref());
    p.diff = diff;
    p.routes_changed = n;
    p.confirm_timeout_secs = CONFIRM_SECS;
    Ok((p, snaps))
}

// ─── Apply / restore ────────────────────────────────────────

/// Write the snapshots back (delete hosts the change created).
async fn write_back(state: &AppState, snaps: &[Snapshot], by: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    for s in snaps {
        if s.is_acl {
            match restore_access_list(state, &s.id, s.acl.as_ref())
                .await
                .map_err(|e| e.to_string())
            {
                Ok(()) => {}
                Err(e) => errors.push(format!("{}: {e}", s.id)),
            }
            continue;
        }
        let current = fetch_host_by_id(state, &s.id).await.ok();
        let r = match &s.host {
            Some(h) => super::caddy_history::write_snapshot(state, h)
                .await
                .map_err(|e| e.to_string()),
            None => sqlx::query("DELETE FROM caddy_proxy_hosts WHERE id = ?")
                .bind(&s.id)
                .execute(&state.db)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
        };
        match r {
            Ok(()) => {
                super::caddy_history::record_as(state, &s.id, "rollback", current.as_ref(), by)
                    .await
            }
            Err(e) => errors.push(format!("{}: {e}", s.id)),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Load SQLite into Caddy (when managed). Ok(detail) or Err(error).
async fn push(state: &AppState) -> Result<String, String> {
    if !CaddySettings::load(state).await.managed {
        return Ok("Caddy is not managed by Panoptikon: desired state only".into());
    }
    sync_to_caddy(
        state,
        SyncOptions {
            trigger: SyncTrigger::Mutation,
            confirm: false,
        },
    )
    .await
    .map(|r| format!("{} routes loaded", r.route_count))
    .map_err(|e| e.to_string())
}

/// Rollback handler for `changes::rollback_change`: restore the stored
/// snapshots, then load the restored config into Caddy.
pub async fn restore(state: &AppState, before: &Value, by: &str) -> Result<String, String> {
    let snaps: Vec<Snapshot> =
        serde_json::from_value(before.clone()).map_err(|e| format!("bad snapshot: {e}"))?;
    write_back(state, &snaps, by).await?;
    push(state)
        .await
        .map(|d| format!("previous state restored; {d}"))
}

async fn mutate(state: &AppState, op: &IngressOp) -> Result<Vec<Snapshot>, AppError> {
    match op {
        IngressOp::Create { host } => {
            let h = create_host(state, host, false, ACTOR).await?;
            Ok(vec![Snapshot::host(h.id, None)])
        }
        IngressOp::Update { id, host } => {
            update_host(state, id, host, false, ACTOR).await?;
            Ok(vec![])
        }
        IngressOp::Delete { ids } => {
            for id in dedup(ids) {
                delete_host(state, &id, false, ACTOR).await?;
            }
            Ok(vec![])
        }
        IngressOp::Toggle { ids, enabled } => {
            for id in dedup(ids) {
                toggle_host(state, &id, *enabled, false, ACTOR).await?;
            }
            Ok(vec![])
        }
        IngressOp::AccessListCreate { access_list } => {
            let id = create_access_list_inner(state, access_list).await?;
            Ok(vec![Snapshot::acl(id, None)])
        }
        IngressOp::AccessListUpdate { id, access_list } => {
            update_access_list_inner(state, id, access_list).await?;
            Ok(vec![])
        }
        IngressOp::AccessListDelete { ids } => {
            for id in dedup(ids) {
                delete_access_list_inner(state, &id).await?;
            }
            Ok(vec![])
        }
    }
}

async fn probe_steps(state: &AppState, ids: &[String]) -> Vec<ChangeStep> {
    let mut targets = Vec::new();
    for id in ids {
        if let Ok(h) = fetch_host_by_id(state, id).await {
            if h.enabled && h.kind == "proxy" && !h.forward_host.is_empty() {
                targets.push(h);
            }
        }
    }
    if targets.is_empty() {
        return vec![];
    }
    let mut lines = Vec::new();
    let mut down = 0;
    for h in targets.iter().take(MAX_PROBES) {
        let r = super::caddy_ops::tcp_check(&h.forward_host, h.forward_port).await;
        if r.reachable {
            lines.push(format!(
                "{}:{} accepts connections",
                h.forward_host, h.forward_port
            ));
        } else {
            down += 1;
            lines.push(format!(
                "{}:{} unreachable ({})",
                h.forward_host,
                h.forward_port,
                r.error.unwrap_or_default()
            ));
        }
    }
    let label = if targets.len() == 1 {
        format!("Probe {}", targets[0].domain)
    } else {
        "Probe upstreams".into()
    };
    vec![ChangeStep::new(
        "probe",
        label,
        if down == 0 { "ok" } else { "warn" },
        Some(lines.join("; ")),
    )]
}

/// Apply `req` and open a pending change (or a failed one when Caddy refuses
/// the config; SQLite is restored then).
pub async fn apply(state: &AppState, req: &IngressChangeRequest) -> Result<Change, AppError> {
    let _guard = state.change_lock.lock().await;
    if let Some(p) = changes::pending_change(state).await? {
        return Err(AppError::Conflict(format!(
            "another change is pending ({}): confirm or roll it back first",
            p.title
        )));
    }
    let (plan, mut snaps) = plan(state, &req.op).await?;
    if plan.fields.is_empty() {
        return Err(AppError::Validation("nothing to change".into()));
    }
    let timeout = req
        .confirm_timeout_secs
        .unwrap_or(CONFIRM_SECS)
        .clamp(MIN_CONFIRM_SECS, MAX_CONFIRM_SECS);

    let mut steps = vec![
        ChangeStep::new("validate", "Validate", "ok", None),
        ChangeStep::new(
            "plan",
            "Plan (dry-run)",
            "ok",
            Some(format!("{} route(s) change", plan.routes_changed)),
        ),
    ];

    if let Err(e) = mutate(state, &req.op)
        .await
        .map(|created| snaps.extend(created))
    {
        let _ = write_back(state, &snaps, ACTOR).await;
        return Err(e);
    }
    let mut host_ids = plan.host_ids.clone();
    for s in &snaps {
        if !s.is_acl && !host_ids.contains(&s.id) {
            host_ids.push(s.id.clone());
        }
    }

    let managed = CaddySettings::load(state).await.managed;
    let mut status = STATUS_PENDING.to_string();
    let mut resolved_by = None;
    let mut result = String::new();
    match push(state).await {
        Ok(detail) if managed => {
            steps.push(ChangeStep::new(
                "apply",
                "Apply to Caddy",
                "ok",
                Some(detail),
            ));
            match read_back(state).await {
                Ok(c) if c.unchanged => steps.push(ChangeStep::new(
                    "readback",
                    "Read back",
                    "ok",
                    Some("live config matches the plan".into()),
                )),
                Ok(c) => steps.push(ChangeStep::new(
                    "readback",
                    "Read back",
                    "warn",
                    Some(format!(
                        "live differs: {} added, {} removed, {} changed",
                        c.added_hosts.len(),
                        c.removed_hosts.len(),
                        c.changed_hosts.len()
                    )),
                )),
                Err(e) => steps.push(ChangeStep::new("readback", "Read back", "warn", Some(e))),
            }
            steps.extend(probe_steps(state, &host_ids).await);
        }
        Ok(detail) => {
            steps.push(ChangeStep::new(
                "apply",
                "Apply to Caddy",
                "skipped",
                Some(detail),
            ));
            steps.extend(probe_steps(state, &host_ids).await);
        }
        Err(e) => {
            steps.push(ChangeStep::new(
                "apply",
                "Apply to Caddy",
                "failed",
                Some(e.clone()),
            ));
            let restored = write_back(state, &snaps, ACTOR).await;
            steps.push(ChangeStep::new(
                "rollback",
                "Restore SQLite",
                if restored.is_ok() { "ok" } else { "failed" },
                restored.err(),
            ));
            status = STATUS_FAILED.into();
            resolved_by = Some(changes::BY_APPLY_FAILED.to_string());
            result = format!("Caddy refused the change: {e}");
        }
    }
    if status == STATUS_PENDING {
        steps.push(ChangeStep::new(
            "confirm",
            "Awaiting confirm",
            "active",
            Some(format!(
                "rolls back automatically unless confirmed within {}",
                human_secs(timeout)
            )),
        ));
    }

    let change = changes::insert(
        state,
        NewChange {
            module: "ingress".into(),
            target: "Caddy".into(),
            op: req.op.name().into(),
            title: plan.title.clone(),
            summary: plan.summary.clone(),
            status,
            resolved_by,
            result,
            host_ids,
            steps,
            fields: plan.fields.clone(),
            diff: plan.diff.clone(),
            before: serde_json::to_value(&snaps).unwrap_or(Value::Null),
            confirm_timeout_secs: timeout,
        },
    )
    .await?;
    info!(change = %change.id, title = %change.title, status = %change.status, "Ingress change applied");
    Ok(change)
}

// ─── Handlers ───────────────────────────────────────────────

/// POST /api/v1/ingress/changes — plan (`dry_run`) or apply an Ingress change.
pub async fn submit(
    State(state): State<AppState>,
    Json(req): Json<IngressChangeRequest>,
) -> Result<Json<IngressChangeResponse>, AppError> {
    if req.dry_run {
        let (plan, _) = plan(&state, &req.op).await?;
        return Ok(Json(IngressChangeResponse { plan, change: None }));
    }
    let change = apply(&state, &req).await?;
    let plan = IngressPlan {
        title: change.title.clone(),
        summary: change.summary.clone(),
        host_ids: change.host_ids.clone(),
        fields: change.fields.clone(),
        diff: change.diff.clone(),
        routes_changed: 0,
        confirm_timeout_secs: change.confirm_timeout_secs,
    };
    Ok(Json(IngressChangeResponse {
        plan,
        change: Some(change),
    }))
}

#[derive(Debug, Serialize)]
pub struct DesiredState {
    pub hosts: usize,
    pub enabled_hosts: usize,
    pub routes: usize,
    pub needs_review: usize,
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct AppliedState {
    pub managed: bool,
    pub last_sync_ok: Option<bool>,
    pub last_sync_at: Option<String>,
    pub last_sync_error: Option<String>,
    pub route_count: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct ObservedState {
    pub reachable: bool,
    pub unchanged: Option<bool>,
    pub added_hosts: Vec<String>,
    pub removed_hosts: Vec<String>,
    pub changed_hosts: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct IngressState {
    /// `in_sync` | `awaiting_confirm` | `drift` | `unmanaged` | `unreachable`
    pub status: String,
    pub desired: DesiredState,
    pub applied: AppliedState,
    pub observed: ObservedState,
    pub pending: Option<Change>,
}

/// GET /api/v1/ingress/state — desired (SQLite), applied (last push),
/// observed (live config read back and compared).
pub async fn state(State(state): State<AppState>) -> Result<Json<IngressState>, AppError> {
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let acls = load_access_lists(&state)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let rows: Vec<ProxyHostRow> = hosts
        .iter()
        .filter(|h| h.enabled)
        .map(|h| to_generator_row(h, &acls))
        .collect();
    let enabled = rows.len();
    let routes = neutral_config(&state, rows)
        .await
        .map(|d| route_count(&d))
        .unwrap_or(0);
    let s = CaddySettings::load(&state).await;
    let sync = state.caddy_sync.read().await.clone();
    let pending = changes::pending_change(&state).await?;
    let observed = if s.managed {
        match read_back(&state).await {
            Ok(c) => ObservedState {
                reachable: true,
                unchanged: Some(c.unchanged),
                added_hosts: c.added_hosts,
                removed_hosts: c.removed_hosts,
                changed_hosts: c.changed_hosts,
                error: None,
            },
            Err(e) => ObservedState {
                reachable: false,
                unchanged: None,
                added_hosts: vec![],
                removed_hosts: vec![],
                changed_hosts: vec![],
                error: Some(e),
            },
        }
    } else {
        ObservedState {
            reachable: false,
            unchanged: None,
            added_hosts: vec![],
            removed_hosts: vec![],
            changed_hosts: vec![],
            error: None,
        }
    };
    let status = if pending.as_ref().is_some_and(|c| c.module == "ingress") {
        "awaiting_confirm"
    } else if !s.managed {
        "unmanaged"
    } else if !observed.reachable {
        "unreachable"
    } else if observed.unchanged == Some(true) {
        "in_sync"
    } else {
        "drift"
    };
    Ok(Json(IngressState {
        status: status.into(),
        desired: DesiredState {
            hosts: hosts.len(),
            enabled_hosts: enabled,
            routes,
            needs_review: hosts.iter().filter(|h| h.needs_review).count(),
            source: "Controller SQLite".into(),
        },
        applied: AppliedState {
            managed: s.managed,
            last_sync_ok: sync.last_ok,
            last_sync_at: sync.last_at,
            last_sync_error: sync.last_error,
            route_count: sync.last_route_count,
        },
        observed,
        pending,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::changes::{
        confirm_change, expire_due, load, rollback_all_pending, rollback_change, BY_RESTART,
        BY_TIMER, STATUS_CONFIRMED, STATUS_ROLLED_BACK,
    };

    async fn test_state() -> AppState {
        let pool = crate::db::init(":memory:").await.unwrap();
        AppState::new(pool, crate::config::AppConfig::default())
    }

    fn body(domain: &str, port: u16) -> CaddyProxyHostRequest {
        serde_json::from_value(json!({
            "domain": domain, "forward_host": "10.0.0.5", "forward_port": port,
            "forward_scheme": "http", "tls_enabled": false
        }))
        .unwrap()
    }

    async fn seed(state: &AppState, domain: &str) -> CaddyProxyHost {
        create_host(state, &body(domain, 8080), false, "test")
            .await
            .unwrap()
    }

    fn req(op: IngressOp, secs: i64) -> IngressChangeRequest {
        IngressChangeRequest {
            op,
            dry_run: false,
            confirm_timeout_secs: Some(secs),
        }
    }

    #[tokio::test]
    async fn dry_run_lists_fields_and_route_diff() {
        let state = test_state().await;
        let h = seed(&state, "a.example.com").await;
        let op = IngressOp::Update {
            id: h.id.clone(),
            host: body("a.example.com", 9090),
        };
        let (p, snaps) = plan(&state, &op).await.unwrap();
        assert_eq!(p.title, "Change a.example.com");
        assert_eq!(p.fields.len(), 1);
        assert_eq!(p.fields[0].field, "forward_port");
        assert_eq!(p.fields[0].before, json!(8080));
        assert_eq!(p.fields[0].after, json!(9090));
        assert!(p.diff.contains("10.0.0.5:9090"), "{}", p.diff);
        assert!(p.diff.contains("10.0.0.5:8080"), "{}", p.diff);
        assert_eq!(snaps.len(), 1);
        // Nothing written by a plan.
        assert_eq!(
            fetch_host_by_id(&state, &h.id).await.unwrap().forward_port,
            8080
        );
        assert!(changes::pending_change(&state).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn unconfirmed_edit_rolls_back_at_the_deadline() {
        let state = test_state().await;
        let h = seed(&state, "b.example.com").await;
        let op = IngressOp::Update {
            id: h.id.clone(),
            host: body("b.example.com", 9090),
        };
        let c = apply(&state, &req(op, 120)).await.unwrap();
        assert_eq!(c.status, STATUS_PENDING);
        assert_eq!(c.confirm_timeout_secs, 120);
        assert!(c.remaining_ms.unwrap() > 110_000);
        assert_eq!(
            fetch_host_by_id(&state, &h.id).await.unwrap().forward_port,
            9090
        );

        // Not due yet: nothing happens.
        assert_eq!(expire_due(&state, chrono::Utc::now()).await, 0);
        // Past the deadline: the timer restores the previous definition.
        let later = chrono::Utc::now() + chrono::Duration::seconds(121);
        assert_eq!(expire_due(&state, later).await, 1);
        let c = load(&state, &c.id).await.unwrap().unwrap();
        assert_eq!(c.status, STATUS_ROLLED_BACK);
        assert_eq!(c.resolved_by.as_deref(), Some(BY_TIMER));
        assert!(
            c.result.contains("not confirmed within 2 min"),
            "{}",
            c.result
        );
        assert!(c
            .steps
            .iter()
            .any(|s| s.key == "rollback" && s.state == "ok"));
        assert_eq!(
            fetch_host_by_id(&state, &h.id).await.unwrap().forward_port,
            8080
        );
    }

    #[tokio::test]
    async fn watchdog_task_rolls_back_without_a_client() {
        let state = test_state().await;
        let h = seed(&state, "w.example.com").await;
        let op = IngressOp::Toggle {
            ids: vec![h.id.clone()],
            enabled: false,
        };
        let c = apply(&state, &req(op, MIN_CONFIRM_SECS)).await.unwrap();
        assert!(!fetch_host_by_id(&state, &h.id).await.unwrap().enabled);
        // Move the deadline into the past instead of sleeping for it.
        sqlx::query("UPDATE changes SET deadline = ? WHERE id = ?")
            .bind(changes::ts(
                chrono::Utc::now() - chrono::Duration::seconds(1),
            ))
            .bind(&c.id)
            .execute(&state.db)
            .await
            .unwrap();
        let task = tokio::spawn(changes::watch_loop(
            state.clone(),
            std::time::Duration::from_millis(50),
        ));
        let mut status = String::new();
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            status = load(&state, &c.id).await.unwrap().unwrap().status;
            if status != STATUS_PENDING {
                break;
            }
        }
        task.abort();
        assert_eq!(status, STATUS_ROLLED_BACK);
        assert!(fetch_host_by_id(&state, &h.id).await.unwrap().enabled);
    }

    #[tokio::test]
    async fn confirmed_change_stays() {
        let state = test_state().await;
        let h = seed(&state, "c.example.com").await;
        let op = IngressOp::Update {
            id: h.id.clone(),
            host: body("c.example.com", 7070),
        };
        let c = apply(&state, &req(op, 120)).await.unwrap();
        let c = confirm_change(&state, &c.id).await.unwrap();
        assert_eq!(c.status, STATUS_CONFIRMED);
        assert!(c
            .steps
            .iter()
            .any(|s| s.key == "confirm" && s.state == "ok"));
        let later = chrono::Utc::now() + chrono::Duration::seconds(600);
        assert_eq!(expire_due(&state, later).await, 0);
        assert_eq!(
            fetch_host_by_id(&state, &h.id).await.unwrap().forward_port,
            7070
        );
        // A resolved change cannot be rolled back through the pending path.
        assert!(rollback_change(&state, &c.id, "operator").await.is_err());
    }

    #[tokio::test]
    async fn one_pending_change_at_a_time() {
        let state = test_state().await;
        let a = seed(&state, "d1.example.com").await;
        let b = seed(&state, "d2.example.com").await;
        apply(
            &state,
            &req(
                IngressOp::Toggle {
                    ids: vec![a.id.clone()],
                    enabled: false,
                },
                120,
            ),
        )
        .await
        .unwrap();
        let second = apply(
            &state,
            &req(
                IngressOp::Toggle {
                    ids: vec![b.id.clone()],
                    enabled: false,
                },
                120,
            ),
        )
        .await;
        assert!(matches!(second, Err(AppError::Conflict(_))));
        assert!(fetch_host_by_id(&state, &b.id).await.unwrap().enabled);
    }

    #[tokio::test]
    async fn rolled_back_create_removes_the_host() {
        let state = test_state().await;
        let c = apply(
            &state,
            &req(
                IngressOp::Create {
                    host: body("new.example.com", 3000),
                },
                120,
            ),
        )
        .await
        .unwrap();
        assert_eq!(c.title, "Add new.example.com");
        assert_eq!(c.host_ids.len(), 1);
        let id = c.host_ids[0].clone();
        assert!(fetch_host_by_id(&state, &id).await.is_ok());
        rollback_change(&state, &c.id, "operator").await.unwrap();
        assert!(fetch_host_by_id(&state, &id).await.is_err());
    }

    #[tokio::test]
    async fn bulk_disable_and_restart_rollback() {
        let state = test_state().await;
        let ids: Vec<String> = [
            seed(&state, "e1.example.com").await,
            seed(&state, "e2.example.com").await,
            seed(&state, "e3.example.com").await,
        ]
        .into_iter()
        .map(|h| h.id)
        .collect();
        let c = apply(
            &state,
            &req(
                IngressOp::Toggle {
                    ids: ids.clone(),
                    enabled: false,
                },
                120,
            ),
        )
        .await
        .unwrap();
        assert_eq!(c.title, "Disable 3 hosts");
        assert_eq!(c.fields.len(), 3);
        for id in &ids {
            assert!(!fetch_host_by_id(&state, id).await.unwrap().enabled);
        }
        // Controller restart: the pending change is rolled back.
        assert_eq!(rollback_all_pending(&state, BY_RESTART).await, 1);
        let c = load(&state, &c.id).await.unwrap().unwrap();
        assert_eq!(c.resolved_by.as_deref(), Some(BY_RESTART));
        for id in &ids {
            assert!(fetch_host_by_id(&state, id).await.unwrap().enabled);
        }
    }

    #[tokio::test]
    async fn no_op_change_is_refused() {
        let state = test_state().await;
        let h = seed(&state, "f.example.com").await;
        let r = apply(
            &state,
            &req(
                IngressOp::Update {
                    id: h.id.clone(),
                    host: body("f.example.com", 8080),
                },
                120,
            ),
        )
        .await;
        assert!(matches!(r, Err(AppError::Validation(_))));
        assert!(changes::pending_change(&state).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn needs_review_only_update_plans_and_rolls_back() {
        let state = test_state().await;
        let h = seed(&state, "review.example.com").await;
        sqlx::query(
            "UPDATE caddy_proxy_hosts SET needs_review = 1, review_reasons = '[\"custom\"]' WHERE id = ?",
        )
        .bind(&h.id)
        .execute(&state.db)
        .await
        .unwrap();

        let mut update = body("review.example.com", 8080);
        update.needs_review = Some(false);
        let op = IngressOp::Update {
            id: h.id.clone(),
            host: update,
        };
        let (p, _) = plan(&state, &op).await.unwrap();
        assert_eq!(p.fields.len(), 1);
        assert_eq!(p.fields[0].field, "needs_review");
        assert_eq!(p.fields[0].before, json!(true));
        assert_eq!(p.fields[0].after, json!(false));

        let c = apply(&state, &req(op, 120)).await.unwrap();
        assert_eq!(c.status, STATUS_PENDING);
        assert!(!fetch_host_by_id(&state, &h.id).await.unwrap().needs_review);

        rollback_change(&state, &c.id, "operator").await.unwrap();
        let restored = fetch_host_by_id(&state, &h.id).await.unwrap();
        assert!(restored.needs_review);
        assert_eq!(restored.review_reasons, vec!["custom".to_string()]);
    }

    fn acl_body(name: &str, allow: &[&str]) -> AccessListRequest {
        serde_json::from_value(json!({
            "name": name, "allow_cidrs": allow, "deny_cidrs": [], "users": [], "satisfy_any": false
        }))
        .unwrap()
    }

    async fn seed_acl(state: &AppState) -> AccessListRecord {
        let id = create_access_list_inner(state, &acl_body("office", &["10.0.0.0/8"]))
            .await
            .unwrap();
        fetch_access_list_record(state, &id).await.unwrap()
    }

    #[tokio::test]
    async fn acl_create_applies_and_rollback_removes() {
        let state = test_state().await;
        let op = IngressOp::AccessListCreate {
            access_list: acl_body("vpn", &["192.168.0.0/16"]),
        };
        let (p, snaps) = plan(&state, &op).await.unwrap();
        assert_eq!(p.title, "Add access list vpn");
        assert!(p.fields.iter().any(|f| f.field == "allow_cidrs"));
        assert!(snaps.is_empty());
        assert!(load_access_lists(&state).await.unwrap().is_empty());

        let c = apply(&state, &req(op, 120)).await.unwrap();
        assert_eq!(c.op, "access_list_create");
        assert_eq!(c.status, STATUS_PENDING);
        let acls = load_access_lists(&state).await.unwrap();
        assert_eq!(acls.len(), 1);
        let id = acls.keys().next().unwrap().clone();
        // Snapshot stores the ACL creation (acl: None, is_acl).
        let before = changes::load_before(&state, &c.id).await.unwrap();
        let stored: Vec<Snapshot> = serde_json::from_value(before).unwrap();
        assert!(stored
            .iter()
            .any(|s| s.is_acl && s.id == id && s.acl.is_none()));

        rollback_change(&state, &c.id, "operator").await.unwrap();
        assert!(load_access_lists(&state).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn acl_update_plans_fields_and_rollback_restores() {
        let state = test_state().await;
        let before = seed_acl(&state).await;
        let op = IngressOp::AccessListUpdate {
            id: before.id.clone(),
            access_list: acl_body("office-renamed", &["10.0.0.0/8", "172.16.0.0/12"]),
        };
        let (p, snaps) = plan(&state, &op).await.unwrap();
        assert_eq!(p.title, "Change access list office");
        assert!(p
            .fields
            .iter()
            .any(|f| f.field == "name" && f.after == json!("office-renamed")));
        assert!(p.fields.iter().any(|f| f.field == "allow_cidrs"));
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].acl.as_ref().unwrap().name, "office");
        // Plan wrote nothing.
        assert_eq!(
            fetch_access_list_record(&state, &before.id)
                .await
                .unwrap()
                .name,
            "office"
        );

        let c = apply(&state, &req(op, 120)).await.unwrap();
        assert_eq!(
            fetch_access_list_record(&state, &before.id)
                .await
                .unwrap()
                .name,
            "office-renamed"
        );
        rollback_change(&state, &c.id, "operator").await.unwrap();
        assert_eq!(
            fetch_access_list_record(&state, &before.id).await.unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn acl_delete_rollback_restores_and_in_use_is_refused() {
        let state = test_state().await;
        let acl = seed_acl(&state).await;
        let host = seed(&state, "guarded.example.com").await;
        // In use: plan refuses with Conflict.
        sqlx::query("UPDATE caddy_proxy_hosts SET access_list_id = ? WHERE id = ?")
            .bind(&acl.id)
            .bind(&host.id)
            .execute(&state.db)
            .await
            .unwrap();
        let r = plan(
            &state,
            &IngressOp::AccessListDelete {
                ids: vec![acl.id.clone()],
            },
        )
        .await;
        assert!(matches!(r, Err(AppError::Conflict(_))));

        sqlx::query("UPDATE caddy_proxy_hosts SET access_list_id = NULL WHERE id = ?")
            .bind(&host.id)
            .execute(&state.db)
            .await
            .unwrap();
        let c = apply(
            &state,
            &req(
                IngressOp::AccessListDelete {
                    ids: vec![acl.id.clone()],
                },
                120,
            ),
        )
        .await
        .unwrap();
        assert!(fetch_access_list_record(&state, &acl.id).await.is_err());
        rollback_change(&state, &c.id, "operator").await.unwrap();
        assert_eq!(
            fetch_access_list_record(&state, &acl.id).await.unwrap(),
            acl
        );
    }

    #[tokio::test]
    async fn acl_invalid_create_is_validation_error() {
        let state = test_state().await;
        let r = plan(
            &state,
            &IngressOp::AccessListCreate {
                access_list: acl_body("bad", &["not-a-cidr"]),
            },
        )
        .await;
        assert!(matches!(r, Err(AppError::Validation(_))));
    }

    #[test]
    fn request_parses_acl_ops() {
        let r: IngressChangeRequest = serde_json::from_value(json!({
            "op": "access_list_create", "access_list": {"name": "x", "allow_cidrs": ["10.0.0.0/8"]}
        }))
        .unwrap();
        assert_eq!(r.op.name(), "access_list_create");
        let r: IngressChangeRequest = serde_json::from_value(json!({
            "op": "access_list_update", "id": "a1", "access_list": {"name": "x", "allow_cidrs": ["10.0.0.0/8"]}
        }))
        .unwrap();
        assert!(matches!(r.op, IngressOp::AccessListUpdate { ref id, .. } if id == "a1"));
        let r: IngressChangeRequest = serde_json::from_value(json!({
            "op": "access_list_delete", "ids": ["a1", "a2"], "dry_run": true
        }))
        .unwrap();
        assert!(matches!(r.op, IngressOp::AccessListDelete { ref ids } if ids.len() == 2));
    }

    #[test]
    fn request_parses_tagged_ops() {
        let r: IngressChangeRequest = serde_json::from_value(json!({
            "op": "toggle", "ids": ["a", "b"], "enabled": false, "dry_run": true
        }))
        .unwrap();
        assert!(r.dry_run);
        assert!(matches!(r.op, IngressOp::Toggle { enabled: false, .. }));
        let r: IngressChangeRequest = serde_json::from_value(json!({
            "op": "create", "host": {"domain": "x.example.com", "forward_host": "h", "forward_port": 1}
        }))
        .unwrap();
        assert_eq!(r.op.name(), "create");
    }
}
