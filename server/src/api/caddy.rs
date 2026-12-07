//! Caddy proxy hosts (schema v2) and access lists: CRUD + the rows the
//! config generator consumes.

use std::collections::{BTreeMap, HashMap};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use tracing::error;

use super::{AppError, AppState};
use crate::caddy::routes::{valid_header_name, validate_host};
use crate::caddy::{AccessListRow, PathRoute, ProxyHostRow};

pub use super::caddy_admin::{start_caddy_sync_task, sync_to_caddy, SyncOptions};

// ─── DTOs ──────────────────────────────────────────────────

/// A Caddy proxy host as returned to the frontend (also the revision snapshot).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct CaddyProxyHost {
    pub id: String,
    pub domain: String,
    pub forward_host: String,
    pub forward_port: u16,
    pub forward_scheme: String,
    pub enabled: bool,
    pub tls_enabled: bool,
    pub kind: String,
    pub aliases: Vec<String>,
    pub path_routes: Vec<PathRoute>,
    pub force_https: bool,
    pub hsts: bool,
    pub hsts_subdomains: bool,
    pub upstream_tls_insecure: bool,
    pub upstream_sni: Option<String>,
    pub upstream_host_header: Option<String>,
    pub upstream_read_timeout_ms: Option<i64>,
    pub upstream_write_timeout_ms: Option<i64>,
    pub fallback_upstream: Option<String>,
    pub fallback_host_header: Option<String>,
    pub request_headers: BTreeMap<String, String>,
    pub request_headers_delete: Vec<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub response_headers_delete: Vec<String>,
    pub max_body_bytes: Option<u64>,
    pub flush_immediately: bool,
    pub block_exploits: bool,
    pub access_list_id: Option<String>,
    pub redirect_to: Option<String>,
    pub redirect_code: u16,
    pub redirect_preserve_path: bool,
    pub custom_routes: Vec<Value>,
    pub tags: Vec<String>,
    pub notes: Option<String>,
    pub source: String,
    pub npm_id: Option<i64>,
    pub npm_kind: Option<String>,
    pub npm_advanced_config: Option<String>,
    pub needs_review: bool,
    pub review_reasons: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn yes() -> bool {
    true
}
fn kind_proxy() -> String {
    "proxy".into()
}
fn default_scheme() -> String {
    "http".to_string()
}
fn code_301() -> u16 {
    301
}
fn empty_object() -> Value {
    Value::Object(Default::default())
}

/// Request body for creating / updating a proxy host. Every v2 field has a
/// default, so a v1 body (domain, forward_*, tls_enabled) is still accepted.
/// `PUT` replaces the whole definition.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CaddyProxyHostRequest {
    pub domain: String,
    #[serde(default)]
    pub forward_host: String,
    #[serde(default)]
    pub forward_port: u16,
    #[serde(default = "default_scheme")]
    pub forward_scheme: String,
    #[serde(default)]
    pub tls_enabled: bool,
    #[serde(default = "kind_proxy")]
    pub kind: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub path_routes: Vec<PathRoute>,
    #[serde(default = "yes")]
    pub force_https: bool,
    #[serde(default)]
    pub hsts: bool,
    #[serde(default)]
    pub hsts_subdomains: bool,
    #[serde(default)]
    pub upstream_tls_insecure: bool,
    #[serde(default)]
    pub upstream_sni: Option<String>,
    #[serde(default)]
    pub upstream_host_header: Option<String>,
    #[serde(default)]
    pub upstream_read_timeout_ms: Option<i64>,
    #[serde(default)]
    pub upstream_write_timeout_ms: Option<i64>,
    #[serde(default)]
    pub fallback_upstream: Option<String>,
    #[serde(default)]
    pub fallback_host_header: Option<String>,
    /// Validated in `validate` (not by serde) so a bad value is a 400.
    #[serde(default = "empty_object")]
    pub request_headers: Value,
    #[serde(default)]
    pub request_headers_delete: Vec<String>,
    #[serde(default = "empty_object")]
    pub extra_headers: Value,
    #[serde(default)]
    pub response_headers_delete: Vec<String>,
    #[serde(default)]
    pub max_body_bytes: Option<u64>,
    #[serde(default)]
    pub flush_immediately: bool,
    #[serde(default)]
    pub block_exploits: bool,
    #[serde(default)]
    pub access_list_id: Option<String>,
    #[serde(default)]
    pub redirect_to: Option<String>,
    #[serde(default = "code_301")]
    pub redirect_code: u16,
    #[serde(default = "yes")]
    pub redirect_preserve_path: bool,
    #[serde(default)]
    pub custom_routes: Vec<Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// Honoured by `PUT` only (clears/sets the review flag); `POST` writes 0.
    #[serde(default)]
    pub needs_review: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleRequest {
    pub enabled: bool,
}

// ─── Row mapping ────────────────────────────────────────────

pub(crate) const HOST_COLUMNS: &str =
    "id, domain, forward_host, forward_port, forward_scheme, enabled, \
    tls_enabled, kind, aliases, path_routes, force_https, hsts, hsts_subdomains, \
    upstream_tls_insecure, upstream_sni, upstream_host_header, upstream_read_timeout_ms, upstream_write_timeout_ms, fallback_upstream, \
    fallback_host_header, request_headers, request_headers_delete, extra_headers, \
    response_headers_delete, max_body_bytes, flush_immediately, block_exploits, access_list_id, \
    redirect_to, redirect_code, redirect_preserve_path, custom_routes, tags, notes, source, \
    npm_id, npm_kind, npm_advanced_config, needs_review, review_reasons, created_at, updated_at";

fn json_col<T: serde::de::DeserializeOwned + Default>(v: Option<String>) -> T {
    v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn opt_str(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

pub(crate) fn host_from_row(r: &sqlx::sqlite::SqliteRow) -> CaddyProxyHost {
    let b = |c: &str| r.get::<i64, _>(c) != 0;
    CaddyProxyHost {
        id: r.get("id"),
        domain: r.get("domain"),
        forward_host: r.get("forward_host"),
        forward_port: u16::try_from(r.get::<i64, _>("forward_port")).unwrap_or(0),
        forward_scheme: r.get("forward_scheme"),
        enabled: b("enabled"),
        tls_enabled: b("tls_enabled"),
        kind: r.get("kind"),
        aliases: json_col(r.get("aliases")),
        path_routes: json_col(r.get("path_routes")),
        force_https: b("force_https"),
        hsts: b("hsts"),
        hsts_subdomains: b("hsts_subdomains"),
        upstream_tls_insecure: b("upstream_tls_insecure"),
        upstream_sni: opt_str(r.get("upstream_sni")),
        upstream_host_header: opt_str(r.get("upstream_host_header")),
        upstream_read_timeout_ms: r.get("upstream_read_timeout_ms"),
        upstream_write_timeout_ms: r.get("upstream_write_timeout_ms"),
        fallback_upstream: opt_str(r.get("fallback_upstream")),
        fallback_host_header: opt_str(r.get("fallback_host_header")),
        request_headers: json_col(r.get("request_headers")),
        request_headers_delete: json_col(r.get("request_headers_delete")),
        extra_headers: json_col(r.get("extra_headers")),
        response_headers_delete: json_col(r.get("response_headers_delete")),
        max_body_bytes: r
            .get::<Option<i64>, _>("max_body_bytes")
            .and_then(|v| u64::try_from(v).ok()),
        flush_immediately: b("flush_immediately"),
        block_exploits: b("block_exploits"),
        access_list_id: opt_str(r.get("access_list_id")),
        redirect_to: opt_str(r.get("redirect_to")),
        redirect_code: u16::try_from(r.get::<i64, _>("redirect_code")).unwrap_or(301),
        redirect_preserve_path: b("redirect_preserve_path"),
        custom_routes: json_col(r.get("custom_routes")),
        tags: json_col(r.get("tags")),
        notes: opt_str(r.get("notes")),
        source: r.get("source"),
        npm_id: r.get("npm_id"),
        npm_kind: r.get("npm_kind"),
        npm_advanced_config: opt_str(r.get("npm_advanced_config")),
        needs_review: b("needs_review"),
        review_reasons: json_col(r.get("review_reasons")),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

/// Generator row for a stored host.
pub(crate) fn to_generator_row(
    h: &CaddyProxyHost,
    acls: &HashMap<String, AccessListRow>,
) -> ProxyHostRow {
    ProxyHostRow {
        id: h.id.clone(),
        domain: h.domain.clone(),
        forward_host: h.forward_host.clone(),
        forward_port: h.forward_port,
        forward_scheme: h.forward_scheme.clone(),
        tls_enabled: h.tls_enabled,
        kind: h.kind.clone(),
        aliases: h.aliases.clone(),
        path_routes: h.path_routes.clone(),
        http_also: !h.force_https,
        hsts: h.hsts,
        hsts_subdomains: h.hsts_subdomains,
        upstream_tls_insecure: h.upstream_tls_insecure,
        upstream_sni: h.upstream_sni.clone().unwrap_or_default(),
        upstream_host_header: h.upstream_host_header.clone().unwrap_or_default(),
        upstream_read_timeout_ms: h.upstream_read_timeout_ms,
        upstream_write_timeout_ms: h.upstream_write_timeout_ms,
        fallback_upstream: h.fallback_upstream.clone().unwrap_or_default(),
        fallback_host_header: h.fallback_host_header.clone().unwrap_or_default(),
        request_headers: h.request_headers.clone(),
        request_headers_delete: h.request_headers_delete.clone(),
        extra_headers: h.extra_headers.clone(),
        response_headers_delete: h.response_headers_delete.clone(),
        max_body_bytes: h.max_body_bytes,
        flush_immediately: h.flush_immediately,
        block_exploits: h.block_exploits,
        access_list: h
            .access_list_id
            .as_ref()
            .and_then(|id| acls.get(id).cloned()),
        redirect_to: h.redirect_to.clone().unwrap_or_default(),
        redirect_code: h.redirect_code,
        redirect_preserve_path: h.redirect_preserve_path,
        custom_routes: h.custom_routes.clone(),
    }
}

pub(crate) async fn load_hosts(
    state: &AppState,
    enabled_only: bool,
) -> Result<Vec<CaddyProxyHost>, sqlx::Error> {
    let sql = format!(
        "SELECT {HOST_COLUMNS} FROM caddy_proxy_hosts {} ORDER BY domain",
        if enabled_only {
            "WHERE enabled = 1"
        } else {
            ""
        }
    );
    let rows = sqlx::query(&sql).fetch_all(&state.db).await?;
    Ok(rows.iter().map(host_from_row).collect())
}

pub(crate) async fn load_access_lists(
    state: &AppState,
) -> Result<HashMap<String, AccessListRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, name, allow_cidrs, deny_cidrs, users, satisfy_any FROM caddy_access_lists",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let users: Vec<AccessListUser> = json_col(r.get("users"));
            let acl = AccessListRow {
                id: r.get("id"),
                name: r.get("name"),
                allow_cidrs: json_col(r.get("allow_cidrs")),
                deny_cidrs: json_col(r.get("deny_cidrs")),
                users: users
                    .into_iter()
                    .map(|u| (u.username, u.password_hash))
                    .collect(),
                satisfy_any: r.get::<i64, _>("satisfy_any") != 0,
            };
            (acl.id.clone(), acl)
        })
        .collect())
}

/// Enabled hosts as generator rows (used by every push and the preview).
pub(crate) async fn load_generator_rows(state: &AppState) -> Result<Vec<ProxyHostRow>, String> {
    let hosts = load_hosts(state, true)
        .await
        .map_err(|e| format!("failed to load proxy hosts: {e}"))?;
    let acls = load_access_lists(state)
        .await
        .map_err(|e| format!("failed to load access lists: {e}"))?;
    Ok(hosts.iter().map(|h| to_generator_row(h, &acls)).collect())
}

pub(crate) async fn fetch_host_by_id(
    state: &AppState,
    id: &str,
) -> Result<CaddyProxyHost, AppError> {
    let row = sqlx::query(&format!(
        "SELECT {HOST_COLUMNS} FROM caddy_proxy_hosts WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to fetch caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?
    .ok_or(AppError::NotFound)?;
    Ok(host_from_row(&row))
}

// ─── Validation ─────────────────────────────────────────────

fn header_map(v: &Value, field: &str) -> Result<BTreeMap<String, String>, AppError> {
    let obj = v
        .as_object()
        .ok_or_else(|| AppError::Validation(format!("{field} must be an object")))?;
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        if !valid_header_name(k) {
            return Err(AppError::Validation(format!(
                "{field}: invalid header name {k:?}"
            )));
        }
        let s = val.as_str().ok_or_else(|| {
            AppError::Validation(format!("{field}: value of {k} must be a string"))
        })?;
        out.insert(k.clone(), s.to_string());
    }
    Ok(out)
}

/// A normalised, validated request.
struct Normalized {
    row: ProxyHostRow,
    domain: String,
    aliases: Vec<String>,
    request_headers: BTreeMap<String, String>,
    extra_headers: BTreeMap<String, String>,
    tags: Vec<String>,
}

fn trimmed(v: &Option<String>) -> Option<String> {
    v.as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn validate(
    state: &AppState,
    body: &CaddyProxyHostRequest,
    except_id: Option<&str>,
) -> Result<Normalized, AppError> {
    let domain = body
        .domain
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() {
        return Err(AppError::Validation("domain is required".into()));
    }
    let mut aliases: Vec<String> = Vec::new();
    for a in &body.aliases {
        let a = a.trim().trim_end_matches('.').to_ascii_lowercase();
        if a.is_empty() {
            return Err(AppError::Validation("aliases must not be empty".into()));
        }
        if a == domain {
            return Err(AppError::Validation(format!(
                "alias {a} is the same as the domain"
            )));
        }
        if aliases.contains(&a) {
            return Err(AppError::Validation(format!("duplicate alias {a}")));
        }
        aliases.push(a);
    }
    let request_headers = header_map(&body.request_headers, "request_headers")?;
    let extra_headers = header_map(&body.extra_headers, "extra_headers")?;
    let mut tags = Vec::new();
    for t in &body.tags {
        let t = t.trim().to_string();
        if t.is_empty() || t.len() > 32 {
            return Err(AppError::Validation("tags must be 1-32 characters".into()));
        }
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    if let Some(id) = trimmed(&body.access_list_id) {
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM caddy_access_lists WHERE id = ?")
                .bind(&id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
        if exists.is_none() {
            return Err(AppError::Validation(format!(
                "access list {id} does not exist"
            )));
        }
    }
    if let Some(sni) = trimmed(&body.upstream_sni) {
        if sni != "{http.request.host}" && !crate::caddy::config::valid_hostname(&sni) {
            return Err(AppError::Validation(
                "upstream_sni must be a hostname or {http.request.host}".into(),
            ));
        }
    }
    if let Some(h) = trimmed(&body.upstream_host_header) {
        if h.contains(char::is_whitespace) {
            return Err(AppError::Validation(
                "upstream_host_header must not contain spaces".into(),
            ));
        }
    }

    // Shape checks shared with the generator.
    let row = ProxyHostRow {
        id: String::new(),
        domain: domain.clone(),
        forward_host: body.forward_host.trim().to_string(),
        forward_port: body.forward_port,
        forward_scheme: body.forward_scheme.clone(),
        tls_enabled: body.tls_enabled,
        kind: body.kind.clone(),
        aliases: aliases.clone(),
        path_routes: body.path_routes.clone(),
        http_also: !body.force_https,
        hsts: body.hsts,
        hsts_subdomains: body.hsts_subdomains,
        upstream_tls_insecure: body.upstream_tls_insecure,
        upstream_sni: trimmed(&body.upstream_sni).unwrap_or_default(),
        upstream_host_header: trimmed(&body.upstream_host_header).unwrap_or_default(),
        upstream_read_timeout_ms: body.upstream_read_timeout_ms,
        upstream_write_timeout_ms: body.upstream_write_timeout_ms,
        fallback_upstream: trimmed(&body.fallback_upstream).unwrap_or_default(),
        fallback_host_header: trimmed(&body.fallback_host_header).unwrap_or_default(),
        request_headers: request_headers.clone(),
        request_headers_delete: body.request_headers_delete.clone(),
        extra_headers: extra_headers.clone(),
        response_headers_delete: body.response_headers_delete.clone(),
        max_body_bytes: body.max_body_bytes,
        flush_immediately: body.flush_immediately,
        block_exploits: body.block_exploits,
        access_list: None,
        redirect_to: trimmed(&body.redirect_to).unwrap_or_default(),
        redirect_code: body.redirect_code,
        redirect_preserve_path: body.redirect_preserve_path,
        custom_routes: body.custom_routes.clone(),
    };
    validate_host(&row).map_err(|e| AppError::Validation(e.to_string()))?;
    let mut row = row;
    row.access_list = match trimmed(&body.access_list_id) {
        Some(id) => load_access_lists(state)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .remove(&id),
        None => None,
    };

    // TLS names must be in a zone the DNS token owns.
    if body.tls_enabled {
        let zones = super::caddy_admin::get_setting(state, "caddy_acme_zones")
            .await
            .unwrap_or_default();
        let zones: Vec<String> = zones
            .split([',', ' ', '\n'])
            .map(|z| z.trim().to_string())
            .filter(|z| !z.is_empty())
            .collect();
        let public: Vec<String> = std::iter::once(domain.clone())
            .chain(aliases.iter().cloned())
            .filter(|n| !crate::caddy::config::is_private_tld(n))
            .collect();
        crate::caddy::tls_subjects(&public, &zones)
            .map_err(|e| AppError::Validation(e.to_string()))?;
    }

    // Every hostname is served by exactly one row.
    let others = load_hosts(state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    for o in others.iter().filter(|o| Some(o.id.as_str()) != except_id) {
        let theirs: Vec<&str> = std::iter::once(o.domain.as_str())
            .chain(o.aliases.iter().map(String::as_str))
            .collect();
        for name in std::iter::once(&domain).chain(aliases.iter()) {
            if theirs.iter().any(|t| t.eq_ignore_ascii_case(name)) {
                return Err(AppError::Conflict(format!(
                    "{name} is already served by proxy host {}",
                    o.domain
                )));
            }
        }
    }

    Ok(Normalized {
        row,
        domain,
        aliases,
        request_headers,
        extra_headers,
        tags,
    })
}

/// Validate a body without writing it (test-before-save); returns the
/// generator row it would produce.
pub(crate) async fn validate_request(
    state: &AppState,
    body: &CaddyProxyHostRequest,
    except_id: Option<&str>,
) -> Result<ProxyHostRow, AppError> {
    let mut row = validate(state, body, except_id).await?.row;
    row.id = except_id.unwrap_or("candidate").to_string();
    Ok(row)
}

fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

async fn row_enabled(state: &AppState, id: &str) -> Result<Option<(bool, String)>, AppError> {
    let v: Option<(i64, String)> =
        sqlx::query_as("SELECT enabled, source FROM caddy_proxy_hosts WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(v.map(|(e, s)| (e != 0, s)))
}

/// Push after a mutation. SQLite stays the source of truth: the HTTP result
/// of the mutation does not depend on the push; its outcome is visible in
/// `GET /caddy/status`.
async fn push_after_mutation(state: &AppState) {
    let _ = sync_to_caddy(state, SyncOptions::mutation()).await;
}

// ─── Handlers ──────────────────────────────────────────────

/// GET /api/v1/caddy/proxy-hosts — list all proxy hosts from SQLite.
pub async fn list(State(state): State<AppState>) -> Result<Json<Vec<CaddyProxyHost>>, AppError> {
    load_hosts(&state, false).await.map(Json).map_err(|e| {
        error!("Failed to list caddy proxy hosts: {e}");
        AppError::Internal(e.to_string())
    })
}

/// GET /api/v1/caddy/proxy-hosts/{id}
pub async fn get_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    fetch_host_by_id(&state, &id).await.map(Json)
}

/// Bind every writable column of `body` (in `WRITE_COLUMNS` order).
fn bind_body<'q>(
    q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    body: &'q CaddyProxyHostRequest,
    n: &'q Normalized,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    q.bind(n.domain.clone())
        .bind(body.forward_host.trim().to_string())
        .bind(body.forward_port as i64)
        .bind(body.forward_scheme.clone())
        .bind(body.tls_enabled as i64)
        .bind(body.kind.clone())
        .bind(to_json(&n.aliases))
        .bind(to_json(&body.path_routes))
        .bind(body.force_https as i64)
        .bind(body.hsts as i64)
        .bind(body.hsts_subdomains as i64)
        .bind(body.upstream_tls_insecure as i64)
        .bind(trimmed(&body.upstream_sni))
        .bind(trimmed(&body.upstream_host_header))
        .bind(body.upstream_read_timeout_ms)
        .bind(body.upstream_write_timeout_ms)
        .bind(trimmed(&body.fallback_upstream))
        .bind(trimmed(&body.fallback_host_header))
        .bind(to_json(&n.request_headers))
        .bind(to_json(&body.request_headers_delete))
        .bind(to_json(&n.extra_headers))
        .bind(to_json(&body.response_headers_delete))
        .bind(body.max_body_bytes.map(|v| v as i64))
        .bind(body.flush_immediately as i64)
        .bind(body.block_exploits as i64)
        .bind(trimmed(&body.access_list_id))
        .bind(trimmed(&body.redirect_to))
        .bind(body.redirect_code as i64)
        .bind(body.redirect_preserve_path as i64)
        .bind(to_json(&body.custom_routes))
        .bind(to_json(&n.tags))
        .bind(trimmed(&body.notes))
}

const WRITE_COLUMNS: &[&str] = &[
    "domain",
    "forward_host",
    "forward_port",
    "forward_scheme",
    "tls_enabled",
    "kind",
    "aliases",
    "path_routes",
    "force_https",
    "hsts",
    "hsts_subdomains",
    "upstream_tls_insecure",
    "upstream_sni",
    "upstream_host_header",
    "upstream_read_timeout_ms",
    "upstream_write_timeout_ms",
    "fallback_upstream",
    "fallback_host_header",
    "request_headers",
    "request_headers_delete",
    "extra_headers",
    "response_headers_delete",
    "max_body_bytes",
    "flush_immediately",
    "block_exploits",
    "access_list_id",
    "redirect_to",
    "redirect_code",
    "redirect_preserve_path",
    "custom_routes",
    "tags",
    "notes",
];

/// Insert a new proxy host. `push` = load the new config into Caddy right
/// away (direct mode); the change workflow pushes once itself.
pub(crate) async fn create_host(
    state: &AppState,
    body: &CaddyProxyHostRequest,
    push: bool,
    actor: &str,
) -> Result<CaddyProxyHost, AppError> {
    let n = validate(state, body, None).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let mut candidate = n.row.clone();
    candidate.id = id.clone();
    super::caddy_admin::check_host_generates(state, None, Some(candidate)).await?;
    let placeholders = vec!["?"; WRITE_COLUMNS.len()].join(", ");
    let sql = format!(
        "INSERT INTO caddy_proxy_hosts (id, {}) VALUES (?, {placeholders})",
        WRITE_COLUMNS.join(", ")
    );
    bind_body(sqlx::query(&sql).bind(&id), body, &n)
        .execute(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to create caddy proxy host: {e}");
            AppError::Internal(e.to_string())
        })?;

    // New rows are enabled (migration 020 default), so the served set changed.
    if push {
        push_after_mutation(state).await;
    }
    super::caddy_history::record_as(state, &id, "create", None, actor).await;
    fetch_host_by_id(state, &id).await
}

/// POST /api/v1/caddy/proxy-hosts — create a new proxy host.
pub async fn create(
    State(state): State<AppState>,
    Json(body): Json<CaddyProxyHostRequest>,
) -> Result<(StatusCode, Json<CaddyProxyHost>), AppError> {
    let host = create_host(&state, &body, true, "operator").await?;
    Ok((StatusCode::CREATED, Json(host)))
}

/// Replace a proxy host definition (see `create_host` for `push`).
pub(crate) async fn update_host(
    state: &AppState,
    id: &str,
    body: &CaddyProxyHostRequest,
    push: bool,
    actor: &str,
) -> Result<CaddyProxyHost, AppError> {
    let before = fetch_host_by_id(state, id).await?;
    let n = validate(state, body, Some(id)).await?;
    if before.enabled {
        let mut candidate = n.row.clone();
        candidate.id = id.to_string();
        super::caddy_admin::check_host_generates(state, Some(id), Some(candidate)).await?;
    }
    let sets = WRITE_COLUMNS
        .iter()
        .map(|c| format!("{c} = ?"))
        .collect::<Vec<_>>()
        .join(", ");
    let review = body
        .needs_review
        .map(|r| {
            if r {
                ", needs_review = 1"
            } else {
                ", needs_review = 0, review_reasons = NULL"
            }
        })
        .unwrap_or("");
    let sql = format!(
        "UPDATE caddy_proxy_hosts SET {sets}{review}, updated_at = datetime('now') WHERE id = ?"
    );
    bind_body(sqlx::query(&sql), body, &n)
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to update caddy proxy host: {e}");
            AppError::Internal(e.to_string())
        })?;

    // Editing a disabled row changes nothing Caddy serves: no push.
    if push && before.enabled {
        push_after_mutation(state).await;
    }
    super::caddy_history::record_as(state, id, "update", Some(&before), actor).await;
    fetch_host_by_id(state, id).await
}

/// PUT /api/v1/caddy/proxy-hosts/{id} — replace a proxy host definition.
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<CaddyProxyHostRequest>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    update_host(&state, &id, &body, true, "operator")
        .await
        .map(Json)
}

/// Delete a proxy host (see `create_host` for `push`).
pub(crate) async fn delete_host(
    state: &AppState,
    id: &str,
    push: bool,
    actor: &str,
) -> Result<(), AppError> {
    let before = fetch_host_by_id(state, id).await?;
    let affected = sqlx::query("DELETE FROM caddy_proxy_hosts WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to delete caddy proxy host: {e}");
            AppError::Internal(e.to_string())
        })?
        .rows_affected();
    if affected == 0 {
        return Err(AppError::NotFound);
    }
    if push && before.enabled {
        push_after_mutation(state).await;
    }
    super::caddy_history::record_as(state, id, "delete", Some(&before), actor).await;
    Ok(())
}

/// DELETE /api/v1/caddy/proxy-hosts/{id} — delete a proxy host.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    delete_host(&state, &id, true, "operator").await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Imported rows stay disabled until Panoptikon owns Caddy.
pub(crate) async fn guard_enable(state: &AppState, source: &str) -> Result<(), AppError> {
    if source == "npm-import" && !super::caddy_admin::CaddySettings::load(state).await.managed {
        return Err(AppError::Conflict(
            "imported host cannot be enabled until Caddy is managed by Panoptikon (caddy_managed setting)"
                .into(),
        ));
    }
    Ok(())
}

/// Enable or disable a proxy host (see `create_host` for `push`).
pub(crate) async fn toggle_host(
    state: &AppState,
    id: &str,
    enabled: bool,
    push: bool,
    actor: &str,
) -> Result<CaddyProxyHost, AppError> {
    let (was_enabled, source) = row_enabled(state, id).await?.ok_or(AppError::NotFound)?;
    let before = fetch_host_by_id(state, id).await?;
    if enabled && !was_enabled {
        guard_enable(state, &source).await?;
        let acls = load_access_lists(state)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        super::caddy_admin::check_host_generates(
            state,
            Some(id),
            Some(to_generator_row(&before, &acls)),
        )
        .await?;
    }
    sqlx::query(
        "UPDATE caddy_proxy_hosts SET enabled = ?, updated_at = datetime('now') WHERE id = ?",
    )
    .bind(enabled as i64)
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to toggle caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?;
    if enabled != was_enabled {
        if push {
            push_after_mutation(state).await;
        }
        super::caddy_history::record_as(
            state,
            id,
            if enabled { "enable" } else { "disable" },
            Some(&before),
            actor,
        )
        .await;
    }
    fetch_host_by_id(state, id).await
}

/// POST /api/v1/caddy/proxy-hosts/{id}/toggle — enable/disable a proxy host.
pub async fn toggle(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ToggleRequest>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    toggle_host(&state, &id, body.enabled, true, "operator")
        .await
        .map(Json)
}

// ─── Access lists ───────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct AccessListUser {
    username: String,
    #[serde(default)]
    password_hash: String,
}

#[derive(Debug, Serialize)]
pub struct AccessList {
    pub id: String,
    pub name: String,
    pub allow_cidrs: Vec<String>,
    pub deny_cidrs: Vec<String>,
    /// Usernames only; hashes are never returned.
    pub users: Vec<String>,
    pub satisfy_any: bool,
    pub npm_id: Option<i64>,
    pub host_count: i64,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AccessListUserInput {
    pub username: String,
    /// New password; empty keeps the stored hash for an existing user.
    #[serde(default)]
    pub password: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AccessListRequest {
    pub name: String,
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
    #[serde(default)]
    pub deny_cidrs: Vec<String>,
    #[serde(default)]
    pub users: Vec<AccessListUserInput>,
    #[serde(default)]
    pub satisfy_any: bool,
}

async fn list_access_lists_inner(state: &AppState) -> Result<Vec<AccessList>, AppError> {
    let rows = sqlx::query(
        "SELECT a.id, a.name, a.allow_cidrs, a.deny_cidrs, a.users, a.satisfy_any, a.npm_id, \
         (SELECT COUNT(*) FROM caddy_proxy_hosts h WHERE h.access_list_id = a.id) AS host_count \
         FROM caddy_access_lists a ORDER BY a.name",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(rows
        .iter()
        .map(|r| {
            let users: Vec<AccessListUser> = json_col(r.get("users"));
            AccessList {
                id: r.get("id"),
                name: r.get("name"),
                allow_cidrs: json_col(r.get("allow_cidrs")),
                deny_cidrs: json_col(r.get("deny_cidrs")),
                users: users.into_iter().map(|u| u.username).collect(),
                satisfy_any: r.get::<i64, _>("satisfy_any") != 0,
                npm_id: r.get("npm_id"),
                host_count: r.get("host_count"),
            }
        })
        .collect())
}

/// GET /api/v1/caddy/access-lists
pub async fn list_access_lists(
    State(state): State<AppState>,
) -> Result<Json<Vec<AccessList>>, AppError> {
    list_access_lists_inner(&state).await.map(Json)
}

/// Full access-list row including password hashes, for change snapshots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessListRecord {
    pub id: String,
    pub name: String,
    pub allow_cidrs: Vec<String>,
    pub deny_cidrs: Vec<String>,
    pub users: Vec<AccessListUser>,
    pub satisfy_any: bool,
}

impl AccessListRecord {
    pub fn usernames(&self) -> Vec<String> {
        self.users.iter().map(|u| u.username.clone()).collect()
    }
    pub fn to_generator_row(&self) -> AccessListRow {
        AccessListRow {
            id: self.id.clone(),
            name: self.name.clone(),
            allow_cidrs: self.allow_cidrs.clone(),
            deny_cidrs: self.deny_cidrs.clone(),
            users: self
                .users
                .iter()
                .map(|u| (u.username.clone(), u.password_hash.clone()))
                .collect(),
            satisfy_any: self.satisfy_any,
        }
    }
    /// Planned generator row from a request; new passwords get a placeholder hash.
    pub fn planned(id: &str, body: &AccessListRequest, before: Option<&Self>) -> Self {
        let users = body
            .users
            .iter()
            .map(|u| {
                let hash = before
                    .and_then(|b| b.users.iter().find(|o| o.username == u.username.trim()))
                    .filter(|_| u.password.is_empty())
                    .map(|o| o.password_hash.clone())
                    .unwrap_or_else(|| "$planned$".into());
                AccessListUser {
                    username: u.username.trim().to_string(),
                    password_hash: hash,
                }
            })
            .collect();
        Self {
            id: id.to_string(),
            name: body.name.trim().to_string(),
            allow_cidrs: body
                .allow_cidrs
                .iter()
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect(),
            deny_cidrs: body
                .deny_cidrs
                .iter()
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect(),
            users,
            satisfy_any: body.satisfy_any,
        }
    }
}

pub(crate) async fn fetch_access_list_record(
    state: &AppState,
    id: &str,
) -> Result<AccessListRecord, AppError> {
    let r = sqlx::query(
        "SELECT id, name, allow_cidrs, deny_cidrs, users, satisfy_any FROM caddy_access_lists WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .ok_or(AppError::NotFound)?;
    Ok(AccessListRecord {
        id: r.get("id"),
        name: r.get("name"),
        allow_cidrs: json_col(r.get("allow_cidrs")),
        deny_cidrs: json_col(r.get("deny_cidrs")),
        users: json_col(r.get("users")),
        satisfy_any: r.get::<i64, _>("satisfy_any") != 0,
    })
}

pub(crate) fn validate_access_list_request(
    body: &AccessListRequest,
    existing: Option<&AccessListRecord>,
) -> Result<(), AppError> {
    if body.name.trim().is_empty() {
        return Err(AppError::Validation("name is required".into()));
    }
    let allow = clean_cidrs(&body.allow_cidrs, "allow_cidrs")?;
    let deny = clean_cidrs(&body.deny_cidrs, "deny_cidrs")?;
    for u in &body.users {
        let name = u.username.trim();
        if name.is_empty() || name.contains(':') {
            return Err(AppError::Validation(
                "usernames must be non-empty without ':'".into(),
            ));
        }
        if u.password.is_empty()
            && !existing.is_some_and(|e| e.users.iter().any(|o| o.username == name))
        {
            return Err(AppError::Validation(format!(
                "user {name} needs a password"
            )));
        }
    }
    if allow.is_empty() && deny.is_empty() && body.users.is_empty() {
        return Err(AppError::Validation(
            "an access list needs at least one range or user".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn create_access_list_inner(
    state: &AppState,
    body: &AccessListRequest,
) -> Result<String, AppError> {
    validate_access_list_request(body, None)?;
    let id = uuid::Uuid::new_v4().to_string();
    save_access_list(state, &id, body, vec![], true).await?;
    Ok(id)
}

pub(crate) async fn update_access_list_inner(
    state: &AppState,
    id: &str,
    body: &AccessListRequest,
) -> Result<(), AppError> {
    let before = fetch_access_list_record(state, id).await?;
    validate_access_list_request(body, Some(&before))?;
    save_access_list(state, id, body, before.users, false).await
}

pub(crate) async fn delete_access_list_inner(state: &AppState, id: &str) -> Result<(), AppError> {
    fetch_access_list_record(state, id).await?;
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM caddy_proxy_hosts WHERE access_list_id = ?")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    if n > 0 {
        return Err(AppError::Conflict(format!(
            "access list is used by {n} proxy host(s)"
        )));
    }
    sqlx::query("DELETE FROM caddy_access_lists WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(())
}

/// Restore a snapshot: `None` deletes the row, `Some` upserts it verbatim (no re-hash).
pub(crate) async fn restore_access_list(
    state: &AppState,
    id: &str,
    record: Option<&AccessListRecord>,
) -> Result<(), AppError> {
    match record {
        None => {
            sqlx::query("DELETE FROM caddy_access_lists WHERE id = ?")
                .bind(id)
                .execute(&state.db)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            Ok(())
        }
        Some(r) => {
            sqlx::query(
                "INSERT INTO caddy_access_lists (name, allow_cidrs, deny_cidrs, users, satisfy_any, id) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name, allow_cidrs=excluded.allow_cidrs, deny_cidrs=excluded.deny_cidrs, users=excluded.users, satisfy_any=excluded.satisfy_any, updated_at=datetime('now')",
            )
            .bind(&r.name)
            .bind(to_json(&r.allow_cidrs))
            .bind(to_json(&r.deny_cidrs))
            .bind(to_json(&r.users))
            .bind(r.satisfy_any as i64)
            .bind(&r.id)
            .execute(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
            Ok(())
        }
    }
}

fn clean_cidrs(items: &[String], field: &str) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for c in items.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
        if c.parse::<ipnetwork::IpNetwork>().is_err() {
            return Err(AppError::Validation(format!(
                "{field}: {c} is not an IP or CIDR"
            )));
        }
        out.push(c.to_string());
    }
    Ok(out)
}

async fn save_access_list(
    state: &AppState,
    id: &str,
    body: &AccessListRequest,
    existing_users: Vec<AccessListUser>,
    insert: bool,
) -> Result<(), AppError> {
    if body.name.trim().is_empty() {
        return Err(AppError::Validation("name is required".into()));
    }
    let allow = clean_cidrs(&body.allow_cidrs, "allow_cidrs")?;
    let deny = clean_cidrs(&body.deny_cidrs, "deny_cidrs")?;
    let mut users = Vec::new();
    for u in &body.users {
        let name = u.username.trim();
        if name.is_empty() || name.contains(':') {
            return Err(AppError::Validation(
                "usernames must be non-empty without ':'".into(),
            ));
        }
        let hash = if !u.password.is_empty() {
            bcrypt::hash(&u.password, bcrypt::DEFAULT_COST)
                .map_err(|e| AppError::Internal(format!("bcrypt: {e}")))?
        } else if let Some(old) = existing_users.iter().find(|o| o.username == name) {
            old.password_hash.clone()
        } else {
            return Err(AppError::Validation(format!(
                "user {name} needs a password"
            )));
        };
        users.push(AccessListUser {
            username: name.to_string(),
            password_hash: hash,
        });
    }
    if allow.is_empty() && deny.is_empty() && users.is_empty() {
        return Err(AppError::Validation(
            "an access list needs at least one range or user".into(),
        ));
    }
    let sql = if insert {
        "INSERT INTO caddy_access_lists (name, allow_cidrs, deny_cidrs, users, satisfy_any, id) VALUES (?, ?, ?, ?, ?, ?)"
    } else {
        "UPDATE caddy_access_lists SET name = ?, allow_cidrs = ?, deny_cidrs = ?, users = ?, satisfy_any = ?, updated_at = datetime('now') WHERE id = ?"
    };
    sqlx::query(sql)
        .bind(body.name.trim())
        .bind(to_json(&allow))
        .bind(to_json(&deny))
        .bind(to_json(&users))
        .bind(body.satisfy_any as i64)
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(())
}

async fn access_list_in_use(state: &AppState, id: &str) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caddy_proxy_hosts WHERE access_list_id = ? AND enabled = 1",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(n > 0)
}

/// POST /api/v1/caddy/access-lists
pub async fn create_access_list(
    State(state): State<AppState>,
    Json(body): Json<AccessListRequest>,
) -> Result<(StatusCode, Json<Vec<AccessList>>), AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    save_access_list(&state, &id, &body, vec![], true).await?;
    Ok((
        StatusCode::CREATED,
        Json(list_access_lists_inner(&state).await?),
    ))
}

/// PUT /api/v1/caddy/access-lists/{id}
pub async fn update_access_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AccessListRequest>,
) -> Result<Json<Vec<AccessList>>, AppError> {
    let existing: Option<String> =
        sqlx::query_scalar("SELECT users FROM caddy_access_lists WHERE id = ?")
            .bind(&id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    let existing = existing.ok_or(AppError::NotFound)?;
    save_access_list(&state, &id, &body, json_col(Some(existing)), false).await?;
    if access_list_in_use(&state, &id).await? {
        push_after_mutation(&state).await;
    }
    Ok(Json(list_access_lists_inner(&state).await?))
}

/// DELETE /api/v1/caddy/access-lists/{id} — refused while hosts use it.
pub async fn delete_access_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM caddy_proxy_hosts WHERE access_list_id = ?")
            .bind(&id)
            .fetch_one(&state.db)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    if n > 0 {
        return Err(AppError::Conflict(format!(
            "access list is used by {n} proxy host(s)"
        )));
    }
    let affected = sqlx::query("DELETE FROM caddy_access_lists WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .rows_affected();
    if affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_body_gets_v2_defaults() {
        let body: CaddyProxyHostRequest = serde_json::from_value(serde_json::json!({
            "domain": "a.example.com", "forward_host": "10.0.0.1", "forward_port": 80,
            "forward_scheme": "http", "tls_enabled": false
        }))
        .unwrap();
        assert_eq!(body.kind, "proxy");
        assert!(body.force_https);
        assert!(body.aliases.is_empty());
        assert_eq!(body.redirect_code, 301);
        assert!(body.extra_headers.as_object().unwrap().is_empty());
        assert!(body.needs_review.is_none());
    }

    #[test]
    fn header_map_validation() {
        assert!(header_map(&serde_json::json!({"X-A": "1"}), "h").is_ok());
        assert!(header_map(&serde_json::json!({"X-A": 1}), "h").is_err());
        assert!(header_map(&serde_json::json!({"Bad Name": "1"}), "h").is_err());
        assert!(header_map(&serde_json::json!(["x"]), "h").is_err());
    }
}
