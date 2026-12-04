//! `panoptikon-gw serve`: the gateway management API (contract:
//! `gateway/api/openapi.yaml`).
//!
//! The server is unprivileged and network-facing. It reads the store and
//! live data itself and sends every privileged operation to the root
//! helper ([`crate::privileged`]) over a Unix socket.

pub mod edit;
pub mod live;
pub mod tls;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, Request as HttpRequest, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::model::DesiredState;
use crate::privileged::{self, Request};
use crate::store::{self, ApplyOutcome, ApplyStatus, Caller, Store, StoreError};

pub const ACTOR_HEADER: &str = "x-panoptikon-actor";
pub const GENERATION_HEADER: &str = "x-panoptikon-generation";

// ---------------------------------------------------------------- errors

#[derive(Debug)]
pub struct ApiError(pub StoreError);

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        ApiError(e)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StoreError::internal(e))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut body = json!({ "error": self.0.error, "message": self.0.message });
        if !self.0.details.is_empty() {
            body["details"] = json!(self.0.details);
        }
        let mut resp = (status, Json(body)).into_response();
        if self.0.audited {
            // Internal marker for `audit_refusals`; removed before sending.
            resp.headers_mut()
                .insert(AUDITED_HEADER, HeaderValue::from_static("1"));
        }
        resp
    }
}

/// Internal response marker: the refusal is already in the audit log.
const AUDITED_HEADER: &str = "x-panoptikon-audited";

/// A request that changes something (or tries to). Dry-runs and
/// diagnostics change nothing.
fn is_write(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    if matches!(*method, Method::GET | Method::HEAD) {
        return false;
    }
    // Exactly the routes that change nothing; a miss next to them is audited.
    let exempt = *method == Method::POST
        && matches!(
            path,
            "/api/v1/dry-run"
                | "/api/v1/diag/ping"
                | "/api/v1/diag/traceroute"
                | "/api/v1/diag/dns"
        );
    !exempt
}

/// Every write attempt ends in the audit log. Accepted writes and refusals
/// decided by the store or the helper are logged there; this layer logs
/// everything else the API refuses itself (bad body, missing or stale
/// If-Match, unknown key, CN not allowed, unknown route or method).
async fn audit_refusals(State(st): State<Arc<AppState>>, req: HttpRequest, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let write = is_write(&method, &path);
    let cn = req.extensions().get::<Peer>().and_then(|p| p.cn.clone());
    let actor = actor(req.headers());
    let mut resp = next.run(req).await;
    let audited = resp.headers_mut().remove(AUDITED_HEADER).is_some();
    let status = resp.status();
    if !write || audited || !(status.is_client_error() || status.is_server_error()) {
        return resp;
    }
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20)
        .await
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let result = v["error"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| status.as_u16().to_string());
    let caller = Caller {
        by: cn.unwrap_or_else(|| "(no client CN)".into()),
        actor,
        op: format!("{method} {path}"),
        target: None,
    };
    let message = v["message"].as_str().unwrap_or_default().to_string();
    if let Err(e) = st
        .helper
        .call(Request::Audit {
            caller,
            result,
            message,
        })
        .await
    {
        eprintln!("panoptikon-gw serve: audit failed: {e}");
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

type ApiResult<T = Response> = Result<T, ApiError>;

fn parse<T: DeserializeOwned>(b: &Bytes) -> ApiResult<T> {
    serde_json::from_slice(b)
        .map_err(|e| ApiError(StoreError::bad_request(format!("request body: {e}"))))
}

// ---------------------------------------------------------------- helper client

/// How the server reaches the privileged helper.
#[derive(Clone, Debug)]
pub enum Priv {
    /// The systemd socket of `panoptikon-gw _priv` (production).
    Socket(PathBuf),
    /// Call the helper code in-process against a scratch root (tests).
    InProcess(PathBuf),
}

impl Priv {
    pub async fn call(&self, req: Request) -> Result<Value, StoreError> {
        let resp: privileged::Response = match self {
            Priv::Socket(path) => {
                let fail = |e: std::io::Error| {
                    StoreError::new(502, "helper_failed", format!("privileged helper: {e}"))
                };
                let body = serde_json::to_vec(&req).map_err(|e| StoreError::internal(e.into()))?;
                let io = async {
                    let mut s = tokio::net::UnixStream::connect(path).await?;
                    s.write_all(&body).await?;
                    s.shutdown().await?;
                    let mut out = Vec::new();
                    s.take(privileged::MAX_REQUEST * 2)
                        .read_to_end(&mut out)
                        .await?;
                    Ok::<_, std::io::Error>(out)
                };
                let out = tokio::time::timeout(Duration::from_secs(180), io)
                    .await
                    .map_err(|_| StoreError::new(504, "timeout", "privileged helper timed out"))?
                    .map_err(fail)?;
                serde_json::from_slice(&out).map_err(|e| {
                    StoreError::new(502, "helper_failed", format!("helper answer: {e}"))
                })?
            }
            Priv::InProcess(root) => {
                // JSON round trip, as over the socket.
                let req: Request = serde_json::from_value(
                    serde_json::to_value(&req).map_err(|e| StoreError::internal(e.into()))?,
                )
                .map_err(|e| StoreError::internal(e.into()))?;
                let root = root.clone();
                tokio::task::spawn_blocking(move || privileged::handle(&root, req))
                    .await
                    .map_err(|e| StoreError::internal(e.into()))?
            }
        };
        if resp.ok {
            Ok(resp.result.unwrap_or(Value::Null))
        } else {
            Err(resp.error.unwrap_or_else(|| {
                StoreError::new(502, "helper_failed", "helper failed without an error")
            }))
        }
    }
}

// ---------------------------------------------------------------- state

pub struct AppState {
    /// `/` on the gateway; a scratch tree in tests.
    pub root: PathBuf,
    pub helper: Priv,
    pub allowed_cns: BTreeSet<String>,
    /// One writer at a time inside this process (the helper also locks).
    pub writer: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn new(root: PathBuf, helper: Priv, allowed_cns: BTreeSet<String>) -> Arc<Self> {
        Arc::new(AppState {
            root,
            helper,
            allowed_cns,
            writer: tokio::sync::Mutex::new(()),
        })
    }

    fn store(&self) -> Store {
        Store::new(&self.root)
    }

    /// Let the helper resolve a decided transaction before reading.
    async fn synced(&self) -> Result<(), StoreError> {
        if self.store().pending().is_some() {
            self.helper.call(Request::Sync).await?;
        }
        Ok(())
    }
}

/// Client certificate subject CN of the connection.
#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub cn: Option<String>,
}

async fn require_allowed_cn(
    State(st): State<Arc<AppState>>,
    req: HttpRequest,
    next: Next,
) -> Response {
    let cn = req.extensions().get::<Peer>().and_then(|p| p.cn.clone());
    match cn {
        Some(cn) if st.allowed_cns.contains(&cn) => next.run(req).await,
        _ => ApiError(StoreError::new(
            403,
            "client_not_allowed",
            "client certificate CN is not allowed",
        ))
        .into_response(),
    }
}

/// `X-Panoptikon-Actor`: the Controller user, percent-encoded UTF-8 (header
/// values are ASCII), decoded losslessly. Control characters are dropped.
fn actor(h: &HeaderMap) -> Option<String> {
    let raw = h.get(ACTOR_HEADER)?.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (
            raw[i],
            raw.get(i + 1).and_then(|b| hex(*b)),
            raw.get(i + 2).and_then(|b| hex(*b)),
        ) {
            (b'%', Some(hi), Some(lo)) => {
                bytes.push((hi * 16 + lo) as u8);
                i += 3;
            }
            (b, _, _) => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    let v: String = String::from_utf8_lossy(&bytes)
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    (!v.trim().is_empty()).then(|| v.trim().to_string())
}

/// Positional edits (outbound NAT by index) need the client's snapshot:
/// exactly one strong ETag (no `*`, no weak tag, no list).
fn need_if_match(h: &HeaderMap) -> ApiResult<()> {
    let concrete = if_match(h).is_some_and(|v| {
        let v = v.trim();
        v.len() >= 2
            && v.starts_with('"')
            && v.ends_with('"')
            && !v[1..v.len() - 1].contains(['"', ','])
    });
    if !concrete {
        return Err(StoreError::new(
            428,
            "if_match_required",
            "outbound NAT rules are addressed by position: send If-Match with the one strong ETag of the list you edited (no wildcard)",
        )
        .into());
    }
    Ok(())
}

fn caller(peer: &Peer, h: &HeaderMap, op: &str, target: Option<String>) -> Caller {
    Caller {
        by: peer.cn.clone().unwrap_or_default(),
        actor: actor(h),
        op: op.into(),
        target,
    }
}

fn if_match(h: &HeaderMap) -> Option<String> {
    h.get(axum::http::header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

#[derive(Deserialize, Default)]
pub struct TimeoutQ {
    confirm_timeout: Option<u64>,
}

impl TimeoutQ {
    fn secs(&self) -> u64 {
        self.confirm_timeout
            .unwrap_or(store::DEFAULT_CONFIRM_TIMEOUT)
    }
}

fn no_state() -> StoreError {
    StoreError::not_found(
        "no desired state on this gateway yet; bootstrap with `panoptikon-gw apply-state`",
    )
}

fn header(name: &'static str, v: &str) -> (HeaderName, HeaderValue) {
    (
        HeaderName::from_static(name),
        HeaderValue::from_str(v).unwrap_or_else(|_| HeaderValue::from_static("")),
    )
}

fn apply_response(v: Value) -> ApiResult {
    let out: ApplyOutcome =
        serde_json::from_value(v.clone()).map_err(|e| StoreError::internal(e.into()))?;
    let code = match out.status {
        ApplyStatus::Pending => StatusCode::ACCEPTED,
        _ => StatusCode::OK,
    };
    Ok((code, Json(v)).into_response())
}

async fn send_state(
    st: &AppState,
    state: DesiredState,
    if_match: Option<String>,
    q: &TimeoutQ,
    caller: Caller,
) -> ApiResult {
    let v = st
        .helper
        .call(Request::ApplyState {
            state,
            if_match,
            confirm_timeout: q.secs(),
            caller,
        })
        .await?;
    apply_response(v)
}

/// Read-modify-write of the current state under the writer lock. The ETag
/// of the state that was edited goes along as If-Match, so a change that
/// lands in between is refused instead of overwritten.
async fn edit<F>(
    st: &AppState,
    peer: &Peer,
    h: &HeaderMap,
    q: &TimeoutQ,
    op: &str,
    target: Option<String>,
    f: F,
) -> ApiResult
where
    F: FnOnce(&mut DesiredState) -> Result<(), StoreError>,
{
    let _w = st.writer.lock().await;
    st.synced().await?;
    let (_, cur) = st.store().current()?.ok_or_else(no_state)?;
    let tag = store::etag(&cur);
    if let Some(m) = if_match(h) {
        if !store::if_match_ok(&m, Some(&tag)) {
            return Err(StoreError::new(
                412,
                "etag_mismatch",
                "the desired state changed since it was read",
            )
            .into());
        }
    }
    let mut new = cur;
    f(&mut new)?;
    send_state(st, new, Some(tag), q, caller(peer, h, op, target)).await
}

async fn current(st: &AppState) -> ApiResult<(u64, DesiredState)> {
    st.synced().await?;
    Ok(st.store().current()?.ok_or_else(no_state)?)
}

pub const PENDING_HEADER: &str = "x-panoptikon-pending";

/// The state the fine-grained GETs show: while a transaction is pending,
/// its (installed) generation, so a list shows what the gateway runs now;
/// otherwise the current one. `GET /desired-state` stays on the confirmed
/// state (the If-Match base).
async fn shown(st: &AppState) -> ApiResult<(u64, DesiredState, Option<store::Pending>)> {
    let (n, s) = current(st).await?;
    let store = st.store();
    match store.pending() {
        Some(p) => match store.load_generation(p.generation) {
            Ok(ps) => Ok((p.generation, ps, Some(p))),
            Err(_) => Ok((n, s, Some(p))),
        },
        None => Ok((n, s, None)),
    }
}

/// `X-Panoptikon-Generation` of the shown state, and `X-Panoptikon-Pending:
/// <transaction id>` while a transaction waits for confirm or rollback.
fn mark(mut resp: Response, generation: u64, pending: &Option<store::Pending>) -> Response {
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&generation.to_string()) {
        h.insert(GENERATION_HEADER, v);
    }
    if let Some(p) = pending {
        if let Ok(v) = HeaderValue::from_str(&p.id) {
            h.insert(PENDING_HEADER, v);
        }
    }
    resp
}

// ---------------------------------------------------------------- router

pub fn router(st: Arc<AppState>) -> Router {
    let v1 = Router::new()
        .route("/status", get(status))
        .route("/desired-state", get(get_state).put(put_state))
        .route("/dry-run", post(dry_run))
        .route("/confirm", post(confirm))
        .route("/rollback", post(rollback))
        .route("/transactions", get(transactions))
        .route("/generations/{generation}", get(generation))
        .route("/generations/{generation}/restore", post(restore))
        .route("/audit", get(audit))
        .route("/dns/hosts", get(hosts_list).post(hosts_create))
        .route(
            "/dns/hosts/{fqdn}",
            get(hosts_get).put(hosts_replace).delete(hosts_delete),
        )
        .route("/dns/zones", get(zones_list).post(zones_create))
        .route("/dns/zones/{name}", put(zones_replace).delete(zones_delete))
        .route(
            "/dns/domain-overrides",
            get(domains_list).post(domains_create),
        )
        .route(
            "/dns/domain-overrides/{domain}",
            put(domains_replace).delete(domains_delete),
        )
        .route("/dns/settings", get(dns_settings_get).put(dns_settings_put))
        .route("/dhcp/scope", get(scope_get).put(scope_put))
        .route("/dhcp/reservations", get(res_list).post(res_create))
        .route(
            "/dhcp/reservations/{mac}",
            put(res_replace).delete(res_delete),
        )
        .route("/dhcp/leases", get(leases))
        .route("/nat/forwards", get(fwd_list).post(fwd_create))
        .route("/nat/forwards/{id}", put(fwd_replace).delete(fwd_delete))
        .route("/nat/outbound", get(out_get).put(out_put).post(out_append))
        .route("/nat/outbound/{index}", put(out_replace).delete(out_delete))
        .route("/firewall/ruleset", get(ruleset))
        .route("/conntrack", get(conntrack))
        .route("/arp", get(arp))
        .route("/ddns", get(ddns))
        .route("/ddns/update", post(ddns_update))
        .route("/logs", get(logs))
        .route("/diag/ping", post(diag_ping))
        .route("/diag/traceroute", post(diag_traceroute))
        .route("/diag/dns", post(diag_dns))
        .route("/services/{name}/restart", post(service_restart))
        .method_not_allowed_fallback(|| async {
            ApiError(StoreError::new(
                405,
                "method_not_allowed",
                "this method is not allowed on this endpoint",
            ))
            .into_response()
        });
    Router::new()
        .nest("/api/v1", v1)
        .fallback(|| async { ApiError(StoreError::not_found("no such endpoint")).into_response() })
        .layer(middleware::from_fn_with_state(
            st.clone(),
            require_allowed_cn,
        ))
        // Outermost: sees the CN refusals too.
        .layer(middleware::from_fn_with_state(st.clone(), audit_refusals))
        .with_state(st)
}

type S = State<Arc<AppState>>;
type P = Extension<Peer>;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError(StoreError::internal(e.into())))
}

// ---------------------------------------------------------------- status & state

async fn status(State(st): S) -> ApiResult {
    st.synced().await?;
    let store = st.store();
    let cur = store.current()?;
    let pending = store.pending();
    let root = st.root.clone();
    let state = cur.as_ref().map(|(_, s)| s.clone());
    let body = blocking(move || {
        let wan = live::wan(&root, state.as_ref());
        json!({
            "hostname": live::hostname(&root),
            "version": env!("CARGO_PKG_VERSION"),
            "time": store::now(),
            "uptime_secs": live::uptime(&root),
            "wan": wan,
            "services": live::unit_states(&root, live::STATUS_UNITS),
            "system": live::system(&root),
        })
    })
    .await?;
    let mut body = body;
    body["generation"] = json!({
        "current": cur.as_ref().map(|(n, _)| *n),
        "etag": cur.as_ref().map(|(_, s)| store::etag(s)),
    });
    body["pending"] = json!(pending);
    let mut response = Json(body).into_response();
    if let Some(p) = pending {
        let (name, value) = header(PENDING_HEADER, &p.id);
        response.headers_mut().insert(name, value);
    }
    Ok(response)
}

async fn get_state(State(st): S) -> ApiResult {
    let (n, s) = current(&st).await?;
    let pending = st.store().pending();
    let headers = [header("etag", &store::etag(&s))];
    Ok(mark(
        (headers, Json(store::redact(&s))).into_response(),
        n,
        &pending,
    ))
}

async fn put_state(
    State(st): S,
    Extension(peer): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    body: Bytes,
) -> ApiResult {
    let Some(m) = if_match(&h) else {
        return Err(StoreError::new(
            428,
            "if_match_required",
            "PUT /desired-state needs If-Match with the current ETag",
        )
        .into());
    };
    let state: DesiredState = parse(&body)?;
    let _w = st.writer.lock().await;
    send_state(
        &st,
        state,
        Some(m),
        &q,
        caller(&peer, &h, "put_desired_state", None),
    )
    .await
}

async fn dry_run(State(st): S, body: Bytes) -> ApiResult {
    let state: DesiredState = parse(&body)?;
    let v = st.helper.call(Request::DryRun { state }).await?;
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionReq {
    transaction_id: String,
}

/// The transaction id from the body (required: the operator decides the
/// transaction they reviewed, never whichever one is pending now).
fn decision_tx(b: &Bytes) -> ApiResult<String> {
    if b.is_empty() {
        return Err(StoreError::bad_request(
            "body {\"transaction_id\": ...} is required: name the transaction you reviewed",
        )
        .into());
    }
    Ok(parse::<DecisionReq>(b)?.transaction_id)
}

async fn confirm(State(st): S, Extension(peer): P, h: HeaderMap, b: Bytes) -> ApiResult {
    let id = decision_tx(&b)?;
    let _w = st.writer.lock().await;
    let v = st
        .helper
        .call(Request::Confirm {
            transaction_id: Some(id.clone()),
            caller: caller(&peer, &h, "confirm", Some(id)),
        })
        .await?;
    Ok(Json(v).into_response())
}

async fn rollback(State(st): S, Extension(peer): P, h: HeaderMap, b: Bytes) -> ApiResult {
    let id = decision_tx(&b)?;
    let _w = st.writer.lock().await;
    let v = st
        .helper
        .call(Request::Rollback {
            transaction_id: Some(id.clone()),
            caller: caller(&peer, &h, "rollback", Some(id)),
        })
        .await?;
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<usize>,
}

async fn transactions(State(st): S, Query(q): Query<LimitQ>) -> ApiResult {
    st.synced().await?;
    let limit = q.limit.unwrap_or(100);
    if !(1..=500).contains(&limit) {
        return Err(StoreError::bad_request("limit must be 1..500").into());
    }
    Ok(Json(st.store().list(limit)?).into_response())
}

async fn generation(State(st): S, UrlPath(n): UrlPath<u64>) -> ApiResult {
    st.synced().await?;
    let store = st.store();
    let meta = store
        .load_meta(n)
        .map_err(|_| StoreError::not_found(format!("generation {n} does not exist")))?;
    let state = store::redact(&store.load_generation(n)?);
    let view = store::GenerationView {
        current: store.current_generation() == Some(n),
        meta,
    };
    Ok(Json(json!({ "generation": view, "state": state })).into_response())
}

async fn restore(
    State(st): S,
    Extension(peer): P,
    h: HeaderMap,
    UrlPath(n): UrlPath<u64>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    let Some(m) = if_match(&h) else {
        return Err(StoreError::new(
            428,
            "if_match_required",
            "restore needs If-Match with the current ETag",
        )
        .into());
    };
    let _w = st.writer.lock().await;
    let v = st
        .helper
        .call(Request::Restore {
            generation: n,
            if_match: Some(m),
            confirm_timeout: q.secs(),
            caller: caller(&peer, &h, "restore", Some(n.to_string())),
        })
        .await?;
    apply_response(v)
}

#[derive(Deserialize)]
struct LinesQ {
    lines: Option<usize>,
}

async fn audit(State(st): S, Query(q): Query<LinesQ>) -> ApiResult {
    let lines = q.lines.unwrap_or(200);
    if !(1..=2000).contains(&lines) {
        return Err(StoreError::bad_request("lines must be 1..2000").into());
    }
    Ok(Json(json!({ "records": st.store().audit_tail(lines) })).into_response())
}

// ---------------------------------------------------------------- DNS

async fn hosts_list(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    Ok(mark(Json(s.dns.host_overrides).into_response(), n, &pend))
}

async fn hosts_get(State(st): S, UrlPath(fqdn): UrlPath<String>) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    let key = fqdn.trim_end_matches('.').to_ascii_lowercase();
    s.dns
        .host_overrides
        .into_iter()
        .find(|h| h.fqdn() == key)
        .map(|h| mark(Json(h).into_response(), n, &pend))
        .ok_or_else(|| StoreError::not_found(format!("host override {key} does not exist")).into())
}

async fn hosts_create(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_hosts.create", None, |s| {
        edit::host_create(s, x)
    })
    .await
}

async fn hosts_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_hosts.replace", Some(k.clone()), |s| {
        edit::host_replace(s, &k, x)
    })
    .await
}

async fn hosts_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    edit(&st, &p, &h, &q, "dns_hosts.delete", Some(k.clone()), |s| {
        edit::host_delete(s, &k)
    })
    .await
}

async fn zones_list(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    let custom = s
        .dns
        .custom_options
        .as_ref()
        .map(|c| c.parsed.local_zones.clone())
        .unwrap_or_default();
    Ok(mark(
        Json(json!({ "zones": s.dns.zones, "custom_options": custom })).into_response(),
        n,
        &pend,
    ))
}

async fn zones_create(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_zones.create", None, |s| {
        edit::zone_create(s, x)
    })
    .await
}

async fn zones_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_zones.replace", Some(k.clone()), |s| {
        edit::zone_replace(s, &k, x)
    })
    .await
}

async fn zones_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    edit(&st, &p, &h, &q, "dns_zones.delete", Some(k.clone()), |s| {
        edit::zone_delete(s, &k)
    })
    .await
}

async fn domains_list(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    Ok(mark(Json(s.dns.domain_overrides).into_response(), n, &pend))
}

async fn domains_create(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_domain_overrides.create", None, |s| {
        edit::domain_create(s, x)
    })
    .await
}

async fn domains_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(
        &st,
        &p,
        &h,
        &q,
        "dns_domain_overrides.replace",
        Some(k.clone()),
        |s| edit::domain_replace(s, &k, x),
    )
    .await
}

async fn domains_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    edit(
        &st,
        &p,
        &h,
        &q,
        "dns_domain_overrides.delete",
        Some(k.clone()),
        |s| edit::domain_delete(s, &k),
    )
    .await
}

async fn dns_settings_get(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    Ok(mark(
        Json(edit::dns_settings(&s.dns)).into_response(),
        n,
        &pend,
    ))
}

async fn dns_settings_put(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dns_settings.put", None, |s| {
        edit::set_dns_settings(s, x)
    })
    .await
}

// ---------------------------------------------------------------- DHCP

async fn scope_get(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    let d = s
        .dhcp
        .as_ref()
        .ok_or_else(|| StoreError::not_found("DHCP is not enabled on this gateway"))?;
    Ok(mark(Json(edit::dhcp_scope(d)).into_response(), n, &pend))
}

async fn scope_put(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dhcp_scope.put", None, |s| {
        edit::set_dhcp_scope(s, x)
    })
    .await
}

async fn res_list(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    let r = s.dhcp.map(|d| d.reservations).unwrap_or_default();
    Ok(mark(Json(r).into_response(), n, &pend))
}

async fn res_create(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "dhcp_reservations.create", None, |s| {
        edit::reservation_create(s, x)
    })
    .await
}

async fn res_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(
        &st,
        &p,
        &h,
        &q,
        "dhcp_reservations.replace",
        Some(k.clone()),
        |s| edit::reservation_replace(s, &k, x),
    )
    .await
}

async fn res_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    edit(
        &st,
        &p,
        &h,
        &q,
        "dhcp_reservations.delete",
        Some(k.clone()),
        |s| edit::reservation_delete(s, &k),
    )
    .await
}

async fn leases(State(st): S) -> ApiResult {
    st.synced().await?;
    let state = st.store().current()?.map(|(_, s)| s);
    let root = st.root.clone();
    let l = blocking(move || live::leases(&root, state.as_ref())).await?;
    Ok(Json(json!({ "leases": l })).into_response())
}

// ---------------------------------------------------------------- NAT

async fn fwd_list(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    Ok(mark(Json(s.nat.port_forwards).into_response(), n, &pend))
}

async fn fwd_create(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "nat_forwards.create", None, |s| {
        edit::forward_create(s, x)
    })
    .await
}

async fn fwd_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    let x = parse(&b)?;
    edit(
        &st,
        &p,
        &h,
        &q,
        "nat_forwards.replace",
        Some(k.clone()),
        |s| edit::forward_replace(s, &k, x),
    )
    .await
}

async fn fwd_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(k): UrlPath<String>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    edit(
        &st,
        &p,
        &h,
        &q,
        "nat_forwards.delete",
        Some(k.clone()),
        |s| edit::forward_delete(s, &k),
    )
    .await
}

async fn out_get(State(st): S) -> ApiResult {
    let (n, s, pend) = shown(&st).await?;
    // The ETag of the very snapshot the mappings come from: positional
    // edits send it back as If-Match. While a transaction is pending that
    // is the pending generation (writes are refused until it is decided;
    // after a rollback the tag no longer matches and the client reloads).
    let headers = [header("etag", &store::etag(&s))];
    Ok(mark(
        (headers, Json(edit::outbound(&s.nat))).into_response(),
        n,
        &pend,
    ))
}

async fn out_put(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    need_if_match(&h)?;
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "nat_outbound.put", None, |s| {
        edit::set_outbound(s, x)
    })
    .await
}

async fn out_append(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    need_if_match(&h)?;
    let x = parse(&b)?;
    edit(&st, &p, &h, &q, "nat_outbound.append", None, |s| {
        edit::outbound_append(s, x)
    })
    .await
}

async fn out_replace(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(i): UrlPath<usize>,
    Query(q): Query<TimeoutQ>,
    b: Bytes,
) -> ApiResult {
    need_if_match(&h)?;
    let x = parse(&b)?;
    edit(
        &st,
        &p,
        &h,
        &q,
        "nat_outbound.replace",
        Some(i.to_string()),
        |s| edit::outbound_replace(s, i, x),
    )
    .await
}

async fn out_delete(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(i): UrlPath<usize>,
    Query(q): Query<TimeoutQ>,
) -> ApiResult {
    need_if_match(&h)?;
    edit(
        &st,
        &p,
        &h,
        &q,
        "nat_outbound.delete",
        Some(i.to_string()),
        |s| edit::outbound_delete(s, i),
    )
    .await
}

// ---------------------------------------------------------------- live data

async fn ruleset(State(st): S) -> ApiResult {
    Ok(Json(st.helper.call(Request::Ruleset).await?).into_response())
}

#[derive(Deserialize)]
struct TopQ {
    top: Option<usize>,
}

async fn conntrack(State(st): S, Query(q): Query<TopQ>) -> ApiResult {
    let top = q.top.unwrap_or(10);
    if !(1..=100).contains(&top) {
        return Err(StoreError::bad_request("top must be 1..100").into());
    }
    Ok(Json(st.helper.call(Request::Conntrack { top }).await?).into_response())
}

async fn arp(State(st): S) -> ApiResult {
    let root = st.root.clone();
    let e = blocking(move || live::arp(&root)).await?;
    Ok(Json(json!({ "entries": e })).into_response())
}

async fn ddns(State(st): S) -> ApiResult {
    st.synced().await?;
    let state = st.store().current()?.map(|(_, s)| s);
    let root = st.root.clone();
    Ok(Json(blocking(move || live::ddns(&root, state.as_ref())).await?).into_response())
}

async fn ddns_update(State(st): S, Extension(p): P, h: HeaderMap) -> ApiResult {
    let v = st
        .helper
        .call(Request::DdnsUpdate {
            caller: caller(&p, &h, "ddns.update", None),
        })
        .await?;
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct LogsQ {
    unit: Option<String>,
    since: Option<String>,
    lines: Option<u32>,
}

async fn logs(State(st): S, Query(q): Query<LogsQ>) -> ApiResult {
    let unit = q
        .unit
        .ok_or_else(|| StoreError::bad_request("unit is required"))?;
    let argv = live::journal_argv(&unit, q.since.as_deref(), q.lines.unwrap_or(200))?;
    if st.root != std::path::Path::new("/") {
        return Err(StoreError::new(503, "unavailable", "not available on a scratch root").into());
    }
    let r = blocking(move || crate::cmd::run(&argv, Duration::from_secs(20))).await?;
    if r.exit_code.is_none() && !r.timed_out {
        return Err(StoreError::new(502, "helper_failed", r.output).into());
    }
    Ok(Json(json!({ "unit": unit, "lines": live::parse_journal(&r.output) })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PingReq {
    host: String,
    #[serde(default)]
    count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceReq {
    host: String,
    #[serde(default)]
    max_hops: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsReq {
    name: String,
    #[serde(default, rename = "type")]
    qtype: Option<String>,
    #[serde(default)]
    server: Option<String>,
}

async fn diag_ping(b: Bytes) -> ApiResult {
    let r: PingReq = parse(&b)?;
    let argv = live::ping_argv(&r.host, r.count.unwrap_or(4))?;
    let out = blocking(move || live::run_diag(argv, Duration::from_secs(20))).await?;
    Ok(Json(out).into_response())
}

async fn diag_traceroute(b: Bytes) -> ApiResult {
    let r: TraceReq = parse(&b)?;
    let argv = live::traceroute_argv(&r.host, r.max_hops.unwrap_or(20))?;
    let out = blocking(move || live::run_diag(argv, Duration::from_secs(60))).await?;
    Ok(Json(out).into_response())
}

async fn diag_dns(b: Bytes) -> ApiResult {
    let r: DnsReq = parse(&b)?;
    let qtype = r.qtype.unwrap_or_else(|| "A".into()).to_ascii_uppercase();
    if crate::dnsq::type_code(&qtype).is_none() {
        return Err(StoreError::bad_request(format!("type {qtype} is not supported")).into());
    }
    let server: std::net::Ipv4Addr = match r.server.as_deref() {
        None | Some("local") => std::net::Ipv4Addr::LOCALHOST,
        Some(s) => s
            .parse()
            .map_err(|_| StoreError::bad_request("server must be `local` or an IPv4 address"))?,
    };
    let name = match (qtype.as_str(), r.name.parse::<std::net::Ipv4Addr>()) {
        ("PTR", Ok(ip)) => crate::dnsq::reverse_name(ip),
        _ => r.name.clone(),
    };
    if !crate::dnsq::valid_name(&name) {
        return Err(StoreError::bad_request("name is not a valid DNS name").into());
    }
    let ans = blocking(move || crate::dnsq::query(server, &name, &qtype, Duration::from_secs(3)))
        .await?
        .map_err(|e| StoreError::new(504, "timeout", format!("{e:#}")))?;
    Ok(Json(ans).into_response())
}

async fn service_restart(
    State(st): S,
    Extension(p): P,
    h: HeaderMap,
    UrlPath(name): UrlPath<String>,
) -> ApiResult {
    if !privileged::RESTARTABLE.contains(&name.as_str()) {
        return Err(StoreError::bad_request(format!(
            "service {name:?} is not restartable (allowed: {})",
            privileged::RESTARTABLE.join(", ")
        ))
        .into());
    }
    let _w = st.writer.lock().await;
    let v = st
        .helper
        .call(Request::RestartService {
            name: name.clone(),
            caller: caller(&p, &h, "service.restart", Some(name)),
        })
        .await?;
    Ok(Json(v).into_response())
}
