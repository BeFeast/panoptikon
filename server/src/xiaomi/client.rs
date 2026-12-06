//! Xiaomi MiWiFi HTTP API client.
//!
//! Implements the SHA256 auth protocol (newEncryptMode=1) used by modern
//! Xiaomi routers (e.g. BE3600 2.5G mesh).
//!
//! Auth flow:
//! 1. GET /cgi-bin/luci/web/home → extract `key` and `deviceId` from HTML
//! 2. Build nonce: `{type}_{deviceId}_{timestamp}_{random}`
//! 3. Hash password: SHA256(nonce + SHA256(password + key))
//! 4. POST /cgi-bin/luci/api/xqsystem/login → returns stok token
//!
//! All authenticated endpoints use URL-path token:
//!   http://<ip>/cgi-bin/luci/;stok=<TOKEN>/api/<endpoint>

use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, RwLock};

use super::ledger::{BudgetExhausted, LoginLedger};
use super::types::*;

/// Build the shared `reqwest::Client` for Xiaomi MiWiFi API calls.
///
/// Xiaomi routers use plain HTTP by default on the LAN.
///
/// Redirects are never followed: a 307/308 would replay a login POST (and the
/// password) without a budget permit, possibly to another host.
pub fn shared_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .expect("failed to build shared reqwest client for Xiaomi MiWiFi")
}

/// How long a stok token is reused before a proactive re-login.
///
/// Bounds logins to ~48 per day per router as long as the same client
/// instance is reused (see [`XiaomiClients`]).
const STOK_TTL: Duration = Duration::from_secs(30 * 60);

/// Body `code` the MiWiFi API returns for a missing or expired stok.
const AUTH_ERROR_CODE: i64 = 401;

/// First retry delay after a failed login; doubles up to [`LOGIN_BACKOFF_MAX`].
const LOGIN_BACKOFF_INITIAL: Duration = Duration::from_secs(60);

/// Upper bound for the login retry delay.
const LOGIN_BACKOFF_MAX: Duration = STOK_TTL;

/// How long an endpoint that rejected a fresh token is not allowed to force a
/// new login (natural token renewal still re-tests it every [`STOK_TTL`]).
const REJECTING_PATH_TTL: Duration = Duration::from_secs(6 * 3600);

/// Error for a failed HTTP exchange, without the URL (it carries the stok).
fn transport_err(e: reqwest::Error, what: &str) -> anyhow::Error {
    let kind = if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connection failed"
    } else if e.is_body() || e.is_decode() {
        "unreadable response"
    } else {
        "request failed"
    };
    anyhow::Error::new(e.without_url()).context(format!("MiWiFi {what}: {kind}"))
}

/// The login endpoint answered with a redirect, which is never followed.
#[derive(Debug)]
pub struct LoginRedirected(pub u16);

impl std::fmt::Display for LoginRedirected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MiWiFi login: redirect refused (HTTP {})", self.0)
    }
}

impl std::error::Error for LoginRedirected {}

/// Future returned by a [`DispatchCheck`].
pub type CheckFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>;

/// Condition re-checked right before a write request is sent (after any
/// session renewal the send needed). Return [`DispatchRefused`] to stop it:
/// the request is then not sent.
pub type DispatchCheck<'a> = &'a (dyn Fn() -> CheckFuture + Send + Sync);

/// A write request stopped by its [`DispatchCheck`]; nothing was sent.
#[derive(Debug)]
pub struct DispatchRefused(pub String);

impl std::fmt::Display for DispatchRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not sent: {}", self.0)
    }
}

impl std::error::Error for DispatchRefused {}

/// The request never reached the router (no session, refused before the
/// send, connection not established, or the router rejected the session):
/// nothing it asked for can have been applied. Attached as context, so the
/// cause stays readable and `downcast_ref::<NotSent>()` finds it.
#[derive(Debug)]
pub struct NotSent;

impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not sent")
    }
}

impl std::error::Error for NotSent {}

/// Whether a write request certainly did not reach the router.
pub fn not_sent(e: &anyhow::Error) -> bool {
    e.downcast_ref::<NotSent>().is_some() || e.downcast_ref::<DispatchRefused>().is_some()
}

tokio::task_local! {
    /// Calls in this task use only the cached session and never log in.
    static SESSION_ONLY: ();
}

/// Run `fut` so that its MiWiFi calls use only the existing session: when
/// there is none (or the router rejects it) they fail with [`NoSession`]
/// instead of logging in.
pub async fn without_login<F: std::future::Future>(fut: F) -> F::Output {
    SESSION_ONLY.scope((), fut).await
}

/// A call made under [`without_login`] found no usable session.
#[derive(Debug)]
pub struct NoSession;

impl std::fmt::Display for NoSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no MiWiFi session; available after the next poll")
    }
}

impl std::error::Error for NoSession {}

/// Decode a router answer. A shape mismatch is reported without the
/// payload: serde messages quote values, and answers carry Wi-Fi secrets.
fn decode<T: serde::de::DeserializeOwned>(val: Value, what: &str) -> Result<T> {
    serde_json::from_value(val)
        .map_err(|_| anyhow::anyhow!("MiWiFi {what}: unexpected response format"))
}

/// Result of one authenticated request.
enum Sent {
    Answer(Value),
    Rejected,
}

/// Fail on a MiWiFi application-level error (`code` present and not 0).
fn ensure_app_ok(val: &Value, what: &str) -> Result<()> {
    match val.get("code").and_then(|v| v.as_i64()) {
        Some(0) | None => Ok(()),
        Some(code) => anyhow::bail!("MiWiFi {what}: error code {code}"),
    }
}

/// In-memory stok token with expiry tracking.
#[derive(Debug, Clone)]
struct StokToken {
    token: String,
    generation: u64,
    obtained_at: Instant,
}

impl StokToken {
    fn is_valid(&self) -> bool {
        self.obtained_at.elapsed() < STOK_TTL
    }
}

/// Retry gate for failed logins, so a wrong password or an unreachable
/// router does not turn every API call into a login attempt.
#[derive(Debug, Default)]
struct LoginBackoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl LoginBackoff {
    fn record_failure(&mut self) {
        self.failures = self.failures.saturating_add(1);
        let delay = LOGIN_BACKOFF_INITIAL
            .saturating_mul(1u32 << (self.failures - 1).min(16))
            .min(LOGIN_BACKOFF_MAX);
        self.retry_at = Some(Instant::now() + delay);
    }

    fn reset(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }

    fn remaining(&self) -> Option<Duration> {
        self.retry_at
            .and_then(|at| at.checked_duration_since(Instant::now()))
            .filter(|d| !d.is_zero())
    }
}

/// Thread-safe Xiaomi MiWiFi API client with automatic token management.
///
/// Clones share the token cache, so one long-lived instance per router
/// (obtained from [`XiaomiClients`]) logs in once per [`STOK_TTL`] no matter
/// how many callers use it.
#[derive(Clone)]
pub struct XiaomiClient {
    base_url: String,
    /// Router address the client was built for (budget and history key).
    node_key: String,
    password: String,
    http: reqwest::Client,
    stok: Arc<RwLock<Option<StokToken>>>,
    /// Serializes logins (single-flight) and holds the failure backoff.
    login_gate: Arc<Mutex<LoginBackoff>>,
    /// Daily login budget shared by every client of the registry.
    ledger: Option<Arc<LoginLedger>>,
    /// Set once plain-password login worked, so later logins skip the SHA256
    /// attempt that this router rejects anyway (one POST per login, not two).
    prefer_plain: Arc<AtomicBool>,
    /// The persisted login method was read from the ledger store.
    auth_mode_loaded: Arc<AtomicBool>,
    /// Counts successful logins: a write path compares it with the value it
    /// verified the node's identity on, so a renewed session is re-verified.
    generation: Arc<std::sync::atomic::AtomicU64>,
    /// Endpoints that rejected a fresh token, with when: they may not force a
    /// re-login (bounds login churn from one broken endpoint).
    rejecting_paths: Arc<std::sync::Mutex<HashMap<String, Instant>>>,
    /// Serializes the handling of rejected tokens, including the retry, so
    /// a burst of rejections on one endpoint renews the session only once.
    renewal_gate: Arc<Mutex<()>>,
}

impl XiaomiClient {
    /// Create a new Xiaomi client reusing an existing `reqwest::Client`.
    ///
    /// When `proxy_host` is `Some`, all HTTP requests are sent to
    /// `http://<proxy_host>` instead of `http://<router_ip>`.
    /// This is used when the router filters port 80 from non-DHCP clients
    /// and a TCP proxy (e.g. socat) on a reachable host forwards traffic
    /// to the router.
    pub fn new(
        router_ip: &str,
        password: &str,
        http: reqwest::Client,
        proxy_host: Option<&str>,
    ) -> Self {
        let target = proxy_host.unwrap_or(router_ip);
        let base_url = format!("http://{}", target.trim_end_matches('/'));
        Self {
            base_url,
            node_key: router_ip.to_string(),
            password: password.to_string(),
            http,
            stok: Arc::new(RwLock::new(None)),
            login_gate: Arc::new(Mutex::new(LoginBackoff::default())),
            ledger: None,
            prefer_plain: Arc::new(AtomicBool::new(false)),
            auth_mode_loaded: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            rejecting_paths: Arc::new(std::sync::Mutex::new(HashMap::new())),
            renewal_gate: Arc::new(Mutex::new(())),
        }
    }

    /// Enforce and record logins through a shared daily budget.
    pub fn with_ledger(mut self, ledger: Arc<LoginLedger>) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// Router address this client talks to (the router IP, not the proxy).
    pub fn node_key(&self) -> &str {
        &self.node_key
    }

    // ── Auth helpers ────────────────────────────────────────

    /// Extract `key` and `deviceId` from the router's home page.
    async fn extract_credentials(&self) -> Result<(String, String)> {
        let url = format!("{}/cgi-bin/luci/web/home", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| transport_err(e, "home page"))?;

        let body = resp
            .text()
            .await
            .map_err(|e| transport_err(e, "home page"))?;

        // Extract key: look for `key = "..."` or `var key = "..."` in the HTML/JS
        let key = extract_js_var(&body, "key")
            .context("failed to extract 'key' from MiWiFi home page")?;
        let device_id = extract_js_var(&body, "deviceId")
            .context("failed to extract 'deviceId' from MiWiFi home page")?;

        Ok((key, device_id))
    }

    /// Generate a nonce string for the login request.
    fn generate_nonce(device_id: &str) -> String {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let random: u32 = (timestamp as u32) ^ 0x1234_5678; // simple deterministic random
        format!("0_{device_id}_{timestamp}_{random}")
    }

    /// Compute the password hash: SHA256(nonce + SHA256(password + key))
    fn hash_password(password: &str, key: &str, nonce: &str) -> String {
        // Step 1: SHA256(password + key)
        let mut hasher = Sha256::new();
        hasher.update(password.as_bytes());
        hasher.update(key.as_bytes());
        let inner_hash = format!("{:x}", hasher.finalize());

        // Step 2: SHA256(nonce + inner_hash)
        let mut hasher = Sha256::new();
        hasher.update(nonce.as_bytes());
        hasher.update(inner_hash.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// POST the login form, under a permit from the daily login budget.
    ///
    /// Every POST needs its own permit: the SHA256 attempt and the plain
    /// fallback are two router-side logins.
    async fn post_login(&self, form: &[(&str, &str)]) -> Result<String> {
        let permit = match &self.ledger {
            Some(ledger) => Some(ledger.reserve(&self.node_key).await?),
            None => None,
        };
        let started = Instant::now();
        let result = self.send_login(form).await;
        if let (Some(ledger), Some(permit)) = (&self.ledger, permit) {
            ledger
                .complete(permit, result.is_ok(), started.elapsed())
                .await;
        }
        result
    }

    /// Send one login POST and extract the stok token from the response.
    async fn send_login(&self, form: &[(&str, &str)]) -> Result<String> {
        let login_url = format!("{}/cgi-bin/luci/api/xqsystem/login", self.base_url);

        let resp = self
            .http
            .post(&login_url)
            .form(form)
            .send()
            .await
            .map_err(|e| transport_err(e, "login"))?;

        let status = resp.status();
        if status.is_redirection() {
            return Err(LoginRedirected(status.as_u16()).into());
        }
        let body: Value = resp.json().await.map_err(|e| transport_err(e, "login"))?;

        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);

        tracing::debug!(
            http_status = %status,
            code,
            "MiWiFi login response"
        );

        // The router's free-form message is not propagated.
        if code != 0 {
            anyhow::bail!("MiWiFi login rejected (code {code})");
        }

        let token = body
            .get("token")
            .and_then(|v| v.as_str())
            .context("MiWiFi login response missing 'token' field")?
            .to_string();

        Ok(token)
    }

    /// Login using SHA256 nonce-based auth (newEncryptMode=1).
    async fn login_sha256(&self) -> Result<String> {
        let (key, device_id) = self.extract_credentials().await?;
        let nonce = Self::generate_nonce(&device_id);
        let password_hash = Self::hash_password(&self.password, &key, &nonce);

        self.post_login(&[
            ("username", "admin"),
            ("password", password_hash.as_str()),
            ("logtype", "2"),
            ("nonce", nonce.as_str()),
        ])
        .await
    }

    /// Login using plain password (no nonce, no hashing).
    async fn login_plain(&self) -> Result<String> {
        self.post_login(&[("username", "admin"), ("password", self.password.as_str())])
            .await
    }

    /// Perform the login flow and obtain a stok token.
    ///
    /// Tries SHA256 nonce-based auth first. If the router does not support it
    /// (returns code 401 — common on BE3600 and similar models), falls back
    /// to plain password auth.
    /// Remember the login method, also across restarts (a router that
    /// rejects SHA256 would otherwise get a wasted SHA256 POST after every
    /// restart, from the login budget).
    async fn set_prefer_plain(&self, plain: bool) {
        self.prefer_plain.store(plain, Ordering::Relaxed);
        if let Some(ledger) = &self.ledger {
            ledger.set_auth_mode(&self.node_key, plain).await;
        }
    }

    async fn login(&self) -> Result<String> {
        if !self.auth_mode_loaded.swap(true, Ordering::Relaxed) {
            if let Some(ledger) = &self.ledger {
                if ledger.auth_mode_plain(&self.node_key).await == Some(true) {
                    self.prefer_plain.store(true, Ordering::Relaxed);
                }
            }
        }
        if self.prefer_plain.load(Ordering::Relaxed) {
            // One POST only. If the router rejected it, the next login (after
            // backoff) runs the full SHA256 + plain sequence again; a network
            // error says nothing about the method, so the preference stays.
            let res = self.login_plain().await;
            if let Err(e) = &res {
                let network = e.chain().any(|c| c.is::<reqwest::Error>());
                let refused = e.downcast_ref::<BudgetExhausted>().is_some();
                if !network && !refused {
                    self.set_prefer_plain(false).await;
                }
            }
            return res;
        }
        match self.login_sha256().await {
            Ok(token) => {
                tracing::debug!("MiWiFi SHA256 login succeeded");
                Ok(token)
            }
            // No permit, a redirect or a transport failure: no fallback POST
            // either (the plain form carries the password in clear and would
            // go to the same endpoint).
            Err(e)
                if e.downcast_ref::<BudgetExhausted>().is_some()
                    || e.downcast_ref::<LoginRedirected>().is_some()
                    || e.chain().any(|c| c.is::<reqwest::Error>()) =>
            {
                Err(e)
            }
            Err(sha256_err) => {
                tracing::info!(
                    error = %sha256_err,
                    "MiWiFi SHA256 login failed, falling back to plain password"
                );
                match self.login_plain().await {
                    Ok(token) => {
                        tracing::debug!("MiWiFi plain password login succeeded");
                        self.set_prefer_plain(true).await;
                        Ok(token)
                    }
                    Err(plain_err) if plain_err.downcast_ref::<BudgetExhausted>().is_some() => {
                        Err(plain_err)
                    }
                    Err(plain_err) => {
                        // Both methods failed — report both errors for debugging.
                        anyhow::bail!(
                            "MiWiFi login failed with both methods. \
                             SHA256: {sha256_err}; plain: {plain_err}"
                        )
                    }
                }
            }
        }
    }

    /// Return the cached token if it is still fresh.
    async fn cached_stok(&self) -> Option<StokToken> {
        self.stok
            .read()
            .await
            .as_ref()
            .filter(|tok| tok.is_valid())
            .cloned()
    }

    /// Session generation: changes with every successful login.
    pub fn session_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Whether a fresh token is cached, so the next authenticated call needs
    /// no login.
    pub async fn has_fresh_session(&self) -> bool {
        self.cached_stok().await.is_some()
    }

    /// Get a valid stok token, logging in if necessary.
    ///
    /// Concurrent callers that find no valid token wait for a single login
    /// instead of each logging in. After a failed login, further attempts are
    /// refused until the backoff delay has passed.
    async fn get_stok(&self) -> Result<StokToken> {
        if let Some(token) = self.cached_stok().await {
            return Ok(token);
        }

        let mut backoff = self.login_gate.lock().await;

        // Another caller may have logged in while we waited for the gate.
        if let Some(token) = self.cached_stok().await {
            return Ok(token);
        }

        if SESSION_ONLY.try_with(|_| ()).is_ok() {
            return Err(anyhow::Error::new(NoSession));
        }

        if let Some(wait) = backoff.remaining() {
            anyhow::bail!(
                "MiWiFi login suspended for {}s after {} failed attempt(s)",
                wait.as_secs(),
                backoff.failures
            );
        }

        match self.login().await {
            Ok(token) => {
                backoff.reset();
                let mut cached = self.stok.write().await;
                let stok = StokToken {
                    token,
                    generation: self.generation.fetch_add(1, Ordering::SeqCst) + 1,
                    obtained_at: Instant::now(),
                };
                *cached = Some(stok.clone());
                Ok(stok)
            }
            // A refused permit is not a router failure: no backoff, so the
            // caller sees "budget exhausted", not "login suspended".
            Err(e) if e.downcast_ref::<BudgetExhausted>().is_some() => Err(e),
            Err(e) => {
                backoff.record_failure();
                Err(e)
            }
        }
    }

    fn path_rejects_tokens(&self, api_path: &str) -> bool {
        let mut paths = self
            .rejecting_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match paths.get(api_path) {
            Some(at) if at.elapsed() < REJECTING_PATH_TTL => true,
            Some(_) => {
                paths.remove(api_path);
                false
            }
            None => false,
        }
    }

    fn set_path_rejects_tokens(&self, api_path: &str, rejects: bool) {
        let mut paths = self
            .rejecting_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if rejects {
            tracing::warn!(
                path = api_path,
                "MiWiFi endpoint rejects a fresh session; not logging in again for it"
            );
            paths.insert(api_path.to_string(), Instant::now());
        } else {
            paths.remove(api_path);
        }
    }

    /// Invalidate the cached token after the router rejected it.
    ///
    /// Only clears the cache if it still holds the rejected token, so a token
    /// refreshed meanwhile by a concurrent caller is not thrown away.
    async fn invalidate_stok(&self, rejected: &str) {
        let mut cached = self.stok.write().await;
        if cached.as_ref().is_some_and(|tok| tok.token == rejected) {
            *cached = None;
        }
    }

    /// Drop the cached token, e.g. after a reboot, so the next call logs in
    /// again. The login backoff is kept.
    pub async fn invalidate_session(&self) {
        *self.stok.write().await = None;
    }

    /// Make the cached token look older than it is (tests only).
    #[cfg(test)]
    pub(crate) async fn age_stok_for_test(&self, by: Duration) {
        if let Some(tok) = self.stok.write().await.as_mut() {
            tok.obtained_at = tok
                .obtained_at
                .checked_sub(by)
                .expect("test clock underflow");
        }
    }

    // ── HTTP helpers ────────────────────────────────────────

    /// GET an unauthenticated endpoint.
    async fn get_no_auth(&self, api_path: &str) -> Result<Value> {
        let url = format!("{}/cgi-bin/luci/api/{}", self.base_url, api_path);

        let start = Instant::now();
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| transport_err(e, api_path))?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| transport_err(e, api_path))?;
        let elapsed = start.elapsed();

        tracing::info!(
            path = api_path,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            "MiWiFi API response (no auth)"
        );

        // The body is not propagated: an error page may echo the request.
        if !status.is_success() {
            anyhow::bail!("MiWiFi {api_path}: HTTP {}", status.as_u16());
        }

        let parsed: Value = serde_json::from_str(&body)
            .map_err(|_| anyhow::anyhow!("MiWiFi {api_path}: response is not JSON"))?;

        Ok(parsed)
    }

    /// GET an authenticated endpoint (uses stok token in URL path).
    async fn get_authed(&self, api_path: &str) -> Result<Value> {
        self.request_authed(reqwest::Method::GET, api_path, None, None)
            .await
            .map(|(value, _)| value)
    }

    /// POST a form to an authenticated endpoint. `check` runs right before
    /// every send (also before the retry that follows a session renewal) and
    /// aborts the request when it fails.
    async fn post_authed(
        &self,
        api_path: &str,
        form: &[(&str, &str)],
        verified_generation: u64,
        check: DispatchCheck<'_>,
    ) -> Result<Value> {
        self.request_authed(
            reqwest::Method::POST,
            api_path,
            Some(form),
            Some((verified_generation, check)),
        )
        .await
        .map(|(value, _)| value)
    }

    /// Call an authenticated endpoint (uses stok token in URL path).
    ///
    /// Retries once with a fresh token when the router rejects the current one
    /// (HTTP 401/403 or body `code` 401). Other error codes are returned to the
    /// caller as-is: they do not indicate an expired session, so logging in
    /// again would not help.
    async fn request_authed(
        &self,
        method: reqwest::Method,
        api_path: &str,
        form: Option<&[(&str, &str)]>,
        check: Option<(u64, DispatchCheck<'_>)>,
    ) -> Result<(Value, u64)> {
        // Writes (they carry a dispatch check) mark failures that prove the
        // request never reached the router; reads keep their plain errors.
        let mark = |e: anyhow::Error| {
            if check.is_some() {
                e.context(NotSent)
            } else {
                e
            }
        };
        let stok = self.get_stok().await.map_err(mark)?;
        Self::check_dispatch(check, &stok).await?;
        if let Sent::Answer(v) = self
            .send_once(&method, api_path, form, &stok.token, 0)
            .await?
        {
            self.set_path_rejects_tokens(api_path, false);
            return Ok((v, stok.generation));
        }
        // Under `without_login` a rejection leaves the shared session alone:
        // the endpoint may refuse sessions as such, and dropping the token
        // here would make the next ordinary read spend a login.
        if SESSION_ONLY.try_with(|_| ()).is_ok() {
            return Err(anyhow::Error::new(NoSession));
        }

        // The token was rejected (expiry, router reboot, session purge, or an
        // endpoint that refuses sessions as such). Only one caller at a time
        // handles a rejection, retry included: the others then see either a
        // renewed token or an endpoint marked as refusing sessions, so a burst
        // on a broken endpoint costs one renewal.
        // A rejected session means the router did not act on the request.
        let _gate = self.renewal_gate.lock().await;
        if self.path_rejects_tokens(api_path) {
            return Err(mark(anyhow::anyhow!("MiWiFi {api_path}: session rejected")));
        }
        // Renew only if nobody did since this token was used.
        if self
            .cached_stok()
            .await
            .is_some_and(|cached| cached.token == stok.token)
        {
            tracing::warn!(path = api_path, "MiWiFi token rejected, refreshing token");
            self.invalidate_stok(&stok.token).await;
        }
        let fresh = self.get_stok().await.map_err(mark)?;
        Self::check_dispatch(check, &fresh).await?;
        match self
            .send_once(&method, api_path, form, &fresh.token, 1)
            .await?
        {
            Sent::Answer(v) => {
                self.set_path_rejects_tokens(api_path, false);
                Ok((v, fresh.generation))
            }
            Sent::Rejected => {
                self.set_path_rejects_tokens(api_path, true);
                Err(mark(anyhow::anyhow!("MiWiFi {api_path}: session rejected")))
            }
        }
    }

    async fn check_dispatch(
        check: Option<(u64, DispatchCheck<'_>)>,
        stok: &StokToken,
    ) -> Result<()> {
        if let Some((verified_generation, check)) = check {
            if stok.generation != verified_generation {
                return Err(DispatchRefused(
                    "the router session was renewed after the node identity check".into(),
                )
                .into());
            }
            check().await?;
        }
        Ok(())
    }

    /// Send one authenticated request with `stok`.
    async fn send_once(
        &self,
        method: &reqwest::Method,
        api_path: &str,
        form: Option<&[(&str, &str)]>,
        stok: &str,
        attempt: u8,
    ) -> Result<Sent> {
        let url = format!(
            "{}/cgi-bin/luci/;stok={}/api/{}",
            self.base_url, stok, api_path
        );

        let start = Instant::now();
        let mut req = self.http.request(method.clone(), &url);
        if let Some(form) = form {
            req = req.form(form);
        }
        let resp = req.send().await.map_err(|e| {
            // No connection: the request never left.
            let connect = e.is_connect() && form.is_some();
            let err = transport_err(e, api_path);
            if connect {
                err.context(NotSent)
            } else {
                err
            }
        })?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| transport_err(e, api_path))?;
        let elapsed = start.elapsed();

        tracing::info!(
            path = api_path,
            method = %method,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            attempt,
            "MiWiFi API response (authed)"
        );

        // An expired or unknown stok is reported with HTTP 401/403 or in the
        // body with HTTP 200 and code 401. The body is never propagated.
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Ok(Sent::Rejected);
        }
        if !status.is_success() {
            anyhow::bail!("MiWiFi {api_path}: HTTP {}", status.as_u16());
        }
        let parsed: Value = serde_json::from_str(&body)
            .map_err(|_| anyhow::anyhow!("MiWiFi {api_path}: response is not JSON"))?;
        if parsed.get("code").and_then(|v| v.as_i64()) == Some(AUTH_ERROR_CODE) {
            return Ok(Sent::Rejected);
        }
        Ok(Sent::Answer(parsed))
    }

    // ── Public API methods ──────────────────────────────────

    /// Fetch mesh topology graph (no auth required).
    pub async fn topo_graph(&self) -> Result<TopoGraph> {
        let val = self.get_no_auth("misystem/topo_graph").await?;
        let res: MiWiFiResponse<TopoGraph> = decode(val, "topo_graph")?;
        Ok(res.data)
    }

    /// Fetch system status (CPU, memory, temp, WAN speeds, device counts).
    pub async fn system_status(&self) -> Result<SystemStatus> {
        self.status_with_session().await.map(|(status, _)| status)
    }

    /// Return the generation of the session that answered this status read.
    pub(crate) async fn status_with_session(&self) -> Result<(SystemStatus, u64)> {
        let (val, generation) = self
            .request_authed(reqwest::Method::GET, "misystem/status", None, None)
            .await?;
        ensure_app_ok(&val, "misystem/status")?;
        Ok((decode(val, "system status")?, generation))
    }

    /// Fetch all connected devices.
    pub async fn device_list(&self) -> Result<Vec<MiWiFiDevice>> {
        let val = self.get_authed("misystem/devicelist").await?;
        let res: DeviceListResponse = decode(val, "device list")?;
        Ok(res.list)
    }

    /// Fetch new status (hardware info, connected count, WiFi SSIDs).
    pub async fn new_status(&self) -> Result<NewStatus> {
        let val = self.get_authed("misystem/newstatus").await?;
        let res: NewStatus = decode(val, "new status")?;
        Ok(res)
    }

    /// Fetch WiFi connected devices with signal strength and band.
    pub async fn wifi_devices(&self) -> Result<Vec<WifiDevice>> {
        let val = self.get_authed("xqnetwork/wifi_connect_devices").await?;
        let res: WifiDevicesResponse = decode(val, "wifi devices")?;
        Ok(res.list)
    }

    /// Fetch WAN info (type, gateway, DNS, IPv6).
    pub async fn wan_info(&self) -> Result<WanInfo> {
        let val = self.get_authed("xqnetwork/wan_info").await?;
        let res: WanInfoResponse = decode(val, "WAN info")?;
        res.info.context("WAN info field missing from response")
    }

    /// Fetch LAN info (IP, subnet, link status per port).
    pub async fn lan_info(&self) -> Result<LanInfo> {
        let val = self.get_authed("xqnetwork/lan_info").await?;
        let res: LanInfoResponse = decode(val, "LAN info")?;
        res.info.context("LAN info field missing from response")
    }

    /// Fetch per-band WiFi details (SSID, channel, bandwidth, band steering).
    pub async fn wifi_detail_all(&self) -> Result<Vec<WifiBandDetail>> {
        let val = self.get_authed("xqnetwork/wifi_detail_all").await?;
        let res: WifiDetailAllResponse = decode(val, "wifi detail all")?;
        Ok(res.info)
    }

    /// Fetch init info (firmware version, hardware model, router name).
    pub async fn init_info(&self) -> Result<InitInfo> {
        let val = self.get_authed("xqsystem/init_info").await?;
        let res: InitInfo = decode(val, "init info")?;
        Ok(res)
    }

    /// Fetch init info without authentication (for reachability probes).
    ///
    /// The `xqsystem/init_info` endpoint on Xiaomi routers does not require
    /// a stok token, so this can succeed even when login/auth is broken.
    pub async fn init_info_no_auth(&self) -> Result<InitInfo> {
        let val = self.get_no_auth("xqsystem/init_info").await?;
        let res: InitInfo = decode(val, "init info")?;
        Ok(res)
    }

    /// Check for ROM/firmware updates.
    pub async fn check_rom_update(&self) -> Result<Option<RomUpdateInfo>> {
        let val = self.get_authed("xqsystem/check_rom_update").await?;
        // The update info may be absent if no update is available.
        let update: Option<RomUpdateInfo> = serde_json::from_value(val).ok();
        Ok(update)
    }

    /// Fetch system uptime.
    pub async fn uptime(&self) -> Result<Option<String>> {
        let val = self.get_authed("misystem/status").await?;
        let res: UptimeResponse = decode(val, "uptime")?;
        Ok(res.uptime)
    }

    /// Fetch raw per-interface radio state (`wl0` = 5 GHz, `wl1` = 2.4 GHz).
    ///
    /// The result carries the Wi-Fi password, which `set_wifi` must send back
    /// unchanged; it is never serialized or logged.
    pub async fn wifi_radios(&self) -> Result<Vec<WifiRadioIface>> {
        let val = self.get_authed("xqnetwork/wifi_detail_all").await?;
        ensure_app_ok(&val, "xqnetwork/wifi_detail_all")?;
        let res: WifiRadiosResponse = decode(val, "wifi_detail_all")?;
        Ok(res.info)
    }

    /// Read the hostap MLO flag (`mlo_enable`), as a string ("0" = off).
    pub async fn hostap_mlo(&self) -> Result<Option<String>> {
        let val = self.get_authed("xqnetwork/get_hostap_mlo").await?;
        ensure_app_ok(&val, "xqnetwork/get_hostap_mlo")?;
        let res: HostapMloResponse = decode(val, "get_hostap_mlo")?;
        Ok(res.mlo_enable)
    }

    /// Apply radio settings to one band (`xqnetwork/set_wifi`).
    /// `check` runs right before the request leaves (see [`DispatchCheck`]).
    pub async fn set_wifi(
        &self,
        req: &SetWifiRequest<'_>,
        verified_generation: u64,
        check: DispatchCheck<'_>,
    ) -> Result<()> {
        let index = req.wifi_index.to_string();
        let on = if req.on { "1" } else { "0" };
        let form = [
            ("wifiIndex", index.as_str()),
            ("on", on),
            ("ssid", req.ssid),
            ("pwd", req.password),
            ("encryption", req.encryption),
            ("channel", req.channel),
            ("bandwidth", req.bandwidth),
            ("txpwr", req.txpwr),
        ];
        let val = self
            .post_authed("xqnetwork/set_wifi", &form, verified_generation, check)
            .await?;
        match val.get("code").and_then(Value::as_i64) {
            Some(0) => Ok(()),
            Some(code) => anyhow::bail!("set_wifi answered code {code}"),
            None => anyhow::bail!("set_wifi response lacked a numeric result code"),
        }
    }

    /// Ask the router to reboot (`xqsystem/reboot`, `client=web`).
    ///
    /// The router may drop the connection before answering; callers verify
    /// the reboot separately (uptime reset).
    pub async fn reboot(
        &self,
        verified_generation: u64,
        check: DispatchCheck<'_>,
    ) -> Result<Value> {
        self.post_authed(
            "xqsystem/reboot",
            &[("client", "web")],
            verified_generation,
            check,
        )
        .await
    }
}

/// Parameters for [`XiaomiClient::set_wifi`].
pub struct SetWifiRequest<'a> {
    /// 1 = 2.4 GHz, 2 = 5 GHz.
    pub wifi_index: u8,
    pub on: bool,
    pub ssid: &'a str,
    pub password: &'a str,
    pub encryption: &'a str,
    pub channel: &'a str,
    pub bandwidth: &'a str,
    pub txpwr: &'a str,
}

/// Registry key: router IP and optional proxy host.
type RouterKey = (String, Option<String>);

/// Long-lived [`XiaomiClient`] instances keyed by router address.
///
/// Every caller (scanner, device resolver, API handlers) must get its client
/// here instead of constructing one, otherwise the stok cache is lost and each
/// call performs a fresh login on the router.
pub struct XiaomiClients {
    http: reqwest::Client,
    /// Daily login budget shared by every router client.
    ledger: Arc<LoginLedger>,
    /// Client per router, with the password it was built for.
    clients: std::sync::Mutex<HashMap<RouterKey, (String, XiaomiClient)>>,
}

impl Default for XiaomiClients {
    fn default() -> Self {
        Self::new()
    }
}

impl XiaomiClients {
    pub fn new() -> Self {
        Self {
            http: shared_http_client(),
            ledger: Arc::new(LoginLedger::default()),
            clients: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The login budget enforced for every client of this registry.
    pub fn ledger(&self) -> Arc<LoginLedger> {
        self.ledger.clone()
    }

    /// Return the shared client for this router, creating it on first use.
    ///
    /// A changed password replaces the client (and its cached token).
    pub fn client_for(
        &self,
        router_ip: &str,
        password: &str,
        proxy_host: Option<&str>,
    ) -> XiaomiClient {
        let key = (router_ip.to_string(), proxy_host.map(str::to_string));
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((known_password, client)) = clients.get(&key) {
            if known_password == password {
                return client.clone();
            }
        }
        let client = XiaomiClient::new(router_ip, password, self.http.clone(), proxy_host)
            .with_ledger(self.ledger.clone());
        clients.insert(key, (password.to_string(), client.clone()));
        client
    }
}

/// Extract a JavaScript variable value from HTML source.
/// Matches patterns like `var key = "abc123"`, `key = "abc123"`, `key: "abc123"`.
fn extract_js_var(html: &str, var_name: &str) -> Option<String> {
    // Build patterns to try, including variants with spaces
    let patterns = [
        format!("{var_name} = \""),
        format!("{var_name} = '"),
        format!("{var_name}= \""),
        format!("{var_name}= '"),
        format!("{var_name}=\""),
        format!("{var_name}='"),
        format!("{var_name}: \""),
        format!("{var_name}: '"),
        format!("{var_name}:\""),
        format!("{var_name}:'"),
    ];

    for pattern in &patterns {
        if let Some(start) = html.find(pattern.as_str()) {
            let value_start = start + pattern.len();
            let quote_char = if pattern.ends_with('"') { '"' } else { '\'' };
            if let Some(end) = html[value_start..].find(quote_char) {
                let value = &html[value_start..value_start + end];
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR #954 r5 #11: a router answer of the wrong shape is reported
    /// without quoting it (answers carry the Wi-Fi password).
    #[test]
    fn decode_errors_do_not_quote_the_payload() {
        let err = decode::<Vec<u32>>(serde_json::json!({"pwd": "SECRET-PSK"}), "wifi_detail_all")
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(!text.contains("SECRET-PSK"), "{text}");
        assert!(text.contains("unexpected response format"), "{text}");
    }

    use crate::xiaomi::ledger::BudgetExhausted;
    use crate::xiaomi::mock::MockMiwifi;

    #[tokio::test]
    async fn mesh_post_refuses_to_use_a_renewed_session() {
        for expired_locally in [true, false] {
            let mock = MockMiwifi::start().await;
            let clients = XiaomiClients::new();
            let client = clients.client_for(&mock.addr, "pw", None);
            let (_, verified_generation) = client.status_with_session().await.unwrap();
            if expired_locally {
                client.age_stok_for_test(STOK_TTL).await;
            } else {
                mock.revoke_token();
            }

            let check = || -> CheckFuture { Box::pin(async { Ok(()) }) };
            let err = client
                .reboot(verified_generation, &check)
                .await
                .unwrap_err();
            assert!(err.downcast_ref::<DispatchRefused>().is_some(), "{err:#}");
            assert_eq!(mock.logins(), 2);
            assert_eq!(mock.reboots(), 0);
            // The rejected POST, if any, was only sent using the old stok.
            assert_eq!(mock.authed_calls(), if expired_locally { 1 } else { 2 });
        }
    }

    // ── stok reuse against a mock router ───────────────────────

    #[tokio::test]
    async fn repeated_calls_reuse_one_login() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);

        for _ in 0..10 {
            let devices = client.device_list().await.expect("device list");
            assert_eq!(devices.len(), 2);
        }

        assert_eq!(mock.logins(), 1, "valid stok must be reused");
        assert_eq!(mock.authed_calls(), 10);
    }

    #[tokio::test]
    async fn expired_stok_triggers_exactly_one_relogin() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);

        client.device_list().await.expect("first call");
        client.age_stok_for_test(STOK_TTL).await;
        for _ in 0..5 {
            client.device_list().await.expect("call after expiry");
        }

        assert_eq!(mock.logins(), 2);
    }

    /// Gate re-review #2: under `without_login` a rejected token (the
    /// endpoint answers 401/403) neither logs in nor drops the shared
    /// session, so the next ordinary read reuses it without a login.
    #[tokio::test]
    async fn session_only_rejection_keeps_the_shared_session() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);
        client.device_list().await.expect("first call");
        mock.reject_path("xqnetwork/wifi_connect_devices");

        let err = without_login(client.wifi_devices()).await.unwrap_err();
        assert!(err.downcast_ref::<NoSession>().is_some(), "{err:#}");
        assert!(client.has_fresh_session().await, "session kept");
        client.device_list().await.expect("ordinary read");
        assert_eq!(mock.login_attempts(), 1, "no login spent");
    }

    /// Under `without_login` a missing session fails without a login POST.
    #[tokio::test]
    async fn session_only_without_a_session_does_not_log_in() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);
        let err = without_login(client.wifi_devices()).await.unwrap_err();
        assert!(err.downcast_ref::<NoSession>().is_some(), "{err:#}");
        assert_eq!(mock.login_attempts(), 0);
    }

    #[tokio::test]
    async fn rejected_token_triggers_exactly_one_relogin() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);

        client.device_list().await.expect("first call");
        mock.revoke_token();
        for _ in 0..5 {
            client
                .device_list()
                .await
                .expect("call recovers after revoke");
        }

        assert_eq!(mock.logins(), 2);
    }

    #[tokio::test]
    async fn non_auth_error_code_does_not_relogin() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);

        for _ in 0..5 {
            // The mock answers code 1523 for this endpoint.
            let _ = client.new_status().await;
        }

        assert_eq!(mock.logins(), 1);
        assert_eq!(mock.authed_calls(), 5, "no retry for a non-auth error");
    }

    #[tokio::test]
    async fn concurrent_calls_share_one_login() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);

        let calls = (0..8).map(|_| {
            let c = client.clone();
            async move { c.device_list().await }
        });
        for result in futures_join_all(calls).await {
            result.expect("concurrent call");
        }

        assert_eq!(mock.logins(), 1);
    }

    #[tokio::test]
    async fn failed_login_backs_off() {
        let mock = MockMiwifi::start().await;
        mock.reject_logins();
        let client = XiaomiClients::new().client_for(&mock.addr, "wrong", None);

        assert!(client.device_list().await.is_err());
        let attempts = mock.login_attempts();
        assert!(attempts > 0);

        for _ in 0..5 {
            let err = client.device_list().await.expect_err("still failing");
            assert!(err.to_string().contains("suspended"), "{err}");
        }
        assert_eq!(
            mock.login_attempts(),
            attempts,
            "no login attempts during backoff"
        );
    }

    #[tokio::test]
    async fn registry_returns_shared_client_per_router() {
        let mock = MockMiwifi::start().await;
        let clients = XiaomiClients::new();

        for _ in 0..5 {
            clients
                .client_for(&mock.addr, "pw", None)
                .device_list()
                .await
                .expect("device list");
        }
        assert_eq!(mock.logins(), 1);

        // A new password replaces the client, so it logs in again once.
        for _ in 0..3 {
            clients
                .client_for(&mock.addr, "new-pw", None)
                .device_list()
                .await
                .expect("device list");
        }
        assert_eq!(mock.logins(), 2);
    }

    // ── Login budget and churn (review r1) ─────────────────────

    async fn temp_store() -> (sqlx::SqlitePool, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "panoptikon-client-test-{}.db",
            uuid::Uuid::new_v4()
        ));
        let db = crate::db::init(path.to_str().unwrap()).await.unwrap();
        (db, path)
    }

    fn remove_store(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    /// r1 #1: the plain fallback after a rejected SHA256 POST is a second
    /// router login and needs its own permit.
    #[tokio::test]
    async fn sha256_fallback_post_needs_its_own_permit() {
        let mock = MockMiwifi::start().await;
        mock.reject_sha256_logins();
        let clients = XiaomiClients::new();
        clients.ledger().set_limit(1);
        let err = clients
            .client_for(&mock.addr, "pw", None)
            .device_list()
            .await
            .expect_err("second POST has no permit");
        assert!(err.downcast_ref::<BudgetExhausted>().is_some(), "{err}");
        assert_eq!(mock.login_attempts(), 1, "only the permitted POST went out");
    }

    /// r1 #1: an endpoint that rejects even a fresh session costs one extra
    /// login, not one per call.
    #[tokio::test]
    async fn endpoint_rejecting_fresh_session_does_not_force_relogins() {
        let mock = MockMiwifi::start().await;
        mock.reject_path("xqnetwork/get_hostap_mlo");
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);
        for _ in 0..5 {
            client.device_list().await.expect("other endpoints work");
            assert!(client.hostap_mlo().await.is_err());
        }
        // One renewal to tell a stale token from a broken endpoint, then none.
        assert_eq!(mock.logins(), 2);
        // A revoked session is still renewed through other endpoints.
        mock.revoke_token();
        client.device_list().await.expect("renewed after revoke");
        assert_eq!(mock.logins(), 3);
    }

    /// r1 #2: logins counted before a restart still count after it.
    #[tokio::test]
    async fn restart_cannot_reset_the_budget() {
        let (db, path) = temp_store().await;
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('xiaomi_mesh_login_budget_per_day', '10')",
        )
        .execute(&db)
        .await
        .unwrap();
        let mock = MockMiwifi::start().await;

        let before = XiaomiClients::new();
        before.ledger().attach_store(db.clone()).await;
        before.ledger().consume_for_test(&mock.addr, 9).await;
        before
            .client_for(&mock.addr, "pw", None)
            .device_list()
            .await
            .expect("tenth login");
        drop(before);

        let after = XiaomiClients::new();
        after.ledger().attach_store(db.clone()).await;
        let err = after
            .client_for(&mock.addr, "pw", None)
            .device_list()
            .await
            .expect_err("budget survives the restart");
        assert!(err.downcast_ref::<BudgetExhausted>().is_some(), "{err}");
        assert_eq!(mock.login_attempts(), 1);
        remove_store(&path);
    }

    /// Wait until the mock has held `n` requests.
    async fn wait_held(mock: &MockMiwifi, n: usize) {
        for _ in 0..500 {
            if mock.held_count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("mock never held {n} request(s)");
    }

    /// r2 B1: while a retry on a broken endpoint is in flight, another
    /// caller's rejection on the same endpoint must not renew again.
    #[tokio::test]
    async fn overlapping_rejections_on_a_broken_path_cost_one_relogin() {
        let mock = MockMiwifi::start().await;
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);
        client.device_list().await.expect("login 1");
        mock.reject_path("xqnetwork/get_hostap_mlo");
        mock.hold_path("xqnetwork/get_hostap_mlo");

        // Y: rejected with token A, renews (login 2), retries with B (held).
        let y = tokio::spawn({
            let c = client.clone();
            async move { c.hostap_mlo().await }
        });
        wait_held(&mock, 1).await;
        mock.release(0);
        wait_held(&mock, 2).await;

        // X: uses B at its first attempt; its rejection comes back first.
        let x = tokio::spawn({
            let c = client.clone();
            async move { c.hostap_mlo().await }
        });
        wait_held(&mock, 3).await;
        mock.release(2);
        tokio::time::sleep(Duration::from_millis(100)).await;
        mock.release(1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        mock.release_all();
        assert!(y.await.unwrap().is_err());
        assert!(x.await.unwrap().is_err());
        assert_eq!(mock.logins(), 2, "one renewal for the whole burst");
    }

    /// r2 new #3: a redirect on the login POST is not followed (it would
    /// replay the credentials outside the budget and to another host).
    #[tokio::test]
    async fn login_redirects_are_not_followed() {
        let mock = MockMiwifi::start().await;
        let elsewhere = MockMiwifi::start().await;
        mock.redirect_logins_to(&format!(
            "http://{}/cgi-bin/luci/api/xqsystem/login",
            elsewhere.addr
        ));
        let clients = XiaomiClients::new();
        let client = clients.client_for(&mock.addr, "pw", None);
        assert!(client.device_list().await.is_err());
        assert_eq!(elsewhere.login_attempts(), 0, "credentials stayed home");
        assert_eq!(
            mock.login_attempts() as u32,
            clients.ledger().usage(&mock.addr).attempts,
            "every POST that reached the router was reserved"
        );
    }

    /// r3 note: a redirected SHA256 login is not followed by a plain-password
    /// POST to the same endpoint.
    #[tokio::test]
    async fn no_plain_fallback_after_a_redirected_login() {
        let mock = MockMiwifi::start().await;
        let elsewhere = MockMiwifi::start().await;
        mock.redirect_logins_to(&format!(
            "http://{}/cgi-bin/luci/api/xqsystem/login",
            elsewhere.addr
        ));
        let client = XiaomiClients::new().client_for(&mock.addr, "pw", None);
        let err = client.device_list().await.expect_err("redirected");
        assert!(err.downcast_ref::<LoginRedirected>().is_some(), "{err}");
        assert_eq!(mock.login_attempts(), 1, "no plain-password fallback");
    }

    /// r1 non-blocking: on a BE3600 only the first login sends two POSTs;
    /// every renewal, from any caller of the registry, sends one.
    #[tokio::test]
    async fn be3600_renewals_send_one_post_across_callers() {
        let mock = MockMiwifi::start().await;
        mock.reject_sha256_logins();
        let clients = XiaomiClients::new();
        let scanner = clients.client_for(&mock.addr, "pw", None);
        scanner.device_list().await.expect("first login");
        assert_eq!(mock.login_attempts(), 2, "SHA256 rejected, then plain");
        for _ in 0..3 {
            scanner.age_stok_for_test(STOK_TTL).await;
            // Another caller (poller, API) gets the same client.
            let poller = clients.client_for(&mock.addr, "pw", None);
            poller.device_list().await.expect("renewal");
            scanner.device_list().await.expect("reuse");
        }
        assert_eq!(mock.login_attempts(), 2 + 3);
        assert_eq!(clients.ledger().usage(&mock.addr).attempts, 5);
    }

    #[test]
    fn login_backoff_doubles_up_to_cap() {
        let mut backoff = LoginBackoff::default();
        let mut delays = Vec::new();
        for _ in 0..8 {
            backoff.record_failure();
            delays.push(backoff.remaining().unwrap().as_secs());
        }
        // 60, 120, 240, 480, 960, then capped at 1800.
        assert!(delays[0] <= 60 && delays[0] >= 59);
        assert!(delays[1] <= 120 && delays[1] >= 119);
        assert!(delays.iter().all(|d| *d <= LOGIN_BACKOFF_MAX.as_secs()));
        assert!(delays[7] >= LOGIN_BACKOFF_MAX.as_secs() - 1);
        backoff.reset();
        assert!(backoff.remaining().is_none());
    }

    /// Run futures concurrently on the current task (avoids a `futures` dep).
    async fn futures_join_all<F, T>(futs: impl Iterator<Item = F>) -> Vec<T>
    where
        F: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let handles: Vec<_> = futs.map(tokio::spawn).collect();
        let mut out = Vec::new();
        for h in handles {
            out.push(h.await.expect("task"));
        }
        out
    }

    // ── extract_js_var tests ───────────────────────────────────

    #[test]
    fn extract_key_from_html() {
        let html = r#"var key = "a2ffa5c9be07488bbb04a3a47d3c5f6a";"#;
        assert_eq!(
            extract_js_var(html, "key"),
            Some("a2ffa5c9be07488bbb04a3a47d3c5f6a".to_string())
        );
    }

    #[test]
    fn extract_device_id_from_html() {
        let html = r#"var deviceId = "AA:BB:CC:DD:EE:FF";"#;
        assert_eq!(
            extract_js_var(html, "deviceId"),
            Some("AA:BB:CC:DD:EE:FF".to_string())
        );
    }

    #[test]
    fn extract_js_var_single_quotes() {
        let html = "var key = 'abc123';";
        assert_eq!(extract_js_var(html, "key"), Some("abc123".to_string()));
    }

    #[test]
    fn extract_js_var_no_var_prefix() {
        let html = r#"key = "deadbeef";"#;
        assert_eq!(extract_js_var(html, "key"), Some("deadbeef".to_string()));
    }

    #[test]
    fn extract_js_var_no_space_around_equals() {
        let html = r#"key="no_spaces";"#;
        assert_eq!(extract_js_var(html, "key"), Some("no_spaces".to_string()));
    }

    #[test]
    fn extract_js_var_colon_syntax() {
        let html = r#"key: "json_style""#;
        assert_eq!(extract_js_var(html, "key"), Some("json_style".to_string()));
    }

    #[test]
    fn extract_js_var_colon_no_space() {
        let html = r#"key:"compact_json""#;
        assert_eq!(
            extract_js_var(html, "key"),
            Some("compact_json".to_string())
        );
    }

    #[test]
    fn extract_js_var_returns_none_for_missing() {
        let html = r#"var other = "value";"#;
        assert_eq!(extract_js_var(html, "key"), None);
    }

    #[test]
    fn extract_js_var_returns_none_for_empty_value() {
        let html = r#"var key = "";"#;
        assert_eq!(extract_js_var(html, "key"), None);
    }

    #[test]
    fn extract_js_var_in_realistic_html_page() {
        let html = r#"
<!DOCTYPE html>
<html>
<head><title>MiWiFi</title></head>
<body>
<script>
    var key = "a2ffa5c9be07488bbb04a3a47d3c5f6a";
    var deviceId = "28:D1:27:AB:CD:EF";
    var newEncryptMode = 1;
</script>
</body>
</html>"#;
        assert_eq!(
            extract_js_var(html, "key"),
            Some("a2ffa5c9be07488bbb04a3a47d3c5f6a".to_string())
        );
        assert_eq!(
            extract_js_var(html, "deviceId"),
            Some("28:D1:27:AB:CD:EF".to_string())
        );
    }

    // ── Nonce generation tests ────────────────────────────────

    #[test]
    fn nonce_format() {
        let nonce = XiaomiClient::generate_nonce("AA:BB:CC:DD:EE:FF");
        assert!(nonce.starts_with("0_AA:BB:CC:DD:EE:FF_"));
        let parts: Vec<&str> = nonce.split('_').collect();
        assert_eq!(parts.len(), 4);
    }

    #[test]
    fn nonce_deterministic_random_from_timestamp() {
        let nonce = XiaomiClient::generate_nonce("28:D1:27:AB:CD:EF");
        let parts: Vec<&str> = nonce.split('_').collect();
        assert_eq!(parts[0], "0");
        assert_eq!(parts[1], "28:D1:27:AB:CD:EF");

        let timestamp: u64 = parts[2].parse().expect("timestamp should be a u64");
        let random: u32 = parts[3].parse().expect("random should be a u32");

        // The random component is derived as (timestamp as u32) ^ 0x1234_5678
        assert_eq!(random, (timestamp as u32) ^ 0x1234_5678);
    }

    #[test]
    fn nonce_same_device_id_produces_consistent_structure() {
        let n1 = XiaomiClient::generate_nonce("AA:BB:CC:DD:EE:FF");
        let n2 = XiaomiClient::generate_nonce("AA:BB:CC:DD:EE:FF");

        // Both should have the same prefix (type and device_id)
        assert!(n1.starts_with("0_AA:BB:CC:DD:EE:FF_"));
        assert!(n2.starts_with("0_AA:BB:CC:DD:EE:FF_"));

        // Both should have 4 parts
        assert_eq!(n1.split('_').count(), 4);
        assert_eq!(n2.split('_').count(), 4);
    }

    // ── Password hashing tests ────────────────────────────────

    #[test]
    fn hash_password_produces_correct_sha256() {
        let password = "admin";
        let key = "a2ffa5c9be07488bbb04a3a47d3c5f6a";
        let nonce = "0_AA:BB:CC:DD:EE:FF_1700000000_305419896";

        let hash = XiaomiClient::hash_password(password, key, nonce);

        // Verify exact expected value:
        // Step 1: SHA256("admin" + "a2ffa5c9be07488bbb04a3a47d3c5f6a")
        //       = 73a1d6d01003067844cd148b1502a24bb8a305c93dfef55f983da80fa8cdfa24
        // Step 2: SHA256(nonce + step1_hex)
        //       = 7266fe03192cf5bb2f2cdc40e70fc58680140e4a200e85bef8232d7b863be30c
        assert_eq!(
            hash,
            "7266fe03192cf5bb2f2cdc40e70fc58680140e4a200e85bef8232d7b863be30c"
        );
    }

    #[test]
    fn hash_password_different_inputs_produce_different_hashes() {
        let nonce = "0_AA:BB:CC:DD:EE:FF_1700000000_305419896";
        let key = "a2ffa5c9be07488bbb04a3a47d3c5f6a";

        let h1 = XiaomiClient::hash_password("admin", key, nonce);
        let h2 = XiaomiClient::hash_password("password123", key, nonce);
        assert_ne!(h1, h2);

        let h3 = XiaomiClient::hash_password("admin", "different_key", nonce);
        assert_ne!(h1, h3);

        let h4 = XiaomiClient::hash_password("admin", key, "different_nonce");
        assert_ne!(h1, h4);
    }

    #[test]
    fn hash_password_output_is_lowercase_hex_64_chars() {
        let hash = XiaomiClient::hash_password("test", "key", "nonce");
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        // SHA256 hex output should be lowercase
        assert_eq!(hash, hash.to_lowercase());
    }

    // ── topo_graph response parsing test ──────────────────────

    #[test]
    fn topo_graph_parses_be3600_fixture() {
        // Real-world fixture from Xiaomi BE3600 2.5G mesh router
        let payload = serde_json::json!({
            "code": 0,
            "graph": {
                "nodes": [
                    {
                        "mac": "28:D1:27:AB:CD:EF",
                        "name": "Xiaomi_BE3600",
                        "locale": "master",
                        "ip": "192.168.31.1",
                        "online": 1,
                        "hardware": "RB03",
                        "model": "xiaomi.router.rb03"
                    },
                    {
                        "mac": "28:D1:27:AB:CD:F0",
                        "name": "Xiaomi_BE3600_node",
                        "locale": "slave",
                        "ip": "192.168.31.2",
                        "online": 1,
                        "hardware": "RB03",
                        "model": "xiaomi.router.rb03"
                    }
                ],
                "leafs": [
                    {
                        "mac": "BC:24:11:BF:35:FB",
                        "ip": "192.168.31.100",
                        "name": "iPhone",
                        "online": 1,
                        "parentId": "28:D1:27:AB:CD:EF"
                    },
                    {
                        "mac": "AA:BB:CC:11:22:33",
                        "ip": "192.168.31.101",
                        "name": "Laptop",
                        "online": 1,
                        "parentId": "28:D1:27:AB:CD:EF"
                    },
                    {
                        "mac": "DD:EE:FF:44:55:66",
                        "ip": "192.168.31.102",
                        "name": "Smart-TV",
                        "online": 0,
                        "parentId": "28:D1:27:AB:CD:F0"
                    }
                ]
            }
        });

        let parsed: MiWiFiResponse<TopoGraph> =
            serde_json::from_value(payload).expect("topo_graph should parse");

        assert_eq!(parsed.code, 0);
        let graph = parsed.data.graph.expect("graph field should be present");

        // Verify mesh nodes
        assert_eq!(graph.nodes.len(), 2);
        assert_eq!(graph.nodes[0].mac.as_deref(), Some("28:D1:27:AB:CD:EF"));
        assert_eq!(graph.nodes[0].locale.as_deref(), Some("master"));
        assert_eq!(graph.nodes[0].hardware.as_deref(), Some("RB03"));
        assert_eq!(graph.nodes[1].locale.as_deref(), Some("slave"));
        assert_eq!(graph.nodes[1].ip.as_deref(), Some("192.168.31.2"));

        // Verify leaf devices
        assert_eq!(graph.leafs.len(), 3);
        assert_eq!(graph.leafs[0].name.as_deref(), Some("iPhone"));
        assert_eq!(
            graph.leafs[0].parent_id.as_deref(),
            Some("28:D1:27:AB:CD:EF")
        );
        assert_eq!(graph.leafs[2].online, Some(0));
        assert_eq!(
            graph.leafs[2].parent_id.as_deref(),
            Some("28:D1:27:AB:CD:F0")
        );
    }

    #[test]
    fn topo_graph_handles_empty_graph() {
        let payload = serde_json::json!({
            "code": 0,
            "graph": {
                "nodes": [],
                "leafs": []
            }
        });

        let parsed: MiWiFiResponse<TopoGraph> =
            serde_json::from_value(payload).expect("empty topo_graph should parse");
        let graph = parsed.data.graph.expect("graph field should be present");
        assert!(graph.nodes.is_empty());
        assert!(graph.leafs.is_empty());
    }

    #[test]
    fn topo_graph_handles_missing_optional_fields() {
        let payload = serde_json::json!({
            "code": 0,
            "graph": {
                "nodes": [{
                    "mac": "28:D1:27:AB:CD:EF"
                }],
                "leafs": [{
                    "mac": "BC:24:11:BF:35:FB"
                }]
            }
        });

        let parsed: MiWiFiResponse<TopoGraph> =
            serde_json::from_value(payload).expect("sparse topo_graph should parse");
        let graph = parsed.data.graph.unwrap();
        assert_eq!(graph.nodes[0].mac.as_deref(), Some("28:D1:27:AB:CD:EF"));
        assert!(graph.nodes[0].name.is_none());
        assert!(graph.nodes[0].locale.is_none());
        assert!(graph.leafs[0].parent_id.is_none());
    }
}
