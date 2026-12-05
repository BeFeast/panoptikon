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
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::changes::{self, ChangeRequest, Reply};
use crate::model::DesiredState;
use crate::privileged::{self, Request};
use crate::store::{self, Caller, Store, StoreError};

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
        let body = changes::error_body(&self.0);
        let (name, value) = header(
            "x-request-id",
            body["request_id"].as_str().unwrap_or_default(),
        );
        let mut resp = (status, Json(body)).into_response();
        resp.headers_mut().insert(name, value);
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
/// If-Match, unknown key, CN not allowed, key not pinned, unknown route or
/// method).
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
    /// Audit records of key-pin refusals, written in the background.
    pub refusal_audit: RefusalAudit,
}

impl AppState {
    pub fn new(root: PathBuf, helper: Priv, allowed_cns: BTreeSet<String>) -> Arc<Self> {
        Arc::new(AppState {
            root,
            helper,
            allowed_cns,
            refusal_audit: RefusalAudit::default(),
        })
    }

    fn store(&self) -> Store {
        Store::new(&self.root)
    }

    /// Let the helper resolve a decided transaction before reading.
    async fn synced(&self) -> Result<(), StoreError> {
        if let Some(pending) = self.store().pending() {
            let engine = crate::apply::read_state(&self.root)?;
            if engine.pending != Some(pending.generation) || store::now() >= pending.deadline {
                self.helper.call(Request::Sync).await?;
            }
        }
        Ok(())
    }
}

/// Client certificate of the request: subject CN, key pin, and whether the
/// key passes the client pins (decided per request by the TLS layer;
/// `false` when unknown, so a request without a verdict is refused).
#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub cn: Option<String>,
    pub key_pin: Option<String>,
    pub key_pinned: bool,
}

// ---------------------------------------------------------------- refusal audit

/// Audit records of key-pin refusals.
///
/// A refused write is answered at once and never waits for, or takes a
/// slot of, the privileged helper on the request path: a revoked client
/// cannot starve the Controller's helper connections. The record goes into
/// a bounded queue; one background task writes it through the helper (at
/// most one helper connection at a time, retrying while the helper is
/// unavailable, each failure logged as an error). Per key at most
/// [`RefusalAudit::MAX_PER_KEY`] records wait in the queue; further
/// refusals from that key are counted and written as one summary record
/// with the count, so the audit log keeps the number of every refusal.
#[derive(Default)]
pub struct RefusalAudit {
    queue: std::sync::Mutex<RefusalQueue>,
    wake: tokio::sync::Notify,
    started: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct RefusalQueue {
    items: std::collections::VecDeque<(Caller, String)>,
    /// Records waiting per key pin.
    per_key: std::collections::HashMap<String, usize>,
    /// Refusals beyond the per-key or total limit: (CN, pin) → count.
    coalesced: std::collections::BTreeMap<(String, String), u64>,
}

impl RefusalAudit {
    pub const MAX_PER_KEY: usize = 32;
    pub const MAX_QUEUED: usize = 1024;

    fn push(st: &Arc<AppState>, caller: Caller, pin: String) {
        let ra = &st.refusal_audit;
        {
            let mut q = ra.queue.lock().unwrap_or_else(|p| p.into_inner());
            let waiting = q.per_key.get(&pin).copied().unwrap_or(0);
            if waiting >= Self::MAX_PER_KEY || q.items.len() >= Self::MAX_QUEUED {
                *q.coalesced.entry((caller.by.clone(), pin)).or_insert(0) += 1;
            } else {
                *q.per_key.entry(pin.clone()).or_insert(0) += 1;
                q.items.push_back((caller, pin));
            }
        }
        if !ra.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            tokio::spawn(Self::flush(st.clone()));
        }
        ra.wake.notify_one();
    }

    /// Records not yet written (queued plus coalesced counts).
    pub fn pending(&self) -> u64 {
        let q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        q.items.len() as u64 + q.coalesced.values().sum::<u64>()
    }

    fn next(&self) -> Option<(Caller, String, Option<String>)> {
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((caller, pin)) = q.items.pop_front() {
            return Some((caller, pin, None));
        }
        let ((by, pin), n) = q.coalesced.pop_first()?;
        let caller = Caller {
            by,
            actor: None,
            op: "refused requests (coalesced)".into(),
            target: Some(pin.clone()),
        };
        Some((
            caller,
            pin.clone(),
            Some(format!(
                "{n} further refused request(s) from key {pin}, over the per-key audit queue limit, counted here"
            )),
        ))
    }

    fn requeue(&self, item: (Caller, String, Option<String>)) {
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        match item {
            (caller, pin, None) => q.items.push_front((caller, pin)),
            (caller, pin, Some(_)) => {
                let n = q.coalesced.entry((caller.by, pin)).or_insert(0);
                *n += 1;
            }
        }
    }

    fn done(&self, pin: &str, coalesced: bool) {
        if coalesced {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = q.per_key.get_mut(pin) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                q.per_key.remove(pin);
            }
        }
    }

    async fn flush(st: Arc<AppState>) {
        let ra = &st.refusal_audit;
        loop {
            let Some(item) = ra.next() else {
                ra.wake.notified().await;
                continue;
            };
            let (caller, pin, summary) = item.clone();
            let message = summary
                .clone()
                .unwrap_or_else(|| "client certificate key is not pinned for its CN".into());
            match st
                .helper
                .call(Request::Audit {
                    caller,
                    result: "client_key_not_pinned".into(),
                    message,
                })
                .await
            {
                Ok(_) => ra.done(&pin, summary.is_some()),
                Err(e) => {
                    eprintln!(
                        "panoptikon-gw serve: ERROR: audit of a refused request failed ({e}); retrying"
                    );
                    ra.requeue(item);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

async fn require_allowed_cn(
    State(st): State<Arc<AppState>>,
    req: HttpRequest,
    next: Next,
) -> Response {
    let peer = req.extensions().get::<Peer>().cloned().unwrap_or_default();
    match peer.cn.as_ref() {
        Some(cn) if st.allowed_cns.contains(cn) => {}
        _ => {
            return ApiError(StoreError::new(
                403,
                "client_not_allowed",
                "client certificate CN is not allowed",
            ))
            .into_response()
        }
    }
    // A refused write is audited through `RefusalAudit` (no helper call on
    // the request path); the marker keeps `audit_refusals` from calling the
    // helper for it.
    if !peer.key_pinned {
        let mut e = StoreError::new(
            403,
            "client_key_not_pinned",
            "client certificate key is not pinned for its CN",
        );
        if is_write(req.method(), req.uri().path()) {
            let caller = Caller {
                by: peer.cn.clone().unwrap_or_default(),
                actor: actor(req.headers()),
                op: format!("{} {}", req.method(), req.uri().path()),
                target: None,
            };
            RefusalAudit::push(
                &st,
                caller,
                peer.key_pin
                    .clone()
                    .unwrap_or_else(|| "(unreadable)".into()),
            );
            e.audited = true;
        }
        return ApiError(e).into_response();
    }
    next.run(req).await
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

fn caller(peer: &Peer, h: &HeaderMap, op: &str, target: Option<String>) -> Caller {
    Caller {
        by: peer.cn.clone().unwrap_or_default(),
        actor: actor(h),
        op: op.into(),
        target,
    }
}

fn if_match(h: &HeaderMap) -> Option<String> {
    if h.get_all(axum::http::header::IF_MATCH).iter().count() != 1 {
        return None;
    }
    h.get(axum::http::header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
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

async fn current(st: &AppState) -> ApiResult<(u64, DesiredState)> {
    st.synced().await?;
    let (n, state) = st.store().current()?.ok_or_else(no_state)?;
    let engine = crate::apply::read_state(&st.root)?;
    if engine.confirmed.or(engine.prev) != Some(n) {
        return Err(StoreError::new(
            409,
            "state_out_of_sync",
            "Register the active configuration on the gateway first",
        )
        .into());
    }
    Ok((n, state))
}

pub const PENDING_HEADER: &str = "x-panoptikon-pending";

/// The state the fine-grained GETs show: while a transaction is pending,
/// its (installed) generation, so a list shows what the gateway runs now;
/// otherwise the current one. `GET /desired-state` stays on the confirmed
/// state (the If-Match base).
async fn shown(st: &AppState) -> ApiResult<(u64, DesiredState)> {
    st.synced().await?;
    let n = crate::apply::active_gen(&st.root).ok_or_else(no_state)?;
    let state = st.store().load_generation(n).map_err(|_| {
        StoreError::new(
            409,
            "state_out_of_sync",
            "The applied generation has no registered desired state",
        )
    })?;
    Ok((n, state))
}

/// `X-Panoptikon-Generation` of the shown state, and `X-Panoptikon-Pending:
/// <transaction id>` while a transaction waits for confirm or rollback.
fn mark(resp: Response, generation: u64, store: &Store) -> Response {
    let mut resp = pending_response(resp, store);
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&generation.to_string()) {
        h.insert(GENERATION_HEADER, v);
    }
    resp
}

// ---------------------------------------------------------------- router

pub fn router(st: Arc<AppState>) -> Router {
    let v1 = Router::new()
        .route(
            "/capabilities",
            get(|| async { Json(changes::capabilities()) }),
        )
        .route("/status", get(status))
        .route("/desired-state", get(get_state))
        .route("/dry-run", post(dry_run))
        .route("/changes", get(list_changes).post(submit_change))
        .route("/changes/{id}", get(get_change))
        .route("/changes/{id}/confirm", post(confirm_change))
        .route("/changes/{id}/rollback", post(rollback_change))
        .route("/generations", get(generations))
        .route("/generations/{generation}", get(generation))
        .route("/exports", get(exports))
        .route("/audit", get(audit))
        .route("/dns/hosts", get(hosts_list))
        .route("/dns/hosts/{fqdn}", get(hosts_get))
        .route("/dns/zones", get(zones_list))
        .route("/dns/domain-overrides", get(domains_list))
        .route("/dns/settings", get(dns_settings_get))
        .route("/dhcp/scope", get(scope_get))
        .route("/dhcp/reservations", get(res_list))
        .route("/dhcp/leases", get(leases))
        .route("/nat/forwards", get(fwd_list))
        .route("/nat/outbound", get(out_get))
        .route("/firewall/ruleset", get(ruleset))
        .route("/conntrack", get(conntrack))
        .route("/arp", get(arp))
        .route("/ddns", get(ddns))
        .route("/logs", get(logs))
        .route("/diag/ping", post(diag_ping))
        .route("/diag/traceroute", post(diag_traceroute))
        .route("/diag/dns", post(diag_dns))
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
        .layer(middleware::from_fn(json_errors))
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
    let pending_id = changes::visible_pending(&store).map(|p| changes::pending_id(&store, &p));
    let mut observed = st.helper.call(Request::Observe).await?;
    let root = st.root.clone();
    let state = cur.as_ref().map(|(_, s)| s.clone());
    let body = blocking(move || {
        let wan = live::wan(&root, state.as_ref());
        json!({
            "hostname": live::hostname(&root),
            "version": env!("CARGO_PKG_VERSION"),
            "server_time": store::now(),
            "uptime_secs": live::uptime(&root),
            "wan": wan,
            "services": live::unit_states(&root, live::STATUS_UNITS),
            "system": live::system(&root),
        })
    })
    .await?;
    let mut body = body;
    let engine = crate::apply::read_state(&st.root)?;
    let applied = crate::apply::active_gen(&st.root);
    let ready = applied.is_some()
        && (engine.pending.is_none() || engine.applied)
        && engine.restore.is_none();
    if !ready || observed["generation"].as_u64() != applied {
        observed["matches_applied"] = Value::Null;
    }
    body["desired"] = json!({
        "generation": engine.confirmed.or(engine.prev),
        "etag": cur.as_ref().filter(|(n, _)| engine.confirmed.or(engine.prev) == Some(*n)).map(|(_, s)| store::etag(s)),
    });
    body["applied"] = json!({
        "generation": applied,
        "ready": ready,
    });
    body["observed"] = observed;
    body["pending_change_id"] = json!(pending_id);
    body["stale_since"] = Value::Null;
    Ok(pending_response(Json(body).into_response(), &store))
}

async fn get_state(State(st): S) -> ApiResult {
    let (n, s) = current(&st).await?;
    let headers = [header("etag", &store::etag(&s))];
    Ok(mark(
        (headers, Json(store::redact(&s))).into_response(),
        n,
        &st.store(),
    ))
}

async fn dry_run(State(st): S, body: Bytes) -> ApiResult {
    let state: DesiredState = parse(&body)?;
    let v = st
        .helper
        .call(Request::DryRun {
            state: Box::new(state),
        })
        .await?;
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<usize>,
}

async fn json_errors(req: HttpRequest, next: Next) -> Response {
    let response = next.run(req).await;
    let status = response.status();
    let json = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if (status.is_client_error() || status.is_server_error()) && !json {
        return ApiError(StoreError::new(
            status.as_u16(),
            "bad_request",
            "Invalid gateway request",
        ))
        .into_response();
    }
    response
}

fn pending_response(mut response: Response, store: &Store) -> Response {
    if let Some(pending) = changes::visible_pending(store) {
        let (name, value) = header(PENDING_HEADER, &changes::pending_id(store, &pending));
        response.headers_mut().insert(name, value);
    }
    response
}

fn bounded_limit(value: Option<usize>) -> ApiResult<usize> {
    let value = value.unwrap_or(100);
    if !(1..=500).contains(&value) {
        return Err(StoreError::bad_request("limit must be 1..500").into());
    }
    Ok(value)
}

async fn list_changes(State(st): S, Query(q): Query<LimitQ>) -> ApiResult {
    let limit = bounded_limit(q.limit)?;
    st.synced().await?;
    Ok(pending_response(
        Json(changes::list(&st.store(), limit)?).into_response(),
        &st.store(),
    ))
}

async fn get_change(State(st): S, UrlPath(id): UrlPath<String>) -> ApiResult {
    st.synced().await?;
    Ok(pending_response(
        Json(changes::get(&st.store(), &id)?).into_response(),
        &st.store(),
    ))
}

fn idempotency_key(h: &HeaderMap) -> String {
    if h.get_all("idempotency-key").iter().count() != 1 {
        return String::new();
    }
    h.get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn submit_change(
    State(st): S,
    Extension(peer): P,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    let request = parse::<ChangeRequest>(&body)?;
    let tag = if_match(&headers);
    let key = idempotency_key(&headers);
    let caller = caller(&peer, &headers, "submitChange", None);
    let store = st.store();
    if let Some(reply) = changes::accepted_submission(&store, &request, &tag, &key, &caller)? {
        return send_change_reply(&st, reply);
    }
    let helper = st.helper.clone();
    let submission = Request::SubmitChange {
        request: request.clone(),
        if_match: tag.clone(),
        key: key.clone(),
        caller: caller.clone(),
    };
    // The root helper keeps working even if the HTTP caller disconnects.
    let mut work = tokio::spawn(async move { helper.call(submission).await });
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            result = &mut work => {
                return change_reply(&st, result.map_err(|e| StoreError::internal(e.into()))??);
            }
            _ = tick.tick() => {
                if let Some(reply) = changes::accepted_submission(&store, &request, &tag, &key, &caller)? {
                    return send_change_reply(&st, reply);
                }
            }
        }
    }
}

async fn confirm_change(
    State(st): S,
    Extension(peer): P,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> ApiResult {
    decide_change(st, peer, id, headers, true).await
}

async fn rollback_change(
    State(st): S,
    Extension(peer): P,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> ApiResult {
    decide_change(st, peer, id, headers, false).await
}

async fn decide_change(
    st: Arc<AppState>,
    peer: Peer,
    id: String,
    headers: HeaderMap,
    keep: bool,
) -> ApiResult {
    let op = if keep {
        "confirmChange"
    } else {
        "rollbackChange"
    };
    let reply = st
        .helper
        .call(Request::DecideChange {
            id: id.clone(),
            key: idempotency_key(&headers),
            keep,
            caller: caller(&peer, &headers, op, Some(id)),
        })
        .await?;
    change_reply(&st, reply)
}

fn change_reply(st: &AppState, value: Value) -> ApiResult {
    let reply: Reply = serde_json::from_value(value).map_err(|e| StoreError::internal(e.into()))?;
    send_change_reply(st, reply)
}

fn send_change_reply(st: &AppState, reply: Reply) -> ApiResult {
    let status = StatusCode::from_u16(reply.status).map_err(|e| StoreError::internal(e.into()))?;
    let request_id = reply.body["request_id"].as_str().map(str::to_owned);
    let mut response = (status, Json(reply.body)).into_response();
    if let Some(location) = reply.location {
        let (name, value) = header("location", &location);
        response.headers_mut().insert(name, value);
    }
    if let Some(request_id) = request_id {
        let (name, value) = header("x-request-id", &request_id);
        response.headers_mut().insert(name, value);
    }
    Ok(pending_response(response, &st.store()))
}

async fn generations(State(st): S, Query(q): Query<LimitQ>) -> ApiResult {
    st.synced().await?;
    let store = st.store();
    Ok(pending_response(
        Json(json!({"generations": store.generation_history(bounded_limit(q.limit)?)?}))
            .into_response(),
        &store,
    ))
}

async fn generation(State(st): S, UrlPath(n): UrlPath<u64>) -> ApiResult {
    st.synced().await?;
    let store = st.store();
    let record = store.generation_record(n)?;
    let state = if record["has_desired_state"] == true {
        Some(store::redact(&store.load_generation(n)?))
    } else {
        None
    };
    Ok(mark(
        Json(json!({ "generation": record, "state": state })).into_response(),
        n,
        &store,
    ))
}

#[derive(Deserialize)]
struct ExportQuery {
    after_generation: Option<u64>,
    limit: Option<usize>,
}

async fn exports(State(st): S, Query(q): Query<ExportQuery>) -> ApiResult {
    let page = st
        .helper
        .call(Request::ExportPage {
            after: q.after_generation.unwrap_or(0),
            limit: bounded_limit(q.limit)?,
        })
        .await?;
    let generations: Vec<u64> =
        serde_json::from_value(page).map_err(|e| StoreError::internal(e.into()))?;
    let store = st.store();
    let exports = blocking(move || {
        generations
            .into_iter()
            .map(|n| store.load_export(n))
            .collect::<anyhow::Result<Vec<_>>>()
    })
    .await??;
    Ok(Json(json!({"exports": exports})).into_response())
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
    let (n, s) = shown(&st).await?;
    Ok(mark(
        Json(s.dns.host_overrides).into_response(),
        n,
        &st.store(),
    ))
}

async fn hosts_get(State(st): S, UrlPath(fqdn): UrlPath<String>) -> ApiResult {
    let (n, s) = shown(&st).await?;
    let key = fqdn.trim_end_matches('.').to_ascii_lowercase();
    s.dns
        .host_overrides
        .into_iter()
        .find(|h| h.fqdn() == key)
        .map(|h| mark(Json(h).into_response(), n, &st.store()))
        .ok_or_else(|| StoreError::not_found(format!("host override {key} does not exist")).into())
}

async fn zones_list(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    let custom = s
        .dns
        .custom_options
        .as_ref()
        .map(|c| c.parsed.local_zones.clone())
        .unwrap_or_default();
    Ok(mark(
        Json(json!({ "zones": s.dns.zones, "custom_options": custom })).into_response(),
        n,
        &st.store(),
    ))
}

async fn domains_list(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    Ok(mark(
        Json(s.dns.domain_overrides).into_response(),
        n,
        &st.store(),
    ))
}

async fn dns_settings_get(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    Ok(mark(
        Json(edit::dns_settings(&s.dns)).into_response(),
        n,
        &st.store(),
    ))
}

// ---------------------------------------------------------------- DHCP

async fn scope_get(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    let d = s
        .dhcp
        .as_ref()
        .ok_or_else(|| StoreError::not_found("DHCP is not enabled on this gateway"))?;
    Ok(mark(
        Json(edit::dhcp_scope(d)).into_response(),
        n,
        &st.store(),
    ))
}

async fn res_list(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    let r = s.dhcp.map(|d| d.reservations).unwrap_or_default();
    Ok(mark(Json(r).into_response(), n, &st.store()))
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
    let (n, s) = shown(&st).await?;
    Ok(mark(
        Json(s.nat.port_forwards).into_response(),
        n,
        &st.store(),
    ))
}

async fn out_get(State(st): S) -> ApiResult {
    let (n, s) = shown(&st).await?;
    // The ETag of the very snapshot the mappings come from: positional
    // edits send it back as If-Match. While a transaction is pending that
    // is the pending generation (writes are refused until it is decided;
    // after a rollback the tag no longer matches and the client reloads).
    let headers = [header("etag", &store::etag(&s))];
    Ok(mark(
        (headers, Json(edit::outbound(&s.nat))).into_response(),
        n,
        &st.store(),
    ))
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
    let result = st
        .helper
        .call(Request::Logs {
            unit,
            since: q.since,
            lines: q.lines.unwrap_or(200),
        })
        .await?;
    Ok(Json(result).into_response())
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
