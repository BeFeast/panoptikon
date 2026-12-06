//! `/api/v1/gateway/*`: Controller proxy to the Panoptikon Gateway API.
//!
//! The web UI calls these routes; the Controller forwards allow-listed
//! paths and methods of the gateway contract (`gateway/api/openapi.yaml`) to
//! the gateway over mutual TLS (`crate::gateway_api`).
//!
//! - A Controller session is required (auth middleware).
//! - `GET` is open to every role; any other method (writes, confirm,
//!   rollback, dry-run, diagnostics, DDNS update, service restarts) needs a
//!   role that may change configuration (`admin` or `operator`); the
//!   `read-only` role gets `403`.
//! - Responses preserve the generation and pending headers. The Controller
//!   forwards write preconditions and supplies the authenticated actor.
//! - Only the query parameters of the contract are forwarded.
//!
//! Both surfaces use the Gateway v1.1 error envelope.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, OriginalUri, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::auth::{session_user, SessionUser};
use super::AppState;
use crate::gateway_api::{
    CallError, GatewayError, GatewayRequest, GENERATION_HEADER, PENDING_HEADER,
};

/// Default lifetime of a proxy-side dry-run binding ticket.
const DEFAULT_DRY_RUN_TTL_SECS: u64 = 300;
/// Cap in-memory dry-run tickets to bound memory use.
const MAX_DRY_RUN_ENTRIES: usize = 512;
const DEFAULT_MIN_CONFIRM_TIMEOUT: u64 = 10;
const DEFAULT_MAX_CONFIRM_TIMEOUT: u64 = 1800;
const RESTARTABLE_SERVICES: &[&str] = &[
    "ppp@wan",
    "unbound",
    "dnsmasq",
    "chrony",
    "systemd-resolved",
];

#[derive(Debug, Clone)]
struct DryRunEntry {
    payload_hash: String,
    base_etag: String,
    expires_at: Instant,
}

/// Short-lived proxy-side cache binding successful Gateway dry-runs to
/// `(plan_digest, actor, payload_hash, base_etag)` so `apply_desired_state`
/// order is enforced server-side before forwarding.
#[derive(Debug, Default)]
pub struct GatewayDryRunCache {
    entries: Mutex<HashMap<(String, String), DryRunEntry>>,
}

impl GatewayDryRunCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(
        &self,
        plan_digest: String,
        actor: String,
        payload_hash: String,
        base_etag: String,
        ttl: Duration,
    ) {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, v| now <= v.expires_at);
        if entries.len() >= MAX_DRY_RUN_ENTRIES {
            if let Some(oldest_key) = entries
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest_key);
            }
        }
        entries.insert(
            (plan_digest, actor),
            DryRunEntry {
                payload_hash,
                base_etag,
                expires_at: now + ttl,
            },
        );
    }

    pub fn verify(
        &self,
        plan_digest: &str,
        actor: &str,
        payload_hash: &str,
        if_match: &str,
    ) -> Result<(), (StatusCode, &'static str, &'static str)> {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = (plan_digest.to_owned(), actor.to_owned());
        let Some(entry) = entries.get(&key) else {
            return Err((
                StatusCode::CONFLICT,
                "plan_changed",
                "No matching dry-run found for this change and actor. Run Check again.",
            ));
        };
        if entry.payload_hash != payload_hash || entry.base_etag != if_match {
            return Err((
                StatusCode::CONFLICT,
                "plan_changed",
                "The configuration changed. Run Check again.",
            ));
        }
        if now > entry.expires_at {
            entries.remove(&key);
            return Err((
                StatusCode::CONFLICT,
                "dry_run_expired",
                "The dry-run expired. Run Check again.",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn expire_all(&self) {
        let past = Instant::now() - Duration::from_secs(1);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for entry in entries.values_mut() {
            entry.expires_at = past;
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum ChangePayload {
    ApplyDesiredState {
        state: serde_json::Map<String, Value>,
        #[serde(default)]
        plan_digest: Option<String>,
        #[serde(default)]
        confirm_timeout_seconds: Option<u64>,
    },
    RestoreGeneration {
        generation: u64,
        #[serde(default)]
        confirm_timeout_seconds: Option<u64>,
    },
    RestartService {
        service: String,
    },
    UpdateDdns {},
}

fn is_strong_etag(tag: &str) -> bool {
    tag.len() > 2
        && tag.starts_with('"')
        && tag.ends_with('"')
        && !tag[1..tag.len() - 1].contains(['"', ','])
}

fn is_valid_plan_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = serde_json::Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for k in keys {
                sorted.insert(k.clone(), canonical_value(&map[k]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

fn payload_hash(value: &Value) -> String {
    let canonical = canonical_value(value).to_string();
    let digest = Sha256::digest(canonical.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn gateway_caps_supports_plan_binding(caps: &Value) -> bool {
    let Some(version) = caps["contract_version"].as_str() else {
        return false;
    };
    let mut parts = version.split('.');
    let major = parts.next().and_then(|v| v.parse::<u64>().ok());
    let minor = parts.next().and_then(|v| v.parse::<u64>().ok());
    major == Some(1) && minor.is_some_and(|m| m >= 2)
}

fn confirm_timeout_bounds(caps: &Value) -> (u64, u64) {
    let limits = caps["modules"]
        .as_array()
        .and_then(|mods| mods.iter().find(|m| m["id"] == "gateway"))
        .and_then(|m| m.get("limits"));
    let min = limits
        .and_then(|l| l["confirm_timeout_min_seconds"].as_u64())
        .unwrap_or(DEFAULT_MIN_CONFIRM_TIMEOUT);
    let max = limits
        .and_then(|l| l["confirm_timeout_max_seconds"].as_u64())
        .unwrap_or(DEFAULT_MAX_CONFIRM_TIMEOUT);
    (min, max)
}

/// Prefix of the proxy routes below `/api/v1`.
const PREFIX: &str = "/api/v1/gateway";

/// Query parameters the contract defines (all others are dropped).
pub const FORWARDED_QUERY: &[&str] =
    &["after_generation", "limit", "lines", "top", "unit", "since"];

/// Segment kinds in [`ROUTES`] patterns: `{n}` = positive integer, `{s}` = one
/// path segment of a name (FQDN, MAC, zone, `tcp-443`, `ppp@wan`).
const ROUTES: &[(&str, &[&str])] = &[
    ("capabilities", &["GET"]),
    ("status", &["GET"]),
    ("desired-state", &["GET"]),
    ("dry-run", &["POST"]),
    ("changes", &["GET", "POST"]),
    ("changes/{s}", &["GET"]),
    ("changes/{s}/confirm", &["POST"]),
    ("changes/{s}/rollback", &["POST"]),
    ("generations", &["GET"]),
    ("generations/{n}", &["GET"]),
    ("exports", &["GET"]),
    ("audit", &["GET"]),
    ("dns/hosts", &["GET"]),
    ("dns/hosts/{s}", &["GET"]),
    ("dns/zones", &["GET"]),
    ("dns/domain-overrides", &["GET"]),
    ("dns/settings", &["GET"]),
    ("dhcp/scope", &["GET"]),
    ("dhcp/reservations", &["GET"]),
    ("dhcp/leases", &["GET"]),
    ("nat/forwards", &["GET"]),
    ("nat/outbound", &["GET"]),
    ("firewall/ruleset", &["GET"]),
    ("conntrack", &["GET"]),
    ("arp", &["GET"]),
    ("ddns", &["GET"]),
    ("logs", &["GET"]),
    ("diag/ping", &["POST"]),
    ("diag/traceroute", &["POST"]),
    ("diag/dns", &["POST"]),
];

#[derive(Debug, PartialEq, Eq)]
pub enum RouteError {
    NotFound,
    MethodNotAllowed,
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode one path segment; `None` on malformed escapes or non-UTF-8.
fn decode_segment(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hi = hex(*b.get(i + 1)?)?;
            let lo = hex(*b.get(i + 2)?)?;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A name segment: letters, digits and `. - _ : @`, not `.`/`..`, ≤ 253.
fn is_name_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_:@".contains(&c))
}

fn segment_matches(kind: &str, seg: &str) -> bool {
    match kind {
        "{n}" => {
            !seg.is_empty()
                && seg.len() <= 18
                && seg.bytes().all(|c| c.is_ascii_digit())
                && seg.parse::<u64>().map(|n| n >= 1).unwrap_or(false)
        }
        "{n0}" => !seg.is_empty() && seg.len() <= 18 && seg.bytes().all(|c| c.is_ascii_digit()),
        "{s}" => is_name_segment(seg),
        lit => lit == seg,
    }
}

/// Map a path below `/api/v1/gateway` to the gateway path below `/api/v1`.
/// Segments are percent-decoded and checked against the allow-list; the
/// returned path contains only allowed characters.
pub fn resolve(method: &Method, rest: &str) -> Result<String, RouteError> {
    let rest = rest.strip_prefix('/').ok_or(RouteError::NotFound)?;
    if rest.is_empty() || rest.ends_with('/') {
        return Err(RouteError::NotFound);
    }
    let mut segs = Vec::new();
    for raw in rest.split('/') {
        let seg = decode_segment(raw).ok_or(RouteError::NotFound)?;
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') {
            return Err(RouteError::NotFound);
        }
        segs.push(seg);
    }
    let mut path_found = false;
    for (pattern, methods) in ROUTES {
        let parts: Vec<&str> = pattern.split('/').collect();
        if parts.len() != segs.len() || !parts.iter().zip(&segs).all(|(p, s)| segment_matches(p, s))
        {
            continue;
        }
        path_found = true;
        if methods.contains(&method.as_str()) {
            return Ok(format!("/{}", segs.join("/")));
        }
    }
    Err(if path_found {
        RouteError::MethodNotAllowed
    } else {
        RouteError::NotFound
    })
}

/// Rewrite a gateway-relative `Location` header (`/api/v1/...`) to the
/// Controller proxy prefix after verifying the target against the `GET`
/// allow-list in [`ROUTES`]. External URLs, malformed paths, query strings,
/// and non-GET routes are dropped.
fn rewrite_location(location: &str) -> Option<String> {
    let gateway_path = location.strip_prefix("/api/v1")?;
    let resolved = resolve(&Method::GET, gateway_path).ok()?;
    Some(format!("{PREFIX}{resolved}"))
}

/// Keep only the contract's query parameters (bounded length, no control chars).
pub fn filter_query(pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .filter(|(k, v)| {
            FORWARDED_QUERY.contains(&k.as_str())
                && v.len() <= 64
                && !v.chars().any(|c| c.is_control())
        })
        .collect()
}

/// Methods that change something on the gateway (or run commands there).
pub fn needs_write_role(method: &Method) -> bool {
    method != Method::GET
}

pub(crate) fn err(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let request_id = uuid::Uuid::new_v4().to_string();
    (
        status,
        [("x-request-id", request_id.clone())],
        Json(json!({
            "code": code, "error": code, "message": message.into(), "details": [],
            "source": "controller", "retryable": matches!(status.as_u16(), 502..=504),
            "request_id": request_id,
        })),
    )
        .into_response()
}

/// Map a transport error of the gateway client to a Controller response.
pub fn gateway_error_response(e: &GatewayError) -> Response {
    match e {
        GatewayError::NotConfigured => err(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_not_configured",
            "The gateway API is not configured (Settings: gateway API URL and certificate paths).",
        ),
        GatewayError::Config(m) => {
            tracing::warn!(error = %m, "gateway API misconfigured");
            err(
                StatusCode::SERVICE_UNAVAILABLE,
                "gateway_misconfigured",
                "The gateway API connection is misconfigured. Check the Controller settings.",
            )
        }
        GatewayError::InvalidServerPins(m) => {
            err(StatusCode::SERVICE_UNAVAILABLE, "gateway_misconfigured", m)
        }
        GatewayError::ServerPinMismatch(m) => {
            tracing::warn!(error = %m, "gateway API server SPKI pin mismatch");
            err(
                StatusCode::BAD_GATEWAY,
                "gateway_server_pin_mismatch",
                "The Gateway server certificate key does not match any configured SPKI pin. Check Settings → Gateway API.",
            )
        }
        GatewayError::Unreachable(m) => {
            tracing::warn!(error = %m, "gateway API unreachable");
            err(
                StatusCode::BAD_GATEWAY,
                "gateway_unreachable",
                "The Controller could not reach the gateway API.",
            )
        }
        GatewayError::Timeout => err(
            StatusCode::GATEWAY_TIMEOUT,
            "gateway_timeout",
            "The gateway did not answer in time.",
        ),
    }
}

/// `GET /api/v1/gateway/access`: what the signed-in user may do on the
/// gateway pages. Answered by the Controller from the session alone (no
/// gateway call), so it works while the gateway is unconfigured or down.
/// `actor` is the name sent to the gateway as `X-Panoptikon-Actor`.
pub async fn access(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match session_user(&state.db, &headers).await {
        Ok(Some(u)) => Json(json!({
            "can_write": u.can_write(),
            "role": u.role,
            "actor": u.username,
        }))
        .into_response(),
        Ok(None) => err(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        ),
        Err(e) => {
            tracing::error!(error = %e, "gateway access: session lookup failed");
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "session lookup failed",
            )
        }
    }
}

/// `ANY /api/v1/gateway/{*rest}`.
pub async fn proxy(
    State(state): State<AppState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let user: SessionUser = match session_user(&state.db, &headers).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Authentication required",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "gateway proxy: session lookup failed");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "session lookup failed",
            );
        }
    };
    // Authorization before route resolution: a read-only session gets 403 for
    // every write, whatever the path, and learns nothing about valid routes.
    if needs_write_role(&method) && !user.can_write() {
        return err(
            StatusCode::FORBIDDEN,
            "forbidden",
            format!(
                "role {} may only read gateway data; changes need the operator or admin role",
                user.role
            ),
        );
    }
    let rest = uri.path().strip_prefix(PREFIX).unwrap_or_default();
    let path = match resolve(&method, rest) {
        Ok(p) => p,
        Err(RouteError::NotFound) => {
            return err(StatusCode::NOT_FOUND, "not_found", "Unknown gateway route")
        }
        Err(RouteError::MethodNotAllowed) => {
            return err(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                format!("{method} is not allowed on this gateway route"),
            )
        }
    };
    // Older browsers may send neither Origin nor Fetch Metadata for a
    // form POST. Require the JSON media type when those signals are absent.
    if needs_write_role(&method)
        && !headers.contains_key(header::ORIGIN)
        && !headers.contains_key("sec-fetch-site")
        && !headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "json_required",
            "Send Content-Type: application/json when request origin headers are absent.",
        );
    }
    let body = match body {
        Ok(body) => body,
        Err(error) => {
            return err(
                error.status(),
                "bad_request",
                "Invalid gateway request body.",
            )
        }
    };
    let client = match state.gateway_clients.get(&state.db).await {
        Ok(c) => c,
        Err(e) => return gateway_error_response(&e),
    };
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut dry_run_payload_hash: Option<String> = None;
    if method == Method::POST && path == "/dry-run" {
        if headers.get_all(header::IF_MATCH).iter().count() > 1 {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Use a single If-Match header.",
            );
        }
        if let Some(tag) = if_match.as_deref() {
            if !is_strong_etag(tag) {
                return err(
                    StatusCode::PRECONDITION_REQUIRED,
                    "if_match_required",
                    "Supply one strong ETag from GET /desired-state.",
                );
            }
        }
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Dry-run body must be a valid JSON object.",
            );
        };
        if !value.as_object().is_some_and(|m| !m.is_empty()) {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Dry-run body must be a non-empty desired-state object.",
            );
        }
        dry_run_payload_hash = Some(payload_hash(&value));
    }
    if method == Method::POST && (path == "/changes" || path.starts_with("/changes/")) {
        if headers.get_all("idempotency-key").iter().count() > 1
            || headers.get_all(header::IF_MATCH).iter().count() > 1
        {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Use a single Idempotency-Key and If-Match.",
            );
        }
        let caps = match client.capabilities().await {
            Ok(caps) => caps,
            Err(CallError::Transport(error)) => return gateway_error_response(&error),
            Err(CallError::Api { status, .. }) if status.is_server_error() => {
                return err(
                    StatusCode::BAD_GATEWAY,
                    "gateway_unreachable",
                    "The gateway capabilities endpoint is temporarily unavailable.",
                )
            }
            Err(_) => {
                return err(
                    StatusCode::CONFLICT,
                    "incompatible_contract",
                    "The gateway change protocol version could not be verified.",
                )
            }
        };
        if caps["contract_version"]
            .as_str()
            .and_then(|v| v.split('.').next())
            != Some("1")
        {
            return err(
                StatusCode::CONFLICT,
                "incompatible_contract",
                "The gateway change protocol major version is incompatible.",
            );
        }
        let is_decision = path.ends_with("/confirm") || path.ends_with("/rollback");
        let parsed_body = if is_decision {
            if !body.is_empty() {
                let Ok(value) = serde_json::from_slice::<Value>(&body) else {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "bad_request",
                        "Invalid gateway decision request body.",
                    );
                };
                if !value.as_object().is_some_and(|m| m.is_empty()) {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "bad_request",
                        "Confirm and rollback requests take no body fields.",
                    );
                }
            }
            None
        } else {
            let Ok(value) = serde_json::from_slice::<Value>(&body) else {
                return err(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Change request body must be a valid JSON object.",
                );
            };
            if !value.is_object() {
                return err(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Change request body must be a JSON object.",
                );
            }
            Some(value)
        };
        let operation = if path.ends_with("/confirm") {
            "confirmChange".to_string()
        } else if path.ends_with("/rollback") {
            "rollbackChange".to_string()
        } else {
            let Some(op) = parsed_body
                .as_ref()
                .and_then(|v| v.get("operation"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return err(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Change request requires an operation string.",
                );
            };
            op.to_owned()
        };
        let allowed = caps["modules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|module| module["id"] == "gateway")
            .flat_map(|module| module["operations"].as_array().into_iter().flatten())
            .any(|available| available.as_str() == Some(operation.as_str()));
        if !allowed {
            return err(
                StatusCode::CONFLICT,
                "operation_unsupported",
                "The gateway does not advertise that operation.",
            );
        }
        if let Some(raw_value) = parsed_body {
            let payload: ChangePayload = match serde_json::from_value(raw_value) {
                Ok(p) => p,
                Err(e) => {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "bad_request",
                        format!("Invalid gateway change payload: {e}"),
                    )
                }
            };
            let (min_timeout, max_timeout) = confirm_timeout_bounds(&caps);
            match payload {
                ChangePayload::ApplyDesiredState {
                    state: desired_state,
                    plan_digest,
                    confirm_timeout_seconds,
                } => {
                    if desired_state.is_empty() {
                        return err(
                            StatusCode::BAD_REQUEST,
                            "bad_request",
                            "apply_desired_state requires a non-empty state object.",
                        );
                    }
                    if let Some(timeout) = confirm_timeout_seconds {
                        if !(min_timeout..=max_timeout).contains(&timeout) {
                            return err(
                                StatusCode::BAD_REQUEST,
                                "bad_request",
                                format!(
                                    "confirm_timeout_seconds {timeout} out of range ({min_timeout}..={max_timeout})."
                                ),
                            );
                        }
                    }
                    let Some(tag) = if_match.as_deref().filter(|t| is_strong_etag(t)) else {
                        return err(
                            StatusCode::PRECONDITION_REQUIRED,
                            "if_match_required",
                            "Supply one strong ETag from GET /desired-state.",
                        );
                    };
                    if gateway_caps_supports_plan_binding(&caps) {
                        let Some(digest) = plan_digest.as_deref() else {
                            return err(
                                StatusCode::PRECONDITION_REQUIRED,
                                "dry_run_required",
                                "Run dry-run before applying a desired state.",
                            );
                        };
                        if !is_valid_plan_digest(digest) {
                            return err(
                                StatusCode::CONFLICT,
                                "plan_changed",
                                "The configuration changed. Run Check again.",
                            );
                        }
                        let hash = payload_hash(&Value::Object(desired_state));
                        if let Err((status, code, msg)) =
                            state
                                .gateway_dry_runs
                                .verify(digest, &user.username, &hash, tag)
                        {
                            return err(status, code, msg);
                        }
                    }
                }
                ChangePayload::RestoreGeneration {
                    generation,
                    confirm_timeout_seconds,
                } => {
                    if generation == 0 {
                        return err(
                            StatusCode::BAD_REQUEST,
                            "bad_request",
                            "restore_generation requires a positive generation number.",
                        );
                    }
                    if let Some(timeout) = confirm_timeout_seconds {
                        if !(min_timeout..=max_timeout).contains(&timeout) {
                            return err(
                                StatusCode::BAD_REQUEST,
                                "bad_request",
                                format!(
                                    "confirm_timeout_seconds {timeout} out of range ({min_timeout}..={max_timeout})."
                                ),
                            );
                        }
                    }
                    if !if_match.as_deref().is_some_and(is_strong_etag) {
                        return err(
                            StatusCode::PRECONDITION_REQUIRED,
                            "if_match_required",
                            "Supply one strong ETag from GET /desired-state.",
                        );
                    }
                }
                ChangePayload::RestartService { service } => {
                    if !RESTARTABLE_SERVICES.contains(&service.as_str()) {
                        return err(
                            StatusCode::BAD_REQUEST,
                            "bad_request",
                            format!("Unsupported service for restart_service: {service}"),
                        );
                    }
                }
                ChangePayload::UpdateDdns {} => {}
            }
        }
    }

    let raw_query = Query::<Vec<(String, String)>>::try_from_uri(&uri);
    let query = if method == Method::GET && path == "/changes" {
        // Keep even malformed values long enough to reject them. Dropping a
        // bad cursor would silently return the first page again.
        let Ok(Query(pairs)) = raw_query else {
            return err(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Invalid history query.",
            );
        };
        let mut forwarded = Vec::new();
        for (key, value) in pairs {
            let valid = match key.as_str() {
                "limit" => value.parse::<usize>().is_ok_and(|n| (1..=200).contains(&n)),
                "before" => {
                    !value.is_empty() && value.len() <= 89 && !value.chars().any(char::is_control)
                }
                _ => continue,
            };
            if !valid || forwarded.iter().any(|(seen, _)| seen == &key) {
                return err(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    format!("Invalid {key} parameter."),
                );
            }
            forwarded.push((key, value));
        }
        forwarded
    } else {
        raw_query.map(|q| filter_query(q.0)).unwrap_or_default()
    };
    let mut req = GatewayRequest::new(method.clone(), path.clone())
        .if_match(if_match)
        .actor(Some(user.username.clone()));
    req.query = query;
    req.idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if !body.is_empty() && method != Method::GET {
        req.body = Some(body);
    }
    let resp = match client.request(req).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, %method, %path, "gateway proxy call failed");
            if method == Method::GET
                && path == "/status"
                && !matches!(e, GatewayError::ServerPinMismatch(_))
            {
                if let Some(stale) = client.stale_status().await {
                    return ([("cache-control", "no-store")], Json(stale)).into_response();
                }
            }
            return gateway_error_response(&e);
        }
    };
    if method == Method::GET && path == "/status" {
        if resp.status.is_success() {
            if let Ok(status) = resp.json() {
                client.remember_status(status).await;
            }
        } else if resp.status.is_server_error() {
            if let Some(stale) = client.stale_status().await {
                return ([("cache-control", "no-store")], Json(stale)).into_response();
            }
        }
    }
    if method == Method::POST && path == "/dry-run" && resp.status.is_success() {
        if let (Some(hash), Ok(dry)) = (dry_run_payload_hash, resp.json::<Value>()) {
            let valid = dry["valid"].as_bool().unwrap_or(false);
            let plan_digest = dry["plan_digest"]
                .as_str()
                .filter(|d| is_valid_plan_digest(d))
                .map(str::to_owned);
            let base_etag = dry["base_etag"]
                .as_str()
                .or(resp.etag.as_deref())
                .filter(|t| is_strong_etag(t))
                .map(str::to_owned);
            if valid {
                if let (Some(digest), Some(etag)) = (plan_digest, base_etag) {
                    state.gateway_dry_runs.record(
                        digest,
                        user.username.clone(),
                        hash,
                        etag,
                        Duration::from_secs(DEFAULT_DRY_RUN_TTL_SECS),
                    );
                }
            }
        }
    }
    // Older gateways may emit only the transitional error field. The proxy
    // exposes the v1.1 envelope consistently on its public surface.
    let mut response_body = resp.body;
    let mut request_id = resp.request_id;
    if !resp.status.is_success() {
        let Ok(mut error) = serde_json::from_slice::<serde_json::Value>(&response_body) else {
            return err(
                StatusCode::BAD_GATEWAY,
                "gateway_unreachable",
                "Invalid gateway error response.",
            );
        };
        if !error.is_object() {
            return err(
                StatusCode::BAD_GATEWAY,
                "gateway_unreachable",
                "Invalid gateway error response.",
            );
        }
        if error["code"].is_null() {
            error["code"] = error["error"].clone();
        }
        if !error["code"].is_string() || !error["message"].is_string() {
            return err(
                StatusCode::BAD_GATEWAY,
                "gateway_unreachable",
                "Invalid gateway error response.",
            );
        }
        if !error["details"].is_array() {
            error["details"] = json!([]);
        }
        if !error["request_id"].is_string() {
            error["request_id"] = json!(uuid::Uuid::new_v4().to_string());
        }
        if !error["retryable"].is_boolean() {
            error["retryable"] = json!(false);
        }
        error["source"] = json!("gateway");
        request_id = error["request_id"].as_str().map(str::to_owned);
        response_body = Bytes::from(error.to_string());
    }
    let location = resp.location.as_deref().and_then(rewrite_location);
    if needs_write_role(&method) {
        tracing::info!(
            user = %user.username,
            %method,
            %path,
            status = resp.status.as_u16(),
            "gateway change via Controller"
        );
    }
    let mut out = Response::builder()
        .status(resp.status.as_u16())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    for (name, value) in [
        (header::ETAG.as_str(), resp.etag),
        (GENERATION_HEADER, resp.generation),
        (PENDING_HEADER, resp.pending),
        (header::DATE.as_str(), resp.date),
        (header::LOCATION.as_str(), location),
        ("x-request-id", request_id),
        (header::RETRY_AFTER.as_str(), resp.retry_after),
    ] {
        if let Some(v) = value.and_then(|v| HeaderValue::from_str(&v).ok()) {
            out = out.header(name, v);
        }
    }
    out.body(axum::body::Body::from(response_body))
        .unwrap_or_else(|_| {
            err(
                StatusCode::BAD_GATEWAY,
                "gateway_unreachable",
                "invalid gateway response",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Uri;
    use std::net::SocketAddr;

    #[test]
    fn allow_list_matches_contract_paths() {
        let ok = |m: Method, p: &str| resolve(&m, p);
        for path in [
            "/status",
            "/capabilities",
            "/generations/12",
            "/exports",
            "/dns/hosts/nas.example.test",
        ] {
            assert_eq!(ok(Method::GET, path), Ok(path.into()));
        }
        for path in [
            "/changes",
            "/changes/chg-sample/confirm",
            "/changes/chg-sample/rollback",
        ] {
            assert_eq!(ok(Method::POST, path), Ok(path.into()));
        }
        assert_eq!(
            ok(Method::PUT, "/desired-state"),
            Err(RouteError::MethodNotAllowed)
        );
    }

    #[test]
    fn location_rewrite_uses_get_allow_list() {
        assert_eq!(
            rewrite_location("/api/v1/changes/chg-test").as_deref(),
            Some("/api/v1/gateway/changes/chg-test")
        );
        assert_eq!(
            rewrite_location("/api/v1/generations/12").as_deref(),
            Some("/api/v1/gateway/generations/12")
        );
        assert_eq!(
            rewrite_location("/api/v1/dns/hosts/nas.example.test").as_deref(),
            Some("/api/v1/gateway/dns/hosts/nas.example.test")
        );
        for rejected in [
            "https://other.example/api/v1/changes/chg-test",
            "/changes/chg-test",
            "/api/v1/changes/chg-test/confirm",
            "/api/v1/changes/chg-test?foo=bar",
            "/api/v1/dns/hosts/..",
            "/api/v1/unknown",
        ] {
            assert_eq!(rewrite_location(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn allow_list_refuses_everything_else() {
        let r = |m: Method, p: &str| resolve(&m, p);
        assert_eq!(r(Method::GET, "/"), Err(RouteError::NotFound));
        assert_eq!(r(Method::GET, ""), Err(RouteError::NotFound));
        assert_eq!(r(Method::GET, "/unknown"), Err(RouteError::NotFound));
        assert_eq!(r(Method::GET, "/status/"), Err(RouteError::NotFound));
        assert_eq!(r(Method::GET, "/dns/hosts/.."), Err(RouteError::NotFound));
        assert_eq!(
            r(Method::GET, "/dns/hosts/%2e%2e"),
            Err(RouteError::NotFound)
        );
        assert_eq!(
            r(Method::GET, "/dns/hosts/a%2fb"),
            Err(RouteError::NotFound)
        );
        assert_eq!(r(Method::GET, "/dns/hosts/a%zz"), Err(RouteError::NotFound));
        assert_eq!(
            r(Method::GET, "/dns/hosts/x/../../status"),
            Err(RouteError::NotFound)
        );
        assert_eq!(r(Method::GET, "/generations/0"), Err(RouteError::NotFound));
        assert_eq!(
            r(Method::GET, "/generations/abc"),
            Err(RouteError::NotFound)
        );
        assert_eq!(
            r(Method::DELETE, "/status"),
            Err(RouteError::MethodNotAllowed)
        );
        assert_eq!(r(Method::GET, "/confirm"), Err(RouteError::NotFound));
        assert_eq!(
            r(Method::PATCH, "/desired-state"),
            Err(RouteError::MethodNotAllowed)
        );
    }

    #[test]
    fn only_contract_query_params_are_forwarded() {
        let q = filter_query(vec![
            ("after_generation".into(), "120".into()),
            ("unit".into(), "dnsmasq".into()),
            ("evil".into(), "1".into()),
            ("lines".into(), "x".repeat(65)),
            ("since".into(), "1h\n".into()),
        ]);
        assert_eq!(
            q,
            vec![
                ("after_generation".to_string(), "120".to_string()),
                ("unit".to_string(), "dnsmasq".to_string()),
            ]
        );
    }

    #[test]
    fn roles() {
        let u = |role: &str| SessionUser {
            user_id: Some("u".into()),
            username: "u".into(),
            role: role.into(),
        };
        assert!(u("admin").can_write());
        assert!(u("operator").can_write());
        assert!(!u("read-only").can_write());
        assert!(!u("something-else").can_write());
        assert!(!needs_write_role(&Method::GET));
        for m in [Method::POST, Method::PUT, Method::DELETE] {
            assert!(needs_write_role(&m));
        }
    }

    // ---------------------------------------------------------- proxy end to end

    /// Mock gateway (plain HTTP; only unit tests may use http://). Echoes the
    /// request it got and answers like the contract.
    async fn spawn_mock_gateway() -> String {
        use axum::routing::any;
        async fn echo(method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
            let h = |n: &str| {
                headers
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            };
            if uri.path() == "/api/v1/capabilities" {
                return Json(json!({
                    "contract_version": "1.3.0",
                    "modules": [{
                        "id": "gateway",
                        "operations": [
                            "dryRun",
                            "apply_desired_state",
                            "restore_generation",
                            "restart_service",
                            "update_ddns",
                            "confirmChange",
                            "rollbackChange"
                        ],
                        "limits": {
                            "confirm_timeout_min_seconds": 10,
                            "confirm_timeout_max_seconds": 1800
                        }
                    }]
                }))
                .into_response();
            }
            if uri.path() == "/api/v1/dry-run" && method == Method::POST {
                let tag = h("if-match").unwrap_or_else(|| "\"abc123\"".into());
                let digest =
                    payload_hash(&json!({"body": String::from_utf8_lossy(&body), "etag": &tag}));
                return Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .header("etag", &tag)
                    .body(axum::body::Body::from(
                        json!({
                            "valid": true,
                            "plan_digest": digest,
                            "base_etag": tag,
                            "errors": [],
                            "warnings": [],
                            "protected_fields": [],
                            "state_diff": "~ change",
                            "files_changed": [],
                            "rendered_diff": ""
                        })
                        .to_string(),
                    ))
                    .unwrap();
            }
            if uri.path() == "/api/v1/conntrack" {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, "1")],
                    Json(json!({
                        "code": "helper_busy",
                        "message": "The Gateway helper is busy. Retry the read shortly.",
                        "details": [],
                        "source": "gateway",
                        "retryable": true,
                        "request_id": "helper-busy-request",
                    })),
                )
                    .into_response();
            }
            let status = if uri.path() == "/api/v1/changes/chg-test/confirm" {
                StatusCode::CONFLICT
            } else if uri.path() == "/api/v1/changes" && method == Method::POST {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            let body = json!({
                "method": method.as_str(),
                "path": uri.path(),
                "query": uri.query(),
                "if_match": h("if-match"),
                "actor": h("x-panoptikon-actor"),
                "cookie": h("cookie"),
                "body": String::from_utf8_lossy(&body),
                "idempotency_key": h("idempotency-key"),
                "error": if status == StatusCode::CONFLICT { Some("transaction_decided") } else { None },
                "message": "Mock gateway reply",
            });
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .header("etag", "\"abc123\"")
                .header("x-panoptikon-generation", "7")
                .header("x-panoptikon-pending", "chg-test")
                .header("location", "/api/v1/changes/chg-test")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route("/{*rest}", any(echo));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    async fn spawn_controller_with_state() -> (String, sqlx::SqlitePool, AppState) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool.clone(), crate::config::AppConfig::default());
        let app = super::super::router(state.clone());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (format!("http://{addr}"), pool, state)
    }

    async fn spawn_controller() -> (String, sqlx::SqlitePool) {
        let (base, pool, _) = spawn_controller_with_state().await;
        (base, pool)
    }

    async fn session(pool: &sqlx::SqlitePool, token: &str, role: Option<&str>) {
        let user_id = match role {
            None => None,
            Some(role) => {
                let id = format!("user-{token}");
                sqlx::query(
                    "INSERT INTO users (id, username, password_hash, role) VALUES (?, ?, 'x', ?)",
                )
                .bind(&id)
                .bind(format!("name-{token}"))
                .bind(role)
                .execute(pool)
                .await
                .unwrap();
                Some(id)
            }
        };
        sqlx::query(
            "INSERT INTO sessions (token, expires_at, user_id) VALUES (?, datetime('now', '+3600 seconds'), ?)",
        )
        .bind(token)
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
    }

    fn cookie(token: &str) -> String {
        format!("panoptikon_session={token}")
    }

    #[tokio::test]
    async fn proxy_passes_through_and_enforces_roles() {
        let (base, pool) = spawn_controller().await;
        session(&pool, "admin-tok", None).await;
        session(&pool, "ro-tok", Some("read-only")).await;
        session(&pool, "op-tok", Some("operator")).await;
        let http = reqwest::Client::new();

        // No session: the auth middleware refuses.
        let r = http
            .get(format!("{base}/api/v1/gateway/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);

        // Not configured yet.
        let r = http
            .get(format!("{base}/api/v1/gateway/status"))
            .header("cookie", cookie("admin-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 503);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["error"], "gateway_not_configured");

        let gw = spawn_mock_gateway().await;
        sqlx::query("INSERT INTO settings (key, value) VALUES ('gateway_api_url', ?)")
            .bind(&gw)
            .execute(&pool)
            .await
            .unwrap();

        // Read by the read-only role: passed through with ETag and generation;
        // the session cookie never reaches the gateway; unknown params dropped.
        let r = http
            .get(format!(
                "{base}/api/v1/gateway/logs?unit=dnsmasq&lines=50&evil=1"
            ))
            .header("cookie", cookie("ro-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["etag"], "\"abc123\"");
        assert_eq!(r.headers()["x-panoptikon-generation"], "7");
        assert_eq!(r.headers()["x-panoptikon-pending"], "chg-test");
        assert_eq!(r.headers()["cache-control"], "no-store");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["path"], "/api/v1/logs");
        assert_eq!(v["query"], "unit=dnsmasq&lines=50");
        assert_eq!(v["actor"], "name-ro-tok");
        assert!(v["cookie"].is_null());

        let r = http
            .get(format!("{base}/api/v1/gateway/conntrack"))
            .header("cookie", cookie("ro-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 503);
        assert_eq!(r.headers()["retry-after"], "1");
        assert_eq!(r.headers()["x-request-id"], "helper-busy-request");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["code"], "helper_busy");
        assert_eq!(v["source"], "gateway");
        assert_eq!(v["retryable"], true);

        let cursor = format!("100.chg-{}", "0".repeat(64));
        let history = format!("{base}/api/v1/gateway/changes");
        let response = http
            .get(&history)
            .query(&[("limit", "2"), ("before", cursor.as_str()), ("evil", "1")])
            .header("cookie", cookie("ro-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let v: serde_json::Value = response.json().await.unwrap();
        assert_eq!(v["query"], format!("limit=2&before={cursor}"));
        for invalid in [
            "limit=201".into(),
            "before=".into(),
            format!("before={}", "x".repeat(90)),
        ] {
            let response = http
                .get(format!("{history}?{invalid}"))
                .header("cookie", cookie("ro-tok"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 400, "{invalid}");
        }

        // Write by the read-only role: refused before the gateway is called.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("ro-tok"))
            .header("if-match", "\"abc123\"")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["error"], "forbidden");

        // Write by an operator: dry-run first, then If-Match, body, actor and status pass through.
        let dry = http
            .post(format!("{base}/api/v1/gateway/dry-run"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("content-type", "application/json")
            .body(r#"{"schema_version":1}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(dry.status(), 200);
        let dry_v: serde_json::Value = dry.json().await.unwrap();
        let digest = dry_v["plan_digest"].as_str().unwrap().to_string();
        let expected_body = format!(
            r#"{{"operation":"apply_desired_state","state":{{"schema_version":1}},"plan_digest":"{digest}"}}"#
        );
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("content-type", "application/json")
            .header("Idempotency-Key", "gateway-controller-test")
            .body(expected_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);
        assert_eq!(r.headers()["location"], "/api/v1/gateway/changes/chg-test");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["method"], "POST");
        assert_eq!(v["idempotency_key"], "gateway-controller-test");
        assert_eq!(v["if_match"], "\"abc123\"");
        assert_eq!(v["body"], expected_body);
        assert_eq!(v["actor"], "name-op-tok");

        // Gateway errors keep their status and body.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes/chg-test/confirm"))
            .header("cookie", cookie("admin-tok"))
            .header("content-type", "application/json")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["code"], "transaction_decided");
        assert_eq!(v["actor"], "admin");

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("admin-tok"))
            .header("content-type", "text/plain")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 415, "originless form writes must be refused");

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("admin-tok"))
            .header("content-type", "application/json")
            .body(vec![b' '; 2 * 1024 * 1024 + 1])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 413);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["code"], "bad_request");
        assert_eq!(v["source"], "controller");

        // Paths outside the allow-list never reach the gateway.
        let r = http
            .get(format!("{base}/api/v1/gateway/internal/secret"))
            .header("cookie", cookie("admin-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        let r = http
            .delete(format!("{base}/api/v1/gateway/status"))
            .header("cookie", cookie("admin-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 405);
    }

    #[tokio::test]
    async fn gateway_rejects_cross_origin_browser_sessions() {
        let (base, pool) = spawn_controller().await;
        session(&pool, "admin-tok", None).await;
        let client = reqwest::Client::new();
        for (method, path) in [
            (Method::GET, "/gateway/access"),
            (Method::POST, "/gateway/changes/chg-test/confirm"),
            (Method::PATCH, "/settings"),
            (Method::POST, "/users"),
        ] {
            let response = client
                .request(method, format!("{base}/api/v1{path}"))
                .header("cookie", cookie("admin-tok"))
                .header("origin", "https://other.example")
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 403, "{path}");
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(body["error"], "forbidden_origin", "{path}");
        }
        let request = || {
            client
                .get(format!("{base}/api/v1/gateway/access"))
                .header("cookie", cookie("admin-tok"))
                .header("origin", &base)
        };
        assert_eq!(
            request()
                .header("sec-fetch-site", "same-site")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            request()
                .header("sec-fetch-site", "same-origin")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }

    #[tokio::test]
    async fn unreachable_gateway_is_502() {
        let (base, pool) = spawn_controller().await;
        session(&pool, "admin-tok", None).await;
        // Bind and drop a listener to get a closed local port.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        sqlx::query("INSERT INTO settings (key, value) VALUES ('gateway_api_url', ?)")
            .bind(format!("http://127.0.0.1:{port}"))
            .execute(&pool)
            .await
            .unwrap();
        let r = reqwest::Client::new()
            .get(format!("{base}/api/v1/gateway/status"))
            .header("cookie", cookie("admin-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 502);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["error"], "gateway_unreachable");

        let r = reqwest::Client::new()
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("admin-tok"))
            .header("Idempotency-Key", "gateway-controller-test")
            .json(&json!({"operation": "update_ddns"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 502);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["code"], "gateway_unreachable");
        assert_eq!(v["retryable"], true);
    }

    /// UI-A (#951): `GET /api/v1/gateway/access` reports what the session
    /// may do, without asking the gateway (works while it is unconfigured).
    #[tokio::test]
    async fn access_reports_the_session_role() {
        let (base, pool) = spawn_controller().await;
        session(&pool, "admin-tok", None).await;
        session(&pool, "ro-tok", Some("read-only")).await;
        session(&pool, "op-tok", Some("operator")).await;
        let http = reqwest::Client::new();
        let get = |tok: Option<&'static str>| {
            let mut r = http.get(format!("{base}/api/v1/gateway/access"));
            if let Some(t) = tok {
                r = r.header("cookie", cookie(t));
            }
            r.send()
        };
        assert_eq!(get(None).await.unwrap().status(), 401);
        for (tok, role, actor, can_write) in [
            ("ro-tok", "read-only", "name-ro-tok", false),
            ("op-tok", "operator", "name-op-tok", true),
            ("admin-tok", "admin", "admin", true),
        ] {
            let r = get(Some(tok)).await.unwrap();
            assert_eq!(r.status(), 200, "{tok}");
            let v: serde_json::Value = r.json().await.unwrap();
            assert_eq!(v["can_write"], can_write, "{tok}: {v}");
            assert_eq!(v["role"], role, "{tok}: {v}");
            assert_eq!(v["actor"], actor, "{tok}: {v}");
        }
        // Any other method is not a gateway route.
        let r = http
            .post(format!("{base}/api/v1/gateway/access"))
            .header("cookie", cookie("admin-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 405);
    }

    /// `GET /api/v1/modules` lists Gateway modules from the advertised
    /// operations, and a missing or dead Gateway leaves only the Controller.
    #[tokio::test]
    async fn modules_follow_gateway_capabilities() {
        let (base, pool) = spawn_controller().await;
        session(&pool, "admin-tok", None).await;
        let http = reqwest::Client::new();
        async fn modules_of(http: &reqwest::Client, base: &str) -> serde_json::Value {
            let r = http
                .get(format!("{base}/api/v1/modules"))
                .header("cookie", cookie("admin-tok"))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let v: serde_json::Value = r.json().await.unwrap();
            v["capabilities"].clone()
        }
        let modules = || modules_of(&http, &base);
        assert_eq!(modules().await, json!(["controller"]));

        // A closed port: discovery fails fast, the shell still loads.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        sqlx::query("INSERT INTO settings (key, value) VALUES ('gateway_api_url', ?)")
            .bind(format!("http://127.0.0.1:{port}"))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(modules().await, json!(["controller"]));

        use axum::routing::get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/api/v1/capabilities",
            get(|| async {
                Json(
                    json!({"contract_version": "1.1.0", "modules": [{"id": "gateway",
                    "operations": ["getStatus", "getRuleset", "getDdns", "getLogs", "diagPing",
                        "listGenerations", "getGeneration", "listChanges", "getChange"],
                    "limits": {}}]}),
                )
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        sqlx::query("UPDATE settings SET value = ? WHERE key = 'gateway_api_url'")
            .bind(format!("http://{addr}"))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            modules().await,
            json!([
                "controller",
                "gateway",
                "gateway:firewall",
                "gateway:ddns",
                "gateway:logs",
                "gateway:history",
                "gateway:changes",
                "gateway:diagnostics"
            ])
        );
    }

    /// Issue #969: Controller proxy enforces dry-run binding (payload hash,
    /// base ETag, actor, TTL) and validates full `gateway:write` payloads.
    #[tokio::test]
    async fn proxy_enforces_dry_run_binding_and_validates_write_payloads() {
        let (base, pool, state) = spawn_controller_with_state().await;
        session(&pool, "admin-tok", None).await;
        session(&pool, "op-tok", Some("operator")).await;
        let gw = spawn_mock_gateway().await;
        sqlx::query("INSERT INTO settings (key, value) VALUES ('gateway_api_url', ?)")
            .bind(&gw)
            .execute(&pool)
            .await
            .unwrap();
        let http = reqwest::Client::new();

        // 1. Missing plan_digest -> 428 dry_run_required.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("content-type", "application/json")
            .header("Idempotency-Key", "proxy-no-token-001")
            .json(&json!({"operation": "apply_desired_state", "state": {"schema_version": 1}}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 428);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["code"], "dry_run_required");
        assert_eq!(v["source"], "controller");

        // 2. Fabricated plan_digest without prior dry-run -> 409 plan_changed.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("content-type", "application/json")
            .header("Idempotency-Key", "proxy-forged-token-001")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": {"schema_version": 1},
                "plan_digest": "a".repeat(64)
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "plan_changed");

        // 3. Operator runs dry-run; admin cannot reuse operator's token.
        let dry = http
            .post(format!("{base}/api/v1/gateway/dry-run"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .json(&json!({"schema_version": 1, "marker": "v1"}))
            .send()
            .await
            .unwrap();
        assert_eq!(dry.status(), 200);
        let digest = dry.json::<Value>().await.unwrap()["plan_digest"]
            .as_str()
            .unwrap()
            .to_string();

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("admin-tok"))
            .header("if-match", "\"abc123\"")
            .header("Idempotency-Key", "proxy-wrong-actor-001")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": {"schema_version": 1, "marker": "v1"},
                "plan_digest": digest
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "plan_changed");

        // 4. Mismatched payload or ETag -> 409 plan_changed.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("Idempotency-Key", "proxy-wrong-payload-001")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": {"schema_version": 1, "marker": "v2"},
                "plan_digest": digest
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "plan_changed");

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"other-etag\"")
            .header("Idempotency-Key", "proxy-wrong-etag-001")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": {"schema_version": 1, "marker": "v1"},
                "plan_digest": digest
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "plan_changed");

        // 5. Expired dry-run -> 409 dry_run_expired.
        state.gateway_dry_runs.expire_all();
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("Idempotency-Key", "proxy-expired-001")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": {"schema_version": 1, "marker": "v1"},
                "plan_digest": digest
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "dry_run_expired");

        // 6. Full payload validation rejects unknown fields, empty state, bad service, bad generation, bad confirm body.
        for bad_body in [
            json!({"operation": "apply_desired_state", "state": {}, "plan_digest": digest}),
            json!({"operation": "apply_desired_state", "state": {"schema_version": 1}, "plan_digest": digest, "extra": true}),
            json!({"operation": "apply_desired_state", "state": {"schema_version": 1}, "plan_digest": digest, "confirm_timeout_seconds": 5}),
            json!({"operation": "restore_generation", "generation": 0}),
            json!({"operation": "restart_service", "service": "sshd"}),
            json!({"operation": "update_ddns", "unexpected": 1}),
        ] {
            let r = http
                .post(format!("{base}/api/v1/gateway/changes"))
                .header("cookie", cookie("op-tok"))
                .header("if-match", "\"abc123\"")
                .header("Idempotency-Key", "proxy-bad-payload-001")
                .json(&bad_body)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "expected 400 for {bad_body}");
        }

        let r = http
            .post(format!("{base}/api/v1/gateway/changes/chg-test/confirm"))
            .header("cookie", cookie("admin-tok"))
            .json(&json!({"unexpected": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);

        // 7. Confirm, rollback, update_ddns, restart_service, restore_generation never require a dry-run token.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes/chg-test/rollback"))
            .header("cookie", cookie("admin-tok"))
            .header("content-type", "application/json")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("Idempotency-Key", "proxy-ddns-001")
            .json(&json!({"operation": "update_ddns"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);

        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("Idempotency-Key", "proxy-restore-001")
            .json(&json!({"operation": "restore_generation", "generation": 2}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);
    }

    #[tokio::test]
    async fn server_pin_mismatch_returns_distinct_error_code() {
        let resp = gateway_error_response(&GatewayError::ServerPinMismatch(
            "Gateway server certificate SPKI does not match any configured pin".into(),
        ));
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["code"], "gateway_server_pin_mismatch");
        assert_eq!(v["error"], "gateway_server_pin_mismatch");
        assert!(
            v["message"]
                .as_str()
                .unwrap_or_default()
                .contains("SPKI pin"),
            "{v}"
        );
    }
}
