use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use tracing::{error, info};

use super::{AppError, AppState};
use crate::{netflow, webhook};

/// Settings object returned by the API.
#[derive(Debug, Serialize, Deserialize)]
pub struct SettingsResponse {
    pub webhook_url: Option<String>,
    // --- Network Scanner ---
    pub scan_interval_seconds: Option<u64>,
    pub scan_subnets: Option<String>,
    pub ping_sweep_enabled: Option<bool>,
    pub nmap_scan_enabled: bool,
    pub netbios_scan_enabled: bool,
    pub snmp_scan_enabled: bool,
    pub http_fingerprint_enabled: bool,
    // --- Data Retention ---
    pub retention_traffic_hours: Option<u64>,
    pub retention_alerts_days: Option<u64>,
    pub retention_agent_reports_days: Option<u64>,
    // --- Speed Test ---
    pub speedtest_retention_days: Option<u64>,
    pub speedtest_auto_interval_hours: Option<u64>,
    // --- Nginx Proxy Manager ---
    pub npm_url: Option<String>,
    pub npm_email: Option<String>,
    /// Never return the password to the frontend — just whether one is set.
    pub npm_password_set: bool,
    // --- MikroTik ---
    pub mikrotik_url: Option<String>,
    pub mikrotik_user: Option<String>,
    /// Never return the password to the frontend — just whether one is set.
    pub mikrotik_password_set: bool,
    pub mikrotik_enabled: bool,
    // --- Unbound DNS ---
    pub unbound_control_path: Option<String>,
    // --- Caddy Reverse Proxy ---
    pub caddy_admin_url: Option<String>,
    // --- Xiaomi Mesh ---
    pub xiaomi_mesh_enabled: bool,
    pub xiaomi_mesh_ip: Option<String>,
    /// Never return the password to the frontend — just whether one is set.
    pub xiaomi_mesh_password_set: bool,
    pub xiaomi_mesh_poll_interval: Option<u64>,
    /// Optional proxy host (IP:port) for reaching the Xiaomi router when direct
    /// access is blocked (e.g. router filters port 80 from non-DHCP clients).
    pub xiaomi_mesh_proxy_host: Option<String>,
    // --- Cloudflare Tunnel ---
    pub cloudflare_api_token_set: bool,
    pub cloudflare_account_id: Option<String>,
    pub cloudflare_tunnel_id: Option<String>,
    // --- pfSense ---
    pub pfsense_enabled: bool,
    pub pfsense_host: Option<String>,
    pub pfsense_port: Option<u16>,
    pub pfsense_username: Option<String>,
    pub pfsense_auth_type: Option<String>,
    pub pfsense_password_set: bool,
    pub pfsense_private_key_set: bool,
    // --- SMTP Email ---
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_username: Option<String>,
    pub smtp_password_set: bool,
    pub smtp_from_email: Option<String>,
    pub smtp_to_email: Option<String>,
    pub smtp_tls_enabled: bool,
    // --- SNMP ---
    pub snmp_community: Option<String>,
    pub snmp_version: Option<String>,
    pub snmp_port: Option<u16>,
    pub snmp_timeout_seconds: Option<u64>,
    pub snmp_retries: Option<u64>,
    // --- Default Router ---
    pub default_router: Option<String>,
    // --- Advanced / Legacy ---
    pub show_legacy_routers: bool,
    // --- Panoptikon Gateway API (mTLS) ---
    /// Base URL, e.g. `https://gw.example.test:8443`.
    pub gateway_api_url: Option<String>,
    /// Paths on the Controller host; the files themselves are never returned.
    pub gateway_api_client_cert_path: Option<String>,
    pub gateway_api_client_key_path: Option<String>,
    pub gateway_api_ca_cert_path: Option<String>,
    pub gateway_api_server_pins: Option<String>,
    pub ui_lab_enabled: bool,
}

/// Request body for updating settings.
#[derive(Debug, Deserialize)]
pub struct UpdateSettingsRequest {
    pub webhook_url: Option<String>,
    // --- Network Scanner ---
    pub scan_interval_seconds: Option<u64>,
    pub scan_subnets: Option<String>,
    pub ping_sweep_enabled: Option<bool>,
    pub nmap_scan_enabled: Option<bool>,
    pub netbios_scan_enabled: Option<bool>,
    pub snmp_scan_enabled: Option<bool>,
    pub http_fingerprint_enabled: Option<bool>,
    // --- Data Retention ---
    pub retention_traffic_hours: Option<u64>,
    pub retention_alerts_days: Option<u64>,
    pub retention_agent_reports_days: Option<u64>,
    // --- Speed Test ---
    pub speedtest_retention_days: Option<u64>,
    pub speedtest_auto_interval_hours: Option<u64>,
    // --- Nginx Proxy Manager ---
    pub npm_url: Option<String>,
    pub npm_email: Option<String>,
    pub npm_password: Option<String>,
    // --- MikroTik ---
    pub mikrotik_url: Option<String>,
    pub mikrotik_user: Option<String>,
    pub mikrotik_password: Option<String>,
    pub mikrotik_enabled: Option<bool>,
    // --- Unbound DNS ---
    pub unbound_control_path: Option<String>,
    // --- Caddy Reverse Proxy ---
    pub caddy_admin_url: Option<String>,
    // --- Xiaomi Mesh ---
    pub xiaomi_mesh_enabled: Option<bool>,
    pub xiaomi_mesh_ip: Option<String>,
    pub xiaomi_mesh_password: Option<String>,
    pub xiaomi_mesh_poll_interval: Option<u64>,
    pub xiaomi_mesh_proxy_host: Option<String>,
    // --- Cloudflare Tunnel ---
    pub cloudflare_api_token: Option<String>,
    pub cloudflare_account_id: Option<String>,
    pub cloudflare_tunnel_id: Option<String>,
    // --- pfSense ---
    pub pfsense_enabled: Option<bool>,
    pub pfsense_host: Option<String>,
    pub pfsense_port: Option<u16>,
    pub pfsense_username: Option<String>,
    pub pfsense_auth_type: Option<String>,
    pub pfsense_password: Option<String>,
    pub pfsense_private_key: Option<String>,
    // --- SMTP Email ---
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
    pub smtp_from_email: Option<String>,
    pub smtp_to_email: Option<String>,
    pub smtp_tls_enabled: Option<bool>,
    // --- SNMP ---
    pub snmp_community: Option<String>,
    pub snmp_version: Option<String>,
    pub snmp_port: Option<u16>,
    pub snmp_timeout_seconds: Option<u64>,
    pub snmp_retries: Option<u64>,
    // --- Default Router ---
    pub default_router: Option<String>,
    // --- Advanced / Legacy ---
    pub show_legacy_routers: Option<bool>,
    // --- Panoptikon Gateway API (admin only; empty string clears) ---
    pub gateway_api_url: Option<String>,
    pub gateway_api_client_cert_path: Option<String>,
    pub gateway_api_client_key_path: Option<String>,
    pub gateway_api_ca_cert_path: Option<String>,
    pub gateway_api_server_pins: Option<String>,
    pub ui_lab_enabled: Option<bool>,
}

/// Whether the request changes the Xiaomi credentials or node addresses
/// (compared with the saved values, so re-saving the same form is not a
/// change).
async fn xiaomi_target_changed(state: &AppState, body: &UpdateSettingsRequest) -> bool {
    for (key, new) in [
        ("xiaomi_mesh_ip", &body.xiaomi_mesh_ip),
        ("xiaomi_mesh_password", &body.xiaomi_mesh_password),
        ("xiaomi_mesh_proxy_host", &body.xiaomi_mesh_proxy_host),
    ] {
        if let Some(new) = new {
            if get_setting(state, key).await.unwrap_or_default() != *new {
                return true;
            }
        }
    }
    false
}

/// Helper: read a string setting from the settings table.
async fn get_setting(state: &AppState, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

pub(super) async fn ui_lab_enabled(state: &AppState) -> Result<bool, AppError> {
    let value = sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind("ui_lab_enabled")
        .fetch_optional(&state.db)
        .await?;
    Ok(matches!(value.as_deref(), Some("1" | "true")))
}

/// GET /api/v1/settings — return current settings.
pub async fn get_settings(
    State(state): State<AppState>,
) -> Result<Json<SettingsResponse>, AppError> {
    let webhook_url = webhook::get_webhook_url(&state.db).await;

    // Network Scanner settings (fall back to config defaults).
    // The interval is the one the scanner loop actually uses.
    let scan_interval_seconds = Some(
        crate::scanner::effective_scan_interval_secs(
            &state.db,
            state.config.scanner.interval_seconds,
        )
        .await,
    );

    let targets =
        crate::scanner::effective_scan_targets(&state.db, &state.config.scanner.subnets).await?;
    let scan_subnets = Some(targets.subnets.join(", "));
    let ping_sweep_enabled = Some(targets.ping_sweep);

    // Scanner source toggles (default: disabled for heavy scans).
    let nmap_scan_enabled = get_setting(&state, "nmap_scan_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let netbios_scan_enabled = get_setting(&state, "netbios_scan_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let snmp_scan_enabled = get_setting(&state, "snmp_scan_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let http_fingerprint_enabled = get_setting(&state, "http_fingerprint_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    // Data Retention settings (fall back to config defaults).
    let retention_traffic_hours = get_setting(&state, "retention_traffic_hours")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(state.config.retention.traffic_samples_hours));

    let retention_alerts_days = get_setting(&state, "retention_alerts_days")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(state.config.retention.alerts_days));

    let retention_agent_reports_days = get_setting(&state, "retention_agent_reports_days")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(state.config.retention.agent_reports_days));

    // Speed Test settings.
    let speedtest_retention_days = get_setting(&state, "speedtest_retention_days")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(90));

    let speedtest_auto_interval_hours = get_setting(&state, "speedtest_auto_interval_hours")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(0));

    // Nginx Proxy Manager settings.
    let npm_url = get_setting(&state, "npm_url").await;
    let npm_email = get_setting(&state, "npm_email").await;
    let npm_password_set = get_setting(&state, "npm_password").await.is_some();

    // MikroTik settings.
    let mikrotik_url = get_setting(&state, "mikrotik_url").await;
    let mikrotik_user = get_setting(&state, "mikrotik_user").await;
    let mikrotik_password_set = get_setting(&state, "mikrotik_password").await.is_some();
    let mikrotik_enabled = get_setting(&state, "mikrotik_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(true);

    // Unbound DNS settings.
    let unbound_control_path = get_setting(&state, "unbound_control_path").await;

    // Caddy settings.
    let caddy_admin_url = get_setting(&state, "caddy_admin_url").await;

    // Xiaomi Mesh settings.
    let xiaomi_mesh_enabled = get_setting(&state, "xiaomi_mesh_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let xiaomi_mesh_ip = get_setting(&state, "xiaomi_mesh_ip").await;
    let xiaomi_mesh_password_set = get_setting(&state, "xiaomi_mesh_password").await.is_some();
    let xiaomi_mesh_poll_interval = get_setting(&state, "xiaomi_mesh_poll_interval")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(30));
    let xiaomi_mesh_proxy_host = get_setting(&state, "xiaomi_mesh_proxy_host").await;

    // Cloudflare Tunnel settings.
    let cloudflare_api_token_set = get_setting(&state, "cloudflare_api_token").await.is_some();
    let cloudflare_account_id = get_setting(&state, "cloudflare_account_id").await;
    let cloudflare_tunnel_id = get_setting(&state, "cloudflare_tunnel_id").await;

    // pfSense settings.
    let pfsense_enabled = get_setting(&state, "pfsense_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let pfsense_host = get_setting(&state, "pfsense_host").await;
    let pfsense_port = get_setting(&state, "pfsense_port")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(22));
    let pfsense_username = get_setting(&state, "pfsense_username").await;
    let pfsense_auth_type = get_setting(&state, "pfsense_auth_type")
        .await
        .or(Some("password".to_string()));
    let pfsense_password_set = get_setting(&state, "pfsense_password").await.is_some();
    let pfsense_private_key_set = get_setting(&state, "pfsense_private_key").await.is_some();

    // SMTP Email settings.
    let smtp_host = get_setting(&state, "smtp_host").await;
    let smtp_port = get_setting(&state, "smtp_port")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(587));
    let smtp_username = get_setting(&state, "smtp_username").await;
    let smtp_password_set = get_setting(&state, "smtp_password").await.is_some();
    let smtp_from_email = get_setting(&state, "smtp_from_email").await;
    let smtp_to_email = get_setting(&state, "smtp_to_email").await;
    let smtp_tls_enabled = get_setting(&state, "smtp_tls_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(true);

    // SNMP settings.
    let snmp_community = get_setting(&state, "snmp_community")
        .await
        .or(Some("public".to_string()));
    let snmp_version = get_setting(&state, "snmp_version")
        .await
        .or(Some("2c".to_string()));
    let snmp_port = get_setting(&state, "snmp_port")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(161));
    let snmp_timeout_seconds = get_setting(&state, "snmp_timeout_seconds")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(5));
    let snmp_retries = get_setting(&state, "snmp_retries")
        .await
        .and_then(|v| v.parse().ok())
        .or(Some(1));

    // Default Router setting.
    let default_router = get_setting(&state, "default_router")
        .await
        .or(Some("mikrotik".to_string()));

    // Advanced / Legacy settings.
    let show_legacy_routers = get_setting(&state, "show_legacy_routers")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    // Panoptikon Gateway API connection.
    let gateway_api_url = get_setting(&state, crate::gateway_api::SETTING_URL).await;
    let gateway_api_client_cert_path =
        get_setting(&state, crate::gateway_api::SETTING_CLIENT_CERT).await;
    let gateway_api_client_key_path =
        get_setting(&state, crate::gateway_api::SETTING_CLIENT_KEY).await;
    let gateway_api_ca_cert_path = get_setting(&state, crate::gateway_api::SETTING_CA_CERT).await;
    let gateway_api_server_pins =
        get_setting(&state, crate::gateway_api::SETTING_SERVER_PINS).await;

    Ok(Json(SettingsResponse {
        webhook_url,
        scan_interval_seconds,
        scan_subnets,
        ping_sweep_enabled,
        nmap_scan_enabled,
        netbios_scan_enabled,
        snmp_scan_enabled,
        http_fingerprint_enabled,
        retention_traffic_hours,
        retention_alerts_days,
        retention_agent_reports_days,
        speedtest_retention_days,
        speedtest_auto_interval_hours,
        npm_url,
        npm_email,
        npm_password_set,
        mikrotik_url,
        mikrotik_user,
        mikrotik_password_set,
        mikrotik_enabled,
        unbound_control_path,
        caddy_admin_url,
        xiaomi_mesh_enabled,
        xiaomi_mesh_ip,
        xiaomi_mesh_password_set,
        xiaomi_mesh_poll_interval,
        xiaomi_mesh_proxy_host,
        cloudflare_api_token_set,
        cloudflare_account_id,
        cloudflare_tunnel_id,
        pfsense_enabled,
        pfsense_host,
        pfsense_port,
        pfsense_username,
        pfsense_auth_type,
        pfsense_password_set,
        pfsense_private_key_set,
        smtp_host,
        smtp_port,
        smtp_username,
        smtp_password_set,
        smtp_from_email,
        smtp_to_email,
        smtp_tls_enabled,
        snmp_community,
        snmp_version,
        snmp_port,
        snmp_timeout_seconds,
        snmp_retries,
        default_router,
        show_legacy_routers,
        gateway_api_url,
        gateway_api_client_cert_path,
        gateway_api_client_key_path,
        gateway_api_ca_cert_path,
        gateway_api_server_pins,
        ui_lab_enabled: ui_lab_enabled(&state).await?,
    }))
}

/// PATCH /api/v1/settings — update settings.
pub async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpdateSettingsRequest>,
) -> Result<Json<SettingsResponse>, AppError> {
    let changes_xiaomi = body.xiaomi_mesh_enabled.is_some()
        || body.xiaomi_mesh_ip.is_some()
        || body.xiaomi_mesh_password.is_some()
        || body.xiaomi_mesh_poll_interval.is_some()
        || body.xiaomi_mesh_proxy_host.is_some();
    // Checked first, so that a refused value leaves every setting as it was.
    validate_cloudflare_ids(&body)?;
    let scan_subnets = body
        .scan_subnets
        .as_deref()
        .map(crate::scanner::parse_scan_subnets)
        .transpose()
        .map_err(AppError::Validation)?
        .map(|subnets| subnets.join(", "));
    update_gateway_settings(&state, &headers, &body).await?;

    if let Some(ref url) = body.webhook_url {
        upsert_setting(&state, "webhook_url", url).await?;
        info!(webhook_url = %url, "Webhook URL updated");
    }

    // --- Network Scanner settings ---
    if let Some(interval) = body.scan_interval_seconds {
        if interval < crate::scanner::MIN_SCAN_INTERVAL_SECS {
            return Err(AppError::Validation(format!(
                "scan_interval_seconds must be at least {}",
                crate::scanner::MIN_SCAN_INTERVAL_SECS
            )));
        }
        upsert_setting(&state, "scan_interval_seconds", &interval.to_string()).await?;
        info!(scan_interval_seconds = interval, "Scan interval updated");
    }

    if let Some(ref subnets) = scan_subnets {
        upsert_setting(&state, "scan_subnets", subnets).await?;
        info!(scan_subnets = %subnets, "Scan subnets updated");
    }

    if let Some(enabled) = body.ping_sweep_enabled {
        upsert_setting(&state, "ping_sweep_enabled", &enabled.to_string()).await?;
        info!(ping_sweep_enabled = enabled, "Ping sweep toggle updated");
    }

    if let Some(enabled) = body.nmap_scan_enabled {
        upsert_setting(&state, "nmap_scan_enabled", if enabled { "1" } else { "0" }).await?;
        info!(nmap_scan_enabled = enabled, "nmap scan toggle updated");
    }

    if let Some(enabled) = body.netbios_scan_enabled {
        upsert_setting(
            &state,
            "netbios_scan_enabled",
            if enabled { "1" } else { "0" },
        )
        .await?;
        info!(
            netbios_scan_enabled = enabled,
            "NetBIOS scan toggle updated"
        );
    }

    if let Some(enabled) = body.snmp_scan_enabled {
        upsert_setting(&state, "snmp_scan_enabled", if enabled { "1" } else { "0" }).await?;
        info!(snmp_scan_enabled = enabled, "SNMP scan toggle updated");
    }

    if let Some(enabled) = body.http_fingerprint_enabled {
        upsert_setting(
            &state,
            "http_fingerprint_enabled",
            if enabled { "1" } else { "0" },
        )
        .await?;
        info!(
            http_fingerprint_enabled = enabled,
            "HTTP fingerprint toggle updated"
        );
    }

    // --- Data Retention settings ---
    if let Some(hours) = body.retention_traffic_hours {
        upsert_setting(&state, "retention_traffic_hours", &hours.to_string()).await?;
        info!(retention_traffic_hours = hours, "Traffic retention updated");
    }

    if let Some(days) = body.retention_alerts_days {
        upsert_setting(&state, "retention_alerts_days", &days.to_string()).await?;
        info!(retention_alerts_days = days, "Alerts retention updated");
    }

    if let Some(days) = body.retention_agent_reports_days {
        upsert_setting(&state, "retention_agent_reports_days", &days.to_string()).await?;
        info!(
            retention_agent_reports_days = days,
            "Agent reports retention updated"
        );
    }

    // --- Speed Test settings ---
    if let Some(days) = body.speedtest_retention_days {
        upsert_setting(&state, "speedtest_retention_days", &days.to_string()).await?;
        info!(
            speedtest_retention_days = days,
            "Speedtest retention updated"
        );
    }

    if let Some(hours) = body.speedtest_auto_interval_hours {
        upsert_setting(&state, "speedtest_auto_interval_hours", &hours.to_string()).await?;
        info!(
            speedtest_auto_interval_hours = hours,
            "Speedtest auto-run interval updated"
        );
    }

    // --- Nginx Proxy Manager settings ---
    if let Some(ref url) = body.npm_url {
        upsert_setting(&state, "npm_url", url).await?;
        info!(npm_url = %url, "NPM URL updated");
    }

    if let Some(ref email) = body.npm_email {
        upsert_setting(&state, "npm_email", email).await?;
        info!(npm_email = %email, "NPM email updated");
    }

    if let Some(ref password) = body.npm_password {
        upsert_setting(&state, "npm_password", password).await?;
        info!("NPM password updated");
    }

    // --- MikroTik settings ---
    if let Some(ref url) = body.mikrotik_url {
        upsert_setting(&state, "mikrotik_url", url).await?;
        info!(mikrotik_url = %url, "MikroTik URL updated");
    }

    if let Some(ref user) = body.mikrotik_user {
        upsert_setting(&state, "mikrotik_user", user).await?;
        info!(mikrotik_user = %user, "MikroTik user updated");
    }

    if let Some(ref password) = body.mikrotik_password {
        upsert_setting(&state, "mikrotik_password", password).await?;
        info!("MikroTik password updated");
    }

    if let Some(enabled) = body.mikrotik_enabled {
        upsert_setting(&state, "mikrotik_enabled", if enabled { "1" } else { "0" }).await?;
        info!(
            mikrotik_enabled = enabled,
            "MikroTik enabled toggle updated"
        );
    }

    // --- Unbound DNS settings ---
    if let Some(ref path) = body.unbound_control_path {
        upsert_setting(&state, "unbound_control_path", path).await?;
        info!(unbound_control_path = %path, "Unbound control path updated");
    }

    // --- Caddy Reverse Proxy settings ---
    if let Some(ref url) = body.caddy_admin_url {
        upsert_setting(&state, "caddy_admin_url", url).await?;
        info!(caddy_admin_url = %url, "Caddy admin URL updated");
    }

    // --- Xiaomi Mesh settings ---
    let mesh_gate = if changes_xiaomi {
        Some(state.mesh_manager.lock_writes().await)
    } else {
        None
    };
    // Only new credentials or node addresses invalidate what the poller saw.
    // Re-saving the form, toggling it or changing the interval does not: the
    // interval applies from the next scheduled poll, with no extra login.
    let mesh_target_changed = xiaomi_target_changed(&state, &body).await;
    if let Some(enabled) = body.xiaomi_mesh_enabled {
        upsert_setting(
            &state,
            "xiaomi_mesh_enabled",
            if enabled { "1" } else { "0" },
        )
        .await?;
        info!(
            xiaomi_mesh_enabled = enabled,
            "Xiaomi Mesh enabled toggle updated"
        );
    }

    if let Some(ref ip) = body.xiaomi_mesh_ip {
        upsert_setting(&state, "xiaomi_mesh_ip", ip).await?;
        info!(xiaomi_mesh_ip = %ip, "Xiaomi Mesh IP updated");
    }

    if let Some(ref password) = body.xiaomi_mesh_password {
        upsert_setting(&state, "xiaomi_mesh_password", password).await?;
        info!("Xiaomi Mesh password updated");
    }

    if let Some(interval) = body.xiaomi_mesh_poll_interval {
        upsert_setting(&state, "xiaomi_mesh_poll_interval", &interval.to_string()).await?;
        info!(
            xiaomi_mesh_poll_interval = interval,
            "Xiaomi Mesh poll interval updated"
        );
    }

    if let Some(ref proxy_host) = body.xiaomi_mesh_proxy_host {
        upsert_setting(&state, "xiaomi_mesh_proxy_host", proxy_host).await?;
        info!(xiaomi_mesh_proxy_host = %proxy_host, "Xiaomi Mesh proxy host updated");
    }
    if mesh_target_changed {
        // Discard observations made with the old target or credentials.
        state.mesh_manager.set_snapshot(None);
        state.mesh_manager.request_poll();
    }
    drop(mesh_gate);

    // --- Cloudflare Tunnel settings ---
    if let Some(ref token) = body.cloudflare_api_token {
        upsert_setting(&state, "cloudflare_api_token", token).await?;
        info!("Cloudflare API token updated");
    }

    if let Some(ref account_id) = body.cloudflare_account_id {
        upsert_setting(&state, "cloudflare_account_id", account_id).await?;
        info!(cloudflare_account_id = %account_id, "Cloudflare account ID updated");
    }

    if let Some(ref tunnel_id) = body.cloudflare_tunnel_id {
        upsert_setting(&state, "cloudflare_tunnel_id", tunnel_id).await?;
        info!(cloudflare_tunnel_id = %tunnel_id, "Cloudflare tunnel ID updated");
    }

    // --- pfSense settings ---
    if let Some(enabled) = body.pfsense_enabled {
        upsert_setting(&state, "pfsense_enabled", if enabled { "1" } else { "0" }).await?;
        info!(pfsense_enabled = enabled, "pfSense enabled toggle updated");
    }

    if let Some(ref host) = body.pfsense_host {
        upsert_setting(&state, "pfsense_host", host).await?;
        info!(pfsense_host = %host, "pfSense host updated");
    }

    if let Some(port) = body.pfsense_port {
        upsert_setting(&state, "pfsense_port", &port.to_string()).await?;
        info!(pfsense_port = port, "pfSense port updated");
    }

    if let Some(ref username) = body.pfsense_username {
        upsert_setting(&state, "pfsense_username", username).await?;
        info!(pfsense_username = %username, "pfSense username updated");
    }

    if let Some(ref auth_type) = body.pfsense_auth_type {
        upsert_setting(&state, "pfsense_auth_type", auth_type).await?;
        info!(pfsense_auth_type = %auth_type, "pfSense auth type updated");
    }

    if let Some(ref password) = body.pfsense_password {
        upsert_setting(&state, "pfsense_password", password).await?;
        info!("pfSense password updated");
    }

    if let Some(ref private_key) = body.pfsense_private_key {
        upsert_setting(&state, "pfsense_private_key", private_key).await?;
        info!("pfSense private key updated");
    }

    // --- SMTP Email settings ---
    if let Some(ref host) = body.smtp_host {
        upsert_setting(&state, "smtp_host", host).await?;
        info!(smtp_host = %host, "SMTP host updated");
    }

    if let Some(port) = body.smtp_port {
        upsert_setting(&state, "smtp_port", &port.to_string()).await?;
        info!(smtp_port = port, "SMTP port updated");
    }

    if let Some(ref username) = body.smtp_username {
        upsert_setting(&state, "smtp_username", username).await?;
        info!("SMTP username updated");
    }

    if let Some(ref password) = body.smtp_password {
        upsert_setting(&state, "smtp_password", password).await?;
        info!("SMTP password updated");
    }

    if let Some(ref from_email) = body.smtp_from_email {
        upsert_setting(&state, "smtp_from_email", from_email).await?;
        info!(smtp_from_email = %from_email, "SMTP from email updated");
    }

    if let Some(ref to_email) = body.smtp_to_email {
        upsert_setting(&state, "smtp_to_email", to_email).await?;
        info!(smtp_to_email = %to_email, "SMTP to email updated");
    }

    if let Some(enabled) = body.smtp_tls_enabled {
        upsert_setting(&state, "smtp_tls_enabled", if enabled { "1" } else { "0" }).await?;
        info!(smtp_tls_enabled = enabled, "SMTP TLS toggle updated");
    }

    // --- SNMP settings ---
    if let Some(ref community) = body.snmp_community {
        upsert_setting(&state, "snmp_community", community).await?;
        info!("SNMP community updated");
    }

    if let Some(ref version) = body.snmp_version {
        upsert_setting(&state, "snmp_version", version).await?;
        info!(snmp_version = %version, "SNMP version updated");
    }

    if let Some(port) = body.snmp_port {
        upsert_setting(&state, "snmp_port", &port.to_string()).await?;
        info!(snmp_port = port, "SNMP port updated");
    }

    if let Some(timeout) = body.snmp_timeout_seconds {
        upsert_setting(&state, "snmp_timeout_seconds", &timeout.to_string()).await?;
        info!(snmp_timeout_seconds = timeout, "SNMP timeout updated");
    }

    if let Some(retries) = body.snmp_retries {
        upsert_setting(&state, "snmp_retries", &retries.to_string()).await?;
        info!(snmp_retries = retries, "SNMP retries updated");
    }

    // --- Default Router ---
    if let Some(ref router) = body.default_router {
        upsert_setting(&state, "default_router", router).await?;
        info!(default_router = %router, "Default router updated");
    }

    // --- Advanced / Legacy settings ---
    if let Some(enabled) = body.show_legacy_routers {
        upsert_setting(
            &state,
            "show_legacy_routers",
            if enabled { "1" } else { "0" },
        )
        .await?;
        info!(
            show_legacy_routers = enabled,
            "Show legacy routers toggle updated"
        );
    }

    if let Some(enabled) = body.ui_lab_enabled {
        upsert_setting(&state, "ui_lab_enabled", if enabled { "1" } else { "0" }).await?;
    }

    // Return current state.
    get_settings(State(state)).await
}

/// POST /api/v1/settings/test-webhook — send a test webhook.
///
/// Uses the same format auto-detection as real alerts, so the test message
/// will appear correctly in Discord, ntfy.sh, Telegram, or generic endpoints.
pub async fn test_webhook(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    let url = webhook::get_webhook_url(&state.db)
        .await
        .ok_or(AppError::Validation("No webhook URL configured".into()))?;

    let data = serde_json::json!({
        "message": "Panoptikon webhook test — if you see this, webhooks are working!",
    });

    // For test, we actually await the result so we can report success/failure.
    webhook::send_alert_webhook(&url, "test", &data).await;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/settings/test-email — send a test email.
pub async fn test_email(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    let config = crate::email::get_smtp_config(&state.db)
        .await
        .ok_or(AppError::Validation(
            "SMTP not fully configured. Set host, from, and to email first.".into(),
        ))?;

    let data = serde_json::json!({
        "message": "Panoptikon email test — if you see this, email alerts are working!",
    });

    crate::email::send_alert_email(&config, "test", &data).await;

    Ok(StatusCode::NO_CONTENT)
}

/// Response for the netflow-status endpoint.
#[derive(Debug, Serialize)]
pub struct NetflowStatusResponse {
    pub enabled: bool,
    pub port: u16,
    pub flows_received: u64,
}

/// GET /api/v1/settings/netflow-status — return NetFlow collector status.
pub async fn netflow_status(State(state): State<AppState>) -> Json<NetflowStatusResponse> {
    Json(NetflowStatusResponse {
        enabled: state.config.scanner.netflow_enabled,
        port: state.config.scanner.netflow_port,
        flows_received: netflow::flows_received(),
    })
}

/// Response for the db-size endpoint.
#[derive(Debug, Serialize)]
pub struct DbSizeResponse {
    pub size_bytes: u64,
}

/// GET /api/v1/settings/db-size — return the current database file size.
pub async fn db_size(State(state): State<AppState>) -> Result<Json<DbSizeResponse>, AppError> {
    // Use SQLite's page_count * page_size to get the logical size.
    let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to get page_count: {e}");
            AppError::Internal(e.to_string())
        })?;
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to get page_size: {e}");
            AppError::Internal(e.to_string())
        })?;

    let size_bytes = (page_count * page_size) as u64;
    Ok(Json(DbSizeResponse { size_bytes }))
}

/// POST /api/v1/settings/vacuum — manually trigger a database VACUUM.
pub async fn vacuum(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    info!("Manual VACUUM requested");

    // Checkpoint WAL first.
    if let Err(e) = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&state.db)
        .await
    {
        error!("WAL checkpoint failed: {e}");
        return Err(AppError::Internal(format!("WAL checkpoint failed: {e}")));
    }

    // Run VACUUM.
    if let Err(e) = sqlx::query("VACUUM").execute(&state.db).await {
        error!("VACUUM failed: {e}");
        return Err(AppError::Internal(format!("VACUUM failed: {e}")));
    }

    // Update last_vacuum_at.
    let _ = sqlx::query(
        r#"INSERT INTO settings (key, value) VALUES ('last_vacuum_at', datetime('now'))
           ON CONFLICT(key) DO UPDATE SET value = datetime('now')"#,
    )
    .execute(&state.db)
    .await;

    info!("Manual VACUUM completed successfully");
    Ok(StatusCode::NO_CONTENT)
}

/// Cloudflare IDs have a fixed format, and an empty value clears one. Checked
/// before anything is saved; a stored value that is not sent is not checked.
fn validate_cloudflare_ids(body: &UpdateSettingsRequest) -> Result<(), AppError> {
    let is_account_id = |v: &str| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit());
    // The parser also takes other notations; Cloudflare uses the 36-character one.
    let is_tunnel_id = |v: &str| v.len() == 36 && uuid::Uuid::try_parse(v).is_ok();

    if let Some(v) = body.cloudflare_account_id.as_deref() {
        if !v.is_empty() && !is_account_id(v) {
            return Err(AppError::Validation(
                "Cloudflare account ID must be a 32-character hex string".into(),
            ));
        }
    }
    if let Some(v) = body.cloudflare_tunnel_id.as_deref() {
        if !v.is_empty() && !is_tunnel_id(v) {
            return Err(AppError::Validation(
                "Cloudflare tunnel ID must be a UUID".into(),
            ));
        }
    }
    Ok(())
}

/// Gateway API connection settings: admin only, validated before anything is saved.
async fn update_gateway_settings(
    state: &AppState,
    headers: &HeaderMap,
    body: &UpdateSettingsRequest,
) -> Result<(), AppError> {
    use crate::gateway_api as gw;
    let fields = [
        (gw::SETTING_URL, &body.gateway_api_url),
        (gw::SETTING_CLIENT_CERT, &body.gateway_api_client_cert_path),
        (gw::SETTING_CLIENT_KEY, &body.gateway_api_client_key_path),
        (gw::SETTING_CA_CERT, &body.gateway_api_ca_cert_path),
        (gw::SETTING_SERVER_PINS, &body.gateway_api_server_pins),
    ];
    if fields.iter().all(|(_, v)| v.is_none()) {
        return Ok(());
    }
    let user = super::auth::session_user(&state.db, headers).await?;
    if !user.as_ref().is_some_and(|u| u.is_admin()) {
        return Err(AppError::Forbidden(
            "only the admin role may change the gateway API connection".into(),
        ));
    }
    let mut updates = Vec::new();
    for (key, value) in fields {
        let Some(v) = value.as_deref().map(str::trim) else {
            continue;
        };
        let stored = match key {
            _ if v.is_empty() => String::new(),
            gw::SETTING_SERVER_PINS => {
                gw::parse_server_pins(v).map_err(AppError::Validation)?;
                let mut seen = std::collections::HashSet::new();
                v.split_whitespace()
                    .filter(|pin| seen.insert(*pin))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => {
                if key == gw::SETTING_URL {
                    gw::validate_url(v)
                } else {
                    gw::validate_path(v)
                }
                .map_err(AppError::Validation)?;
                v.trim_end_matches('/').to_string()
            }
        };
        updates.push((key, stored));
    }
    let mut tx = state.db.begin().await?;
    for (key, value) in updates {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    info!("Gateway API settings updated");
    Ok(())
}

/// Helper to upsert a key-value pair into the settings table.
async fn upsert_setting(state: &AppState, key: &str, value: &str) -> Result<(), AppError> {
    sqlx::query(
        r#"INSERT INTO settings (key, value) VALUES (?, ?)
           ON CONFLICT(key) DO UPDATE SET value = excluded.value"#,
    )
    .bind(key)
    .bind(value)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to save setting '{key}': {e}");
        AppError::Internal(e.to_string())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use axum::response::IntoResponse;

    fn ok<T>(result: Result<T, AppError>) -> T {
        match result {
            Ok(value) => value,
            Err(e) => panic!("settings request failed: {:?}", e.into_response().status()),
        }
    }

    async fn state_with_toml_interval(secs: u64) -> AppState {
        let pool = crate::db::init(":memory:").await.expect("DB init failed");
        let mut config = AppConfig::default();
        config.scanner.interval_seconds = secs;
        AppState::new(pool, config)
    }

    async fn patch_interval(
        state: &AppState,
        secs: u64,
    ) -> Result<Json<SettingsResponse>, AppError> {
        let body: UpdateSettingsRequest =
            serde_json::from_value(serde_json::json!({ "scan_interval_seconds": secs })).unwrap();
        update_settings(State(state.clone()), HeaderMap::new(), Json(body)).await
    }

    #[tokio::test]
    async fn settings_show_the_interval_the_scanner_uses() {
        let state = state_with_toml_interval(45).await;
        let scanner_interval = || async {
            crate::scanner::effective_scan_interval_secs(
                &state.db,
                state.config.scanner.interval_seconds,
            )
            .await
        };

        // Nothing saved yet: TOML value is the default for both.
        let shown = ok(get_settings(State(state.clone())).await).0;
        assert_eq!(shown.scan_interval_seconds, Some(45));
        assert_eq!(scanner_interval().await, 45);

        // Saved through the settings API: the scanner switches to it.
        let _ = ok(patch_interval(&state, 180).await);
        let shown = ok(get_settings(State(state.clone())).await).0;
        assert_eq!(shown.scan_interval_seconds, Some(180));
        assert_eq!(scanner_interval().await, 180);
    }

    #[tokio::test]
    async fn gateway_settings_are_admin_only_and_validated() {
        let state = state_with_toml_interval(60).await;
        let patch = |headers: HeaderMap, v: serde_json::Value| {
            let state = state.clone();
            async move {
                let body: UpdateSettingsRequest = serde_json::from_value(v).unwrap();
                update_settings(State(state), headers, Json(body)).await
            }
        };
        let with_session = |token: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                axum::http::header::COOKIE,
                format!("panoptikon_session={token}").parse().unwrap(),
            );
            h
        };
        sqlx::query("INSERT INTO users (id, username, password_hash, role) VALUES ('op', 'op', 'x', 'operator'), ('ro', 'ro', 'x', 'read-only')")
            .execute(&state.db)
            .await
            .unwrap();
        for (tok, uid) in [
            ("admin-tok", None),
            ("op-tok", Some("op")),
            ("ro-tok", Some("ro")),
        ] {
            sqlx::query("INSERT INTO sessions (token, expires_at, user_id) VALUES (?, datetime('now', '+3600 seconds'), ?)")
                .bind(tok)
                .bind(uid)
                .execute(&state.db)
                .await
                .unwrap();
        }
        let url = serde_json::json!({ "gateway_api_url": "https://gw.example.test:8443" });

        let r = patch(HeaderMap::new(), url.clone()).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))));
        let r = patch(with_session("op-tok"), url.clone()).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))));
        let r = patch(
            with_session("admin-tok"),
            serde_json::json!({ "gateway_api_url": "ftp://gw.example.test" }),
        )
        .await;
        assert!(matches!(r, Err(AppError::Validation(_))));
        let r = patch(
            with_session("admin-tok"),
            serde_json::json!({ "gateway_api_client_key_path": "client.key" }),
        )
        .await;
        assert!(matches!(r, Err(AppError::Validation(_))));

        let shown = ok(patch(
            with_session("admin-tok"),
            serde_json::json!({
                "gateway_api_url": "https://gw.example.test:8443/",
                "gateway_api_client_cert_path": "/etc/panoptikon/gateway/client.crt",
                "gateway_api_client_key_path": "/etc/panoptikon/gateway/client.key",
                "gateway_api_ca_cert_path": "/etc/panoptikon/gateway/ca.crt",
            }),
        )
        .await)
        .0;
        assert_eq!(
            shown.gateway_api_url.as_deref(),
            Some("https://gw.example.test:8443")
        );
        assert_eq!(
            shown.gateway_api_client_key_path.as_deref(),
            Some("/etc/panoptikon/gateway/client.key")
        );

        let first = "sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let second = "sha256/AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
        let pins = serde_json::json!({
            "gateway_api_server_pins": format!("  {first} \t {second}\n{first}  "),
        });
        for token in ["op-tok", "ro-tok"] {
            let result = patch(with_session(token), pins.clone()).await;
            assert!(matches!(result, Err(AppError::Forbidden(_))));
        }
        let shown = ok(get_settings(State(state.clone())).await).0;
        assert_eq!(shown.gateway_api_server_pins, None);

        let normalized = format!("{first}\n{second}");
        let shown = ok(patch(with_session("admin-tok"), pins).await).0;
        assert_eq!(
            shown.gateway_api_server_pins.as_deref(),
            Some(normalized.as_str())
        );

        // Other settings stay open to every session, as before.
        assert!(patch(
            HeaderMap::new(),
            serde_json::json!({ "scan_interval_seconds": 120 })
        )
        .await
        .is_ok());

        // Empty string clears.
        let shown = ok(patch(
            with_session("admin-tok"),
            serde_json::json!({ "gateway_api_url": "" }),
        )
        .await)
        .0;
        assert_eq!(shown.gateway_api_url, None);
    }

    #[tokio::test]
    async fn cloudflare_ids_are_validated_before_anything_is_saved() {
        const ACCOUNT: &str = "1a2b3c4d5e6f7890ABCDEF1234567890";
        const TUNNEL: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
        let state = state_with_toml_interval(60).await;
        let patch = |v: serde_json::Value| {
            let body: UpdateSettingsRequest = serde_json::from_value(v).unwrap();
            update_settings(State(state.clone()), HeaderMap::new(), Json(body))
        };

        let shown = ok(patch(serde_json::json!({
            "cloudflare_account_id": ACCOUNT,
            "cloudflare_tunnel_id": TUNNEL,
        }))
        .await)
        .0;
        assert_eq!(shown.cloudflare_account_id.as_deref(), Some(ACCOUNT));
        assert_eq!(shown.cloudflare_tunnel_id.as_deref(), Some(TUNNEL));

        let braced = format!("{{{TUNNEL}}}");
        let undashed = TUNNEL.replace('-', "");
        for (key, bad) in [
            ("cloudflare_account_id", "not-an-id"),
            ("cloudflare_account_id", &ACCOUNT[1..]),
            ("cloudflare_account_id", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            ("cloudflare_account_id", TUNNEL),
            ("cloudflare_account_id", " "),
            ("cloudflare_tunnel_id", "not-a-uuid"),
            ("cloudflare_tunnel_id", braced.as_str()),
            ("cloudflare_tunnel_id", undashed.as_str()),
        ] {
            let r = patch(serde_json::json!({ key: bad, "webhook_url": "http://e.test" })).await;
            assert!(matches!(r, Err(AppError::Validation(_))), "{key}: {bad}");
        }
        let shown = ok(get_settings(State(state.clone())).await).0;
        assert_eq!(shown.cloudflare_account_id.as_deref(), Some(ACCOUNT));
        assert_eq!(shown.cloudflare_tunnel_id.as_deref(), Some(TUNNEL));
        assert_eq!(shown.webhook_url, None);

        // A bad value from before the check does not block other fields, and
        // an empty value clears it.
        ok(upsert_setting(&state, "cloudflare_account_id", "not-an-id").await);
        let shown = ok(patch(serde_json::json!({ "cloudflare_tunnel_id": "" })).await).0;
        assert_eq!(shown.cloudflare_account_id.as_deref(), Some("not-an-id"));
        assert_eq!(shown.cloudflare_tunnel_id, None);
        let shown = ok(patch(serde_json::json!({ "cloudflare_account_id": "" })).await).0;
        assert_eq!(shown.cloudflare_account_id, None);
    }

    #[tokio::test]
    async fn invalid_scan_subnets_are_refused_before_anything_is_saved() {
        let state = state_with_toml_interval(60).await;
        let patch = |v: serde_json::Value| {
            let body: UpdateSettingsRequest = serde_json::from_value(v).unwrap();
            update_settings(State(state.clone()), HeaderMap::new(), Json(body))
        };

        let valid = "127.0.0.2/32, 10.0.0.0/20";
        let shown = ok(patch(serde_json::json!({ "scan_subnets": valid })).await).0;
        assert_eq!(shown.scan_subnets.as_deref(), Some(valid));

        for (entry, reason) in [
            ("nonsense", "Invalid subnet"),
            ("192.168.1.0", "Invalid subnet"),
            ("192.168.1.0/33", "Invalid subnet"),
            ("2001:db8::/120", "Invalid subnet"),
            ("10.0.0.0/8", "too large"),
            ("10.0.0.0/19", "too large"),
        ] {
            let result = patch(serde_json::json!({
                "webhook_url": "https://example.test/hook",
                "scan_interval_seconds": 77,
                "scan_subnets": format!("127.0.0.3/32, {entry}"),
            }))
            .await;
            match result {
                Err(AppError::Validation(message)) => {
                    assert!(message.contains(reason), "{message}");
                    assert!(message.contains(&format!("\"{entry}\"")), "{message}");
                }
                _ => panic!("{entry} was not refused as invalid"),
            }
            let shown = ok(get_settings(State(state.clone())).await).0;
            assert_eq!(shown.scan_subnets.as_deref(), Some(valid));
            assert_eq!(shown.scan_interval_seconds, Some(60));
            assert_eq!(shown.webhook_url, None);
        }
    }

    #[tokio::test]
    async fn settings_show_the_subnets_the_scanner_uses() {
        let pool = crate::db::init(":memory:").await.expect("DB init failed");
        let mut config = AppConfig::default();
        config.scanner.subnets = vec!["127.0.0.1/32".into(), "127.0.0.2/32".into()];
        let state = AppState::new(pool, config);

        // Stored before validation existed, or blank: the config file counts.
        for stored in ["10.0.0.0/8", "nonsense", ""] {
            ok(upsert_setting(&state, "scan_subnets", stored).await);
            let shown = ok(get_settings(State(state.clone())).await).0;
            assert_eq!(
                shown.scan_subnets.as_deref(),
                Some("127.0.0.1/32, 127.0.0.2/32"),
                "{stored:?}"
            );
        }
    }

    #[tokio::test]
    async fn interval_below_minimum_is_rejected_and_clamped() {
        let state = state_with_toml_interval(60).await;

        let rejected = patch_interval(&state, 5).await;
        assert!(matches!(rejected, Err(AppError::Validation(_))));

        // A legacy value below the minimum stored before validation existed.
        ok(upsert_setting(&state, "scan_interval_seconds", "3").await);
        let shown = ok(get_settings(State(state.clone())).await).0;
        assert_eq!(
            shown.scan_interval_seconds,
            Some(crate::scanner::MIN_SCAN_INTERVAL_SECS)
        );
        assert_eq!(
            crate::scanner::effective_scan_interval_secs(&state.db, 60).await,
            crate::scanner::MIN_SCAN_INTERVAL_SECS
        );
    }
}
