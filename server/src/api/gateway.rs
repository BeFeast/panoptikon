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

use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, OriginalUri, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use super::auth::{session_user, SessionUser};
use super::AppState;
use crate::gateway_api::{
    CallError, GatewayError, GatewayRequest, GENERATION_HEADER, PENDING_HEADER,
};

/// Prefix of the proxy routes below `/api/v1`.
const PREFIX: &str = "/api/v1/gateway";

/// Query parameters the contract defines (all others are dropped).
pub const FORWARDED_QUERY: &[&str] = &[
    "after_generation",
    "limit",
    "cursor",
    "lines",
    "top",
    "unit",
    "since",
];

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

/// A gateway `next_cursor` in its canonical form: `<created_at>.<sequence>.<id
/// digits>`, decimal numbers without leading zeros, 1..32 lowercase hex
/// digits, at most 64 bytes. Anything else is refused instead of dropped,
/// so a client never silently restarts from the first page.
pub fn valid_cursor(v: &str) -> bool {
    let number = |p: &str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && (p == "0" || !p.starts_with('0'))
            && p.parse::<u64>().is_ok()
    };
    let mut parts = v.splitn(3, '.');
    let (Some(created), Some(sequence), Some(id)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    v.len() <= 64
        && number(created)
        && number(sequence)
        && (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    // form POST. Require the JSON media type when those signals are absent:
    // a cross-site form cannot send `application/json` without a CORS
    // preflight. Originless Controller clients (scripts, CLI) therefore send
    // `Content-Type: application/json` on every write, including decisions
    // without a body (gateway/api/openapi.yaml). Browser requests with
    // Origin or Fetch Metadata are checked by the auth middleware instead.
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
        let operation = if path.ends_with("/confirm") {
            Some("confirmChange".to_string())
        } else if path.ends_with("/rollback") {
            Some("rollbackChange".to_string())
        } else {
            serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["operation"].as_str().map(str::to_owned))
        };
        if let Some(operation) = operation {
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
        }
    }

    let raw_query = Query::<Vec<(String, String)>>::try_from_uri(&uri)
        .map(|q| q.0)
        .unwrap_or_default();
    if raw_query
        .iter()
        .any(|(k, v)| k == "cursor" && !valid_cursor(v))
    {
        return err(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "cursor must be a next_cursor returned by the gateway",
        );
    }
    let query = filter_query(raw_query);
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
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
            if method == Method::GET && path == "/status" {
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
    let location = resp
        .location
        .as_deref()
        .and_then(|loc| loc.strip_prefix("/api/v1/"))
        .and_then(|loc| loc.strip_prefix("changes/"))
        .filter(|id| is_name_segment(id))
        .map(|id| format!("{PREFIX}/changes/{id}"));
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
    fn cursors_are_checked_not_dropped() {
        assert!(valid_cursor(
            "1733400000.12.0123456789abcdef0123456789abcdef"
        ));
        assert!(valid_cursor("0.0.a"));
        for bad in [
            "",
            "12",
            "12.1",
            "012.1.ab",
            "12.01.ab",
            "12.1.AB",
            "12.1.xyz",
            "-1.1.ab",
            "12.1.",
            "99999999999999999999.1.ab",
        ] {
            assert!(!valid_cursor(bad), "{bad}");
        }
        let long = format!(
            "18446744073709551615.18446744073709551615.{}",
            "a".repeat(32)
        );
        assert!(long.len() > 64 && !valid_cursor(&long));
    }

    #[test]
    fn only_contract_query_params_are_forwarded() {
        let q = filter_query(vec![
            ("after_generation".into(), "120".into()),
            ("unit".into(), "dnsmasq".into()),
            (
                "cursor".into(),
                "1733400000.12.0123456789abcdef0123456789abcdef".into(),
            ),
            ("evil".into(), "1".into()),
            ("lines".into(), "x".repeat(65)),
            ("since".into(), "1h\n".into()),
        ]);
        assert_eq!(
            q,
            vec![
                ("after_generation".to_string(), "120".to_string()),
                ("unit".to_string(), "dnsmasq".to_string()),
                (
                    "cursor".to_string(),
                    "1733400000.12.0123456789abcdef0123456789abcdef".to_string()
                ),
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
                return Json(json!({"contract_version":"1.1.0","modules":[{"id":"gateway","operations":["apply_desired_state","confirmChange"]}]})).into_response();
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

    async fn spawn_controller() -> (String, sqlx::SqlitePool) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool.clone(), crate::config::AppConfig::default());
        let app = super::super::router(state);
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (format!("http://{addr}"), pool)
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

        // A gateway cursor is forwarded; a malformed one is refused rather
        // than dropped (which would silently restart at the first page).
        let r = http
            .get(format!(
                "{base}/api/v1/gateway/changes?limit=2&cursor=12.3.ab"
            ))
            .header("cookie", cookie("ro-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["query"], "limit=2&cursor=12.3.ab");
        let long = format!("12.3.{}", "a".repeat(80));
        for bad in ["012.3.ab", "12.3.AB", long.as_str()] {
            let r = http
                .get(format!("{base}/api/v1/gateway/changes?cursor={bad}"))
                .header("cookie", cookie("ro-tok"))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "{bad}");
            let v: serde_json::Value = r.json().await.unwrap();
            assert_eq!(v["error"], "bad_request");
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

        // Write by an operator: If-Match, body, actor and the status pass through.
        let r = http
            .post(format!("{base}/api/v1/gateway/changes"))
            .header("cookie", cookie("op-tok"))
            .header("if-match", "\"abc123\"")
            .header("content-type", "application/json")
            .header("Idempotency-Key", "gateway-controller-test")
            .body(r#"{"operation":"apply_desired_state","state":{"schema_version":1}}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);
        assert_eq!(r.headers()["location"], "/api/v1/gateway/changes/chg-test");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["method"], "POST");
        assert_eq!(v["idempotency_key"], "gateway-controller-test");
        assert_eq!(v["if_match"], "\"abc123\"");
        assert_eq!(
            v["body"],
            r#"{"operation":"apply_desired_state","state":{"schema_version":1}}"#
        );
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

        // Originless writes: only the JSON media type passes, with or
        // without parameters and with or without a body (#960).
        let confirm = || {
            http.post(format!("{base}/api/v1/gateway/changes/chg-test/confirm"))
                .header("cookie", cookie("admin-tok"))
                .header("Idempotency-Key", "gateway-originless-test")
        };
        for (content_type, why) in [
            (None, "no media type"),
            (Some("application/x-www-form-urlencoded"), "HTML form"),
            (Some("multipart/form-data; boundary=x"), "multipart form"),
            (Some("application/jsonx"), "lookalike media type"),
        ] {
            let mut request = confirm();
            if let Some(content_type) = content_type {
                request = request.header("content-type", content_type);
            }
            let r = request.send().await.unwrap();
            assert_eq!(r.status(), 415, "{why}");
            let v: serde_json::Value = r.json().await.unwrap();
            assert_eq!(v["code"], "json_required", "{why}");
        }
        for content_type in ["application/json", "Application/JSON; charset=utf-8"] {
            let r = confirm()
                .header("content-type", content_type)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 409, "{content_type} reaches the gateway");
            let v: serde_json::Value = r.json().await.unwrap();
            assert_eq!(v["code"], "transaction_decided");
        }
        // A same-origin browser write carries Fetch Metadata instead.
        let r = confirm()
            .header("origin", &base)
            .header("sec-fetch-site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "same-origin browser decision");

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
}
