//! Certificate visibility by live TLS probing.
//!
//! Caddy's admin API cannot list the leaf certificates its `tls` app manages,
//! so Panoptikon looks at what is actually served: a TLS handshake with
//! `SNI = <hostname>` and the presented leaf parsed. Two vantage points per
//! name:
//!
//! * `caddy` — the Caddy host itself (probe host/port), for every *enabled*
//!   TLS proxy host: what Caddy serves once DNS points at it;
//! * `dns` — the address the name resolves to from Panoptikon today, for
//!   every TLS proxy host (enabled or not): what users get now (NPM before
//!   the cutover, Caddy after).
//!
//! Chain validation against the public roots is *recorded*, not required, so
//! internal-CA and self-signed certificates are still shown. Certificates
//! expiring within the threshold raise a `certificate_expiring` alert (at
//! most one per name per 24 h).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tracing::{error, info, warn};

use crate::api::AppState;

pub const DEFAULT_INTERVAL_SECS: u64 = 21_600;
pub const MIN_INTERVAL_SECS: u64 = 300;
pub const DEFAULT_THRESHOLD_DAYS: i64 = 14;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const CONCURRENCY: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedCert {
    pub issuer: String,
    pub subject: String,
    pub sans: Vec<String>,
    pub not_before: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
    pub serial: String,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub cert: ParsedCert,
    pub chain_valid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    Connect(String),
    Timeout(u64),
    Handshake(String),
    NoCertificate,
    Parse(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::Connect(e) => write!(f, "connect failed: {e}"),
            ProbeError::Timeout(s) => write!(f, "timed out after {s}s"),
            ProbeError::Handshake(e) => write!(f, "handshake failed: {e}"),
            ProbeError::NoCertificate => write!(f, "no certificate presented"),
            ProbeError::Parse(e) => write!(f, "certificate parse failed: {e}"),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse a DER leaf certificate.
pub fn parse_leaf(der: &[u8]) -> Result<ParsedCert, ProbeError> {
    use x509_parser::prelude::*;
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| ProbeError::Parse(e.to_string()))?;
    let ts = |t: i64| {
        DateTime::<Utc>::from_timestamp(t, 0)
            .ok_or_else(|| ProbeError::Parse("validity out of range".into()))
    };
    let mut sans = Vec::new();
    if let Ok(Some(ext)) = cert.subject_alternative_name() {
        for name in &ext.value.general_names {
            if let GeneralName::DNSName(d) = name {
                sans.push(d.to_string());
            }
        }
    }
    Ok(ParsedCert {
        issuer: cert.issuer().to_string(),
        subject: cert.subject().to_string(),
        sans,
        not_before: ts(cert.validity().not_before.timestamp())?,
        not_after: ts(cert.validity().not_after.timestamp())?,
        serial: cert.raw_serial_as_string(),
        fingerprint_sha256: hex(&Sha256::digest(der)),
    })
}

/// Accepts every certificate but records whether the public-root check passed.
#[derive(Debug)]
struct RecordingVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    chain_valid: Mutex<Option<bool>>,
}

impl ServerCertVerifier for RecordingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let ok = self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            .is_ok();
        if let Ok(mut v) = self.chain_valid.lock() {
            *v = Some(ok);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// TLS handshake with `host:port`, `SNI = sni`; no HTTP request is sent.
pub async fn probe_tls(
    host: &str,
    port: u16,
    sni: &str,
    timeout: Duration,
) -> Result<ProbeResult, ProbeError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = Arc::new(rustls::RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ));
    let inner =
        rustls::client::WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
            .build()
            .map_err(|e| ProbeError::Handshake(e.to_string()))?;
    let verifier = Arc::new(RecordingVerifier {
        inner,
        chain_valid: Mutex::new(None),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ProbeError::Handshake(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let name = ServerName::try_from(sni.to_string())
        .map_err(|e| ProbeError::Handshake(format!("invalid SNI {sni}: {e}")))?;
    let secs = timeout.as_secs().max(1);
    let tcp = match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Err(_) => return Err(ProbeError::Timeout(secs)),
        Ok(Err(e)) => return Err(ProbeError::Connect(e.to_string())),
        Ok(Ok(s)) => s,
    };
    let connector = TlsConnector::from(Arc::new(config));
    let stream = match tokio::time::timeout(timeout, connector.connect(name, tcp)).await {
        Err(_) => return Err(ProbeError::Timeout(secs)),
        Ok(Err(e)) => return Err(ProbeError::Handshake(e.to_string())),
        Ok(Ok(s)) => s,
    };
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or(ProbeError::NoCertificate)?
        .to_vec();
    drop(stream);
    let cert = parse_leaf(&leaf)?;
    let chain_valid = verifier
        .chain_valid
        .lock()
        .ok()
        .and_then(|v| *v)
        .unwrap_or(false);
    Ok(ProbeResult { cert, chain_valid })
}

/// `error` > `expired` > `expiring` > `ok`.
pub fn cert_status(
    days_remaining: Option<i64>,
    error: Option<&str>,
    threshold: i64,
) -> &'static str {
    if error.is_some() {
        return "error";
    }
    match days_remaining {
        None => "error",
        Some(d) if d < 0 => "expired",
        Some(d) if d < threshold => "expiring",
        Some(_) => "ok",
    }
}

/// `None` → default, `"0"` → disabled, garbage → default, below the minimum
/// → the minimum.
pub fn effective_interval(raw: Option<&str>) -> Option<Duration> {
    match raw.map(str::trim).map(str::parse::<u64>) {
        Some(Ok(0)) => None,
        Some(Ok(n)) => Some(Duration::from_secs(n.max(MIN_INTERVAL_SECS))),
        _ => Some(Duration::from_secs(DEFAULT_INTERVAL_SECS)),
    }
}

pub fn effective_threshold(raw: Option<&str>) -> i64 {
    raw.and_then(|r| r.trim().parse::<i64>().ok())
        .filter(|t| *t >= 0)
        .unwrap_or(DEFAULT_THRESHOLD_DAYS)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProbeSummary {
    pub probed: usize,
    pub ok: usize,
    pub failed: usize,
    pub alerts_created: usize,
}

#[derive(Debug, Default)]
pub struct ProbeState {
    pub running: AtomicBool,
    pub last_summary: Mutex<Option<ProbeSummary>>,
}

/// One handshake to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTarget {
    pub domain: String,
    pub via: &'static str,
    pub host: String,
    pub port: u16,
    pub proxy_host_id: String,
}

pub async fn setting(state: &AppState, key: &str) -> Option<String> {
    crate::api::caddy_admin::get_setting(state, key).await
}

/// Probe host/port for the `caddy` vantage point.
pub async fn probe_endpoint(state: &AppState) -> (String, u16) {
    let port = setting(state, "caddy_cert_probe_port")
        .await
        .and_then(|p| p.parse().ok())
        .filter(|p: &u16| *p > 0)
        .unwrap_or(443);
    if let Some(h) = setting(state, "caddy_cert_probe_host").await {
        return (h, port);
    }
    let s = crate::api::caddy_admin::CaddySettings::load(state).await;
    if !s.lan_ip.is_empty() {
        return (s.lan_ip, port);
    }
    let host = reqwest::Url::parse(&s.admin_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "localhost".into());
    (host, port)
}

async fn load_targets(state: &AppState) -> Result<Vec<ProbeTarget>, String> {
    let hosts = crate::api::caddy::load_hosts(state, false)
        .await
        .map_err(|e| e.to_string())?;
    let (caddy_host, caddy_port) = probe_endpoint(state).await;
    let mut out = Vec::new();
    for h in hosts.iter().filter(|h| h.tls_enabled) {
        for name in std::iter::once(&h.domain).chain(h.aliases.iter()) {
            if name.starts_with("*.") {
                continue;
            }
            if h.enabled {
                out.push(ProbeTarget {
                    domain: name.clone(),
                    via: "caddy",
                    host: caddy_host.clone(),
                    port: caddy_port,
                    proxy_host_id: h.id.clone(),
                });
            }
            out.push(ProbeTarget {
                domain: name.clone(),
                via: "dns",
                host: name.clone(),
                port: 443,
                proxy_host_id: h.id.clone(),
            });
        }
    }
    Ok(out)
}

async fn upsert(state: &AppState, t: &ProbeTarget, r: &Result<ProbeResult, ProbeError>, now: &str) {
    let endpoint = format!("{}:{}", t.host, t.port);
    let q = match r {
        Ok(p) => sqlx::query(
            "INSERT INTO caddy_certificates (domain, via, endpoint, proxy_host_id, issuer, subject, sans, \
             not_before, not_after, serial, fingerprint_sha256, chain_valid, error, probed_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?) \
             ON CONFLICT(domain, via) DO UPDATE SET endpoint = excluded.endpoint, \
             proxy_host_id = excluded.proxy_host_id, issuer = excluded.issuer, subject = excluded.subject, \
             sans = excluded.sans, not_before = excluded.not_before, not_after = excluded.not_after, \
             serial = excluded.serial, fingerprint_sha256 = excluded.fingerprint_sha256, \
             chain_valid = excluded.chain_valid, error = NULL, probed_at = excluded.probed_at",
        )
        .bind(&t.domain)
        .bind(t.via)
        .bind(&endpoint)
        .bind(&t.proxy_host_id)
        .bind(&p.cert.issuer)
        .bind(&p.cert.subject)
        .bind(serde_json::to_string(&p.cert.sans).unwrap_or_default())
        .bind(p.cert.not_before.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .bind(p.cert.not_after.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .bind(&p.cert.serial)
        .bind(&p.cert.fingerprint_sha256)
        .bind(p.chain_valid as i64)
        .bind(now),
        Err(e) => sqlx::query(
            "INSERT INTO caddy_certificates (domain, via, endpoint, proxy_host_id, error, probed_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(domain, via) DO UPDATE SET endpoint = excluded.endpoint, \
             proxy_host_id = excluded.proxy_host_id, issuer = NULL, subject = NULL, sans = NULL, \
             not_before = NULL, not_after = NULL, serial = NULL, fingerprint_sha256 = NULL, \
             chain_valid = NULL, error = excluded.error, probed_at = excluded.probed_at",
        )
        .bind(&t.domain)
        .bind(t.via)
        .bind(&endpoint)
        .bind(&t.proxy_host_id)
        .bind(e.to_string())
        .bind(now),
    };
    if let Err(e) = q.execute(&state.db).await {
        error!("Failed to store certificate probe for {}: {e}", t.domain);
    }
}

/// One full probe cycle. Returns early (empty summary) if one is running.
pub async fn run_probe_cycle(state: &AppState) -> ProbeSummary {
    if state.caddy_probe.running.swap(true, Ordering::SeqCst) {
        return ProbeSummary::default();
    }
    let summary = cycle(state).await;
    if let Ok(mut s) = state.caddy_probe.last_summary.lock() {
        *s = Some(summary.clone());
    }
    state.caddy_probe.running.store(false, Ordering::SeqCst);
    summary
}

async fn cycle(state: &AppState) -> ProbeSummary {
    let targets = match load_targets(state).await {
        Ok(t) => t,
        Err(e) => {
            error!("Certificate probe: cannot load targets: {e}");
            return ProbeSummary::default();
        }
    };
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let sem = Arc::new(tokio::sync::Semaphore::new(CONCURRENCY));
    let mut set = tokio::task::JoinSet::new();
    for t in targets.clone() {
        let sem = sem.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let r = probe_tls(&t.host, t.port, &t.domain, PROBE_TIMEOUT).await;
            (t, r)
        });
    }
    let mut summary = ProbeSummary::default();
    while let Some(joined) = set.join_next().await {
        let Ok((t, r)) = joined else { continue };
        summary.probed += 1;
        match &r {
            Ok(_) => summary.ok += 1,
            Err(e) => {
                summary.failed += 1;
                warn!("Certificate probe {} via {}: {e}", t.domain, t.via);
            }
        }
        upsert(state, &t, &r, &now).await;
    }
    // Rows for names that are no longer targets.
    let keep: BTreeSet<(String, &str)> =
        targets.iter().map(|t| (t.domain.clone(), t.via)).collect();
    let existing: Vec<(String, String)> =
        sqlx::query_as("SELECT domain, via FROM caddy_certificates")
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
    for (d, v) in existing {
        if !keep.iter().any(|(kd, kv)| *kd == d && *kv == v) {
            let _ = sqlx::query("DELETE FROM caddy_certificates WHERE domain = ? AND via = ?")
                .bind(&d)
                .bind(&v)
                .execute(&state.db)
                .await;
        }
    }
    let _ = crate::api::caddy_admin::set_setting(state, "caddy_cert_last_probe_at", &now).await;
    summary.alerts_created = evaluate_expiry_alerts(state).await;
    info!(
        probed = summary.probed,
        ok = summary.ok,
        failed = summary.failed,
        alerts_created = summary.alerts_created,
        "Certificate probe cycle finished"
    );
    summary
}

/// Raise `certificate_expiring` for names below the threshold (one per name
/// per 24 h). Returns the number of alerts created.
pub async fn evaluate_expiry_alerts(state: &AppState) -> usize {
    let threshold = effective_threshold(
        setting(state, "caddy_cert_expiry_threshold_days")
            .await
            .as_deref(),
    );
    if threshold == 0 {
        return 0;
    }
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT domain, via, not_after, COALESCE(issuer, '') FROM caddy_certificates \
         WHERE error IS NULL AND not_after IS NOT NULL",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let now = Utc::now();
    let mut created = 0;
    let mut done: BTreeSet<String> = BTreeSet::new();
    for (domain, via, not_after, issuer) in rows {
        let Ok(na) = DateTime::parse_from_rfc3339(&not_after) else {
            continue;
        };
        let days = (na.with_timezone(&Utc) - now).num_days();
        if days >= threshold || done.contains(&domain) {
            continue;
        }
        let recent: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM alerts WHERE type = 'certificate_expiring' \
             AND json_extract(details, '$.domain') = ? AND created_at > datetime('now', '-1 day')",
        )
        .bind(&domain)
        .fetch_optional(&state.db)
        .await
        .unwrap_or(None);
        done.insert(domain.clone());
        if recent.is_some() {
            continue;
        }
        let (message, severity) = if days < 0 {
            (
                format!(
                    "Certificate for {domain} expired {} days ago ({not_after})",
                    -days
                ),
                "CRITICAL",
            )
        } else {
            (
                format!("Certificate for {domain} expires in {days} days ({not_after})"),
                "WARNING",
            )
        };
        let details = serde_json::json!({
            "domain": domain,
            "not_after": not_after,
            "days_remaining": days,
            "issuer": issuer,
            "via": via,
        });
        let id = uuid::Uuid::new_v4().to_string();
        let inserted = sqlx::query(
            "INSERT INTO alerts (id, type, message, details, severity, created_at) \
             VALUES (?, 'certificate_expiring', ?, ?, ?, datetime('now'))",
        )
        .bind(&id)
        .bind(&message)
        .bind(details.to_string())
        .bind(severity)
        .execute(&state.db)
        .await;
        if let Err(e) = inserted {
            error!("Failed to insert certificate alert for {domain}: {e}");
            continue;
        }
        created += 1;
        state
            .ws_hub
            .broadcast("certificate_expiring", details.clone());
        crate::webhook::dispatch_webhook(&state.db, "certificate_expiring", details.clone());
        crate::email::dispatch_email(&state.db, "certificate_expiring", details);
    }
    created
}

/// Background task: first cycle 30 s after boot, then every interval
/// (re-read each time; `0` disables until changed).
pub fn start_cert_probe_task(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            let interval = effective_interval(
                setting(&state, "caddy_cert_probe_interval_secs")
                    .await
                    .as_deref(),
            );
            match interval {
                None => tokio::time::sleep(Duration::from_secs(MIN_INTERVAL_SECS)).await,
                Some(every) => {
                    run_probe_cycle(&state).await;
                    tokio::time::sleep(every).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_rules() {
        assert_eq!(cert_status(Some(30), None, 14), "ok");
        assert_eq!(cert_status(Some(13), None, 14), "expiring");
        assert_eq!(cert_status(Some(-1), None, 14), "expired");
        assert_eq!(cert_status(Some(30), Some("x"), 14), "error");
        assert_eq!(cert_status(None, None, 14), "error");
        assert_eq!(cert_status(Some(1), None, 0), "ok");
    }

    #[test]
    fn interval_and_threshold() {
        assert_eq!(effective_interval(None), Some(Duration::from_secs(21_600)));
        assert_eq!(effective_interval(Some("0")), None);
        assert_eq!(
            effective_interval(Some("300")),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            effective_interval(Some("10")),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            effective_interval(Some("x")),
            Some(Duration::from_secs(21_600))
        );
        assert_eq!(effective_threshold(None), 14);
        assert_eq!(effective_threshold(Some("0")), 0);
        assert_eq!(effective_threshold(Some("-3")), 14);
    }

    #[test]
    fn error_strings() {
        assert_eq!(
            ProbeError::Connect("x".into()).to_string(),
            "connect failed: x"
        );
        assert_eq!(ProbeError::Timeout(10).to_string(), "timed out after 10s");
        assert_eq!(
            ProbeError::NoCertificate.to_string(),
            "no certificate presented"
        );
    }

    #[test]
    fn parse_leaf_rejects_garbage() {
        assert!(matches!(parse_leaf(b"nope"), Err(ProbeError::Parse(_))));
    }

    #[tokio::test]
    async fn second_cycle_is_skipped_while_running() {
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = crate::api::AppState::new(pool, crate::config::AppConfig::default());
        state.caddy_probe.running.store(true, Ordering::SeqCst);
        let s = run_probe_cycle(&state).await;
        assert_eq!(s.probed, 0);
        assert!(state.caddy_probe.running.load(Ordering::SeqCst));
    }

    /// A refused connection is reported, not panicked on. The handshake and
    /// parsing paths are covered against a real Caddy in caddy_integration.
    #[tokio::test]
    async fn probe_reports_connect_errors() {
        let r = probe_tls("127.0.0.1", 1, "x.example.com", Duration::from_secs(2)).await;
        assert!(matches!(r, Err(ProbeError::Connect(_))));
    }
}
