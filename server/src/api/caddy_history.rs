//! Per-host change history and undo.
//!
//! Every mutation of a proxy host stores a revision with the definition
//! before and after the change and a unified diff. "Restore" writes a
//! revision's `before` snapshot back (undo of that change), including
//! re-creating a deleted host, then pushes like any other mutation.

use axum::{
    extract::{Path, State},
    Json,
};
use serde::Serialize;
use serde_json::Value;
use tracing::{error, warn};

use super::caddy::{guard_enable, host_from_row, CaddyProxyHost, HOST_COLUMNS};
use super::{AppError, AppState};

async fn current(state: &AppState, id: &str) -> Option<CaddyProxyHost> {
    sqlx::query(&format!(
        "SELECT {HOST_COLUMNS} FROM caddy_proxy_hosts WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
    .map(|r| host_from_row(&r))
}

/// Snapshot without volatile timestamps, so diffs show only real changes.
fn snapshot(h: &CaddyProxyHost) -> Value {
    let mut v = serde_json::to_value(h).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("created_at");
        o.remove("updated_at");
    }
    v
}

/// Record a revision for `id` after a change. `before` is the definition
/// before the change (None on create); the after-state is read from SQLite.
pub async fn record(state: &AppState, id: &str, action: &str, before: Option<&CaddyProxyHost>) {
    record_as(state, id, action, before, "operator").await;
}

pub async fn record_as(
    state: &AppState,
    id: &str,
    action: &str,
    before: Option<&CaddyProxyHost>,
    actor: &str,
) {
    let after = current(state, id).await;
    let domain = after
        .as_ref()
        .or(before)
        .map(|h| h.domain.clone())
        .unwrap_or_default();
    let b = before.map(snapshot).unwrap_or(Value::Null);
    let a = after.as_ref().map(snapshot).unwrap_or(Value::Null);
    let diff = super::caddy_admin::json_diff(&b, &a, "before", "after");
    if let Err(e) = sqlx::query(
        "INSERT INTO caddy_host_revisions (host_id, domain, action, actor, before, after, diff) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&domain)
    .bind(action)
    .bind(actor)
    .bind(before.map(|h| serde_json::to_string(h).unwrap_or_default()))
    .bind(after.map(|h| serde_json::to_string(&h).unwrap_or_default()))
    .bind(diff)
    .execute(&state.db)
    .await
    {
        warn!("Failed to record proxy host revision for {domain}: {e}");
    }
}

#[derive(Debug, Serialize)]
pub struct Revision {
    pub id: i64,
    pub host_id: String,
    pub domain: String,
    pub action: String,
    pub actor: String,
    pub diff: String,
    pub created_at: String,
    /// Whether this revision has a `before` snapshot to restore.
    pub restorable: bool,
    /// The definition before this change (None on create). The Host page
    /// submits it as a normal change so undo gets the confirm window too.
    pub before: Option<Value>,
}

type RevisionRow = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
);

/// GET /api/v1/caddy/proxy-hosts/{id}/history — newest first.
pub async fn list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Revision>>, AppError> {
    let rows: Vec<RevisionRow> = sqlx::query_as(
        "SELECT id, host_id, domain, action, actor, diff, created_at, before \
             FROM caddy_host_revisions WHERE host_id = ? ORDER BY id DESC LIMIT 100",
    )
    .bind(&id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(id, host_id, domain, action, actor, diff, created_at, before)| Revision {
                    id,
                    host_id,
                    domain,
                    action,
                    actor,
                    diff: diff.unwrap_or_default(),
                    created_at,
                    restorable: before.is_some(),
                    before: before
                        .as_deref()
                        .and_then(|b| serde_json::from_str::<Value>(b).ok())
                        .filter(|v| !v.is_null()),
                },
            )
            .collect(),
    ))
}

/// Write a full snapshot back (insert or replace by id).
pub(crate) async fn write_snapshot(state: &AppState, h: &CaddyProxyHost) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, enabled, \
           tls_enabled, kind, aliases, path_routes, force_https, hsts, hsts_subdomains, \
           upstream_tls_insecure, upstream_sni, upstream_host_header, fallback_upstream, \
           fallback_host_header, request_headers, request_headers_delete, extra_headers, \
           response_headers_delete, max_body_bytes, flush_immediately, block_exploits, access_list_id, \
           redirect_to, redirect_code, redirect_preserve_path, custom_routes, tags, notes, source, \
           npm_id, npm_kind, npm_advanced_config, needs_review, review_reasons, \
           upstream_read_timeout_ms, upstream_write_timeout_ms) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET domain = excluded.domain, forward_host = excluded.forward_host, \
           forward_port = excluded.forward_port, forward_scheme = excluded.forward_scheme, \
           enabled = excluded.enabled, tls_enabled = excluded.tls_enabled, kind = excluded.kind, \
           aliases = excluded.aliases, path_routes = excluded.path_routes, force_https = excluded.force_https, \
           hsts = excluded.hsts, hsts_subdomains = excluded.hsts_subdomains, \
           upstream_tls_insecure = excluded.upstream_tls_insecure, upstream_sni = excluded.upstream_sni, \
           upstream_host_header = excluded.upstream_host_header, fallback_upstream = excluded.fallback_upstream, \
           fallback_host_header = excluded.fallback_host_header, request_headers = excluded.request_headers, \
           request_headers_delete = excluded.request_headers_delete, extra_headers = excluded.extra_headers, \
           response_headers_delete = excluded.response_headers_delete, max_body_bytes = excluded.max_body_bytes, \
           flush_immediately = excluded.flush_immediately, block_exploits = excluded.block_exploits, \
           access_list_id = excluded.access_list_id, redirect_to = excluded.redirect_to, \
           redirect_code = excluded.redirect_code, redirect_preserve_path = excluded.redirect_preserve_path, \
           custom_routes = excluded.custom_routes, tags = excluded.tags, notes = excluded.notes, \
           source = excluded.source, npm_id = excluded.npm_id, npm_kind = excluded.npm_kind, \
           npm_advanced_config = excluded.npm_advanced_config, needs_review = excluded.needs_review, \
           review_reasons = excluded.review_reasons, upstream_read_timeout_ms = excluded.upstream_read_timeout_ms, \
           upstream_write_timeout_ms = excluded.upstream_write_timeout_ms, updated_at = datetime('now')",
    )
    .bind(&h.id)
    .bind(&h.domain)
    .bind(&h.forward_host)
    .bind(h.forward_port as i64)
    .bind(&h.forward_scheme)
    .bind(h.enabled as i64)
    .bind(h.tls_enabled as i64)
    .bind(&h.kind)
    .bind(j(&h.aliases))
    .bind(j(&h.path_routes))
    .bind(h.force_https as i64)
    .bind(h.hsts as i64)
    .bind(h.hsts_subdomains as i64)
    .bind(h.upstream_tls_insecure as i64)
    .bind(&h.upstream_sni)
    .bind(&h.upstream_host_header)
    .bind(&h.fallback_upstream)
    .bind(&h.fallback_host_header)
    .bind(j(&h.request_headers))
    .bind(j(&h.request_headers_delete))
    .bind(j(&h.extra_headers))
    .bind(j(&h.response_headers_delete))
    .bind(h.max_body_bytes.map(|v| v as i64))
    .bind(h.flush_immediately as i64)
    .bind(h.block_exploits as i64)
    .bind(&h.access_list_id)
    .bind(&h.redirect_to)
    .bind(h.redirect_code as i64)
    .bind(h.redirect_preserve_path as i64)
    .bind(j(&h.custom_routes))
    .bind(j(&h.tags))
    .bind(&h.notes)
    .bind(&h.source)
    .bind(h.npm_id)
    .bind(&h.npm_kind)
    .bind(&h.npm_advanced_config)
    .bind(h.needs_review as i64)
    .bind(j(&h.review_reasons))
    .bind(h.upstream_read_timeout_ms)
    .bind(h.upstream_write_timeout_ms)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to restore proxy host {}: {e}", h.domain);
        AppError::Internal(e.to_string())
    })?;
    Ok(())
}

fn j<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// POST /api/v1/caddy/proxy-hosts/{id}/history/{rev}/restore — undo a change
/// by writing back the definition from before it.
pub async fn restore(
    State(state): State<AppState>,
    Path((id, rev)): Path<(String, i64)>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    let before: Option<Option<String>> =
        sqlx::query_scalar("SELECT before FROM caddy_host_revisions WHERE id = ? AND host_id = ?")
            .bind(rev)
            .bind(&id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let snap = before.ok_or(AppError::NotFound)?.ok_or_else(|| {
        AppError::Validation("this revision created the host; delete it instead".into())
    })?;
    let target: CaddyProxyHost = serde_json::from_str(&snap)
        .map_err(|e| AppError::Internal(format!("stored revision is unreadable: {e}")))?;

    // The restored names must not collide with another row.
    let names: Vec<String> = std::iter::once(target.domain.clone())
        .chain(target.aliases.iter().cloned())
        .collect();
    let others = super::caddy::load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    for o in others.iter().filter(|o| o.id != id) {
        for n in &names {
            if o.domain.eq_ignore_ascii_case(n)
                || o.aliases.iter().any(|a| a.eq_ignore_ascii_case(n))
            {
                return Err(AppError::Conflict(format!(
                    "{n} is now served by proxy host {}",
                    o.domain
                )));
            }
        }
    }
    let now = current(&state, &id).await;
    if target.enabled && !now.as_ref().is_some_and(|n| n.enabled) {
        guard_enable(&state, &target.source).await?;
    }
    write_snapshot(&state, &target).await?;
    if target.enabled || now.as_ref().is_some_and(|n| n.enabled) {
        let _ =
            super::caddy_admin::sync_to_caddy(&state, super::caddy_admin::SyncOptions::mutation())
                .await;
    }
    record_as(
        &state,
        &id,
        &format!("restore #{rev}"),
        now.as_ref(),
        "operator",
    )
    .await;
    current(&state, &id)
        .await
        .map(Json)
        .ok_or(AppError::NotFound)
}
