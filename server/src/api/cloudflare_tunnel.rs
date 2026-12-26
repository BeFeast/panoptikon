use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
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
#[derive(Debug, Deserialize)]
pub struct RouteSelector {
    #[serde(default)]
    pub path: Option<String>,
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
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .expect("cloudflare HTTP client")
}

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
    let new = RouteSpec::new(body.hostname, body.service, body.path);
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
    };
    let old_route = target.name();
    let new = RouteSpec::new(body.hostname, body.service, body.path);
    let route = route_name(&new.hostname, new.path.as_deref());
    write_change(state, RouteChange::Edit(target, new)).await?;

    info!(old_route = %old_route, route = %route, "Updated Cloudflare Tunnel route");
    Ok(Json(TunnelWriteResponse {
        success: true,
        message: format!("Route for {route} updated successfully"),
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
            path: normalize_path_matcher(path),
        }
    }
}

/// The rule a client chose. `path` is `None` when the client did not name one.
struct RouteTarget {
    hostname: String,
    path: Option<String>,
}

impl RouteTarget {
    fn name(&self) -> String {
        route_name(
            &self.hostname,
            normalize_path_matcher(self.path.clone()).as_deref(),
        )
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

fn rule_path(rule: &Value) -> Option<String> {
    normalize_path_matcher(rule["path"].as_str().map(str::to_string))
}

fn is_rule(rule: &Value, hostname: &str, path: Option<&str>) -> bool {
    rule_host(rule).is_some_and(|host| host.eq_ignore_ascii_case(hostname))
        && rule_path(rule).as_deref() == path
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

/// Where a rule for `host` has to stand: in front of the first rule without a
/// path that takes all requests of the host. The first match wins, so behind it
/// the rule would never match.
fn position_for(rules: &[Value], host: &str) -> usize {
    rules
        .iter()
        .position(|rule| rule_path(rule).is_none() && host_covers(rule_host(rule), host))
        .unwrap_or(rules.len())
}

/// Index of the one rule the client chose.
fn find_rule(rules: &[Value], target: &RouteTarget) -> Result<usize, AppError> {
    let path = normalize_path_matcher(target.path.clone());
    let mut found = rules.iter().enumerate().filter(|(_, rule)| {
        if target.path.is_some() {
            is_rule(rule, &target.hostname, path.as_deref())
        } else {
            rule_host(rule).is_some_and(|host| host.eq_ignore_ascii_case(&target.hostname))
        }
    });

    let Some((index, _)) = found.next() else {
        return Err(AppError::Conflict(format!(
            "There is no route for {} any more. Nothing was changed.",
            target.name()
        )));
    };
    if found.next().is_some() {
        return Err(AppError::Conflict(if target.path.is_some() {
            format!(
                "There are several identical routes for {}. Nothing was changed. Remove the extra one in the Cloudflare dashboard.",
                target.name()
            )
        } else {
            format!(
                "'{}' has several routes. Nothing was changed. Name the path of the route in the `path` parameter.",
                target.hostname
            )
        }));
    }
    Ok(index)
}

fn refuse_duplicate(rules: &[Value], new: &RouteSpec) -> Result<(), AppError> {
    if rules
        .iter()
        .any(|rule| is_rule(rule, &new.hostname, new.path.as_deref()))
    {
        return Err(AppError::Conflict(format!(
            "Route for {} already exists",
            route_name(&new.hostname, new.path.as_deref())
        )));
    }
    Ok(())
}

/// Make one change to the rules. All other rules keep their content and their
/// order among themselves.
fn change_rules(rules: &mut Vec<Value>, change: &RouteChange) -> Result<(), AppError> {
    match change {
        RouteChange::Add(new) => {
            refuse_duplicate(rules, new)?;
            // The last rule of a configuration has to be a catch-all rule.
            if rules.is_empty() {
                rules.push(json!({ "service": "http_status:404" }));
            }
            let mut rule = json!({ "hostname": new.hostname, "service": new.service });
            if let Some(path) = &new.path {
                rule["path"] = json!(path);
            }
            rules.insert(position_for(rules, &new.hostname), rule);
        }
        RouteChange::Edit(target, new) => {
            let index = find_rule(rules, target)?;
            let same_route = is_rule(&rules[index], &new.hostname, new.path.as_deref());
            let mut rule = rules.remove(index);
            refuse_duplicate(rules, new)?;

            rule["hostname"] = json!(new.hostname);
            rule["service"] = json!(new.service);
            if rule_path(&rule) != new.path {
                if let Some(path) = &new.path {
                    rule["path"] = json!(path);
                } else if let Some(fields) = rule.as_object_mut() {
                    fields.remove("path");
                }
            }

            // The rule keeps its place, unless its new host or path would hide
            // it behind another rule or hide others behind it.
            let position = position_for(rules, &new.hostname);
            let hidden = position < index;
            let hides_others = new.path.is_none()
                && rules[index..position.max(index)].iter().any(|other| {
                    rule_host(other).is_some_and(|host| host_covers(Some(&new.hostname), host))
                });
            let moves = !same_route && (hidden || hides_others);
            rules.insert(if moves { position } else { index }, rule);
        }
        RouteChange::Remove(target) => {
            rules.remove(find_rule(rules, target)?);
        }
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

/// Make one change to the tunnel configuration. Writes run one after another.
///
/// The work is a task of its own: when the client gives up, the lock is still
/// held until Cloudflare has answered.
async fn write_change(state: AppState, change: RouteChange) -> Result<(), AppError> {
    tokio::spawn(async move {
        let _writing = state.cloudflare_tunnel_lock.lock().await;
        let config = load_cf_config(&state).await.ok_or_else(not_configured)?;

        if let RouteChange::Add(new) | RouteChange::Edit(_, new) = &change {
            // A change that will be refused must not touch DNS.
            changed_config(fetch_tunnel_config(&config).await?, &change)?;
            ensure_route_dns(&config, &new.hostname)
                .await
                .map_err(DnsEnsureError::into_app_error)?;
        }

        // Cloudflare has no conditional write. The configuration is read again
        // right before the write, so that a change made in the dashboard in the
        // meantime is kept.
        let changed = changed_config(fetch_tunnel_config(&config).await?, &change)?;
        put_tunnel_config(&config, changed).await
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

    parse_tunnel_config(body["result"].take()).map_err(|problem| {
        error!("Unexpected Cloudflare tunnel configuration: {problem}");
        AppError::BadGateway(format!(
            "Cloudflare returned a tunnel configuration that Panoptikon cannot read: {problem}"
        ))
    })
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
fn parse_tunnel_config(mut result: Value) -> Result<TunnelConfig, String> {
    let config = match result.get_mut("config").map(Value::take) {
        Some(Value::Object(config)) => config,
        // A new tunnel.
        Some(Value::Null) => return Ok(TunnelConfig::new()),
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
    Ok(config)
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
                path: rule_path(rule),
                dns: None,
            })
        })
        .collect()
}

/// Replace the tunnel configuration.
async fn put_tunnel_config(config: &CfConfig, changed: TunnelConfig) -> Result<(), AppError> {
    let unknown = |e: reqwest::Error| {
        error!("No usable answer to the Cloudflare tunnel write: {e}");
        AppError::BadGateway(
            "Cloudflare did not confirm the change. It may have been made: reload the routes before you try again."
                .into(),
        )
    };
    let resp = cf_http_client()
        .put(format!("{}/configurations", tunnel_url(config)))
        .bearer_auth(&config.api_token)
        .json(&json!({ "config": changed }))
        .send()
        .await
        .map_err(unknown)?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(unknown)?;

    if !status.is_success() || body["success"] != json!(true) {
        let message = cf_answer_error(status, &body);
        error!("Cloudflare refused the tunnel configuration: {message}");
        return Err(AppError::BadGateway(format!(
            "Cloudflare refused the tunnel configuration: {message}"
        )));
    }
    Ok(())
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
            .query(&[("name", name.as_str()), ("status", "active")])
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
    }
}

async fn route_dns_status(
    client: &reqwest::Client,
    config: &CfConfig,
    hostname: &str,
) -> TunnelRouteDns {
    let target = tunnel_dns_target(config);
    let zone = match find_managed_zone(client, config, hostname).await {
        Ok(Some(zone)) => zone,
        Ok(None) => {
            return TunnelRouteDns {
                configured: false,
                status: "zone_missing".to_string(),
                message: format!(
                    "No managed Cloudflare zone was found for {hostname}. Add the zone to Cloudflare or create a proxied CNAME for {hostname} to {target}."
                ),
                zone_name: None,
                record_type: None,
                proxied: None,
                target: Some(target),
            };
        }
        Err(err) => {
            return TunnelRouteDns {
                configured: false,
                status: "unknown".to_string(),
                message: match err {
                    DnsEnsureError::MissingZone(message)
                    | DnsEnsureError::Conflict(message)
                    | DnsEnsureError::Upstream(message) => message,
                },
                zone_name: None,
                record_type: None,
                proxied: None,
                target: Some(target),
            };
        }
    };

    match fetch_dns_records(client, config, &zone, hostname).await {
        Ok(records) => dns_status_from_records(hostname, &zone, &target, &records),
        Err(err) => TunnelRouteDns {
            configured: false,
            status: "unknown".to_string(),
            message: match err {
                DnsEnsureError::MissingZone(message)
                | DnsEnsureError::Conflict(message)
                | DnsEnsureError::Upstream(message) => message,
            },
            zone_name: Some(zone.name),
            record_type: None,
            proxied: None,
            target: Some(target),
        },
    }
}

async fn annotate_dns_status(config: &CfConfig, routes: Vec<TunnelRoute>) -> Vec<TunnelRoute> {
    let client = cf_http_client();
    let mut annotated = Vec::with_capacity(routes.len());

    for mut route in routes {
        route.dns = Some(route_dns_status(&client, config, &route.hostname).await);
        annotated.push(route);
    }

    annotated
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

async fn update_dns_record_to_proxied(
    client: &reqwest::Client,
    config: &CfConfig,
    zone: &CfZone,
    record: &CfDnsRecord,
    hostname: &str,
    target: &str,
) -> Result<(), DnsEnsureError> {
    let url = format!(
        "{}/zones/{}/dns_records/{}",
        config.api_base, zone.id, record.id
    );
    let body = serde_json::json!({
        "type": "CNAME",
        "name": hostname,
        "content": target,
        "ttl": 1,
        "proxied": true,
    });

    let resp = client
        .put(&url)
        .bearer_auth(&config.api_token)
        .json(&body)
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

async fn ensure_route_dns(config: &CfConfig, hostname: &str) -> Result<(), DnsEnsureError> {
    let client = cf_http_client();
    let target = tunnel_dns_target(config);
    let zone = find_managed_zone(&client, config, hostname).await?.ok_or_else(|| {
        DnsEnsureError::MissingZone(format!(
            "No managed Cloudflare zone was found for {hostname}. Add the zone to Cloudflare or create a proxied CNAME for {hostname} to {target} before creating this tunnel route."
        ))
    })?;
    let records = fetch_dns_records(&client, config, &zone, hostname).await?;

    if records.is_empty() {
        create_dns_record(&client, config, &zone, hostname, &target).await?;
        return Ok(());
    }

    if let Some(record) = matching_cname(&records, &target) {
        if record.proxied.unwrap_or(false) {
            return Ok(());
        }
        update_dns_record_to_proxied(&client, config, &zone, record, hostname, &target).await?;
        return Ok(());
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
mod tests {
    use super::*;

    fn zone() -> CfZone {
        CfZone {
            id: "zone-1".to_string(),
            name: "oklabs.uk".to_string(),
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
