//! Client of the Panoptikon Gateway management API (`panoptikon-gw serve`).
//!
//! The contract is `gateway/api/openapi.yaml` (`/api/v1`). Transport is HTTPS
//! with mutual TLS: the Controller presents a client certificate signed by the
//! gateway API CA and trusts only that CA for the gateway's server
//! certificate (no public roots).
//!
//! Most bodies are passed through as JSON; [`GatewayClient::request`] is the
//! generic call used by the Controller proxy routes, and a few typed wrappers
//! exist for Controller-side use (status, desired state, transactions).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

mod tls;
pub use tls::parse_server_pins;

/// Settings key: base URL of the gateway API, e.g. `https://gw.example.test:8443`.
pub const SETTING_URL: &str = "gateway_api_url";
/// Settings key: PEM client certificate of the Controller (path on the Controller host).
pub const SETTING_CLIENT_CERT: &str = "gateway_api_client_cert_path";
/// Settings key: PEM private key of the client certificate (path; never returned).
pub const SETTING_CLIENT_KEY: &str = "gateway_api_client_key_path";
/// Settings key: PEM certificate of the gateway API CA (path).
pub const SETTING_CA_CERT: &str = "gateway_api_ca_cert_path";
/// Settings key: whitespace separated SHA-256 pins of the Gateway server SPKI.
pub const SETTING_SERVER_PINS: &str = "gateway_api_server_pins";

/// Timeout of reads.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout of writes, confirm/rollback, diagnostics, DDNS update and
/// service restarts (an apply validates, renders and reloads daemons).
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(90);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Header with the Controller user on whose behalf a call is made.
pub const ACTOR_HEADER: &str = "x-panoptikon-actor";

/// Percent-encode a user name for `X-Panoptikon-Actor` (header values are
/// ASCII; the gateway decodes it back to UTF-8 losslessly).
pub fn encode_actor(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
/// Header with the generation number of the current desired state.
pub const GENERATION_HEADER: &str = "x-panoptikon-generation";
pub const PENDING_HEADER: &str = "x-panoptikon-pending";

/// Connection settings of the gateway API, as stored in the settings table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GatewaySettings {
    pub base_url: String,
    pub client_cert_path: Option<String>,
    pub client_key_path: Option<String>,
    pub ca_cert_path: Option<String>,
    pub server_pins: Option<String>,
}

#[derive(Debug)]
pub enum GatewayError {
    /// No gateway URL configured.
    NotConfigured,
    /// Settings are incomplete or the certificate files are unusable.
    Config(String),
    /// Stored server pins are malformed.
    InvalidServerPins(String),
    /// The Gateway server certificate leaf SPKI did not match any configured pin.
    ServerPinMismatch(String),
    /// Connection, TLS or protocol failure talking to the gateway.
    Unreachable(String),
    /// The gateway did not answer in time.
    Timeout,
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayError::NotConfigured => write!(f, "gateway API is not configured"),
            GatewayError::Config(m) | GatewayError::InvalidServerPins(m) => {
                write!(f, "gateway API settings: {m}")
            }
            GatewayError::ServerPinMismatch(m) => {
                write!(f, "gateway API server key pin mismatch: {m}")
            }
            GatewayError::Unreachable(m) => write!(f, "gateway API unreachable: {m}"),
            GatewayError::Timeout => write!(f, "gateway API timed out"),
        }
    }
}

impl std::error::Error for GatewayError {}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `https://` always; plain `http://` only in this crate's unit tests.
fn scheme_allowed(url: &str) -> bool {
    url.starts_with("https://") || (cfg!(test) && url.starts_with("http://"))
}

impl GatewaySettings {
    /// Read the settings; `None` when no gateway URL is set.
    pub async fn load(db: &sqlx::SqlitePool) -> Result<Option<Self>, sqlx::Error> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT key, value FROM settings WHERE key IN (?, ?, ?, ?, ?)")
                .bind(SETTING_URL)
                .bind(SETTING_CLIENT_CERT)
                .bind(SETTING_CLIENT_KEY)
                .bind(SETTING_CA_CERT)
                .bind(SETTING_SERVER_PINS)
                .fetch_all(db)
                .await?;
        let mut values: std::collections::HashMap<_, _> = rows.into_iter().collect();
        let Some(base_url) = non_empty(values.remove(SETTING_URL)) else {
            return Ok(None);
        };
        Ok(Some(GatewaySettings {
            base_url: base_url.trim_end_matches('/').to_string(),
            client_cert_path: non_empty(values.remove(SETTING_CLIENT_CERT)),
            client_key_path: non_empty(values.remove(SETTING_CLIENT_KEY)),
            ca_cert_path: non_empty(values.remove(SETTING_CA_CERT)),
            server_pins: values.remove(SETTING_SERVER_PINS).filter(|s| !s.is_empty()),
        }))
    }

    /// Check everything that can be checked without the files.
    pub fn validate(&self) -> Result<(), String> {
        validate_url(&self.base_url)?;
        if self.base_url.starts_with("https://") {
            for (what, p) in [
                ("client certificate", &self.client_cert_path),
                ("client key", &self.client_key_path),
                ("CA certificate", &self.ca_cert_path),
            ] {
                match p {
                    None => return Err(format!("{what} path is not set")),
                    Some(p) => validate_path(p).map_err(|e| format!("{what}: {e}"))?,
                }
            }
        }
        Ok(())
    }

    fn file_stamps(&self) -> Vec<Option<SystemTime>> {
        [
            &self.client_cert_path,
            &self.client_key_path,
            &self.ca_cert_path,
        ]
        .iter()
        .map(|p| {
            p.as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
        })
        .collect()
    }
}

/// Validate a gateway API base URL (scheme, host, no path/query).
pub fn validate_url(url: &str) -> Result<(), String> {
    if !scheme_allowed(url) {
        return Err("gateway API URL must start with https://".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid gateway API URL: {e}"))?;
    if parsed.host_str().is_none() {
        return Err("gateway API URL has no host".into());
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err("gateway API URL must not have a path (the client adds /api/v1)".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("gateway API URL must not have a query or fragment".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("gateway API URL must not carry credentials".into());
    }
    Ok(())
}

/// Validate a certificate/key path setting (absolute path).
pub fn validate_path(p: &str) -> Result<(), String> {
    if !Path::new(p).is_absolute() {
        return Err(format!("{p:?} is not an absolute path"));
    }
    if p.contains('\n') || p.contains('\0') {
        return Err("path contains a control character".into());
    }
    Ok(())
}

/// Response of the gateway, passed through as is.
#[derive(Debug, Clone)]
pub struct GatewayResponse {
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub generation: Option<String>,
    pub pending: Option<String>,
    pub date: Option<String>,
    pub location: Option<String>,
    pub request_id: Option<String>,
    pub retry_after: Option<String>,
    pub body: Bytes,
}

impl GatewayResponse {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, GatewayError> {
        serde_json::from_slice(&self.body)
            .map_err(|e| GatewayError::Unreachable(format!("gateway sent invalid JSON: {e}")))
    }

    /// The gateway's error body (`{error, message, details}`) for a non-2xx response.
    pub fn api_error(&self) -> Option<GatewayApiError> {
        if self.status.is_success() {
            return None;
        }
        serde_json::from_slice(&self.body).ok()
    }
}

/// Error body of the gateway API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatewayApiError {
    pub error: String,
    pub message: String,
    #[serde(default)]
    pub details: Vec<String>,
}

/// One call of the gateway API.
#[derive(Debug, Clone)]
pub struct GatewayRequest {
    pub method: Method,
    /// Path below `/api/v1`, starting with `/` (e.g. `/dns/hosts`).
    pub path: String,
    pub query: Vec<(String, String)>,
    pub if_match: Option<String>,
    pub idempotency_key: Option<String>,
    pub actor: Option<String>,
    /// JSON body.
    pub body: Option<Bytes>,
}

impl GatewayRequest {
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        GatewayRequest {
            method,
            path: path.into(),
            query: Vec::new(),
            if_match: None,
            idempotency_key: None,
            actor: None,
            body: None,
        }
    }

    pub fn json(mut self, v: &impl Serialize) -> Self {
        self.body = Some(Bytes::from(
            serde_json::to_vec(v).expect("JSON value serializes"),
        ));
        self
    }

    pub fn if_match(mut self, etag: Option<String>) -> Self {
        self.if_match = etag;
        self
    }

    pub fn actor(mut self, actor: Option<String>) -> Self {
        self.actor = actor;
        self
    }

    pub fn query(mut self, k: &str, v: impl ToString) -> Self {
        self.query.push((k.to_string(), v.to_string()));
        self
    }

    fn timeout(&self) -> Duration {
        if self.method == Method::GET {
            READ_TIMEOUT
        } else {
            WRITE_TIMEOUT
        }
    }
}

/// Pending apply transaction (contract `PendingTransaction`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingTransaction {
    pub id: String,
    pub generation: u64,
    pub created: u64,
    pub deadline: u64,
    pub by: String,
    #[serde(default)]
    pub actor: Option<String>,
    pub source: String,
}

/// Result of a write (contract `ApplyResult`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApplyResult {
    pub status: String,
    pub generation: u64,
    pub etag: String,
    #[serde(default)]
    pub transaction: Option<PendingTransaction>,
    #[serde(default)]
    pub state_diff: String,
    #[serde(default)]
    pub files_changed: Vec<String>,
    #[serde(default)]
    pub rendered_diff: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result of confirm/rollback (contract `TransactionOutcome`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransactionOutcome {
    pub transaction_id: String,
    pub generation: u64,
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
}

/// Current desired state with its ETag and generation.
#[derive(Debug, Clone)]
pub struct DesiredStateDoc {
    pub state: Value,
    pub etag: Option<String>,
    pub generation: Option<u64>,
}

/// A call that reached the gateway but was answered with an error.
#[derive(Debug)]
pub enum CallError {
    Transport(GatewayError),
    Api {
        status: StatusCode,
        error: Option<GatewayApiError>,
    },
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Transport(e) => write!(f, "{e}"),
            CallError::Api {
                status,
                error: Some(e),
            } => write!(f, "gateway API {status}: {} ({})", e.message, e.error),
            CallError::Api {
                status,
                error: None,
            } => write!(f, "gateway API {status}"),
        }
    }
}

impl std::error::Error for CallError {}

impl From<GatewayError> for CallError {
    fn from(e: GatewayError) -> Self {
        CallError::Transport(e)
    }
}

/// HTTP client for one gateway.
#[derive(Debug)]
pub struct GatewayClient {
    base_url: String,
    http: reqwest::Client,
    status_snapshot: Mutex<Option<(Value, Option<i64>)>>,
    caps_cache: Mutex<Option<(std::time::Instant, Value)>>,
}

/// How long [`GatewayClient::capabilities_for_menu`] reuses a discovery answer.
pub const CAPABILITIES_TTL: Duration = Duration::from_secs(30);
/// Discovery budget of `GET /api/v1/modules`: the UI shell waits for it.
pub const CAPABILITIES_MENU_TIMEOUT: Duration = Duration::from_secs(3);

fn read_file(what: &str, p: &Option<String>) -> Result<Vec<u8>, GatewayError> {
    let p = p
        .as_ref()
        .ok_or_else(|| GatewayError::Config(format!("{what} path is not set")))?;
    std::fs::read(p).map_err(|e| GatewayError::Config(format!("reading {what} {p}: {e}")))
}

impl GatewayClient {
    /// Build the client: mTLS identity and the gateway CA as the only trust root.
    pub fn build(settings: &GatewaySettings) -> Result<Self, GatewayError> {
        let pins = settings
            .server_pins
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(parse_server_pins)
            .transpose()
            .map_err(GatewayError::InvalidServerPins)?;
        settings.validate().map_err(GatewayError::Config)?;
        let mut builder = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(WRITE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .pool_max_idle_per_host(2);
        if settings.base_url.starts_with("https://") {
            let cert = read_file("client certificate", &settings.client_cert_path)?;
            let key = read_file("client key", &settings.client_key_path)?;
            let ca = read_file("CA certificate", &settings.ca_cert_path)?;
            builder = builder.https_only(true);
            if let Some(pins) = pins {
                builder =
                    builder.use_preconfigured_tls(tls::pinned_config(&ca, &cert, &key, pins)?);
            } else {
                let mut pem = cert;
                if !pem.ends_with(b"\n") {
                    pem.push(b'\n');
                }
                pem.extend_from_slice(&key);
                let identity = reqwest::Identity::from_pem(&pem).map_err(|e| {
                    GatewayError::Config(format!("client certificate/key are not usable PEM: {e}"))
                })?;
                let ca = reqwest::Certificate::from_pem(&ca)
                    .map_err(|e| GatewayError::Config(format!("CA certificate is not PEM: {e}")))?;
                builder = builder
                    .use_rustls_tls()
                    .tls_built_in_root_certs(false)
                    .add_root_certificate(ca)
                    .identity(identity);
            }
        }
        let http = builder
            .build()
            .map_err(|e| GatewayError::Config(format!("building the HTTP client: {e}")))?;
        Ok(GatewayClient {
            base_url: settings.base_url.trim_end_matches('/').to_string(),
            http,
            status_snapshot: Mutex::new(None),
            caps_cache: Mutex::new(None),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Generic call; any HTTP status is returned as a response.
    pub async fn request(&self, req: GatewayRequest) -> Result<GatewayResponse, GatewayError> {
        if !req.path.starts_with('/') {
            return Err(GatewayError::Config(format!(
                "path {:?} must start with /",
                req.path
            )));
        }
        let url = format!("{}/api/v1{}", self.base_url, req.path);
        let mut rb = self
            .http
            .request(req.method.clone(), &url)
            .timeout(req.timeout())
            .header(reqwest::header::ACCEPT, "application/json");
        if !req.query.is_empty() {
            rb = rb.query(&req.query);
        }
        if let Some(key) = &req.idempotency_key {
            rb = rb.header("idempotency-key", key);
        }
        if let Some(etag) = &req.if_match {
            rb = rb.header(reqwest::header::IF_MATCH, etag);
        }
        if let Some(actor) = &req.actor {
            if let Ok(v) = reqwest::header::HeaderValue::from_str(&encode_actor(actor)) {
                rb = rb.header(ACTOR_HEADER, v);
            }
        }
        if let Some(body) = req.body {
            rb = rb
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let resp = rb.send().await.map_err(map_reqwest)?;
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let status = resp.status();
        let content_type = header("content-type");
        let etag = header("etag");
        let generation = header(GENERATION_HEADER);
        let pending = header(PENDING_HEADER);
        let date = header("date");
        let location = header("location");
        let request_id = header("x-request-id");
        let retry_after = header("retry-after");
        let body = resp.bytes().await.map_err(map_reqwest)?;
        Ok(GatewayResponse {
            status,
            content_type,
            etag,
            generation,
            pending,
            date,
            location,
            request_id,
            retry_after,
            body,
        })
    }

    async fn call_json<T: DeserializeOwned>(
        &self,
        req: GatewayRequest,
    ) -> Result<(T, GatewayResponse), CallError> {
        let resp = self.request(req).await?;
        if !resp.status.is_success() {
            return Err(CallError::Api {
                status: resp.status,
                error: resp.api_error(),
            });
        }
        Ok((resp.json()?, resp))
    }

    /// `GET /status`.
    pub async fn status(&self) -> Result<Value, CallError> {
        Ok(self
            .call_json(GatewayRequest::new(Method::GET, "/status"))
            .await?
            .0)
    }

    /// `GET /desired-state`.
    pub async fn desired_state(&self) -> Result<DesiredStateDoc, CallError> {
        let (state, resp) = self
            .call_json::<Value>(GatewayRequest::new(Method::GET, "/desired-state"))
            .await?;
        Ok(DesiredStateDoc {
            state,
            etag: resp.etag,
            generation: resp.generation.and_then(|g| g.parse().ok()),
        })
    }

    pub async fn capabilities(&self) -> Result<Value, CallError> {
        Ok(self
            .call_json(GatewayRequest::new(Method::GET, "/capabilities"))
            .await?
            .0)
    }

    /// `GET /capabilities` for the module menu: a successful answer is reused
    /// for [`CAPABILITIES_TTL`], and a slow gateway costs at most
    /// [`CAPABILITIES_MENU_TIMEOUT`] (then `None`, i.e. no Gateway modules).
    pub async fn capabilities_for_menu(&self) -> Option<Value> {
        if let Some((at, caps)) = self.caps_cache.lock().await.as_ref() {
            if at.elapsed() < CAPABILITIES_TTL {
                return Some(caps.clone());
            }
        }
        let caps = tokio::time::timeout(CAPABILITIES_MENU_TIMEOUT, self.capabilities())
            .await
            .ok()?
            .ok()?;
        *self.caps_cache.lock().await = Some((std::time::Instant::now(), caps.clone()));
        Some(caps)
    }

    pub async fn remember_status(&self, status: Value) {
        if status.get("server_time").and_then(Value::as_u64).is_some() {
            *self.status_snapshot.lock().await = Some((status, None));
        }
    }

    pub async fn stale_status(&self) -> Option<Value> {
        let mut snapshot = self.status_snapshot.lock().await;
        let (status, since) = snapshot.as_mut()?;
        let since = since.get_or_insert_with(|| chrono::Utc::now().timestamp());
        let mut stale = status.clone();
        stale["stale_since"] = serde_json::json!(since);
        stale["pending_change_id"] = Value::Null;
        Some(stale)
    }
}

fn is_pin_mismatch(mut err: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if err.is::<tls::ServerPinMismatch>() {
            return true;
        }
        if let Some(rustls::Error::InvalidCertificate(rustls::CertificateError::Other(other))) =
            err.downcast_ref::<rustls::Error>()
        {
            let inner: &(dyn std::error::Error + 'static) = &*other.0;
            if inner.is::<tls::ServerPinMismatch>() {
                return true;
            }
        }
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            if let Some(inner) = io_err.get_ref() {
                err = inner;
                continue;
            }
        }
        return false;
    }
}

fn map_reqwest(e: reqwest::Error) -> GatewayError {
    if e.is_timeout() {
        return GatewayError::Timeout;
    }
    // Include the source chain: TLS failures sit below "error sending request".
    let mut msg = e.to_string();
    let mut pin_mismatch = false;
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        if is_pin_mismatch(s) {
            pin_mismatch = true;
        }
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    if pin_mismatch {
        return GatewayError::ServerPinMismatch(msg);
    }
    GatewayError::Unreachable(msg)
}

type CacheKey = (GatewaySettings, Vec<Option<SystemTime>>);

/// One client per settings value (and certificate file mtimes), rebuilt when
/// the settings change or the files are replaced.
#[derive(Default)]
pub struct GatewayClientCache {
    inner: Mutex<Option<(CacheKey, Arc<GatewayClient>)>>,
}

impl GatewayClientCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Client for the current settings.
    pub async fn get(&self, db: &sqlx::SqlitePool) -> Result<Arc<GatewayClient>, GatewayError> {
        let settings = GatewaySettings::load(db)
            .await
            .map_err(|e| GatewayError::Config(format!("reading settings: {e}")))?
            .ok_or(GatewayError::NotConfigured)?;
        let key = (settings.clone(), settings.file_stamps());
        let mut guard = self.inner.lock().await;
        if let Some((k, c)) = guard.as_ref() {
            if *k == key {
                return Ok(c.clone());
            }
        }
        let client = Arc::new(GatewayClient::build(&settings)?);
        *guard = Some((key, client.clone()));
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn https(url: &str) -> GatewaySettings {
        GatewaySettings {
            base_url: url.into(),
            client_cert_path: Some("/etc/panoptikon/gw/client.crt".into()),
            client_key_path: Some("/etc/panoptikon/gw/client.key".into()),
            ca_cert_path: Some("/etc/panoptikon/gw/ca.crt".into()),
            server_pins: None,
        }
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://gw.example.test:8443").is_ok());
        assert!(validate_url("https://192.0.2.1:8443/").is_ok());
        assert!(validate_url("ftp://gw.example.test").is_err());
        assert!(validate_url("https://gw.example.test:8443/api/v1").is_err());
        assert!(validate_url("https://user:pw@gw.example.test").is_err());
        assert!(validate_url("https://gw.example.test/?x=1").is_err());
    }

    #[test]
    fn https_needs_all_three_files() {
        assert!(https("https://gw.example.test:8443").validate().is_ok());
        let mut s = https("https://gw.example.test:8443");
        s.client_key_path = None;
        assert!(s.validate().unwrap_err().contains("client key"));
        let mut s = https("https://gw.example.test:8443");
        s.ca_cert_path = Some("relative/ca.crt".into());
        assert!(s.validate().unwrap_err().contains("absolute"));
    }

    #[test]
    fn missing_files_are_a_config_error() {
        let s = https("https://gw.example.test:8443");
        match GatewayClient::build(&s) {
            Err(GatewayError::Config(m)) => assert!(m.contains("client certificate"), "{m}"),
            other => panic!("expected config error, got {other:?}"),
        }
    }

    #[test]
    fn writes_get_the_long_timeout() {
        assert_eq!(
            GatewayRequest::new(Method::GET, "/status").timeout(),
            READ_TIMEOUT
        );
        assert_eq!(
            GatewayRequest::new(Method::POST, "/confirm").timeout(),
            WRITE_TIMEOUT
        );
    }

    #[tokio::test]
    async fn cache_rebuilds_on_settings_change() {
        let db = crate::db::init(":memory:").await.unwrap();
        let cache = GatewayClientCache::new();
        assert!(matches!(
            cache.get(&db).await,
            Err(GatewayError::NotConfigured)
        ));
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?)")
            .bind(SETTING_URL)
            .bind("http://127.0.0.1:9")
            .execute(&db)
            .await
            .unwrap();
        let a = cache.get(&db).await.unwrap();
        let b = cache.get(&db).await.unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        sqlx::query("UPDATE settings SET value = ? WHERE key = ?")
            .bind("http://127.0.0.1:10")
            .bind(SETTING_URL)
            .execute(&db)
            .await
            .unwrap();
        let c = cache.get(&db).await.unwrap();
        assert_eq!(c.base_url(), "http://127.0.0.1:10");
    }
}

#[cfg(test)]
mod actor_tests {
    #[test]
    fn actor_is_percent_encoded() {
        assert_eq!(super::encode_actor("alice"), "alice");
        assert_eq!(super::encode_actor("Jürgen K"), "J%C3%BCrgen%20K");
    }
}
