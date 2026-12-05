//! Reverse-proxy operations around the host table: live upstream health,
//! where each name is served today (NPM / Caddy), per-host checks through
//! Caddy and the verification lane, test-before-save, bulk actions, upstream
//! candidates from the device inventory and the per-host route diff.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;
use tracing::info;

use super::caddy::{load_access_lists, load_hosts, to_generator_row, CaddyProxyHost};
use super::caddy_admin::{json_diff, routes_by_host, CaddySettings};
use super::{AppError, AppState};
use crate::caddy::config::lane_alias;
use crate::caddy::routes::host_route;

const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

// ─── Shared state ───────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Default)]
pub struct Health {
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ServedBy {
    /// `caddy` | `npm` | `other` | `unresolved`
    pub state: String,
    pub ips: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct HttpProbe {
    pub ok: bool,
    pub url: String,
    pub status: Option<u16>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CertSummary {
    pub issuer: Option<String>,
    pub days_remaining: Option<i64>,
    pub chain_valid: Option<bool>,
    pub covers_name: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct HostCheck {
    pub host_id: String,
    pub domain: String,
    pub checked_at: String,
    pub upstream: Health,
    pub upstream_http: Option<HttpProbe>,
    /// The canonical name requested from the Caddy host (as after a DNS move).
    pub via_caddy: Option<HttpProbe>,
    pub via_caddy_cert: Option<CertSummary>,
    /// The verification-lane name through normal DNS.
    pub lane: Option<HttpProbe>,
    pub served_by: ServedBy,
    /// Caddy answers the canonical name with a working TLS + upstream path.
    pub caddy_ready: bool,
}

#[derive(Debug, Default)]
pub struct OpsState {
    pub health: RwLock<HashMap<String, Health>>,
    pub served_by: RwLock<HashMap<String, ServedBy>>,
    pub checks: RwLock<HashMap<String, HostCheck>>,
}

pub type SharedOps = Arc<OpsState>;

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ─── Probes ─────────────────────────────────────────────────

pub async fn tcp_check(host: &str, port: u16) -> Health {
    let start = Instant::now();
    let r = tokio::time::timeout(CHECK_TIMEOUT, tokio::net::TcpStream::connect((host, port))).await;
    let (reachable, error) = match r {
        Ok(Ok(_)) => (true, None),
        Ok(Err(e)) => (false, Some(e.to_string())),
        Err(_) => (
            false,
            Some(format!("timed out after {}s", CHECK_TIMEOUT.as_secs())),
        ),
    };
    Health {
        reachable,
        latency_ms: reachable.then(|| start.elapsed().as_millis() as u64),
        error,
        checked_at: now(),
    }
}

/// GET without following redirects; `resolve` pins the URL host to an IP.
async fn http_probe(
    url: &str,
    resolve: Option<(&str, std::net::SocketAddr)>,
    insecure: bool,
) -> HttpProbe {
    let mut b = reqwest::Client::builder()
        .timeout(CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(insecure);
    if let Some((host, addr)) = resolve {
        b = b.resolve(host, addr);
    }
    let client = match b.build() {
        Ok(c) => c,
        Err(e) => {
            return HttpProbe {
                url: url.into(),
                error: Some(e.to_string()),
                ..Default::default()
            }
        }
    };
    let start = Instant::now();
    match client.get(url).send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            HttpProbe {
                // Any HTTP answer below 500 means the path works end to end
                // (auth pages and redirects included).
                ok: status < 500,
                url: url.into(),
                status: Some(status),
                latency_ms: Some(start.elapsed().as_millis() as u64),
                error: None,
            }
        }
        Err(e) => HttpProbe {
            url: url.into(),
            error: Some(format!("{e:#}")),
            ..Default::default()
        },
    }
}

async fn npm_ip(state: &AppState) -> Option<IpAddr> {
    let url = super::caddy_admin::get_setting(state, "npm_url").await?;
    let host = reqwest::Url::parse(&url).ok()?.host_str()?.to_string();
    resolve_ips(&host).await.into_iter().next()
}

pub async fn resolve_ips(name: &str) -> Vec<IpAddr> {
    if let Ok(ip) = name.parse::<IpAddr>() {
        return vec![ip];
    }
    match tokio::time::timeout(CHECK_TIMEOUT, tokio::net::lookup_host((name, 443))).await {
        Ok(Ok(addrs)) => {
            let mut v: Vec<IpAddr> = addrs.map(|a| a.ip()).collect();
            v.sort();
            v.dedup();
            v
        }
        _ => vec![],
    }
}

fn classify(ips: &[IpAddr], caddy: Option<IpAddr>, npm: Option<IpAddr>) -> ServedBy {
    let state = if ips.is_empty() {
        "unresolved"
    } else if caddy.is_some_and(|c| ips.contains(&c)) {
        "caddy"
    } else if npm.is_some_and(|n| ips.contains(&n)) {
        "npm"
    } else {
        "other"
    };
    ServedBy {
        state: state.into(),
        ips: ips.iter().map(|i| i.to_string()).collect(),
    }
}

/// Refresh upstream health and served-by for every host.
pub async fn refresh_all(state: &AppState) {
    let Ok(hosts) = load_hosts(state, false).await else {
        return;
    };
    let s = CaddySettings::load(state).await;
    let caddy_ip = s.lan_ip.parse::<IpAddr>().ok();
    let npm = npm_ip(state).await;
    let sem = Arc::new(tokio::sync::Semaphore::new(16));
    let mut set = tokio::task::JoinSet::new();
    for h in hosts {
        let sem = sem.clone();
        set.spawn(async move {
            let _p = sem.acquire_owned().await;
            let health = if h.kind == "redirect" {
                None
            } else {
                Some(tcp_check(&h.forward_host, h.forward_port).await)
            };
            let served = classify(&resolve_ips(&h.domain).await, caddy_ip, npm);
            (h.id, health, served)
        });
    }
    let mut health = HashMap::new();
    let mut served = HashMap::new();
    while let Some(Ok((id, h, s))) = set.join_next().await {
        if let Some(h) = h {
            health.insert(id.clone(), h);
        }
        served.insert(id, s);
    }
    *state.caddy_ops.health.write().await = health;
    *state.caddy_ops.served_by.write().await = served;
}

/// Background refresh (`caddy_health_interval_secs`, default 300, 0 = off).
pub fn start_health_task(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            let secs = super::caddy_admin::get_setting(&state, "caddy_health_interval_secs")
                .await
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(300);
            if secs == 0 {
                tokio::time::sleep(Duration::from_secs(300)).await;
                continue;
            }
            refresh_all(&state).await;
            tokio::time::sleep(Duration::from_secs(secs.max(60))).await;
        }
    });
}

async fn cert_summary(caddy_ip: &str, port: u16, name: &str) -> CertSummary {
    match crate::caddy_probe::probe_tls(caddy_ip, port, name, CHECK_TIMEOUT).await {
        Ok(p) => {
            let covers = p.cert.sans.iter().any(|san| name_matches(san, name));
            CertSummary {
                issuer: Some(p.cert.issuer.clone()),
                days_remaining: Some((p.cert.not_after - chrono::Utc::now()).num_days()),
                chain_valid: Some(p.chain_valid),
                covers_name: covers,
                error: None,
            }
        }
        Err(e) => CertSummary {
            error: Some(e.to_string()),
            ..Default::default()
        },
    }
}

/// Certificate name matching (one-label wildcard).
pub fn name_matches(san: &str, name: &str) -> bool {
    let san = san.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    if let Some(rest) = san.strip_prefix("*.") {
        name.split_once('.')
            .is_some_and(|(_, parent)| parent == rest)
    } else {
        san == name
    }
}

/// Full check of one host: upstream, canonical name through Caddy (pinned to
/// the Caddy IP, as after a DNS move), lane name through DNS, served-by.
pub async fn check_host(state: &AppState, h: &CaddyProxyHost) -> HostCheck {
    let s = CaddySettings::load(state).await;
    let caddy_ip = s.lan_ip.parse::<IpAddr>().ok();
    let npm = npm_ip(state).await;
    let upstream = if h.kind == "redirect" {
        Health {
            reachable: true,
            checked_at: now(),
            ..Default::default()
        }
    } else {
        tcp_check(&h.forward_host, h.forward_port).await
    };
    let upstream_http = (h.kind != "redirect").then(|| {
        let host = if h.forward_host.contains(':') {
            format!("[{}]", h.forward_host)
        } else {
            h.forward_host.clone()
        };
        format!("{}://{}:{}/", h.forward_scheme, host, h.forward_port)
    });
    let upstream_http = match upstream_http {
        Some(url) => Some(http_probe(&url, None, true).await),
        None => None,
    };
    let scheme = if h.tls_enabled { "https" } else { "http" };
    let port = if h.tls_enabled { 443 } else { 80 };
    let (via_caddy, via_caddy_cert) = match caddy_ip {
        Some(ip) if h.enabled => {
            let addr = std::net::SocketAddr::new(ip, port);
            let probe = http_probe(
                &format!("{scheme}://{}/", h.domain),
                Some((&h.domain, addr)),
                false,
            )
            .await;
            let cert = if h.tls_enabled {
                Some(cert_summary(&ip.to_string(), 443, &h.domain).await)
            } else {
                None
            };
            (Some(probe), cert)
        }
        _ => (None, None),
    };
    let lane = match lane_alias(&h.domain, &s.lane_zone) {
        Some(l) if h.enabled => Some(http_probe(&format!("https://{l}/"), None, false).await),
        _ => None,
    };
    let served_by = classify(&resolve_ips(&h.domain).await, caddy_ip, npm);
    let caddy_ready = via_caddy.as_ref().is_some_and(|p| p.ok)
        && via_caddy_cert
            .as_ref()
            .is_none_or(|c| c.error.is_none() && c.covers_name);
    let result = HostCheck {
        host_id: h.id.clone(),
        domain: h.domain.clone(),
        checked_at: now(),
        upstream: upstream.clone(),
        upstream_http,
        via_caddy,
        via_caddy_cert,
        lane,
        served_by: served_by.clone(),
        caddy_ready,
    };
    if !h.id.is_empty() {
        state
            .caddy_ops
            .health
            .write()
            .await
            .insert(h.id.clone(), upstream);
        state
            .caddy_ops
            .served_by
            .write()
            .await
            .insert(h.id.clone(), served_by);
        state
            .caddy_ops
            .checks
            .write()
            .await
            .insert(h.id.clone(), result.clone());
    }
    result
}

type CertQueryRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);
type CandidateRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    Option<String>,
);

// ─── Handlers ───────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct OverviewHost {
    pub id: String,
    pub health: Option<Health>,
    pub served_by: Option<ServedBy>,
    pub lane_name: Option<String>,
    pub last_check: Option<HostCheck>,
    pub cert: Option<CertRow>,
}

#[derive(Debug, Serialize, Clone)]
pub struct CertRow {
    pub via: String,
    pub status: &'static str,
    pub issuer: Option<String>,
    pub days_remaining: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub caddy_ip: String,
    pub npm_ip: Option<String>,
    pub lane_zone: String,
    pub hosts: Vec<OverviewHost>,
}

/// GET /api/v1/caddy/overview — live columns for the host list.
pub async fn overview(State(state): State<AppState>) -> Result<Json<Overview>, AppError> {
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let s = CaddySettings::load(&state).await;
    let threshold = crate::caddy_probe::effective_threshold(
        super::caddy_admin::get_setting(&state, "caddy_cert_expiry_threshold_days")
            .await
            .as_deref(),
    );
    let certs: Vec<CertQueryRow> =
        sqlx::query_as("SELECT domain, via, issuer, not_after, error FROM caddy_certificates")
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
    let mut cert_by_domain: HashMap<String, CertRow> = HashMap::new();
    for (domain, via, issuer, not_after, error) in certs {
        let days = not_after
            .as_deref()
            .and_then(|n| chrono::DateTime::parse_from_rfc3339(n).ok())
            .map(|n| (n.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days());
        let row = CertRow {
            status: crate::caddy_probe::cert_status(days, error.as_deref(), threshold),
            via: via.clone(),
            issuer,
            days_remaining: days,
            error,
        };
        // Prefer what users get today (dns), then Caddy's own view.
        let replace = match cert_by_domain.get(&domain) {
            None => true,
            Some(existing) => existing.via != "dns" && via == "dns",
        };
        if replace {
            cert_by_domain.insert(domain, row);
        }
    }
    let health = state.caddy_ops.health.read().await;
    let served = state.caddy_ops.served_by.read().await;
    let checks = state.caddy_ops.checks.read().await;
    let out = hosts
        .iter()
        .map(|h| OverviewHost {
            id: h.id.clone(),
            health: health.get(&h.id).cloned(),
            served_by: served.get(&h.id).cloned(),
            lane_name: lane_alias(&h.domain, &s.lane_zone),
            last_check: checks.get(&h.id).cloned(),
            cert: cert_by_domain.get(&h.domain).cloned(),
        })
        .collect();
    Ok(Json(Overview {
        caddy_ip: s.lan_ip.clone(),
        npm_ip: npm_ip(&state).await.map(|i| i.to_string()),
        lane_zone: s.lane_zone.clone(),
        hosts: out,
    }))
}

/// POST /api/v1/caddy/proxy-hosts/{id}/check
pub async fn check(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<HostCheck>, AppError> {
    let h = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .into_iter()
        .find(|h| h.id == id)
        .ok_or(AppError::NotFound)?;
    Ok(Json(check_host(&state, &h).await))
}

/// POST /api/v1/caddy/health/refresh — refresh every host now.
pub async fn refresh(State(state): State<AppState>) -> Json<Value> {
    refresh_all(&state).await;
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Debug, Serialize)]
pub struct RouteView {
    pub generated: Value,
    pub live: Option<Value>,
    pub live_error: Option<String>,
    pub diff: String,
}

async fn route_view(state: &AppState, row: crate::caddy::ProxyHostRow) -> RouteView {
    let s = CaddySettings::load(state).await;
    let mut names = vec![row.domain.to_ascii_lowercase()];
    names.extend(row.aliases.iter().map(|a| a.to_ascii_lowercase()));
    if let Some(l) = lane_alias(&row.domain, &s.lane_zone) {
        names.push(l);
    }
    let generated = host_route(names, &row);
    let (live, live_error) = match super::caddy_admin::fetch_live_config(state, &s, None, 5).await {
        Ok(cfg) => (
            routes_by_host(&crate::caddy::redact_secrets(&cfg))
                .get(&row.domain.to_ascii_lowercase())
                .cloned(),
            None,
        ),
        Err(e) => (None, Some(e)),
    };
    let diff = json_diff(
        live.as_ref().unwrap_or(&Value::Null),
        &generated,
        "live",
        "generated",
    );
    RouteView {
        generated,
        live,
        live_error,
        diff,
    }
}

/// GET /api/v1/caddy/proxy-hosts/{id}/route — this host's generated route vs
/// the one Caddy runs.
pub async fn route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RouteView>, AppError> {
    let h = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .into_iter()
        .find(|h| h.id == id)
        .ok_or(AppError::NotFound)?;
    let acls = load_access_lists(&state)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(route_view(&state, to_generator_row(&h, &acls)).await))
}

#[derive(Debug, Deserialize)]
pub struct TestRequest {
    /// The host being edited (None for a new host).
    #[serde(default)]
    pub id: Option<String>,
    pub host: super::caddy::CaddyProxyHostRequest,
}

#[derive(Debug, Serialize)]
pub struct TestResponse {
    pub valid: bool,
    pub error: Option<String>,
    pub upstream: Option<Health>,
    pub upstream_http: Option<HttpProbe>,
    /// TLS on the Caddy host for the canonical name and the lane name.
    pub caddy_cert: Option<CertSummary>,
    pub lane_cert: Option<CertSummary>,
    pub lane_name: Option<String>,
    pub route: Option<RouteView>,
}

/// POST /api/v1/caddy/test — test a definition before saving it: validation
/// (incl. whole-config generation), upstream reachability, the TLS side of
/// the path on Caddy (canonical + lane name) and the route diff.
pub async fn test(
    State(state): State<AppState>,
    Json(req): Json<TestRequest>,
) -> Json<TestResponse> {
    let mut resp = TestResponse {
        valid: false,
        error: None,
        upstream: None,
        upstream_http: None,
        caddy_cert: None,
        lane_cert: None,
        lane_name: None,
        route: None,
    };
    let row = match super::caddy::validate_request(&state, &req.host, req.id.as_deref()).await {
        Ok(row) => row,
        Err(e) => {
            resp.error = Some(error_text(e));
            return Json(resp);
        }
    };
    if let Err(e) =
        super::caddy_admin::check_host_generates(&state, req.id.as_deref(), Some(row.clone())).await
    {
        resp.error = Some(error_text(e));
        return Json(resp);
    }
    resp.valid = true;
    if !row.is_redirect() {
        resp.upstream = Some(tcp_check(&row.forward_host, row.forward_port).await);
        let host = if row.forward_host.contains(':') {
            format!("[{}]", row.forward_host)
        } else {
            row.forward_host.clone()
        };
        resp.upstream_http = Some(
            http_probe(
                &format!("{}://{}:{}/", row.forward_scheme, host, row.forward_port),
                None,
                true,
            )
            .await,
        );
    }
    let s = CaddySettings::load(&state).await;
    if row.tls_enabled && !s.lan_ip.is_empty() {
        resp.caddy_cert = Some(cert_summary(&s.lan_ip, 443, &row.domain).await);
    }
    if let Some(l) = lane_alias(&row.domain, &s.lane_zone) {
        if !s.lan_ip.is_empty() {
            resp.lane_cert = Some(cert_summary(&s.lan_ip, 443, &l).await);
        }
        resp.lane_name = Some(l);
    }
    resp.route = Some(route_view(&state, row).await);
    Json(resp)
}

fn error_text(e: AppError) -> String {
    match e {
        AppError::Validation(m) | AppError::Conflict(m) | AppError::Internal(m) => m,
        _ => "invalid host".into(),
    }
}

#[derive(Debug, Deserialize)]
pub struct BulkRequest {
    pub ids: Vec<String>,
    /// `enable` | `disable` | `delete`
    pub action: String,
}

#[derive(Debug, Serialize)]
pub struct BulkResult {
    pub id: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// POST /api/v1/caddy/proxy-hosts/bulk — one push for the whole batch.
pub async fn bulk(
    State(state): State<AppState>,
    Json(req): Json<BulkRequest>,
) -> Result<Json<Vec<BulkResult>>, AppError> {
    if !matches!(req.action.as_str(), "enable" | "disable" | "delete") {
        return Err(AppError::Validation(
            "action must be enable, disable or delete".into(),
        ));
    }
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let acls = load_access_lists(&state)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut results = Vec::new();
    let mut changed_served = false;
    for id in &req.ids {
        let Some(h) = hosts.iter().find(|h| &h.id == id) else {
            results.push(BulkResult {
                id: id.clone(),
                ok: false,
                error: Some("not found".into()),
            });
            continue;
        };
        let outcome: Result<(), AppError> = async {
            match req.action.as_str() {
                "enable" if !h.enabled => {
                    super::caddy::guard_enable(&state, &h.source).await?;
                    super::caddy_admin::check_host_generates(
                        &state,
                        Some(&h.id),
                        Some(to_generator_row(h, &acls)),
                    )
                    .await?;
                    sqlx::query("UPDATE caddy_proxy_hosts SET enabled = 1, updated_at = datetime('now') WHERE id = ?")
                        .bind(&h.id)
                        .execute(&state.db)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))?;
                    changed_served = true;
                    super::caddy_history::record(&state, &h.id, "enable (bulk)", Some(h)).await;
                }
                "disable" if h.enabled => {
                    sqlx::query("UPDATE caddy_proxy_hosts SET enabled = 0, updated_at = datetime('now') WHERE id = ?")
                        .bind(&h.id)
                        .execute(&state.db)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))?;
                    changed_served = true;
                    super::caddy_history::record(&state, &h.id, "disable (bulk)", Some(h)).await;
                }
                "delete" => {
                    sqlx::query("DELETE FROM caddy_proxy_hosts WHERE id = ?")
                        .bind(&h.id)
                        .execute(&state.db)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))?;
                    changed_served |= h.enabled;
                    super::caddy_history::record(&state, &h.id, "delete (bulk)", Some(h)).await;
                }
                _ => {}
            }
            Ok(())
        }
        .await;
        results.push(match outcome {
            Ok(()) => BulkResult {
                id: id.clone(),
                ok: true,
                error: None,
            },
            Err(e) => BulkResult {
                id: id.clone(),
                ok: false,
                error: Some(error_text(e)),
            },
        });
    }
    if changed_served {
        let _ =
            super::caddy_admin::sync_to_caddy(&state, super::caddy_admin::SyncOptions::mutation())
                .await;
    }
    info!(action = %req.action, count = req.ids.len(), "Bulk proxy host action");
    Ok(Json(results))
}

#[derive(Debug, Serialize)]
pub struct UpstreamCandidate {
    pub device_id: String,
    pub name: String,
    pub ip: String,
    pub online: bool,
    /// Open ports from the last port scan.
    pub ports: Vec<CandidatePort>,
    /// Ports other proxy hosts already use on this IP.
    pub used_ports: Vec<u16>,
}

#[derive(Debug, Serialize)]
pub struct CandidatePort {
    pub port: u16,
    pub service: String,
}

/// GET /api/v1/caddy/upstream-candidates — devices + their open ports for
/// the upstream picker.
pub async fn upstream_candidates(
    State(state): State<AppState>,
) -> Result<Json<Vec<UpstreamCandidate>>, AppError> {
    let rows: Vec<CandidateRow> =
        sqlx::query_as(
            "SELECT d.id, d.name, d.hostname, d.vendor, i.ip, COALESCE(d.is_online, 0), \
             (SELECT result_json FROM port_scans p WHERE p.device_id = d.id ORDER BY scanned_at DESC LIMIT 1) \
             FROM devices d JOIN device_ips i ON i.device_id = d.id AND i.is_current = 1 \
             ORDER BY i.ip",
        )
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut used: HashMap<String, Vec<u16>> = HashMap::new();
    for h in &hosts {
        used.entry(h.forward_host.clone())
            .or_default()
            .push(h.forward_port);
    }
    let out = rows
        .into_iter()
        .filter(|r| !r.4.contains(':'))
        .map(|(id, name, hostname, vendor, ip, online, scan)| {
            let ports: Vec<CandidatePort> = scan
                .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
                .unwrap_or_default()
                .iter()
                .filter(|p| p["state"] == "open" && p["protocol"] == "tcp")
                .filter_map(|p| {
                    Some(CandidatePort {
                        port: u16::try_from(p["port"].as_u64()?).ok()?,
                        service: p["service"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect();
            let mut used_ports = used.get(&ip).cloned().unwrap_or_default();
            used_ports.sort_unstable();
            used_ports.dedup();
            UpstreamCandidate {
                device_id: id,
                name: name.or(hostname).or(vendor).unwrap_or_else(|| ip.clone()),
                online: online != 0,
                ip,
                ports,
                used_ports,
            }
        })
        .collect();
    Ok(Json(out))
}

#[derive(Debug, Serialize)]
pub struct HostLogs {
    /// Whether Panoptikon is receiving Caddy access logs at all.
    pub listening: bool,
    pub target: Option<String>,
    pub received_total: u64,
    pub names: Vec<String>,
    pub lines: Vec<crate::caddy_logs::AccessLine>,
    pub minutes: Vec<crate::caddy_logs::MinuteStats>,
}

/// GET /api/v1/caddy/proxy-hosts/{id}/logs — recent access-log lines and
/// per-minute status/latency for the host's names (domain, aliases, lane).
pub async fn logs(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<HostLogs>, AppError> {
    let h = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .into_iter()
        .find(|h| h.id == id)
        .ok_or(AppError::NotFound)?;
    let s = CaddySettings::load(&state).await;
    let mut names: Vec<String> = std::iter::once(h.domain.to_ascii_lowercase())
        .chain(h.aliases.iter().map(|a| a.to_ascii_lowercase()))
        .collect();
    names.extend(lane_alias(&h.domain, &s.lane_zone));
    let store = state.caddy_logs.store.read().await;
    let (lines, minutes) = store.view(&names, 100);
    Ok(Json(HostLogs {
        listening: state.caddy_logs.listening.lock().await.is_some(),
        target: super::caddy_admin::get_setting(&state, "caddy_access_log_target").await,
        received_total: store.received,
        names,
        lines,
        minutes,
    }))
}

#[derive(Debug, Deserialize, Default)]
pub struct AccessLogQuery {
    /// Proxy host id (its domain, aliases and lane name).
    pub host: Option<String>,
    /// `2xx` | `3xx` | `4xx` | `5xx`
    pub status: Option<String>,
    /// Substring of the client address.
    pub client: Option<String>,
    /// Unix seconds.
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct AccessLogEntry {
    #[serde(flatten)]
    pub line: crate::caddy_logs::AccessLine,
    /// The proxy host that owns the name (None: no host serves it).
    pub host_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AccessLogHost {
    pub id: String,
    pub domain: String,
}

#[derive(Debug, Serialize)]
pub struct AccessLogs {
    pub listening: bool,
    pub target: Option<String>,
    pub received_total: u64,
    pub lines: Vec<AccessLogEntry>,
    /// Lines per status class under every filter except the status class.
    pub counts: crate::caddy_logs::ClassCounts,
    pub hosts: Vec<AccessLogHost>,
}

/// `"4xx"` → 4.
pub fn parse_status_class(s: &str) -> Option<u16> {
    let s = s.trim().to_ascii_lowercase();
    let d = s.strip_suffix("xx")?;
    match d {
        "2" | "3" | "4" | "5" => d.parse().ok(),
        _ => None,
    }
}

/// Every name a host answers to (domain, aliases, lane name), lowercased.
fn host_names(h: &CaddyProxyHost, lane_zone: &str) -> Vec<String> {
    let mut names: Vec<String> = std::iter::once(h.domain.to_ascii_lowercase())
        .chain(h.aliases.iter().map(|a| a.to_ascii_lowercase()))
        .collect();
    names.extend(lane_alias(&h.domain, lane_zone));
    names
}

/// GET /api/v1/caddy/access-logs — the access log of every host in one
/// stream, newest first, filtered by host, status class, client and time.
pub async fn access_logs(
    State(state): State<AppState>,
    Query(q): Query<AccessLogQuery>,
) -> Result<Json<AccessLogs>, AppError> {
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let s = CaddySettings::load(&state).await;
    let mut owner: HashMap<String, String> = HashMap::new();
    for h in &hosts {
        for n in host_names(h, &s.lane_zone) {
            owner.entry(n).or_insert_with(|| h.id.clone());
        }
    }
    let names = match q.host.as_deref().filter(|h| !h.is_empty()) {
        Some(id) => Some(host_names(
            hosts
                .iter()
                .find(|h| h.id == id)
                .ok_or(AppError::NotFound)?,
            &s.lane_zone,
        )),
        None => None,
    };
    let status_class = match q.status.as_deref().filter(|v| !v.is_empty() && *v != "all") {
        Some(v) => Some(parse_status_class(v).ok_or_else(|| {
            AppError::Validation(format!("status must be 2xx, 3xx, 4xx or 5xx, not {v}"))
        })?),
        None => None,
    };
    let filter = crate::caddy_logs::LineFilter {
        names,
        status_class,
        client: q.client.map(|c| c.trim().to_string()),
        since: q.since,
        until: q.until,
    };
    let store = state.caddy_logs.store.read().await;
    let (lines, counts) = store.query(&filter, q.limit.unwrap_or(500).clamp(1, 2000));
    Ok(Json(AccessLogs {
        listening: state.caddy_logs.listening.lock().await.is_some(),
        target: super::caddy_admin::get_setting(&state, "caddy_access_log_target").await,
        received_total: store.received,
        lines: lines
            .into_iter()
            .map(|line| AccessLogEntry {
                host_id: owner.get(&line.host).cloned(),
                line,
            })
            .collect(),
        counts,
        hosts: hosts
            .iter()
            .map(|h| AccessLogHost {
                id: h.id.clone(),
                domain: h.domain.clone(),
            })
            .collect(),
    }))
}

// ─── Pre-check (live, no network probes) ────────────────────

/// How one name gets its certificate.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TlsPlan {
    pub name: String,
    /// `acme` (DNS-01 for `subject`) | `internal` (Caddy internal CA, private
    /// TLD) | `http` (TLS off) | `uncovered` (zone not in the DNS token scope)
    /// | `invalid` (no subject can be derived).
    pub mode: String,
    pub subject: Option<String>,
    pub zone: Option<String>,
    /// Other TLS hosts that already use `subject` (the certificate is shared).
    pub subject_hosts: usize,
}

/// A name of the candidate that another host already serves.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NameClash {
    pub name: String,
    pub host_id: String,
    pub host_domain: String,
}

#[derive(Debug, Serialize)]
pub struct PrecheckResponse {
    /// Domain first, then aliases, normalised.
    pub names: Vec<String>,
    pub clashes: Vec<NameClash>,
    pub tls: Vec<TlsPlan>,
    pub lane_name: Option<String>,
    /// First validation error that is not a name clash (shown next to the form).
    pub error: Option<String>,
}

fn norm_name(n: &str) -> String {
    n.trim().trim_end_matches('.').to_ascii_lowercase()
}

pub(crate) fn split_zones(zones: &str) -> Vec<String> {
    zones
        .split([',', ' ', '\n'])
        .map(norm_name)
        .filter(|z| !z.is_empty())
        .collect()
}

/// The certificate plan for each name, the way the generator will issue it.
pub fn tls_plan(
    names: &[String],
    tls_enabled: bool,
    zones: &[String],
    others: &[CaddyProxyHost],
) -> Vec<TlsPlan> {
    use crate::caddy::config::{is_private_tld, tls_subjects};
    let mut used: HashMap<String, usize> = HashMap::new();
    for o in others.iter().filter(|o| o.enabled && o.tls_enabled) {
        let mut subs: Vec<String> = std::iter::once(&o.domain)
            .chain(o.aliases.iter())
            .filter(|n| !is_private_tld(n))
            .filter_map(|n| tls_subjects(std::slice::from_ref(n), &[]).ok())
            .flatten()
            .collect();
        subs.sort();
        subs.dedup();
        for s in subs {
            *used.entry(s).or_default() += 1;
        }
    }
    names
        .iter()
        .map(|raw| {
            let name = norm_name(raw);
            let labels: Vec<&str> = name.split('.').collect();
            let zone = (labels.len() >= 2).then(|| labels[labels.len() - 2..].join("."));
            let (mode, subject) = if !tls_enabled {
                ("http", None)
            } else if is_private_tld(&name) {
                ("internal", Some(name.clone()))
            } else {
                match tls_subjects(std::slice::from_ref(&name), zones) {
                    Ok(s) => ("acme", s.into_iter().next()),
                    Err(crate::caddy::config::ConfigError::ZoneNotAllowed(_)) => {
                        ("uncovered", None)
                    }
                    Err(_) => ("invalid", None),
                }
            };
            let subject_hosts = subject
                .as_ref()
                .filter(|_| mode == "acme")
                .and_then(|s| used.get(s).copied())
                .unwrap_or(0);
            TlsPlan {
                name,
                mode: mode.into(),
                subject,
                zone,
                subject_hosts,
            }
        })
        .collect()
}

/// Names of the candidate already served by another host (domain or alias).
pub fn name_clashes(
    names: &[String],
    others: &[CaddyProxyHost],
    except_id: Option<&str>,
) -> Vec<NameClash> {
    let mut out = Vec::new();
    for name in names {
        let n = norm_name(name);
        if let Some(o) = others
            .iter()
            .filter(|o| Some(o.id.as_str()) != except_id)
            .find(|o| {
                std::iter::once(&o.domain)
                    .chain(o.aliases.iter())
                    .any(|t| norm_name(t) == n)
            })
        {
            out.push(NameClash {
                name: n,
                host_id: o.id.clone(),
                host_domain: o.domain.clone(),
            });
        }
    }
    out
}

/// POST /api/v1/caddy/precheck — the cheap live checks of the Add host page:
/// name clashes, the certificate each name gets and the lane name. No
/// network probes (those run in `POST /caddy/test`).
pub async fn precheck(
    State(state): State<AppState>,
    Json(req): Json<TestRequest>,
) -> Result<Json<PrecheckResponse>, AppError> {
    let mut names: Vec<String> = Vec::new();
    for n in std::iter::once(&req.host.domain).chain(req.host.aliases.iter()) {
        let n = norm_name(n);
        if !n.is_empty() && !names.contains(&n) {
            names.push(n);
        }
    }
    let others = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let s = CaddySettings::load(&state).await;
    let zones = split_zones(&s.acme_zones);
    let error = if names.is_empty() {
        None
    } else {
        match super::caddy::validate_request(&state, &req.host, req.id.as_deref()).await {
            Ok(_) | Err(AppError::Conflict(_)) => None,
            Err(e) => Some(error_text(e)),
        }
    };
    Ok(Json(PrecheckResponse {
        clashes: name_clashes(&names, &others, req.id.as_deref()),
        tls: tls_plan(&names, req.host.tls_enabled, &zones, &others),
        lane_name: names.first().and_then(|d| lane_alias(d, &s.lane_zone)),
        names,
        error,
    }))
}

#[cfg(test)]
mod precheck_tests {
    use super::*;

    fn host(id: &str, domain: &str, aliases: &[&str]) -> CaddyProxyHost {
        CaddyProxyHost {
            id: id.into(),
            domain: domain.into(),
            forward_host: "10.0.0.5".into(),
            forward_port: 80,
            forward_scheme: "http".into(),
            enabled: true,
            tls_enabled: true,
            kind: "proxy".into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            path_routes: vec![],
            force_https: true,
            hsts: false,
            hsts_subdomains: false,
            upstream_tls_insecure: false,
            upstream_sni: None,
            upstream_host_header: None,
            upstream_read_timeout_ms: None,
            upstream_write_timeout_ms: None,
            fallback_upstream: None,
            fallback_host_header: None,
            request_headers: Default::default(),
            request_headers_delete: vec![],
            extra_headers: Default::default(),
            response_headers_delete: vec![],
            max_body_bytes: None,
            flush_immediately: false,
            block_exploits: false,
            access_list_id: None,
            redirect_to: None,
            redirect_code: 301,
            redirect_preserve_path: true,
            custom_routes: vec![],
            tags: vec![],
            notes: None,
            source: "manual".into(),
            npm_id: None,
            npm_kind: None,
            npm_advanced_config: None,
            needs_review: false,
            review_reasons: vec![],
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn tls_plan_picks_wildcard_internal_http_and_uncovered() {
        let zones = vec!["example.com".to_string()];
        let others = vec![
            host("1", "git.example.com", &[]),
            host("2", "cv.example.com", &[]),
        ];
        let names: Vec<String> = ["app.example.com", "nas.lan", "app.other.org", "example.com"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let p = tls_plan(&names, true, &zones, &others);
        assert_eq!(p[0].mode, "acme");
        assert_eq!(p[0].subject.as_deref(), Some("*.example.com"));
        assert_eq!(p[0].subject_hosts, 2);
        assert_eq!(p[1].mode, "internal");
        assert_eq!(p[1].subject.as_deref(), Some("nas.lan"));
        assert_eq!(p[2].mode, "uncovered");
        assert_eq!(p[2].zone.as_deref(), Some("other.org"));
        assert_eq!(p[3].mode, "acme");
        assert_eq!(p[3].subject.as_deref(), Some("example.com"));
        assert_eq!(p[3].subject_hosts, 0);

        let off = tls_plan(&names[..1], false, &zones, &others);
        assert_eq!(off[0].mode, "http");
        assert_eq!(off[0].subject, None);
    }

    #[test]
    fn name_clashes_match_domains_and_aliases() {
        let others = vec![host("1", "git.example.com", &["www.git.example.com"])];
        let names = vec![
            "new.example.com".to_string(),
            "WWW.git.example.com.".to_string(),
        ];
        let c = name_clashes(&names, &others, None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "www.git.example.com");
        assert_eq!(c[0].host_domain, "git.example.com");
        assert!(name_clashes(&names, &others, Some("1")).is_empty());
    }

    #[test]
    fn zones_split_on_commas_spaces_and_newlines() {
        assert_eq!(
            split_zones("example.com, Other.org\nthird.net "),
            vec!["example.com", "other.org", "third.net"]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_name_matching() {
        assert!(name_matches("*.example.com", "git.example.com"));
        assert!(!name_matches("*.example.com", "a.b.example.com"));
        assert!(name_matches("pomoi.co", "POMOI.co"));
        assert!(!name_matches("*.example.com", "example.com"));
    }

    #[test]
    fn served_by_classification() {
        let caddy: IpAddr = "10.0.0.32".parse().unwrap();
        let npm: IpAddr = "10.0.0.20".parse().unwrap();
        assert_eq!(classify(&[caddy], Some(caddy), Some(npm)).state, "caddy");
        assert_eq!(classify(&[npm], Some(caddy), Some(npm)).state, "npm");
        assert_eq!(
            classify(&["1.1.1.1".parse().unwrap()], Some(caddy), Some(npm)).state,
            "other"
        );
        assert_eq!(classify(&[], Some(caddy), Some(npm)).state, "unresolved");
    }

    #[tokio::test]
    async fn tcp_check_reports_refused() {
        let h = tcp_check("127.0.0.1", 1).await;
        assert!(!h.reachable);
        assert!(h.error.is_some());
    }

    #[test]
    fn status_class_parsing() {
        assert_eq!(parse_status_class("4xx"), Some(4));
        assert_eq!(parse_status_class("5XX"), Some(5));
        assert_eq!(parse_status_class("1xx"), None);
        assert_eq!(parse_status_class("404"), None);
    }

    #[tokio::test]
    async fn access_logs_merge_hosts_and_filter() {
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool, crate::config::AppConfig::default());
        let req = |d: &str, aliases: Vec<&str>| -> super::super::caddy::CaddyProxyHostRequest {
            serde_json::from_value(serde_json::json!({
                "domain": d, "aliases": aliases, "forward_host": "10.0.0.5",
                "forward_port": 80, "forward_scheme": "http", "tls_enabled": false
            }))
            .unwrap()
        };
        let a = super::super::caddy::create_host(
            &state,
            &req("a.example.com", vec!["www.example.com"]),
            false,
            "test",
        )
        .await
        .unwrap();
        let b =
            super::super::caddy::create_host(&state, &req("b.example.com", vec![]), false, "test")
                .await
                .unwrap();
        {
            let mut store = state.caddy_logs.store.write().await;
            let mk = |host: &str, ts: f64, status: u16, ip: &str| crate::caddy_logs::AccessLine {
                ts,
                host: host.into(),
                method: "GET".into(),
                uri: "/".into(),
                status,
                duration_ms: 1.0,
                size: 10,
                remote_ip: ip.into(),
            };
            store.ingest(mk("a.example.com", 100.0, 200, "10.0.0.7"));
            store.ingest(mk("www.example.com", 101.0, 502, "10.0.0.8"));
            store.ingest(mk("b.example.com", 102.0, 404, "10.0.0.7"));
            store.ingest(mk("stray.example.net", 103.0, 200, "10.0.0.9"));
        }
        let run = |q: AccessLogQuery| access_logs(State(state.clone()), Query(q));

        let all = run(AccessLogQuery::default()).await.unwrap().0;
        assert_eq!(all.lines.len(), 4);
        assert_eq!(all.counts.all, 4);
        assert_eq!(all.hosts.len(), 2);
        assert_eq!(all.lines[0].line.host, "stray.example.net");
        assert_eq!(all.lines[0].host_id, None);
        assert_eq!(
            all.lines[2].host_id.as_deref(),
            Some(a.id.as_str()),
            "alias maps to its host"
        );

        let only_a = run(AccessLogQuery {
            host: Some(a.id.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .0;
        assert_eq!(only_a.lines.len(), 2);

        let errs = run(AccessLogQuery {
            status: Some("5xx".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .0;
        assert_eq!(errs.lines.len(), 1);
        assert_eq!(errs.counts.s5xx, 1);
        assert_eq!(errs.counts.all, 4);

        let client = run(AccessLogQuery {
            client: Some("10.0.0.7".into()),
            host: Some(b.id.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .0;
        assert_eq!(client.lines.len(), 1);
        assert_eq!(client.lines[0].line.status, 404);

        let since = run(AccessLogQuery {
            since: Some(102.0),
            ..Default::default()
        })
        .await
        .unwrap()
        .0;
        assert_eq!(since.lines.len(), 2);

        assert!(matches!(
            run(AccessLogQuery {
                status: Some("7xx".into()),
                ..Default::default()
            })
            .await,
            Err(AppError::Validation(_))
        ));
        assert!(matches!(
            run(AccessLogQuery {
                host: Some("missing".into()),
                ..Default::default()
            })
            .await,
            Err(AppError::NotFound)
        ));
    }
}
