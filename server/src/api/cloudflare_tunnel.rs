use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::{
    sync::{Mutex, MutexGuard, Semaphore},
    task::JoinSet,
    time::{timeout, timeout_at, Duration, Instant},
};
use tracing::{error, info, warn};

use super::{AppError, AppState};

// ─── Cloudflare API base URL ────────────────────────────────
#[cfg(not(test))]
const CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";

// ─── DTOs ───────────────────────────────────────────────────

/// Cloudflare Tunnel status returned to the frontend.
#[derive(Debug, Serialize)]
pub struct TunnelStatus {
    pub configured: bool,
    pub connected: bool,
    pub tunnel_id: Option<String>,
    pub tunnel_name: Option<String>,
    pub created_at: Option<String>,
    pub connections: Vec<TunnelConnection>,
}

/// An active Cloudflare Tunnel connection (connector).
#[derive(Debug, Serialize)]
pub struct TunnelConnection {
    pub colo_name: Option<String>,
    pub is_pending_reconnect: bool,
    pub origin_ip: Option<String>,
    pub opened_at: Option<String>,
}

/// A tunnel route (hostname → service mapping).
#[derive(Debug, Serialize)]
pub struct TunnelRoute {
    pub hostname: String,
    pub service: String,
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns: Option<TunnelRouteDns>,
}

/// Cloudflare DNS status for a tunnel route hostname.
#[derive(Debug, Serialize, Clone)]
pub struct TunnelRouteDns {
    pub configured: bool,
    pub status: String,
    pub message: String,
    pub zone_name: Option<String>,
    pub record_type: Option<String>,
    pub proxied: Option<bool>,
    pub target: Option<String>,
    /// The wildcard record that gave this state, when the host has no own record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wildcard: Option<String>,
}

/// Response for the routes endpoint.
#[derive(Debug, Serialize)]
pub struct TunnelRoutesResponse {
    pub routes: Vec<TunnelRoute>,
}

/// Request body for adding a new tunnel route.
#[derive(Debug, Deserialize)]
pub struct AddRouteRequest {
    pub hostname: String,
    pub service: String,
    #[serde(default)]
    pub path: Option<String>,
}

/// Request body for updating an existing tunnel route.
#[derive(Debug, Deserialize)]
pub struct UpdateRouteRequest {
    pub hostname: String,
    pub service: String,
    #[serde(default)]
    pub path: Option<String>,
}

/// Names the rule to change together with the host name in the URL.
///
/// The path is a query value because it can hold slashes and regular expression
/// characters. `path=` (empty) means the rule without a path. Without the
/// parameter the host name alone has to be enough.
///
/// With `service` the rule is only changed while it still has that service.
#[derive(Debug, Deserialize)]
pub struct RouteSelector {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
}

/// Generic write response.
#[derive(Debug, Serialize)]
pub struct TunnelWriteResponse {
    pub success: bool,
    pub message: String,
}

// ─── Helpers ────────────────────────────────────────────────

/// Read a setting from the database.
async fn get_setting(state: &AppState, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

/// Cloudflare config required for API calls.
#[derive(Clone)]
struct CfConfig {
    api_base: String,
    api_token: String,
    account_id: String,
    tunnel_id: String,
}

/// Load Cloudflare configuration from settings.
async fn load_cf_config(state: &AppState) -> Option<CfConfig> {
    let api_token = get_setting(state, "cloudflare_api_token").await?;
    let account_id = get_setting(state, "cloudflare_account_id").await?;
    let tunnel_id = get_setting(state, "cloudflare_tunnel_id").await?;
    Some(CfConfig {
        api_base: cf_api_base(state).await,
        api_token,
        account_id,
        tunnel_id,
    })
}

/// Build a reqwest client for Cloudflare API calls.
fn cf_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("cloudflare HTTP client")
}

/// Clean up a path that somebody typed as a new value. Paths that exist at
/// Cloudflare are regular expressions and are never changed by this.
fn normalize_path_matcher(path: Option<String>) -> Option<String> {
    let path = path?.trim().to_string();
    if path.is_empty() || path == "/" {
        None
    } else {
        Some(path)
    }
}

#[cfg(not(test))]
async fn cf_api_base(_state: &AppState) -> String {
    std::env::var("PANOPTIKON_CF_API_BASE").unwrap_or_else(|_| CF_API_BASE.to_string())
}

/// Every test has its own fake API. Without one nothing is reached.
#[cfg(test)]
async fn cf_api_base(state: &AppState) -> String {
    get_setting(state, "test_cloudflare_api_base")
        .await
        .unwrap_or_else(|| "http://127.0.0.1:1".to_string())
}

fn not_configured() -> AppError {
    warn!("Cloudflare tunnel not configured");
    AppError::Validation("Cloudflare tunnel not configured".into())
}

// ─── Handlers ───────────────────────────────────────────────

/// GET /api/v1/cloudflare-tunnel/status
///
/// Returns tunnel status including whether it's connected and active connections.
pub async fn status(State(state): State<AppState>) -> Json<TunnelStatus> {
    let config = match load_cf_config(&state).await {
        Some(c) => c,
        None => {
            return Json(TunnelStatus {
                configured: false,
                connected: false,
                tunnel_id: None,
                tunnel_name: None,
                created_at: None,
                connections: vec![],
            });
        }
    };

    let client = cf_http_client();

    // Fetch tunnel details.
    let tunnel_resp = client
        .get(tunnel_url(&config))
        .bearer_auth(&config.api_token)
        .send()
        .await;

    let (tunnel_name, created_at, connections) = match tunnel_resp {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            let result = &body["result"];
            let name = result["name"].as_str().map(|s| s.to_string());
            let created = result["created_at"].as_str().map(|s| s.to_string());

            // Parse connections from the tunnel response.
            let conns = result["connections"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| TunnelConnection {
                            colo_name: c["colo_name"].as_str().map(|s| s.to_string()),
                            is_pending_reconnect: c["is_pending_reconnect"]
                                .as_bool()
                                .unwrap_or(false),
                            origin_ip: c["origin_ip"].as_str().map(|s| s.to_string()),
                            opened_at: c["opened_at"].as_str().map(|s| s.to_string()),
                        })
                        .collect()
                })
                .unwrap_or_default();

            (name, created, conns)
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!("Cloudflare tunnel API returned HTTP {status}: {body}");
            (None, None, vec![])
        }
        Err(e) => {
            warn!("Failed to reach Cloudflare API: {e}");
            (None, None, vec![])
        }
    };

    let connected = !connections.is_empty();

    Json(TunnelStatus {
        configured: true,
        connected,
        tunnel_id: Some(config.tunnel_id),
        tunnel_name,
        created_at,
        connections,
    })
}

/// GET /api/v1/cloudflare-tunnel/routes
///
/// Returns the hostname → service mapping from the tunnel configuration.
pub async fn list_routes(
    State(state): State<AppState>,
) -> Result<Json<TunnelRoutesResponse>, AppError> {
    let config = load_cf_config(&state).await.ok_or_else(not_configured)?;
    let routes = tunnel_routes(&fetch_tunnel_config(&config).await?);
    let routes = annotate_dns_status(&config, routes).await;

    Ok(Json(TunnelRoutesResponse { routes }))
}

/// POST /api/v1/cloudflare-tunnel/routes
///
/// Add a route. A host can have several routes with different paths.
pub async fn add_route(
    State(state): State<AppState>,
    Json(body): Json<AddRouteRequest>,
) -> Result<(StatusCode, Json<TunnelWriteResponse>), AppError> {
    let new = RouteSpec::new(
        body.hostname,
        body.service,
        normalize_path_matcher(body.path),
    );
    let route = route_name(&new.hostname, new.path.as_deref());
    write_change(state, RouteChange::Add(new)).await?;

    info!(route = %route, "Added Cloudflare Tunnel route");
    Ok((
        StatusCode::CREATED,
        Json(TunnelWriteResponse {
            success: true,
            message: format!("Route for {route} added successfully"),
        }),
    ))
}

/// DELETE /api/v1/cloudflare-tunnel/routes/:hostname?path=
///
/// Remove one route. The DNS record stays: all paths of the host share it, and
/// it can be older than the route.
pub async fn delete_route(
    State(state): State<AppState>,
    Path(hostname): Path<String>,
    Query(selector): Query<RouteSelector>,
) -> Result<Json<TunnelWriteResponse>, AppError> {
    let target = RouteTarget {
        hostname,
        path: selector.path,
        service: selector.service,
    };
    let route = target.name();
    write_change(state, RouteChange::Remove(target)).await?;

    info!(route = %route, "Removed Cloudflare Tunnel route");
    Ok(Json(TunnelWriteResponse {
        success: true,
        message: format!("Route for {route} removed successfully"),
    }))
}

/// PUT /api/v1/cloudflare-tunnel/routes/:hostname?path=
///
/// Update one route. The URL names the route as it is now, the body holds the
/// new values.
pub async fn update_route(
    State(state): State<AppState>,
    Path(old_hostname): Path<String>,
    Query(selector): Query<RouteSelector>,
    Json(body): Json<UpdateRouteRequest>,
) -> Result<Json<TunnelWriteResponse>, AppError> {
    let target = RouteTarget {
        hostname: old_hostname,
        path: selector.path,
        service: selector.service,
    };
    let old_route = target.name();
    let new = RouteSpec::new(body.hostname, body.service, body.path);
    let hostname = new.hostname.clone();
    write_change(state, RouteChange::Edit(target, new)).await?;

    info!(old_route = %old_route, hostname = %hostname, "Updated Cloudflare Tunnel route");
    Ok(Json(TunnelWriteResponse {
        success: true,
        message: format!("Route for '{hostname}' updated successfully"),
    }))
}

// ─── Changing the ingress rules ─────────────────────────────

/// The `config` object of a tunnel exactly as Cloudflare returned it. Fields
/// that Panoptikon does not know have to survive a write.
type TunnelConfig = Map<String, Value>;

/// The values Panoptikon sets in a rule.
struct RouteSpec {
    hostname: String,
    service: String,
    path: Option<String>,
}

impl RouteSpec {
    fn new(hostname: String, service: String, path: Option<String>) -> Self {
        Self {
            hostname: hostname.trim().to_string(),
            service,
            path: path.filter(|path| !path.is_empty()),
        }
    }
}

/// The rule a client chose. `path` is `None` when the client did not name one,
/// and so is `service`.
struct RouteTarget {
    hostname: String,
    path: Option<String>,
    service: Option<String>,
}

impl RouteTarget {
    /// The exact path, `None` for the rule without one.
    fn path(&self) -> Option<&str> {
        self.path.as_deref().filter(|path| !path.is_empty())
    }

    fn name(&self) -> String {
        route_name(&self.hostname, self.path())
    }
}

enum RouteChange {
    Add(RouteSpec),
    Edit(RouteTarget, RouteSpec),
    Remove(RouteTarget),
}

fn route_name(hostname: &str, path: Option<&str>) -> String {
    match path {
        Some(path) => format!("'{hostname}' with path '{path}'"),
        None => format!("'{hostname}'"),
    }
}

/// Host name of a rule. `None` for the catch-all rule.
fn rule_host(rule: &Value) -> Option<&str> {
    rule["hostname"].as_str().filter(|host| !host.is_empty())
}

/// Path of a rule, exactly as it is. It is a regular expression, so `/a` and
/// `/a ` are two paths. `None` when it is missing, null or empty.
fn rule_path(rule: &Value) -> Option<&str> {
    rule["path"].as_str().filter(|path| !path.is_empty())
}

fn is_rule(rule: &Value, hostname: &str, path: Option<&str>) -> bool {
    rule_host(rule).is_some_and(|host| host.eq_ignore_ascii_case(hostname))
        && rule_path(rule) == path
}

/// Whether a path matches every request. All request paths contain a slash.
fn takes_all_paths(path: Option<&str>) -> bool {
    path.is_none_or(|path| path == "/")
}

/// The rule for everything that no other rule takes. It has to be the last one.
fn is_catch_all(rule: &Value) -> bool {
    rule_host(rule).is_none_or(|host| host == "*") && rule_path(rule).is_none()
}

/// Whether a rule for `rule_host` receives every request for `host`, as
/// cloudflared matches them: `*.example.com` stands for all levels below.
fn host_covers(rule_host: Option<&str>, host: &str) -> bool {
    let Some(rule_host) = rule_host.filter(|host| *host != "*") else {
        return true;
    };
    let (rule_host, host) = (rule_host.to_ascii_lowercase(), host.to_ascii_lowercase());
    rule_host == host
        || rule_host
            .strip_prefix('*')
            .is_some_and(|suffix| suffix.starts_with('.') && host.ends_with(suffix))
}

/// Whether some requests for `host` can also be for the host of a rule.
fn hosts_overlap(rule_host: Option<&str>, host: &str) -> bool {
    host_covers(rule_host, host) || rule_host.is_some_and(|other| host_covers(Some(host), other))
}

/// Where a rule for `host` has to stand: in front of the first rule that takes
/// all requests of the host. The first match wins, so behind it
/// the rule would never match.
fn position_for(rules: &[Value], host: &str) -> usize {
    rules
        .iter()
        .position(|rule| takes_all_paths(rule_path(rule)) && host_covers(rule_host(rule), host))
        .unwrap_or(rules.len())
}

/// Index of the one rule the client chose.
fn find_rule(rules: &[Value], target: &RouteTarget) -> Result<usize, AppError> {
    let mut found = rules.iter().enumerate().filter(|(_, rule)| {
        if target.path.is_some() {
            is_rule(rule, &target.hostname, target.path())
        } else {
            rule_host(rule).is_some_and(|host| host.eq_ignore_ascii_case(&target.hostname))
        }
    });

    let Some((index, rule)) = found.next() else {
        return Err(AppError::Conflict(format!(
            "There is no route for {} any more. The tunnel was not changed.",
            target.name()
        )));
    };
    if found.next().is_some() {
        return Err(AppError::Conflict(if target.path.is_some() {
            format!(
                "There are several identical routes for {}. The tunnel was not changed. Remove the extra one in the Cloudflare dashboard.",
                target.name()
            )
        } else {
            format!(
                "'{}' has several routes. The tunnel was not changed. Name the path of the route in the `path` parameter.",
                target.hostname
            )
        }));
    }
    if is_catch_all(rule) {
        return Err(AppError::Conflict(
            "This rule takes everything that no other route takes, and the tunnel needs it. The tunnel was not changed. Change it in the Cloudflare dashboard."
                .into(),
        ));
    }
    if target
        .service
        .as_deref()
        .is_some_and(|service| rule["service"] != service)
    {
        return Err(AppError::Conflict(format!(
            "The route for {} has another service now. The tunnel was not changed. Reload the routes and try again.",
            target.name()
        )));
    }
    Ok(index)
}

/// Two rules of one host must not have the same path, and only one of them can
/// take all requests.
fn refuse_duplicate(rules: &[Value], hostname: &str, path: Option<&str>) -> Result<(), AppError> {
    let duplicate = rules.iter().any(|rule| {
        is_rule(rule, hostname, path)
            || (takes_all_paths(path)
                && takes_all_paths(rule_path(rule))
                && is_rule(rule, hostname, rule_path(rule)))
    });
    if duplicate {
        return Err(AppError::Conflict(format!(
            "Route for {} already exists",
            route_name(hostname, path)
        )));
    }
    Ok(())
}

/// Whether the connector checks the Access token for this rule.
fn needs_access(rule: &Value) -> bool {
    rule["originRequest"]["access"]["required"] == json!(true)
}

/// A rule must not take requests that a later rule lets through only with
/// Access. Two regular expressions cannot be compared reliably, so the paths do
/// not count here.
fn refuse_bypass_of_access(rules: &[Value], placed: usize) -> Result<(), AppError> {
    let rule = &rules[placed];
    let host = rule_host(rule).unwrap_or("*");
    if needs_access(rule) {
        return Ok(());
    }
    let protected = rules[placed + 1..]
        .iter()
        .find(|other| needs_access(other) && hosts_overlap(rule_host(other), host));
    let Some(protected) = protected else {
        return Ok(());
    };
    Err(AppError::Conflict(format!(
        "The route for {} could take requests from the route for {}, which is protected by Access. The tunnel was not changed. Make this change in the Cloudflare dashboard.",
        route_name(host, rule_path(rule)),
        route_name(rule_host(protected).unwrap_or("*"), rule_path(protected)),
    )))
}

/// Make one change to the rules. All other rules keep their content and their
/// order among themselves.
fn change_rules(rules: &mut Vec<Value>, change: &RouteChange) -> Result<(), AppError> {
    match change {
        RouteChange::Add(new) => {
            refuse_duplicate(rules, &new.hostname, new.path.as_deref())?;
            // The last rule of a configuration has to be a catch-all rule.
            if rules.is_empty() {
                rules.push(json!({ "service": "http_status:404" }));
            }
            let mut rule = json!({ "hostname": new.hostname, "service": new.service });
            if let Some(path) = &new.path {
                rule["path"] = json!(path);
            }
            let position = position_for(rules, &new.hostname);
            rules.insert(position, rule);
            refuse_bypass_of_access(rules, position)?;
        }
        RouteChange::Edit(target, new) => {
            let index = find_rule(rules, target)?;
            // A path that was not touched stays exactly as it is.
            let path = if rule_path(&rules[index]) == new.path.as_deref() {
                new.path.clone()
            } else {
                normalize_path_matcher(new.path.clone())
            };
            let path = path.as_deref();
            let same_route = is_rule(&rules[index], &new.hostname, path);
            let same_host = rule_host(&rules[index])
                .is_some_and(|host| host.eq_ignore_ascii_case(&new.hostname));
            let mut rule = rules.remove(index);
            if !same_route {
                refuse_duplicate(rules, &new.hostname, path)?;
            }

            rule["hostname"] = json!(new.hostname);
            rule["service"] = json!(new.service);
            if rule_path(&rule) != path {
                if let Some(path) = path {
                    rule["path"] = json!(path);
                } else if let Some(fields) = rule.as_object_mut() {
                    fields.remove("path");
                }
            }

            // The rule keeps its place, unless its new host or path would hide
            // it behind another rule or hide others behind it. A rule without a
            // host or with a wildcard also takes requests of the new host.
            let position = position_for(rules, &new.hostname);
            let hidden = position < index;
            let hides_others = takes_all_paths(path)
                && rules[index..position.max(index)]
                    .iter()
                    .any(|other| hosts_overlap(rule_host(other), &new.hostname));
            let moves = !same_route && (hidden || hides_others);
            let position = if moves { position } else { index };
            rules.insert(position, rule);

            // Another path of the same host in the same place was in front of the
            // later rules before, unless it now takes everything.
            let stood_there = same_host && !moves && !takes_all_paths(path);
            if !same_route && !stood_there {
                refuse_bypass_of_access(rules, position)?;
            }
        }
        RouteChange::Remove(target) => {
            rules.remove(find_rule(rules, target)?);
        }
    }

    // cloudflared does not accept any other list.
    if rules.iter().position(is_catch_all) != rules.len().checked_sub(1) {
        return Err(AppError::Conflict(
            "Exactly the last rule of a tunnel has to take everything that is left. The tunnel was not changed. Check the rules in the Cloudflare dashboard."
                .into(),
        ));
    }
    Ok(())
}

fn changed_config(
    mut config: TunnelConfig,
    change: &RouteChange,
) -> Result<TunnelConfig, AppError> {
    let mut rules = ingress_rules(&config).to_vec();
    change_rules(&mut rules, change)?;
    config.insert("ingress".to_string(), Value::Array(rules));
    Ok(config)
}

/// Held by the one write that runs. After a write without a clear answer it
/// holds the time until which no other write may start.
pub type WriteTurn = Mutex<Option<Instant>>;

/// How long a write waits for the one before it.
const TURN_WAIT: Duration = Duration::from_secs(15);
/// How long the lookup of zone and records may take.
const DNS_LOOKUP_LIMIT: Duration = Duration::from_secs(30);
/// How long Cloudflare may still carry out a write that it did not answer.
const UNCLEAR_WRITE_PAUSE: Duration = Duration::from_secs(60);

/// Wait for the turn of this write. The client may have given up on a write that
/// waited long, so that one must not start any more.
async fn take_turn(
    turn: &WriteTurn,
    wait: Duration,
) -> Result<MutexGuard<'_, Option<Instant>>, AppError> {
    let held = timeout(wait, turn.lock()).await.map_err(|_| {
        AppError::Conflict(
            "Another change of the tunnel is still running. The tunnel was not changed. Try again later."
                .into(),
        )
    })?;
    if let Some(left) = held.and_then(|until| until.checked_duration_since(Instant::now())) {
        return Err(AppError::Conflict(format!(
            "Cloudflare did not confirm the last change and may still make it. The tunnel was not changed now. Reload the routes and try again in {} seconds.",
            left.as_secs() + 1
        )));
    }
    Ok(held)
}

/// Make one change to the tunnel configuration. Writes run one after another.
///
/// The work is a task of its own: when the client gives up, the lock is still
/// held until Cloudflare has answered.
///
/// It takes at most 135 seconds: 15 for the turn, 30 for each of the two reads of
/// the configuration, 30 for the DNS lookup and 15 for each of the two writes.
/// The limit of the web client (`TUNNEL_WRITE_TIMEOUT_MS`) has to be longer.
async fn write_change(state: AppState, change: RouteChange) -> Result<(), AppError> {
    tokio::spawn(async move {
        let mut turn = take_turn(&state.cloudflare_tunnel_lock, TURN_WAIT).await?;
        let config = load_cf_config(&state).await.ok_or_else(not_configured)?;

        let mut dns_change = None;
        if let RouteChange::Add(new) | RouteChange::Edit(_, new) = &change {
            // A change that will be refused must not touch DNS.
            changed_config(fetch_tunnel_config(&config).await?, &change)?;
            dns_change = ensure_route_dns(&config, &new.hostname)
                .await
                .map_err(DnsEnsureError::into_app_error)?;
        }

        // Cloudflare has no conditional write. The configuration is read again
        // right before the write, so that a change made in the dashboard in the
        // meantime is kept.
        let written = match fetch_tunnel_config(&config).await {
            Ok(current) => match changed_config(current, &change) {
                Ok(changed) => put_tunnel_config(&config, changed, &mut turn).await,
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        written.map_err(|e| match (dns_change, e) {
            (Some(dns), AppError::Conflict(m)) => AppError::Conflict(format!("{m} {dns}")),
            (Some(dns), AppError::BadGateway(m)) => AppError::BadGateway(format!("{m} {dns}")),
            (_, e) => e,
        })
    })
    .await
    .map_err(|e| {
        error!("Cloudflare tunnel write stopped: {e}");
        AppError::Internal("The tunnel configuration write stopped unexpectedly".into())
    })?
}

// ─── Cloudflare API helpers ─────────────────────────────────

/// Error code of a tunnel for which no configuration was ever stored.
const CF_NO_CONFIGURATION: i64 = 1055;

fn tunnel_url(config: &CfConfig) -> String {
    format!(
        "{}/accounts/{}/cfd_tunnel/{}",
        config.api_base, config.account_id, config.tunnel_id
    )
}

async fn get_json(config: &CfConfig, url: &str) -> Result<(StatusCode, Value), AppError> {
    let failed = |e: reqwest::Error| {
        error!("Failed to read the Cloudflare tunnel: {e}");
        AppError::BadGateway("Unable to read the tunnel from Cloudflare".into())
    };
    let resp = cf_http_client()
        .get(url)
        .bearer_auth(&config.api_token)
        .send()
        .await
        .map_err(failed)?;
    let status = resp.status();
    Ok((status, resp.json().await.map_err(failed)?))
}

fn cf_answer_error(status: StatusCode, body: &Value) -> String {
    match body["errors"][0]["message"].as_str() {
        Some(message) => format!("{message} (HTTP {status})"),
        None => format!("HTTP {status}"),
    }
}

/// Read the tunnel configuration. An answer that does not have the documented
/// form is an error, because a write sends back what was read here.
async fn fetch_tunnel_config(config: &CfConfig) -> Result<TunnelConfig, AppError> {
    let url = format!("{}/configurations", tunnel_url(config));
    let (status, mut body) = get_json(config, &url).await?;

    if !status.is_success() || body["success"] != json!(true) {
        if body["errors"][0]["code"].as_i64() == Some(CF_NO_CONFIGURATION)
            && is_managed_at_cloudflare(config).await?
        {
            return Ok(TunnelConfig::new());
        }
        let message = cf_answer_error(status, &body);
        error!("Cloudflare did not return the tunnel configuration: {message}");
        return Err(AppError::BadGateway(format!(
            "Cloudflare did not return the tunnel configuration: {message}"
        )));
    }

    let config_or_none = parse_tunnel_config(body["result"].take()).map_err(|problem| {
        error!("Unexpected Cloudflare tunnel configuration: {problem}");
        AppError::BadGateway(format!(
            "Cloudflare returned a tunnel configuration that Panoptikon cannot read: {problem}"
        ))
    })?;
    match config_or_none {
        Some(config) => Ok(config),
        None if is_managed_at_cloudflare(config).await? => Ok(TunnelConfig::new()),
        None => Err(AppError::BadGateway(
            "The tunnel has no configuration at Cloudflare and is not managed there".into(),
        )),
    }
}

/// A tunnel that is managed by a file on its origin also has no configuration at
/// Cloudflare. Storing one there would replace the file.
async fn is_managed_at_cloudflare(config: &CfConfig) -> Result<bool, AppError> {
    let (status, body) = get_json(config, &tunnel_url(config)).await?;
    Ok(status.is_success()
        && body["success"] == json!(true)
        && body["result"]["config_src"] == json!("cloudflare"))
}

/// Take `config` out of the result and check everything that Panoptikon reads.
/// `None` when there is no configuration.
fn parse_tunnel_config(mut result: Value) -> Result<Option<TunnelConfig>, String> {
    let config = match result.get_mut("config").map(Value::take) {
        Some(Value::Object(config)) => config,
        Some(Value::Null) => return Ok(None),
        Some(_) => return Err("`config` is not an object".into()),
        None => return Err("`config` is missing".into()),
    };

    let rules = match config.get("ingress") {
        Some(Value::Array(rules)) => rules.as_slice(),
        Some(_) => return Err("`ingress` is not a list".into()),
        None => &[],
    };
    for (index, rule) in rules.iter().enumerate() {
        let text =
            |field: &str| matches!(rule.get(field), None | Some(Value::Null | Value::String(_)));
        if !rule["service"].is_string() || !text("hostname") || !text("path") {
            return Err(format!("rule {} has an unknown form", index + 1));
        }
    }
    Ok(Some(config))
}

fn ingress_rules(config: &TunnelConfig) -> &[Value] {
    config
        .get("ingress")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The rules that have a host name, for the table.
fn tunnel_routes(config: &TunnelConfig) -> Vec<TunnelRoute> {
    ingress_rules(config)
        .iter()
        .filter_map(|rule| {
            Some(TunnelRoute {
                hostname: rule_host(rule)?.to_string(),
                service: rule["service"].as_str().unwrap_or_default().to_string(),
                path: rule_path(rule).map(str::to_string),
                dns: None,
            })
        })
        .collect()
}

/// Replace the tunnel configuration. Without a clear answer Cloudflare may still
/// carry out the write, so the next ones have to wait.
async fn put_tunnel_config(
    config: &CfConfig,
    changed: TunnelConfig,
    turn: &mut Option<Instant>,
) -> Result<(), AppError> {
    let sent = cf_http_client()
        .put(format!("{}/configurations", tunnel_url(config)))
        .bearer_auth(&config.api_token)
        .json(&json!({ "config": changed }))
        .send()
        .await;
    let answer = match sent {
        Ok(resp) => {
            let status = resp.status();
            resp.json::<Value>().await.map(|body| (status, body))
        }
        Err(e) => Err(e),
    };

    let problem = match answer {
        Ok((status, body)) if status.is_success() && body["success"] == json!(true) => {
            return Ok(());
        }
        Ok((status, body)) if !status.is_server_error() && body["success"] == json!(false) => {
            let message = cf_answer_error(status, &body);
            error!("Cloudflare refused the tunnel configuration: {message}");
            return Err(AppError::BadGateway(format!(
                "Cloudflare refused the tunnel configuration: {message}"
            )));
        }
        Ok((status, body)) => cf_answer_error(status, &body),
        Err(e) => e.to_string(),
    };
    error!("No clear answer to the Cloudflare tunnel write: {problem}");
    *turn = Some(Instant::now() + UNCLEAR_WRITE_PAUSE);
    Err(AppError::BadGateway(
        "Cloudflare did not confirm the change. It may have been made: reload the routes before you try again."
            .into(),
    ))
}

#[derive(Debug, Deserialize)]
struct CfListResponse<T> {
    success: bool,
    #[serde(default = "empty_cf_result")]
    result: Vec<T>,
    #[serde(default)]
    errors: Vec<CfApiError>,
}

fn empty_cf_result<T>() -> Vec<T> {
    Vec::new()
}

#[derive(Debug, Deserialize)]
struct CfItemResponse<T> {
    success: bool,
    result: Option<T>,
    #[serde(default)]
    errors: Vec<CfApiError>,
}

#[derive(Debug, Deserialize)]
struct CfApiError {
    message: String,
}

#[derive(Debug, Deserialize, Clone)]
struct CfZone {
    id: String,
    name: String,
    /// `full` when Cloudflare is the DNS provider of the zone.
    #[serde(rename = "type", default)]
    setup: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
struct CfDnsRecord {
    id: String,
    #[serde(rename = "type")]
    record_type: String,
    name: String,
    content: String,
    proxied: Option<bool>,
}

#[derive(Debug)]
enum DnsEnsureError {
    MissingZone(String),
    Conflict(String),
    Upstream(String),
}

impl DnsEnsureError {
    fn into_app_error(self) -> AppError {
        match self {
            DnsEnsureError::MissingZone(message) => AppError::PreconditionRequired(message),
            DnsEnsureError::Conflict(message) => AppError::Conflict(message),
            DnsEnsureError::Upstream(message) => AppError::BadGateway(message),
        }
    }
}

fn tunnel_dns_target(config: &CfConfig) -> String {
    format!("{}.cfargotunnel.com", config.tunnel_id)
}

fn normalize_dns_value(value: &str) -> String {
    value.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn hostname_zone_candidates(hostname: &str) -> Vec<String> {
    let labels: Vec<&str> = hostname.trim().trim_end_matches('.').split('.').collect();
    if labels.len() < 2 {
        return vec![];
    }
    (0..labels.len() - 1)
        .map(|idx| labels[idx..].join(".").to_ascii_lowercase())
        .collect()
}

fn cf_error_message(errors: &[CfApiError], fallback: &str) -> String {
    errors
        .first()
        .map(|e| e.message.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// Find the zone of a host in the account of the tunnel. A token can reach zones
/// of other accounts, and a tunnel only serves hosts of its own.
async fn find_managed_zone(
    client: &reqwest::Client,
    config: &CfConfig,
    hostname: &str,
) -> Result<Option<CfZone>, DnsEnsureError> {
    let url = format!("{}/zones", config.api_base);

    for name in hostname_zone_candidates(hostname) {
        let resp = client
            .get(&url)
            .bearer_auth(&config.api_token)
            .query(&[
                ("name", name.as_str()),
                ("status", "active"),
                ("account.id", config.account_id.as_str()),
            ])
            .send()
            .await
            .map_err(|e| {
                DnsEnsureError::Upstream(format!(
                    "Unable to query Cloudflare zones for '{hostname}': {e}"
                ))
            })?;

        let status = resp.status();
        let body: CfListResponse<CfZone> = resp.json().await.map_err(|e| {
            DnsEnsureError::Upstream(format!(
                "Unable to parse Cloudflare zone lookup for '{hostname}': {e}"
            ))
        })?;

        if !status.is_success() || !body.success {
            return Err(DnsEnsureError::Upstream(format!(
                "Cloudflare zone lookup failed for '{hostname}': {}. Ensure the API token has Zone:Read permission.",
                cf_error_message(&body.errors, &status.to_string())
            )));
        }

        if let Some(zone) = body.result.into_iter().find(|zone| zone.name == name) {
            return Ok(Some(zone));
        }
    }

    Ok(None)
}

async fn fetch_dns_records(
    client: &reqwest::Client,
    config: &CfConfig,
    zone: &CfZone,
    hostname: &str,
) -> Result<Vec<CfDnsRecord>, DnsEnsureError> {
    let url = format!("{}/zones/{}/dns_records", config.api_base, zone.id);
    let resp = client
        .get(&url)
        .bearer_auth(&config.api_token)
        .query(&[("name", hostname), ("per_page", "100")])
        .send()
        .await
        .map_err(|e| {
            DnsEnsureError::Upstream(format!(
                "Unable to query Cloudflare DNS records for '{hostname}': {e}"
            ))
        })?;

    let status = resp.status();
    let body: CfListResponse<CfDnsRecord> = resp.json().await.map_err(|e| {
        DnsEnsureError::Upstream(format!(
            "Unable to parse Cloudflare DNS records for '{hostname}': {e}"
        ))
    })?;

    if !status.is_success() || !body.success {
        return Err(DnsEnsureError::Upstream(format!(
            "Cloudflare DNS lookup failed for '{hostname}': {}. Ensure the API token has Zone:Read permission for '{}'.",
            cf_error_message(&body.errors, &status.to_string()),
            zone.name
        )));
    }

    Ok(body.result)
}

fn matching_cname<'a>(records: &'a [CfDnsRecord], target: &str) -> Option<&'a CfDnsRecord> {
    records.iter().find(|record| {
        record.record_type.eq_ignore_ascii_case("CNAME")
            && normalize_dns_value(&record.content) == normalize_dns_value(target)
    })
}

fn dns_status_from_records(
    hostname: &str,
    zone: &CfZone,
    target: &str,
    records: &[CfDnsRecord],
) -> TunnelRouteDns {
    if records.is_empty() {
        return TunnelRouteDns {
            configured: false,
            status: "missing".to_string(),
            message: format!("Create a proxied CNAME for {hostname} to {target}."),
            zone_name: Some(zone.name.clone()),
            record_type: None,
            proxied: None,
            target: Some(target.to_string()),
            wildcard: None,
        };
    }

    if let Some(record) = matching_cname(records, target) {
        let proxied = record.proxied.unwrap_or(false);
        return TunnelRouteDns {
            configured: proxied,
            status: if proxied { "configured" } else { "unproxied" }.to_string(),
            message: if proxied {
                format!("{hostname} has a proxied CNAME to {target}.")
            } else {
                format!("{hostname} points to {target}, but the CNAME is not proxied.")
            },
            zone_name: Some(zone.name.clone()),
            record_type: Some(record.record_type.clone()),
            proxied: Some(proxied),
            target: Some(record.content.clone()),
            wildcard: None,
        };
    }

    let record = &records[0];
    TunnelRouteDns {
        configured: false,
        status: "conflict".to_string(),
        message: format!(
            "{hostname} has a conflicting {} record pointing to '{}'. Replace it with a proxied CNAME to {target}.",
            record.record_type, record.content
        ),
        zone_name: Some(zone.name.clone()),
        record_type: Some(record.record_type.clone()),
        proxied: record.proxied,
        target: Some(record.content.clone()),
        wildcard: None,
    }
}

/// The state of a host that only a wildcard record answers for. `None` when the
/// wildcard has no address, for example only a TXT record.
fn dns_status_from_wildcard(
    hostname: &str,
    zone: &CfZone,
    target: &str,
    records: &[CfDnsRecord],
) -> Option<TunnelRouteDns> {
    let to_tunnel = matching_cname(records, target);
    let record = to_tunnel.or_else(|| {
        records
            .iter()
            .find(|record| matches!(record.record_type.as_str(), "A" | "AAAA" | "CNAME"))
    })?;
    let (wildcard, kind, content) = (&record.name, &record.record_type, &record.content);
    let proxied = record.proxied.unwrap_or(false);
    let (status, message) = match (to_tunnel, proxied) {
        (Some(_), true) => (
            "configured",
            format!("The wildcard record {wildcard} covers {hostname} with a proxied CNAME to {target}."),
        ),
        (Some(_), false) => (
            "unproxied",
            format!("The wildcard record {wildcard} covers {hostname} and points to {target}, but it is not proxied. Create a proxied CNAME for {hostname} to {target}."),
        ),
        (None, _) => (
            "conflict",
            format!("The wildcard record {wildcard} covers {hostname} with a {kind} record pointing to '{content}'. Create a proxied CNAME for {hostname} to {target}."),
        ),
    };
    Some(TunnelRouteDns {
        configured: status == "configured",
        status: status.to_string(),
        message,
        zone_name: Some(zone.name.clone()),
        record_type: Some(kind.clone()),
        proxied: record.proxied,
        target: Some(content.clone()),
        wildcard: Some(wildcard.clone()),
    })
}

/// How long the DNS states of the route list may take in all. The routes are
/// shown without them after that.
#[cfg(not(test))]
const DNS_STATUS_LIMIT: Duration = Duration::from_secs(8);
#[cfg(test)]
const DNS_STATUS_LIMIT: Duration = Duration::from_secs(3);
/// How many zones are read at the same time.
const ZONES_IN_PARALLEL: usize = 4;
/// Largest page that Cloudflare allows for zones.
const ZONES_PER_PAGE: usize = 50;
const RECORDS_PER_PAGE: usize = 1000;

/// One page of a Cloudflare list.
#[derive(Debug, Deserialize)]
struct CfPage<T> {
    success: bool,
    result: Option<Vec<T>>,
    #[serde(default)]
    errors: Vec<CfApiError>,
    result_info: Option<CfPageInfo>,
}

#[derive(Debug, Deserialize)]
struct CfPageInfo {
    total_pages: Option<usize>,
}

/// Why a list could not be read.
#[derive(Debug, Clone)]
enum ListError {
    /// Cloudflare blocks all requests for some minutes, so no other may follow.
    RateLimited,
    TimeLimit,
    Refused(String),
    NoAnswer(String),
}

impl ListError {
    /// The reason as a sentence. `scope` is what the token has to be able to read.
    fn reason(&self, scope: &str) -> String {
        match self {
            Self::RateLimited => {
                "The rate limit of the Cloudflare API is reached. Try again in a few minutes."
                    .to_string()
            }
            Self::TimeLimit => format!(
                "Cloudflare did not answer within {} seconds.",
                DNS_STATUS_LIMIT.as_secs()
            ),
            Self::Refused(message) => {
                format!("{message}. Ensure the API token has Zone:Read permission{scope}.")
            }
            Self::NoAnswer(problem) => format!("{problem}."),
        }
    }
}

/// Read all pages of a Cloudflare list. Nothing is tried again.
async fn fetch_all<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    config: &CfConfig,
    path: &str,
    filter: &[(&str, &str)],
    per_page: usize,
) -> Result<Vec<T>, ListError> {
    let no_answer = |e: reqwest::Error| ListError::NoAnswer(e.without_url().to_string());
    let mut all = Vec::new();
    for page in 1.. {
        let resp = client
            .get(format!("{}{path}", config.api_base))
            .bearer_auth(&config.api_token)
            .query(filter)
            .query(&[("page", page), ("per_page", per_page)])
            .send()
            .await
            .map_err(no_answer)?;
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(ListError::RateLimited);
        }
        let body: CfPage<T> = resp.json().await.map_err(|e| {
            if status.is_success() {
                no_answer(e)
            } else {
                ListError::Refused(status.to_string())
            }
        })?;
        if !status.is_success() || !body.success {
            return Err(ListError::Refused(cf_error_message(
                &body.errors,
                &status.to_string(),
            )));
        }
        let Some(items) = body.result else {
            return Err(ListError::NoAnswer("The answer has no result".into()));
        };

        let count = items.len();
        all.extend(items);
        let last = match body.result_info.and_then(|info| info.total_pages) {
            Some(pages) => page >= pages,
            None => count < per_page,
        };
        if last || count == 0 {
            break;
        }
    }
    Ok(all)
}

/// A name as Cloudflare returns it, to compare names in memory: lower case and
/// Punycode.
fn canonical_name(name: &str) -> String {
    let name = normalize_dns_value(name);
    if name.is_ascii() {
        return name;
    }
    reqwest::Url::parse(&format!("http://{name}"))
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or(name)
}

/// All records of one zone.
struct ZoneNames {
    /// Records of any type by canonical name.
    records: HashMap<String, Vec<CfDnsRecord>>,
    /// Every name that exists: the zone itself, names with a record, and names
    /// that only have a longer name with a record below them (RFC 4592, 2.2.3).
    existing: HashSet<String>,
}

impl ZoneNames {
    fn new(zone: &CfZone, all: Vec<CfDnsRecord>) -> Self {
        let mut records: HashMap<String, Vec<CfDnsRecord>> = HashMap::new();
        let mut existing = HashSet::from([canonical_name(&zone.name)]);
        for record in all {
            let name = canonical_name(&record.name);
            let mut rest = Some(name.as_str());
            while let Some(name) = rest.filter(|name| !existing.contains(*name)) {
                existing.insert(name.to_string());
                rest = name.split_once('.').map(|(_, parent)| parent);
            }
            records.entry(name).or_default().push(record);
        }
        Self { records, existing }
    }

    fn of_host(&self, host: &str) -> &[CfDnsRecord] {
        self.records.get(host).map_or(&[], Vec::as_slice)
    }

    /// Records of the wildcard that answers for a host. Only the one directly
    /// below the closest existing name counts, and there is no search for
    /// another one further up (RFC 4592, 3.3.1). A host that exists itself has
    /// none.
    ///
    /// The standard nameservers of Cloudflare are less strict: a name without
    /// records of its own does not block the wildcard there. The API does not
    /// tell reliably which ones answer, so the strict rule counts.
    fn of_wildcard(&self, host: &str) -> &[CfDnsRecord] {
        let mut name = host;
        while !self.existing.contains(name) {
            let Some((_, parent)) = name.split_once('.') else {
                break;
            };
            if self.existing.contains(parent) {
                return self.of_host(&format!("*.{parent}"));
            }
            name = parent;
        }
        &[]
    }
}

/// Records of one zone, or why they could not be read.
type ZoneRecords = Result<ZoneNames, ListError>;

/// Read the records of the zones, a few zones at a time. Zones that are not done
/// at the deadline get the time limit as their result.
async fn fetch_zone_records(
    client: &reqwest::Client,
    config: &CfConfig,
    zones: Vec<CfZone>,
    deadline: Instant,
) -> HashMap<String, ZoneRecords> {
    let mut results: HashMap<String, ZoneRecords> = zones
        .iter()
        .map(|zone| (zone.id.clone(), Err(ListError::TimeLimit)))
        .collect();
    let places = Arc::new(Semaphore::new(ZONES_IN_PARALLEL));
    // Requests that still run are cancelled when the set is dropped.
    let mut running = JoinSet::new();
    for zone in zones {
        let (client, config, places) = (client.clone(), config.clone(), places.clone());
        running.spawn(async move {
            let Ok(_place) = places.acquire().await else {
                return (zone.id, Err(ListError::RateLimited));
            };
            let path = format!("/zones/{}/dns_records", zone.id);
            let records =
                fetch_all::<CfDnsRecord>(&client, &config, &path, &[], RECORDS_PER_PAGE).await;
            if matches!(records, Err(ListError::RateLimited)) {
                // The zones that still wait must not ask.
                places.close();
            }
            let names = records.map(|records| ZoneNames::new(&zone, records));
            (zone.id, names)
        });
    }
    while let Ok(Some(done)) = timeout_at(deadline, running.join_next()).await {
        match done {
            Ok((zone, records)) => {
                results.insert(zone, records);
            }
            Err(e) => error!("Reading DNS records of a zone stopped: {e}"),
        }
    }
    results
}

fn unknown_dns(zone_name: Option<String>, target: &str, message: String) -> TunnelRouteDns {
    TunnelRouteDns {
        configured: false,
        status: "unknown".to_string(),
        message,
        zone_name,
        record_type: None,
        proxied: None,
        target: Some(target.to_string()),
        wildcard: None,
    }
}

/// Add the DNS state to the routes. The zones of the account and the records of
/// each zone in use are read once and compared in memory, so the number of
/// requests does not grow with the number of routes.
async fn annotate_dns_status(config: &CfConfig, mut routes: Vec<TunnelRoute>) -> Vec<TunnelRoute> {
    if routes.is_empty() {
        return routes;
    }
    let deadline = Instant::now() + DNS_STATUS_LIMIT;
    let client = cf_http_client();
    let target = tunnel_dns_target(config);

    let filter = [
        ("status", "active"),
        ("account.id", config.account_id.as_str()),
    ];
    let zones = fetch_all::<CfZone>(&client, config, "/zones", &filter, ZONES_PER_PAGE);
    let zones = match timeout_at(deadline, zones).await {
        Ok(zones) => zones,
        Err(_) => Err(ListError::TimeLimit),
    };
    let zones: HashMap<String, CfZone> = match zones {
        Ok(zones) => zones
            .into_iter()
            .map(|zone| (canonical_name(&zone.name), zone))
            .collect(),
        Err(e) => {
            let reason = e.reason("");
            warn!("Cloudflare zones could not be read: {reason}");
            for route in &mut routes {
                let message = format!(
                    "Cloudflare zone lookup failed for '{}': {reason}",
                    route.hostname
                );
                route.dns = Some(unknown_dns(None, &target, message));
            }
            return routes;
        }
    };

    // The candidates start with the longest name.
    let zone_of = |hostname: &str| {
        hostname_zone_candidates(&canonical_name(hostname))
            .iter()
            .find_map(|name| zones.get(name))
    };
    let used: HashMap<&str, &CfZone> = routes
        .iter()
        .filter_map(|route| zone_of(&route.hostname))
        .map(|zone| (zone.id.as_str(), zone))
        .collect();
    let used = used.into_values().cloned().collect();
    let records = fetch_zone_records(&client, config, used, deadline).await;

    for route in &mut routes {
        let hostname = &route.hostname;
        let dns = match zone_of(hostname) {
            None => TunnelRouteDns {
                configured: false,
                status: "zone_missing".to_string(),
                message: format!(
                    "No managed Cloudflare zone was found for {hostname}. Add the zone to Cloudflare or create a proxied CNAME for {hostname} to {target}."
                ),
                zone_name: None,
                record_type: None,
                proxied: None,
                target: Some(target.clone()),
                wildcard: None,
            },
            Some(zone) => match &records[&zone.id] {
                Ok(names) => {
                    let name = canonical_name(hostname);
                    // Elsewhere other nameservers answer, with names that are
                    // not in this list.
                    let by_wildcard = if zone.setup.as_deref() == Some("full") {
                        dns_status_from_wildcard(hostname, zone, &target, names.of_wildcard(&name))
                    } else {
                        None
                    };
                    by_wildcard.unwrap_or_else(|| {
                        dns_status_from_records(hostname, zone, &target, names.of_host(&name))
                    })
                }
                Err(e) => {
                    let reason = e.reason(&format!(" for '{}'", zone.name));
                    let message =
                        format!("Cloudflare DNS lookup failed for '{hostname}': {reason}");
                    unknown_dns(Some(zone.name.clone()), &target, message)
                }
            },
        };
        route.dns = Some(dns);
    }
    routes
}

async fn create_dns_record(
    client: &reqwest::Client,
    config: &CfConfig,
    zone: &CfZone,
    hostname: &str,
    target: &str,
) -> Result<(), DnsEnsureError> {
    let url = format!("{}/zones/{}/dns_records", config.api_base, zone.id);
    let body = serde_json::json!({
        "type": "CNAME",
        "name": hostname,
        "content": target,
        "ttl": 1,
        "proxied": true,
    });

    let resp = client
        .post(&url)
        .bearer_auth(&config.api_token)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            DnsEnsureError::Upstream(format!(
                "Unable to create Cloudflare DNS record for '{hostname}': {e}"
            ))
        })?;

    let status = resp.status();
    let body: CfItemResponse<CfDnsRecord> = resp.json().await.map_err(|e| {
        DnsEnsureError::Upstream(format!(
            "Unable to parse Cloudflare DNS create response for '{hostname}': {e}"
        ))
    })?;

    if !status.is_success() || !body.success {
        return Err(DnsEnsureError::Upstream(format!(
            "Cloudflare could not create the DNS record for '{hostname}': {}. Create a proxied CNAME for {hostname} to {target}.",
            cf_error_message(&body.errors, &status.to_string())
        )));
    }

    let _ = body.result;
    Ok(())
}

/// Switch on the proxy of an existing record and leave the rest of it alone.
async fn update_dns_record_to_proxied(
    client: &reqwest::Client,
    config: &CfConfig,
    zone: &CfZone,
    record: &CfDnsRecord,
    hostname: &str,
) -> Result<(), DnsEnsureError> {
    let url = format!(
        "{}/zones/{}/dns_records/{}",
        config.api_base, zone.id, record.id
    );
    let resp = client
        .patch(&url)
        .bearer_auth(&config.api_token)
        .json(&json!({ "proxied": true }))
        .send()
        .await
        .map_err(|e| {
            DnsEnsureError::Upstream(format!(
                "Unable to update Cloudflare DNS record for '{hostname}': {e}"
            ))
        })?;

    let status = resp.status();
    let body: CfItemResponse<CfDnsRecord> = resp.json().await.map_err(|e| {
        DnsEnsureError::Upstream(format!(
            "Unable to parse Cloudflare DNS update response for '{hostname}': {e}"
        ))
    })?;

    if !status.is_success() || !body.success {
        return Err(DnsEnsureError::Upstream(format!(
            "Cloudflare could not update the DNS record for '{hostname}': {}. Ensure the API token has DNS:Edit permission for '{}'.",
            cf_error_message(&body.errors, &status.to_string()),
            zone.name
        )));
    }

    let _ = body.result;
    Ok(())
}

/// Make sure that the host leads to the tunnel. Returns what was changed for that,
/// as a sentence for the error message in case the route is not written.
async fn ensure_route_dns(
    config: &CfConfig,
    hostname: &str,
) -> Result<Option<String>, DnsEnsureError> {
    let client = cf_http_client();
    let target = tunnel_dns_target(config);
    let lookup = async {
        let zone = find_managed_zone(&client, config, hostname).await?.ok_or_else(|| {
            DnsEnsureError::MissingZone(format!(
                "No managed Cloudflare zone was found for {hostname} in the account of the tunnel. Add the zone to this account before creating this tunnel route."
            ))
        })?;
        let records = fetch_dns_records(&client, config, &zone, hostname).await?;
        Ok::<_, DnsEnsureError>((zone, records))
    };
    let (zone, records) = timeout(DNS_LOOKUP_LIMIT, lookup).await.map_err(|_| {
        DnsEnsureError::Upstream(format!(
            "Cloudflare took too long to look up the DNS records of '{hostname}'. The tunnel was not changed."
        ))
    })??;

    if records.is_empty() {
        create_dns_record(&client, config, &zone, hostname, &target).await?;
        return Ok(Some(format!(
            "The DNS record of '{hostname}' was created before that and stays."
        )));
    }

    if let Some(record) = matching_cname(&records, &target) {
        if record.proxied.unwrap_or(false) {
            return Ok(None);
        }
        // A wildcard record also answers for hosts that are not on this tunnel.
        if record.name.starts_with("*.") {
            return Err(DnsEnsureError::Conflict(format!(
                "The wildcard record {} points to the tunnel, but it is not proxied. Panoptikon does not change wildcard records. The tunnel was not changed. Switch on the proxy in the Cloudflare dashboard.",
                record.name
            )));
        }
        update_dns_record_to_proxied(&client, config, &zone, record, hostname).await?;
        return Ok(Some(format!(
            "The DNS record of '{hostname}' was switched to proxied before that and stays so."
        )));
    }

    let record = &records[0];
    Err(DnsEnsureError::Conflict(format!(
        "{hostname} already has a conflicting Cloudflare DNS record: {} {} -> '{}'. Replace it with a proxied CNAME to {target}.",
        record.record_type, record.name, record.content
    )))
}

#[cfg(test)]
#[path = "cloudflare_tunnel_write_tests.rs"]
mod write_tests;

#[cfg(test)]
#[path = "cloudflare_tunnel_list_tests.rs"]
mod list_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> CfZone {
        CfZone {
            id: "zone-1".to_string(),
            name: "oklabs.uk".to_string(),
            setup: Some("full".to_string()),
        }
    }

    fn record(record_type: &str, content: &str, proxied: Option<bool>) -> CfDnsRecord {
        CfDnsRecord {
            id: "record-1".to_string(),
            record_type: record_type.to_string(),
            name: "scribe.oklabs.uk".to_string(),
            content: content.to_string(),
            proxied,
        }
    }

    #[test]
    fn normalizes_empty_and_root_path_matchers() {
        assert_eq!(normalize_path_matcher(None), None);
        assert_eq!(normalize_path_matcher(Some(String::new())), None);
        assert_eq!(normalize_path_matcher(Some("   ".to_string())), None);
        assert_eq!(normalize_path_matcher(Some("/".to_string())), None);
        assert_eq!(normalize_path_matcher(Some(" / ".to_string())), None);
    }

    #[test]
    fn preserves_specific_path_matchers() {
        assert_eq!(
            normalize_path_matcher(Some("/api".to_string())),
            Some("/api".to_string())
        );
        assert_eq!(
            normalize_path_matcher(Some(" ^/api ".to_string())),
            Some("^/api".to_string())
        );
    }

    #[test]
    fn cloudflare_tunnel_dns_candidates_include_parent_zones() {
        assert_eq!(
            hostname_zone_candidates("scribe.oklabs.uk"),
            vec!["scribe.oklabs.uk", "oklabs.uk"]
        );
    }

    #[test]
    fn cloudflare_tunnel_dns_accepts_existing_proxied_cname() {
        let status = dns_status_from_records(
            "scribe.oklabs.uk",
            &zone(),
            "abc.cfargotunnel.com",
            &[record("CNAME", "abc.cfargotunnel.com.", Some(true))],
        );

        assert!(status.configured);
        assert_eq!(status.status, "configured");
    }

    #[test]
    fn cloudflare_tunnel_dns_marks_unproxied_cname_not_configured() {
        let status = dns_status_from_records(
            "scribe.oklabs.uk",
            &zone(),
            "abc.cfargotunnel.com",
            &[record("CNAME", "abc.cfargotunnel.com", Some(false))],
        );

        assert!(!status.configured);
        assert_eq!(status.status, "unproxied");
    }

    #[test]
    fn cloudflare_tunnel_dns_reports_conflicting_record() {
        let status = dns_status_from_records(
            "scribe.oklabs.uk",
            &zone(),
            "abc.cfargotunnel.com",
            &[record("A", "203.0.113.10", None)],
        );

        assert!(!status.configured);
        assert_eq!(status.status, "conflict");
        assert!(status.message.contains("proxied CNAME"));
    }

    #[test]
    fn cloudflare_tunnel_dns_reports_missing_record_action() {
        let status =
            dns_status_from_records("scribe.oklabs.uk", &zone(), "abc.cfargotunnel.com", &[]);

        assert!(!status.configured);
        assert_eq!(status.status, "missing");
        assert!(status.message.contains("Create a proxied CNAME"));
    }
}
