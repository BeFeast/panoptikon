//! `panoptikon-gw serve`: the gateway management API (contract:
//! `gateway/api/openapi.yaml`).
//!
//! The server is unprivileged and network-facing. It reads the store and
//! live data itself and sends every privileged operation to the root
//! helper ([`crate::privileged`]) over a Unix socket.

pub mod live;
pub mod tls;
pub mod views;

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
        receipt: None,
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

/// Where the privileged helper runs.
#[derive(Clone, Debug)]
pub enum PrivTarget {
    /// The systemd socket of `panoptikon-gw _priv` (production).
    Socket(PathBuf),
    /// Call the helper code in-process against a scratch root (tests).
    InProcess(PathBuf),
}

/// Most helper calls that may wait for a free helper connection. Beyond
/// this the API answers 503 `unavailable` (retryable) instead of queueing.
/// The TLS layer admits at most [`tls::MAX_CONNECTIONS`] HTTP connections,
/// so this only bites when detached submits and audit writes pile up.
/// Decisions queue separately (same bound), so reads cannot fill their queue.
pub const MAX_QUEUED_HELPER_CALLS: usize = tls::MAX_CONNECTIONS;

/// How long a helper call waits for a free connection before 503. A
/// decision with a commit-confirm deadline waits less (see
/// [`DECISION_MARGIN`]).
pub const HELPER_QUEUE_WAIT: Duration = Duration::from_secs(30);

/// Helper slots only decisions may use (see [`Lane::Decision`]). Slow reads
/// such as `/logs` or `/firewall/ruleset` can hold every other slot; a
/// confirm or rollback still starts at once.
pub const DECISION_SLOTS: usize = 2;

/// A decision stops waiting for a helper slot this long before its
/// commit-confirm deadline, so the helper still has time to commit it.
pub const DECISION_MARGIN: Duration = Duration::from_secs(2);

/// How long the API waits for a helper answer. The helper call itself keeps
/// its slot until the helper closes the connection (see [`Priv::call`]).
pub const HELPER_ANSWER_WAIT: Duration = Duration::from_secs(180);

/// Which helper slots a call may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Everything a read can cause (including the `Sync` a read sends
    /// after a deadline), submits, dry-runs, audit records: shared slots.
    Shared,
    /// Confirm and rollback requests: the reserved slots first, then any
    /// free shared slot. The automatic rollback itself runs in systemd
    /// (watcher and backstop), not through the API.
    Decision,
}

impl Lane {
    pub fn of(req: &Request) -> Lane {
        match req {
            Request::DecideChange { .. } => Lane::Decision,
            _ => Lane::Shared,
        }
    }
}

/// Bounded admission to the helper: at most `slots` calls run at once
/// (below the socket's `MaxConnections=`), [`DECISION_SLOTS`] of them only
/// for decisions; at most `max_queued` more wait per lane, each for at most
/// `wait` (a decision never past its deadline).
#[derive(Debug)]
pub struct HelperSlots {
    shared: Arc<tokio::sync::Semaphore>,
    reserved: Arc<tokio::sync::Semaphore>,
    queued: std::sync::atomic::AtomicUsize,
    decisions_queued: std::sync::atomic::AtomicUsize,
    total: usize,
    max_queued: usize,
    wait: Duration,
}

/// A running helper call; frees its slot when dropped. Owned, so it can
/// move into the task that talks to the helper and outlive the request.
#[derive(Debug)]
pub struct HelperPermit(#[allow(dead_code)] tokio::sync::OwnedSemaphorePermit);

fn busy() -> StoreError {
    StoreError::new(
        503,
        "unavailable",
        "The gateway is busy with other requests; retry shortly.",
    )
}

struct Leave<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn join(counter: &std::sync::atomic::AtomicUsize, max: usize) -> Result<Leave<'_>, StoreError> {
    use std::sync::atomic::Ordering;
    counter
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < max).then_some(n + 1)
        })
        .map(|_| Leave(counter))
        .map_err(|_| busy())
}

impl HelperSlots {
    /// `slots` calls at once, [`DECISION_SLOTS`] of them reserved for
    /// decisions (at least one shared slot is always left).
    pub fn new(slots: usize, max_queued: usize, wait: Duration) -> Self {
        let reserved = DECISION_SLOTS.min(slots.saturating_sub(1));
        HelperSlots {
            shared: Arc::new(tokio::sync::Semaphore::new(slots - reserved)),
            reserved: Arc::new(tokio::sync::Semaphore::new(reserved)),
            queued: std::sync::atomic::AtomicUsize::new(0),
            decisions_queued: std::sync::atomic::AtomicUsize::new(0),
            total: slots,
            max_queued,
            wait,
        }
    }

    /// Calls waiting for a slot right now (both lanes).
    pub fn queued(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.queued.load(Ordering::SeqCst) + self.decisions_queued.load(Ordering::SeqCst)
    }

    /// Helper calls running right now.
    pub fn running(&self) -> usize {
        self.total - self.shared.available_permits() - self.reserved.available_permits()
    }

    /// A shared slot (reads, submits, audit records).
    pub async fn admit(&self) -> Result<HelperPermit, StoreError> {
        self.admit_lane(Lane::Shared, None).await
    }

    /// A slot in `lane`. `deadline` bounds the wait of a decision: if no
    /// slot frees up before it, the call is refused (503, retryable)
    /// instead of reaching the helper after the commit-confirm deadline.
    pub async fn admit_lane(
        &self,
        lane: Lane,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<HelperPermit, StoreError> {
        match lane {
            Lane::Shared => {
                if let Ok(p) = self.shared.clone().try_acquire_owned() {
                    return Ok(HelperPermit(p));
                }
                let _leave = join(&self.queued, self.max_queued)?;
                match tokio::time::timeout(self.wait, self.shared.clone().acquire_owned()).await {
                    Ok(Ok(p)) => Ok(HelperPermit(p)),
                    _ => Err(busy()),
                }
            }
            Lane::Decision => {
                // A free slot is granted at once, whatever the deadline:
                // the engine checks the deadline authoritatively under its
                // own lock (`apply::confirm`).
                if let Ok(p) = self.reserved.clone().try_acquire_owned() {
                    return Ok(HelperPermit(p));
                }
                if let Ok(p) = self.shared.clone().try_acquire_owned() {
                    return Ok(HelperPermit(p));
                }
                // Waiting is bounded by the cutoff: a decision never waits
                // for a slot into the last DECISION_MARGIN before its
                // deadline.
                let late = || {
                    StoreError::new(
                        503,
                        "unavailable",
                        "The gateway is busy and cannot take the decision before its deadline.",
                    )
                };
                let passed = |d: &tokio::time::Instant| tokio::time::Instant::now() >= *d;
                if deadline.as_ref().is_some_and(passed) {
                    return Err(late());
                }
                let mut until = tokio::time::Instant::now() + self.wait;
                if let Some(d) = deadline {
                    until = until.min(d);
                }
                let _leave = join(&self.decisions_queued, self.max_queued)?;
                let first = async {
                    tokio::select! {
                        p = self.reserved.clone().acquire_owned() => p,
                        p = self.shared.clone().acquire_owned() => p,
                    }
                };
                let permit = match tokio::time::timeout_at(until, first).await {
                    Ok(Ok(p)) => p,
                    _ => return Err(busy()),
                };
                // `timeout_at` polls the permit first and a task can resume
                // late: a slot obtained by waiting past the cutoff is given
                // back.
                if deadline.as_ref().is_some_and(passed) {
                    return Err(late());
                }
                Ok(HelperPermit(permit))
            }
        }
    }
}

/// How the server reaches the privileged helper. Clones share one
/// [`HelperSlots`], so the whole process stays within the socket's limit.
#[derive(Clone, Debug)]
pub struct Priv {
    target: PrivTarget,
    slots: Arc<HelperSlots>,
}

/// One request to the helper socket, read to the end. Runs to completion
/// even when nobody waits for the answer any more.
async fn socket_call(path: PathBuf, body: Vec<u8>) -> std::io::Result<Vec<u8>> {
    let mut s = tokio::net::UnixStream::connect(path).await?;
    s.write_all(&body).await?;
    s.shutdown().await?;
    let mut out = Vec::new();
    // Read to EOF: the helper instance (and systemd's count of it) lives
    // until it closes the connection.
    let mut rest = s.take(privileged::MAX_REQUEST * 2);
    rest.read_to_end(&mut out).await?;
    let mut s = rest.into_inner();
    let mut sink = [0u8; 4096];
    while s.read(&mut sink).await? > 0 {}
    Ok(out)
}

impl Priv {
    pub fn new(target: PrivTarget, slots: HelperSlots) -> Self {
        Priv {
            target,
            slots: Arc::new(slots),
        }
    }

    fn with_default_slots(target: PrivTarget) -> Self {
        Self::new(
            target,
            HelperSlots::new(
                privileged::API_CONCURRENCY,
                MAX_QUEUED_HELPER_CALLS,
                HELPER_QUEUE_WAIT,
            ),
        )
    }

    /// The systemd socket of `panoptikon-gw _priv` (production).
    pub fn socket(path: PathBuf) -> Self {
        Self::with_default_slots(PrivTarget::Socket(path))
    }

    /// The helper code in-process against a scratch root (tests). Bounded
    /// like the socket so tests exercise the same admission.
    pub fn in_process(root: PathBuf) -> Self {
        Self::with_default_slots(PrivTarget::InProcess(root))
    }

    pub fn slots(&self) -> &HelperSlots {
        &self.slots
    }

    /// A helper call in the lane of its request, without a deadline.
    pub async fn call(&self, req: Request) -> Result<Value, StoreError> {
        let lane = Lane::of(&req);
        self.call_until(req, lane, None).await
    }

    /// A helper call. The slot moves into the task that talks to the
    /// helper and is freed only when the helper has finished, so a client
    /// that disconnects (and drops this future) cannot free a slot while
    /// its helper instance still holds a systemd connection.
    pub async fn call_until(
        &self,
        req: Request,
        lane: Lane,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, StoreError> {
        let permit = self.slots.admit_lane(lane, deadline).await?;
        let resp: privileged::Response = match &self.target {
            PrivTarget::Socket(path) => {
                let body = serde_json::to_vec(&req).map_err(|e| StoreError::internal(e.into()))?;
                let path = path.clone();
                let task = tokio::spawn(async move {
                    let out = socket_call(path, body).await;
                    drop(permit);
                    out
                });
                let out = tokio::time::timeout(HELPER_ANSWER_WAIT, task)
                    .await
                    .map_err(|_| StoreError::new(504, "timeout", "privileged helper timed out"))?
                    .map_err(|e| StoreError::internal(e.into()))?
                    .map_err(|e| {
                        StoreError::new(502, "helper_failed", format!("privileged helper: {e}"))
                    })?;
                serde_json::from_slice(&out).map_err(|e| {
                    StoreError::new(502, "helper_failed", format!("helper answer: {e}"))
                })?
            }
            PrivTarget::InProcess(root) => {
                // JSON round trip, as over the socket.
                let req: Request = serde_json::from_value(
                    serde_json::to_value(&req).map_err(|e| StoreError::internal(e.into()))?,
                )
                .map_err(|e| StoreError::internal(e.into()))?;
                let root = root.clone();
                tokio::task::spawn_blocking(move || {
                    let resp = privileged::handle(&root, req);
                    drop(permit);
                    resp
                })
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
    /// Last live observation for `GET /status` (see [`AppState::observation`]).
    observed: tokio::sync::Mutex<Option<Observation>>,
}

/// How long `GET /status` reuses a live observation. Several UI tabs poll
/// status; each observation runs the root helper (`nft -j list ruleset`,
/// generation hashes, unit states).
pub const OBSERVATION_TTL: Duration = Duration::from_secs(2);

/// Everything an observation is linked to. A different engine state,
/// applied generation, firewall baseline or registered generation makes the
/// cached observation unusable at once, whatever its age.
#[derive(Debug, Clone, PartialEq)]
struct ObservationKey {
    engine: crate::apply::State,
    applied: Option<u64>,
    current: Option<u64>,
    firewall_baseline: Option<String>,
}

struct Observation {
    key: ObservationKey,
    taken: std::time::Instant,
    value: Value,
}

impl AppState {
    pub fn new(root: PathBuf, helper: Priv, allowed_cns: BTreeSet<String>) -> Arc<Self> {
        Arc::new(AppState {
            root,
            helper,
            allowed_cns,
            observed: tokio::sync::Mutex::new(None),
        })
    }

    fn observation_key(&self) -> Result<ObservationKey, StoreError> {
        let store = self.store();
        let applied = crate::apply::active_gen(&self.root);
        Ok(ObservationKey {
            engine: crate::apply::read_state(&self.root)?,
            applied,
            current: store.current_generation(),
            firewall_baseline: applied.and_then(|n| store.firewall_observation(n)),
        })
    }

    /// The live observation of the applied generation, shared by concurrent
    /// and closely spaced status reads: callers queue on one in-flight
    /// helper call and reuse its answer for [`OBSERVATION_TTL`] while
    /// nothing it is linked to changed. The answer keeps its own
    /// `generation` and `checked_at`, so a reused observation never claims
    /// to be newer than it is.
    async fn observation(&self) -> Result<Value, StoreError> {
        let mut cached = self.observed.lock().await;
        let key = self.observation_key()?;
        if let Some(o) = cached.as_ref() {
            if o.key == key && o.taken.elapsed() < OBSERVATION_TTL {
                return Ok(o.value.clone());
            }
        }
        let value = self.helper.call(Request::Observe).await?;
        // The helper observes whatever is applied when it runs. Cache the
        // answer only if nothing it is linked to changed meanwhile and it
        // describes the generation of the key; otherwise answer it once
        // and observe again next time.
        let after = self.observation_key()?;
        *cached =
            (after == key && value["generation"].as_u64() == key.applied).then(|| Observation {
                key,
                taken: std::time::Instant::now(),
                value: value.clone(),
            });
        Ok(value)
    }

    fn store(&self) -> Store {
        Store::new(&self.root)
    }

    /// Let the helper resolve a decided transaction before reading. The
    /// `Sync` runs in the shared lane: reads never take a decision slot.
    async fn synced(&self) -> Result<(), StoreError> {
        if let Some(pending) = self.store().pending() {
            let engine = crate::apply::read_state(&self.root)?;
            let now = (crate::apply::boot_id(), crate::apply::read_uptime());
            if needs_sync(&engine, pending.generation, now) {
                self.helper.call(Request::Sync).await?;
            }
        }
        Ok(())
    }
}

/// Whether the transaction the store calls pending is decided or expired.
/// Expiry is judged on the engine's boot-scoped monotonic deadline only
/// (`now` = boot id and uptime), never on the wall clock, so a wall-clock
/// jump cannot make reads send `Sync`.
fn needs_sync(
    engine: &crate::apply::State,
    pending: u64,
    (boot_id, uptime): (Option<String>, Option<f64>),
) -> bool {
    let other_boot = engine.boot_id.is_some() && engine.boot_id != boot_id;
    let expired = match (engine.deadline, uptime) {
        (Some(deadline), Some(uptime)) => uptime >= deadline,
        (Some(_), None) => {
            // Never call a deadline expired without a monotonic reading.
            eprintln!("panoptikon-gw serve: /proc/uptime unreadable; not syncing on the deadline");
            false
        }
        (None, _) => false,
    };
    engine.pending != Some(pending) || other_boot || expired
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

fn caller(peer: &Peer, h: &HeaderMap, op: &str, target: Option<String>) -> Caller {
    Caller {
        by: peer.cn.clone().unwrap_or_default(),
        actor: actor(h),
        op: op.into(),
        target,
        receipt: None,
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
    // The pending id, the applied generation and the observation must
    // describe one engine state. If the engine changed while they were
    // collected (e.g. a rollback finished meanwhile), collect once more.
    let mut attempt = 0;
    loop {
        attempt += 1;
        let before = crate::apply::read_state(&st.root)?;
        let applied_before = crate::apply::active_gen(&st.root);
        let response = status_snapshot(&st).await?;
        let after = crate::apply::read_state(&st.root)?;
        if (after == before && crate::apply::active_gen(&st.root) == applied_before) || attempt == 2
        {
            return Ok(response);
        }
    }
}

async fn status_snapshot(st: &Arc<AppState>) -> ApiResult {
    let store = st.store();
    let cur = store.current()?;
    let pending_id = changes::visible_pending(&store).map(|p| changes::pending_id(&store, &p));
    let mut observed = st.observation().await?;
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
    // The header names the same pending change as the body.
    let mut response = Json(body).into_response();
    if let Some(id) = pending_id {
        let (name, value) = header(PENDING_HEADER, &id);
        response.headers_mut().insert(name, value);
    }
    Ok(response)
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

#[derive(Deserialize)]
struct ChangesQ {
    limit: Option<usize>,
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
}

async fn list_changes(State(st): S, Query(q): Query<ChangesQ>) -> ApiResult {
    let limit = bounded_limit(q.limit)?;
    let cursor = q
        .cursor
        .as_deref()
        .map(changes::Cursor::parse)
        .transpose()?;
    st.synced().await?;
    let store = st.store();
    let page = blocking(move || changes::list(&store, limit, cursor.as_ref())).await??;
    Ok(pending_response(Json(page).into_response(), &st.store()))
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
    let key = idempotency_key(&headers);
    let caller = caller(&peer, &headers, op, Some(id.clone()));
    // A replay of a finished decision is answered from its receipt, with
    // no helper slot and no cutoff.
    if let Some(reply) = changes::decided(&st.store(), &id, &key, keep, &caller)? {
        return send_change_reply(&st, reply);
    }
    let reply = st
        .helper
        .call_until(
            Request::DecideChange {
                id: id.clone(),
                key,
                keep,
                caller,
            },
            Lane::Decision,
            decision_deadline(&st.store(), &id),
        )
        .await?;
    change_reply(&st, reply)
}

/// How long a decision about change `id` may wait for a helper slot: until
/// [`DECISION_MARGIN`] before the commit-confirm deadline (boot-scoped
/// monotonic seconds, immune to wall-clock jumps), and only when `id` is
/// the change that is pending now. A decision about any other change (a
/// replay of an earlier decision, a decided change) is never cut off.
fn decision_deadline(store: &Store, id: &str) -> Option<tokio::time::Instant> {
    let pending = changes::visible_pending(store)?;
    if changes::pending_id(store, &pending) != id {
        return None;
    }
    let engine = crate::apply::read_state(store.root()).ok()?;
    let left = decision_cutoff(
        &engine,
        (crate::apply::boot_id(), crate::apply::read_uptime()),
    )?;
    Some(tokio::time::Instant::now() + left)
}

/// Time left until a decision must have entered the helper. `None` when
/// nothing is pending or the deadline itself has passed (or belongs to
/// another boot): such a decision can no longer commit, so it goes to the
/// helper without a cutoff and gets the definitive answer there (409
/// `transaction_decided`, and the rollback runs) instead of a retryable
/// 503. Between the cutoff and the deadline the cutoff is already zero.
fn decision_cutoff(
    engine: &crate::apply::State,
    (boot_id, uptime): (Option<String>, Option<f64>),
) -> Option<Duration> {
    engine.pending?;
    if engine.boot_id.is_some() && engine.boot_id != boot_id {
        return None;
    }
    // No monotonic reading: no cutoff (the engine still decides).
    let left = engine.deadline? - uptime?;
    (left > 0.0).then(|| Duration::from_secs_f64(left).saturating_sub(DECISION_MARGIN))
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
        Json(views::dns_settings(&s.dns)).into_response(),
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
        Json(views::dhcp_scope(d)).into_response(),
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
    // The ETag of the very snapshot the mappings come from. While a
    // transaction is pending that is the pending generation; writes still
    // take If-Match from `GET /desired-state` (the confirmed state).
    let headers = [header("etag", &store::etag(&s))];
    Ok(mark(
        (headers, Json(views::outbound(&s.nat))).into_response(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counters {
        active: AtomicUsize,
        peak: AtomicUsize,
        in_call: AtomicUsize,
        peak_in_call: AtomicUsize,
        refused: AtomicUsize,
        served: AtomicUsize,
    }

    type Handler = Arc<dyn Fn(&[u8]) -> (Duration, Vec<u8>) + Send + Sync>;

    /// A helper socket that behaves like systemd with `Accept=yes`: a
    /// connection above `limit` is closed at once, and a connection still
    /// counts for a moment after the answer was sent (instance exiting).
    fn fake_helper(path: &std::path::Path, limit: usize) -> Arc<Counters> {
        fake_helper_with(
            path,
            limit,
            Arc::new(|_| {
                (
                    Duration::from_millis(20),
                    br#"{"ok":true,"result":"served"}"#.to_vec(),
                )
            }),
        )
    }

    /// [`fake_helper`] whose answer (and time to answer) `handler` picks
    /// from the request.
    fn fake_helper_with(path: &std::path::Path, limit: usize, handler: Handler) -> Arc<Counters> {
        let listener = tokio::net::UnixListener::bind(path).unwrap();
        let c = Arc::new(Counters::default());
        let counters = c.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                let n = c.active.fetch_add(1, Ordering::SeqCst) + 1;
                if n > limit {
                    c.active.fetch_sub(1, Ordering::SeqCst);
                    c.refused.fetch_add(1, Ordering::SeqCst);
                    drop(s);
                    continue;
                }
                c.peak.fetch_max(n, Ordering::SeqCst);
                let calls = c.in_call.fetch_add(1, Ordering::SeqCst) + 1;
                c.peak_in_call.fetch_max(calls, Ordering::SeqCst);
                let c = c.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let _ = s.read_to_end(&mut req).await;
                    let (delay, answer) = handler(&req);
                    tokio::time::sleep(delay).await;
                    let _ = s.write_all(&answer).await;
                    c.in_call.fetch_sub(1, Ordering::SeqCst);
                    drop(s);
                    c.served.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    c.active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        counters
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_helper_calls_stay_within_the_socket_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("priv.sock");
        let counters = fake_helper(&path, privileged::MAX_CONNECTIONS);
        let helper = Priv::socket(path);
        // As many calls at once as the TLS layer admits connections.
        let calls: Vec<_> = (0..tls::MAX_CONNECTIONS)
            .map(|_| {
                let helper = helper.clone();
                tokio::spawn(async move { helper.call(Request::Observe).await })
            })
            .collect();
        for call in calls {
            assert_eq!(call.await.unwrap().unwrap(), json!("served"));
        }
        assert_eq!(counters.refused.load(Ordering::SeqCst), 0);
        assert_eq!(counters.served.load(Ordering::SeqCst), tls::MAX_CONNECTIONS);
        // systemd's count includes instances still exiting; it stays
        // within MaxConnections, and the API itself never runs more than
        // API_CONCURRENCY calls at once.
        let peak = counters.peak.load(Ordering::SeqCst);
        assert!(
            peak <= privileged::MAX_CONNECTIONS,
            "{peak} helper connections at once"
        );
        let calls = counters.peak_in_call.load(Ordering::SeqCst);
        assert!(
            calls <= privileged::API_CONCURRENCY,
            "{calls} helper calls at once"
        );
        assert_eq!(helper.slots().queued(), 0);
    }

    #[tokio::test]
    async fn helper_queue_is_bounded() {
        let slots = Arc::new(HelperSlots::new(1, 1, Duration::from_secs(30)));
        let running = slots.admit().await.unwrap();
        let waiter = {
            let slots = slots.clone();
            tokio::spawn(async move { slots.admit().await.map(|_| ()) })
        };
        while slots.queued() == 0 {
            tokio::task::yield_now().await;
        }
        // One running, one queued: the next caller is turned away.
        let refused = slots.admit().await.err().unwrap();
        assert_eq!(
            (refused.status, refused.error.as_str()),
            (503, "unavailable")
        );
        assert_eq!(changes::error_body(&refused)["retryable"], true);
        drop(running);
        waiter.await.unwrap().unwrap();
        assert_eq!(slots.queued(), 0);
        slots.admit().await.unwrap();
    }

    #[tokio::test]
    async fn queued_helper_calls_give_up_after_the_wait() {
        let slots = HelperSlots::new(1, 4, Duration::from_millis(50));
        let _running = slots.admit().await.unwrap();
        let e = slots.admit().await.err().unwrap();
        assert_eq!(e.status, 503);
        assert_eq!(slots.queued(), 0);
    }

    fn decide_request() -> Request {
        Request::DecideChange {
            id: "chg-x".into(),
            key: "decision-key-0001".into(),
            keep: true,
            caller: Caller::default(),
        }
    }

    /// Review #963: slow reads fill every shared slot and the read queue;
    /// a confirm still reaches the helper at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn decisions_are_not_blocked_by_slow_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("priv.sock");
        let counters = fake_helper_with(
            &path,
            privileged::MAX_CONNECTIONS,
            Arc::new(|req| {
                let slow = String::from_utf8_lossy(req).contains(r#""op":"logs""#);
                let delay = if slow { 1_500 } else { 20 };
                (
                    Duration::from_millis(delay),
                    br#"{"ok":true,"result":"served"}"#.to_vec(),
                )
            }),
        );
        let helper = Priv::socket(path);
        let shared = privileged::API_CONCURRENCY - DECISION_SLOTS;
        let reads: Vec<_> = (0..shared + MAX_QUEUED_HELPER_CALLS)
            .map(|_| {
                let helper = helper.clone();
                tokio::spawn(async move {
                    helper
                        .call(Request::Logs {
                            unit: "dnsmasq".into(),
                            since: None,
                            lines: 10,
                        })
                        .await
                })
            })
            .collect();
        while helper.slots().queued() < MAX_QUEUED_HELPER_CALLS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(helper.slots().running(), shared);
        // One more read is refused; a decision runs at once.
        let refused = helper.slots().admit().await.err().unwrap();
        assert_eq!(refused.status, 503);
        let started = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let answer = helper
            .call_until(decide_request(), Lane::Decision, Some(deadline))
            .await
            .unwrap();
        assert_eq!(answer, json!("served"));
        assert!(started.elapsed() < Duration::from_secs(1));
        for read in reads {
            read.await.unwrap().unwrap();
        }
        assert_eq!(counters.refused.load(Ordering::SeqCst), 0);
        let calls = counters.peak_in_call.load(Ordering::SeqCst);
        assert!(calls <= privileged::API_CONCURRENCY, "{calls} at once");
    }

    /// Review #963: a decision never waits for a slot past its deadline,
    /// and reads cannot take the reserved slots.
    #[tokio::test]
    async fn decision_wait_ends_at_its_deadline() {
        let slots = HelperSlots::new(DECISION_SLOTS + 1, 4, Duration::from_secs(30));
        let _read = slots.admit().await.unwrap();
        // The reserved slots are free, but not for reads.
        let quick = HelperSlots::new(DECISION_SLOTS + 1, 4, Duration::from_millis(50));
        let _held = quick.admit().await.unwrap();
        assert_eq!(quick.admit().await.err().unwrap().status, 503);
        let _decisions: Vec<_> = futures_admit(&slots, DECISION_SLOTS).await;
        assert_eq!(slots.running(), DECISION_SLOTS + 1);
        let started = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        let e = slots
            .admit_lane(Lane::Decision, Some(deadline))
            .await
            .err()
            .unwrap();
        assert_eq!((e.status, e.error.as_str()), (503, "unavailable"));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited past the deadline"
        );
        // Already past the deadline: refused without queueing.
        let past = tokio::time::Instant::now();
        let e = slots
            .admit_lane(Lane::Decision, Some(past))
            .await
            .err()
            .unwrap();
        assert_eq!(e.status, 503);
        assert_eq!(slots.queued(), 0);
    }

    async fn futures_admit(slots: &HelperSlots, n: usize) -> Vec<HelperPermit> {
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(slots.admit_lane(Lane::Decision, None).await.unwrap());
        }
        out
    }

    /// Review #963: a client that disconnects drops the request future, but
    /// its slot stays taken until the helper instance has finished, so the
    /// next requests cannot oversubscribe the socket.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelled_calls_keep_their_slot_until_the_helper_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("priv.sock");
        let counters = fake_helper_with(
            &path,
            privileged::MAX_CONNECTIONS,
            Arc::new(|_| {
                (
                    Duration::from_millis(1_000),
                    br#"{"ok":true,"result":"served"}"#.to_vec(),
                )
            }),
        );
        let helper = Priv::socket(path);
        let shared = privileged::API_CONCURRENCY - DECISION_SLOTS;
        for _ in 0..shared {
            let helper = helper.clone();
            // The HTTP request goes away long before the helper answers.
            let _ = tokio::time::timeout(Duration::from_millis(50), async move {
                helper.call(Request::Observe).await
            })
            .await;
        }
        assert_eq!(helper.slots().running(), shared);
        let next: Vec<_> = (0..shared)
            .map(|_| {
                let helper = helper.clone();
                tokio::spawn(async move { helper.call(Request::Observe).await })
            })
            .collect();
        for call in next {
            assert_eq!(call.await.unwrap().unwrap(), json!("served"));
        }
        let calls = counters.peak_in_call.load(Ordering::SeqCst);
        assert!(calls <= shared, "{calls} helper calls at once");
        assert_eq!(counters.refused.load(Ordering::SeqCst), 0);
    }

    /// Review #963: an observation taken while the generation changed is
    /// not cached under the generation read before the call.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn status_cache_never_keeps_an_observation_of_another_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let state = root.join(crate::apply::STATE);
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let path = dir.path().join("priv.sock");
        let flip = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let handler: Handler = {
            let (state, flip, calls) = (state.clone(), flip.clone(), calls.clone());
            Arc::new(move |_| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                // The first observation runs while another generation
                // becomes pending.
                if flip.swap(false, Ordering::SeqCst) {
                    std::fs::write(&state, r#"{"pending":5}"#).unwrap();
                }
                let answer = json!({"ok": true, "result": {"generation": null, "call": n}});
                (Duration::from_millis(1), answer.to_string().into_bytes())
            })
        };
        fake_helper_with(&path, privileged::MAX_CONNECTIONS, handler);
        let st = AppState::new(root.clone(), Priv::socket(path), BTreeSet::new());
        let first = st.observation().await.unwrap();
        assert_eq!(first["call"], 0);
        // Back to the state read before the first call, within the TTL.
        std::fs::remove_file(&state).unwrap();
        let second = st.observation().await.unwrap();
        assert_eq!(second["call"], 1, "reused an observation of another state");
        // Nothing changes now: the next read reuses it.
        let third = st.observation().await.unwrap();
        assert_eq!(third["call"], 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// A pending generation 5 (no change record: `local-5`) whose
    /// monotonic deadline is `left` seconds away.
    fn pending_root(left: f64) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let state = root.join(crate::apply::STATE);
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let engine = crate::apply::State {
            pending: Some(5),
            applied: true,
            deadline: Some(crate::apply::uptime() + left),
            boot_id: crate::apply::boot_id(),
            ..Default::default()
        };
        std::fs::write(&state, serde_json::to_vec(&engine).unwrap()).unwrap();
        let store = Store::new(&root);
        (dir, store)
    }

    /// Review #963 (round 3): a timely confirm 1.5 s before its deadline
    /// (inside the margin) gets a free slot at once; the engine decides.
    /// Only waiting is cut off.
    #[tokio::test]
    async fn a_free_slot_is_granted_inside_the_margin() {
        let (_dir, store) = pending_root(1.5);
        let pending = changes::visible_pending(&store).unwrap();
        let id = changes::pending_id(&store, &pending);
        assert_eq!(id, "local-5");
        let cutoff = decision_deadline(&store, &id).unwrap();
        assert!(cutoff <= tokio::time::Instant::now(), "inside the margin");
        let slots = HelperSlots::new(DECISION_SLOTS + 1, 4, Duration::from_secs(30));
        let _permit = slots
            .admit_lane(Lane::Decision, Some(cutoff))
            .await
            .unwrap();
        // With every slot busy, the same decision is not queued.
        let _more: Vec<_> = futures_admit(&slots, DECISION_SLOTS).await;
        let e = slots
            .admit_lane(Lane::Decision, Some(cutoff))
            .await
            .err()
            .unwrap();
        assert_eq!(e.status, 503);
        assert_eq!(slots.queued(), 0);
    }

    /// Review #963 (round 3): a decision about another change (a replay of
    /// an earlier, decided change id) is never cut off by the deadline of
    /// the generation that is pending now.
    #[test]
    fn only_the_pending_change_has_a_cutoff() {
        let (_dir, store) = pending_root(1.0);
        let earlier = format!("chg-{}", "ab".repeat(32));
        assert!(decision_deadline(&store, &earlier).is_none());
        assert!(decision_deadline(&store, "local-5").is_some());
        let idle = tempfile::tempdir().unwrap();
        assert!(decision_deadline(&Store::new(idle.path()), "local-5").is_none());
    }

    /// Review #963 (round 2): reads judge expiry on the monotonic deadline
    /// only and never use the decision lane.
    #[test]
    fn reads_sync_only_on_the_monotonic_deadline_and_in_the_shared_lane() {
        let boot = Some("boot-a".to_string());
        let engine = crate::apply::State {
            pending: Some(5),
            deadline: Some(1_000.0),
            boot_id: boot.clone(),
            ..Default::default()
        };
        // Wall clock far past the epoch deadline, uptime before the
        // deadline: no sync.
        assert!(!needs_sync(&engine, 5, (boot.clone(), Some(900.0))));
        assert!(needs_sync(&engine, 5, (boot.clone(), Some(1_000.0))));
        assert!(needs_sync(&engine, 4, (boot.clone(), Some(900.0))));
        assert!(needs_sync(&engine, 5, (Some("boot-b".into()), Some(900.0))));
        // No monotonic reading: the deadline is never called expired.
        assert!(!needs_sync(&engine, 5, (boot.clone(), None)));
        assert_eq!(Lane::of(&Request::Sync), Lane::Shared);
        assert_eq!(Lane::of(&Request::Observe), Lane::Shared);
        assert_eq!(Lane::of(&decide_request()), Lane::Decision);
    }

    /// Review #963 (round 2): with the wall clock jumped past the epoch
    /// deadline of a pending transaction, reads send no `Sync`, so they
    /// cannot take a helper slot meant for decisions.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_during_a_wall_clock_jump_sends_no_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let state = root.join(crate::apply::STATE);
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let engine = crate::apply::State {
            pending: Some(5),
            applied: true,
            deadline: Some(crate::apply::uptime() + 600.0),
            boot_id: crate::apply::boot_id(),
            ..Default::default()
        };
        std::fs::write(&state, serde_json::to_vec(&engine).unwrap()).unwrap();
        let store = Store::new(&root);
        let pending = store::Pending {
            id: "5".into(),
            generation: 5,
            created: 1,
            // The epoch deadline lies far in the past: the wall clock
            // jumped forward.
            deadline: 2,
            by: "test".into(),
            actor: None,
            source: store::ChangeSource::Api,
            state_diff: String::new(),
            rendered_diff: String::new(),
        };
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(
            store.dir().join("pending.json"),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let path = dir.path().join("priv.sock");
        let syncs = Arc::new(AtomicUsize::new(0));
        let handler: Handler = {
            let syncs = syncs.clone();
            Arc::new(move |req| {
                if String::from_utf8_lossy(req).contains(r#""op":"sync""#) {
                    syncs.fetch_add(1, Ordering::SeqCst);
                }
                (
                    Duration::from_millis(1),
                    br#"{"ok":true,"result":null}"#.to_vec(),
                )
            })
        };
        fake_helper_with(&path, privileged::MAX_CONNECTIONS, handler);
        let st = AppState::new(root.clone(), Priv::socket(path), BTreeSet::new());
        st.synced().await.unwrap();
        assert_eq!(syncs.load(Ordering::SeqCst), 0, "a read sent Sync");
        // Once the monotonic deadline passes, the read syncs (shared lane).
        let mut expired = engine.clone();
        expired.deadline = Some(crate::apply::uptime() - 1.0);
        std::fs::write(&state, serde_json::to_vec(&expired).unwrap()).unwrap();
        st.synced().await.unwrap();
        assert_eq!(syncs.load(Ordering::SeqCst), 1);
        assert_eq!(st.helper.slots().running(), 0);
    }

    #[test]
    fn the_decision_cutoff_applies_only_while_the_deadline_is_ahead() {
        let boot = Some("boot-a".to_string());
        let engine = crate::apply::State {
            pending: Some(5),
            deadline: Some(100.0),
            boot_id: boot.clone(),
            ..Default::default()
        };
        let cutoff = |uptime| decision_cutoff(&engine, (boot.clone(), Some(uptime)));
        assert_eq!(cutoff(90.0), Some(Duration::from_secs(8)));
        // Inside the margin: no time left, the decision is refused (503).
        assert_eq!(cutoff(99.0), Some(Duration::ZERO));
        // Past the deadline: no cutoff, the helper answers definitively.
        assert_eq!(cutoff(100.0), None);
        assert_eq!(
            decision_cutoff(&engine, (Some("boot-b".into()), Some(90.0))),
            None
        );
        let idle = crate::apply::State::default();
        assert_eq!(decision_cutoff(&idle, (boot.clone(), Some(90.0))), None);
        // No monotonic reading: no cutoff, the engine decides.
        assert_eq!(decision_cutoff(&engine, (boot.clone(), None)), None);
    }

    /// Review #963 (round 3): a rollback that finishes while `/status`
    /// observes must not pair the old pending id with the restored state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn status_reports_one_engine_snapshot() {
        let (dir, _store) = pending_root(600.0);
        let root = dir.path().to_path_buf();
        let state = root.join(crate::apply::STATE);
        let path = dir.path().join("priv.sock");
        let observes = Arc::new(AtomicUsize::new(0));
        let handler: Handler = {
            let (state, observes) = (state.clone(), observes.clone());
            Arc::new(move |req| {
                if String::from_utf8_lossy(req).contains(r#""op":"observe""#)
                    && observes.fetch_add(1, Ordering::SeqCst) == 0
                {
                    // The rollback completes during the first observation.
                    std::fs::write(&state, r#"{"confirmed":4}"#).unwrap();
                }
                let answer = json!({"ok": true, "result": {"generation": null}});
                (Duration::from_millis(1), answer.to_string().into_bytes())
            })
        };
        fake_helper_with(&path, privileged::MAX_CONNECTIONS, handler);
        let st = AppState::new(root, Priv::socket(path), BTreeSet::new());
        let response = status(State(st)).await.unwrap();
        assert!(!response.headers().contains_key(PENDING_HEADER));
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert!(body["pending_change_id"].is_null(), "{body}");
        assert_eq!(body["desired"]["generation"], 4);
        assert_eq!(observes.load(Ordering::SeqCst), 2, "collected again");
    }
}
