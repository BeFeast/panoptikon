//! MikroTik RouterOS API handler endpoints.
//!
//! These endpoints proxy requests to a MikroTik router via its REST API,
//! using cached responses to avoid redundant network calls.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use super::{audit, AppError, AppState};
use crate::mikrotik::client::{removed_fields, InvalidWrite, MikrotikClient};
use crate::mikrotik::types::{
    DhcpNetworkWriteRequest, DhcpServerWriteRequest, DhcpStaticLeaseWriteRequest,
    FirewallAddressListWriteRequest, FirewallFilterWriteRequest, FirewallMangleWriteRequest,
    FirewallNatWriteRequest, IpPoolWriteRequest, NetwatchWriteRequest, RoutingRuleWriteRequest,
    VlanWriteRequest,
};

// ── Helper: build a MikroTik client from DB settings ───────

async fn get_setting(state: &AppState, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

/// Try to construct a MikroTik client from saved settings.
/// Returns `None` if MikroTik is not configured or not enabled.
async fn mikrotik_client(state: &AppState) -> Option<MikrotikClient> {
    let enabled = get_setting(state, "mikrotik_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    if !enabled {
        return None;
    }

    let url = get_setting(state, "mikrotik_url").await?;
    let user = get_setting(state, "mikrotik_user")
        .await
        .unwrap_or_else(|| "admin".to_string());
    let password = get_setting(state, "mikrotik_password")
        .await
        .unwrap_or_default();

    Some(MikrotikClient::with_http(
        &url,
        &user,
        &password,
        state.mikrotik_http.clone(),
    ))
}

// ── Response types ─────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikStatusResponse {
    pub configured: bool,
    pub reachable: bool,
    pub version: Option<String>,
    pub uptime: Option<String>,
    pub cpu_load: Option<String>,
    pub total_memory: Option<String>,
    pub free_memory: Option<String>,
    pub board_name: Option<String>,
    pub architecture: Option<String>,
    pub platform: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikTestConnectionRequest {
    pub url: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikInterfaceResponse {
    pub name: String,
    pub iface_type: Option<String>,
    pub mac: Option<String>,
    pub ip_address: Option<String>,
    pub mtu: Option<String>,
    pub disabled: bool,
    pub running: bool,
    pub comment: Option<String>,
    pub tx_bytes: Option<String>,
    pub rx_bytes: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikRouteResponse {
    pub dst_address: String,
    pub gateway: Option<String>,
    pub distance: Option<String>,
    pub routing_table: Option<String>,
    pub active: bool,
    pub dynamic: bool,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikVlanResponse {
    pub id: Option<String>,
    pub vlan_id: Option<String>,
    pub name: Option<String>,
    pub interface: Option<String>,
    pub mtu: Option<String>,
}

/// An update keeps every field that is left out.
#[derive(Debug, Deserialize)]
pub struct MikrotikVlanUpdateRequest {
    pub vlan_id: Option<u16>,
    pub name: Option<String>,
    pub interface: Option<String>,
    pub mtu: Option<u16>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikVlanUpsertRequest {
    pub vlan_id: u16,
    pub name: String,
    pub interface: String,
    pub mtu: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDhcpLeaseResponse {
    pub address: String,
    pub mac_address: Option<String>,
    pub host_name: Option<String>,
    pub status: Option<String>,
    pub expires_after: Option<String>,
    pub server: Option<String>,
    pub dynamic: bool,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikCreateDhcpStaticRequest {
    pub address: String,
    pub mac_address: String,
    pub comment: Option<String>,
}

// ── DHCP Server Pool Configuration types ────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDhcpServerResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub interface: Option<String>,
    pub address_pool: Option<String>,
    pub lease_time: Option<String>,
    pub disabled: bool,
    pub authoritative: Option<String>,
    pub dynamic: bool,
    pub invalid: bool,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikUpdateDhcpServerRequest {
    pub lease_time: Option<String>,
    pub address_pool: Option<String>,
    pub disabled: Option<bool>,
    pub authoritative: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDhcpNetworkResponse {
    pub id: Option<String>,
    pub address: Option<String>,
    pub gateway: Option<String>,
    pub dns_server: Option<String>,
    pub domain: Option<String>,
    pub ntp_server: Option<String>,
    pub comment: Option<String>,
    pub dynamic: bool,
}

/// An update keeps every field that is left out. A new entry needs `address`.
#[derive(Debug, Deserialize)]
pub struct MikrotikDhcpNetworkRequest {
    pub address: Option<String>,
    pub gateway: Option<String>,
    pub dns_server: Option<String>,
    pub domain: Option<String>,
    pub ntp_server: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikIpPoolResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub ranges: Option<String>,
    pub comment: Option<String>,
    pub dynamic: bool,
}

/// An update keeps every field that is left out. A new entry needs `name` and `ranges`.
#[derive(Debug, Deserialize)]
pub struct MikrotikIpPoolRequest {
    pub name: Option<String>,
    pub ranges: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDhcpLogEntry {
    pub id: Option<String>,
    pub time: Option<String>,
    pub topics: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikFirewallResponse {
    pub filter_rules: Vec<MikrotikFirewallRule>,
    pub nat_rules: Vec<MikrotikNatRule>,
    pub address_lists: Vec<MikrotikAddressListEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikFirewallRule {
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub src_port: Option<String>,
    pub dst_port: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: bool,
    pub bytes: Option<String>,
    pub packets: Option<String>,
    pub time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MoveFilterRequest {
    pub id: String,
    pub destination: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikNatRule {
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub dst_port: Option<String>,
    pub to_addresses: Option<String>,
    pub to_ports: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikAddressListEntry {
    pub id: Option<String>,
    pub list: Option<String>,
    pub address: Option<String>,
    pub comment: Option<String>,
    pub disabled: bool,
    pub dynamic: bool,
}

/// An update keeps every field that is left out. A new entry needs `chain` and `action`.
#[derive(Debug, Deserialize)]
pub struct MikrotikFirewallFilterRequest {
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub src_port: Option<String>,
    pub dst_port: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<bool>,
    pub time: Option<String>,
}

/// An update keeps every field that is left out. A new entry needs `chain` and `action`.
#[derive(Debug, Deserialize)]
pub struct MikrotikFirewallNatRequest {
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub dst_port: Option<String>,
    pub to_addresses: Option<String>,
    pub to_ports: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikToggleRequest {
    pub disabled: bool,
}

/// An update keeps every field that is left out. A new entry needs `list` and `address`.
#[derive(Debug, Deserialize)]
pub struct MikrotikAddressListRequest {
    pub list: Option<String>,
    pub address: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDnsResponse {
    pub servers: Vec<String>,
    pub allow_remote_requests: bool,
    pub cache_size: Option<String>,
    pub cache_used: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikWireguardResponse {
    pub interfaces: Vec<MikrotikWgInterface>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikWgInterface {
    pub name: String,
    pub listen_port: Option<String>,
    pub public_key: Option<String>,
    pub mtu: Option<String>,
    pub disabled: bool,
    pub running: bool,
    pub peers: Vec<MikrotikWgPeer>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikWgPeer {
    pub public_key: Option<String>,
    pub endpoint: Option<String>,
    pub allowed_address: Option<String>,
    pub rx: Option<String>,
    pub tx: Option<String>,
    pub last_handshake: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

// ── Helpers ────────────────────────────────────────────────

fn is_true(val: &Option<String>) -> bool {
    val.as_deref() == Some("true")
}

/// Reject a new entry without a value that it needs.
pub(super) fn require(fields: &[(&str, Option<&str>)]) -> Result<(), AppError> {
    match fields
        .iter()
        .find(|(_, value)| value.is_none_or(|v| v.trim().is_empty()))
    {
        Some((name, _)) => Err(AppError::Validation(format!("{name} is required"))),
        None => Ok(()),
    }
}

/// A refusal by our own client is a validation error, anything else came from
/// the router.
pub(super) fn write_error(e: anyhow::Error) -> AppError {
    if e.is::<InvalidWrite>() {
        AppError::Validation(e.to_string())
    } else {
        AppError::BadGateway(e.to_string())
    }
}

/// The audit entry of an update, with the names of the fields that it removes.
/// An update that is not valid is refused here, before it is logged.
pub(super) fn update_command<B: Serialize>(
    menu: &str,
    id: &str,
    req: &B,
) -> Result<String, AppError> {
    let removed = removed_fields(menu, req).map_err(write_error)?;
    Ok(if removed.is_empty() {
        format!("PATCH {menu}/{id}")
    } else {
        format!("PATCH {menu}/{id} remove={}", removed.join(","))
    })
}

fn validate_vlan(vlan_id: Option<u16>, mtu: Option<u16>) -> Result<(), AppError> {
    if vlan_id.is_some_and(|id| !(1..=4094).contains(&id)) {
        return Err(AppError::Validation(
            "VLAN ID must be between 1 and 4094".into(),
        ));
    }
    if mtu == Some(0) {
        return Err(AppError::Validation("MTU must be greater than 0".into()));
    }
    Ok(())
}

// ── Endpoints ──────────────────────────────────────────────

/// POST /api/v1/mikrotik/test-connection
///
/// Tests connectivity using request body values first (unsaved form fields),
/// then falls back to saved settings for omitted fields.
pub async fn test_connection(
    State(state): State<AppState>,
    Json(body): Json<MikrotikTestConnectionRequest>,
) -> Result<Json<MikrotikStatusResponse>, AppError> {
    let url = body
        .url
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string())
        .or(get_setting(&state, "mikrotik_url").await);

    let Some(url) = url else {
        return Ok(Json(MikrotikStatusResponse {
            configured: false,
            reachable: false,
            version: None,
            uptime: None,
            cpu_load: None,
            total_memory: None,
            free_memory: None,
            board_name: None,
            architecture: None,
            platform: None,
        }));
    };

    let user = body
        .user
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string())
        .or(get_setting(&state, "mikrotik_user").await)
        .unwrap_or_else(|| "admin".to_string());

    let password = match body.password {
        Some(password) => password,
        None => get_setting(&state, "mikrotik_password")
            .await
            .unwrap_or_default(),
    };

    let client = MikrotikClient::with_http(&url, &user, &password, state.mikrotik_http.clone());

    match client.system_resource().await {
        Ok(res) => Ok(Json(MikrotikStatusResponse {
            configured: true,
            reachable: true,
            version: res.version,
            uptime: res.uptime,
            cpu_load: res.cpu_load,
            total_memory: res.total_memory,
            free_memory: res.free_memory,
            board_name: res.board_name,
            architecture: res.architecture,
            platform: res.platform,
        })),
        Err(e) => {
            tracing::warn!("MikroTik test connection failed: {e}");
            Ok(Json(MikrotikStatusResponse {
                configured: true,
                reachable: false,
                version: None,
                uptime: None,
                cpu_load: None,
                total_memory: None,
                free_memory: None,
                board_name: None,
                architecture: None,
                platform: None,
            }))
        }
    }
}

/// GET /api/v1/mikrotik/status
pub async fn status(
    State(state): State<AppState>,
) -> Result<Json<MikrotikStatusResponse>, AppError> {
    let Some(client) = mikrotik_client(&state).await else {
        return Ok(Json(MikrotikStatusResponse {
            configured: false,
            reachable: false,
            version: None,
            uptime: None,
            cpu_load: None,
            total_memory: None,
            free_memory: None,
            board_name: None,
            architecture: None,
            platform: None,
        }));
    };

    // Check cache first
    if let Some(cached) = state.mikrotik_cache.get("status") {
        if let Ok(resp) = serde_json::from_value::<MikrotikStatusResponse>(cached) {
            return Ok(Json(resp));
        }
    }

    match client.system_resource().await {
        Ok(res) => {
            let resp = MikrotikStatusResponse {
                configured: true,
                reachable: true,
                version: res.version,
                uptime: res.uptime,
                cpu_load: res.cpu_load,
                total_memory: res.total_memory,
                free_memory: res.free_memory,
                board_name: res.board_name,
                architecture: res.architecture,
                platform: res.platform,
            };
            if let Ok(val) = serde_json::to_value(&resp) {
                state.mikrotik_cache.set("status".into(), val);
            }
            Ok(Json(resp))
        }
        Err(e) => {
            tracing::warn!("MikroTik status check failed: {e}");
            Ok(Json(MikrotikStatusResponse {
                configured: true,
                reachable: false,
                version: None,
                uptime: None,
                cpu_load: None,
                total_memory: None,
                free_memory: None,
                board_name: None,
                architecture: None,
                platform: None,
            }))
        }
    }
}

/// GET /api/v1/mikrotik/interfaces
pub async fn interfaces(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikInterfaceResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("interfaces") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let ifaces = client.interfaces().await.map_err(|e| {
        tracing::error!("MikroTik interfaces error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    // Fetch IP addresses to join onto interfaces
    let addrs = client.ip_addresses().await.unwrap_or_default();

    let result: Vec<MikrotikInterfaceResponse> = ifaces
        .into_iter()
        .map(|iface| {
            let name = iface.name.clone().unwrap_or_default();
            let ip = addrs
                .iter()
                .find(|a| a.interface.as_deref() == Some(&name))
                .and_then(|a| a.address.clone());
            MikrotikInterfaceResponse {
                name,
                iface_type: iface.iface_type,
                mac: iface.mac_address,
                ip_address: ip,
                mtu: iface.mtu,
                disabled: is_true(&iface.disabled),
                running: is_true(&iface.running),
                comment: iface.comment,
                tx_bytes: iface.tx_byte,
                rx_bytes: iface.rx_byte,
            }
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("interfaces".into(), val);
    }
    Ok(Json(result))
}

/// GET /api/v1/mikrotik/vlans
pub async fn vlans(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikVlanResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("vlans") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let vlans = client.vlans().await.map_err(|e| {
        tracing::error!("MikroTik VLAN list error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikVlanResponse> = vlans
        .into_iter()
        .map(|vlan| MikrotikVlanResponse {
            id: vlan.id,
            vlan_id: vlan.vlan_id,
            name: vlan.name,
            interface: vlan.interface,
            mtu: vlan.mtu,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("vlans".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/vlans
pub async fn create_vlan(
    State(state): State<AppState>,
    Json(body): Json<MikrotikVlanUpsertRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("VLAN name", Some(body.name.as_str())),
        ("Interface", Some(body.interface.as_str())),
    ])?;
    validate_vlan(Some(body.vlan_id), body.mtu)?;

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = VlanWriteRequest {
        name: Some(body.name),
        interface: Some(body.interface),
        vlan_id: Some(body.vlan_id.to_string()),
        mtu: body.mtu.map(|v| v.to_string()),
    };

    client.create_vlan(&req).await.map_err(|e| {
        tracing::error!("MikroTik VLAN create error: {e}");
        write_error(e)
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// PUT /api/v1/mikrotik/vlans/:id
pub async fn update_vlan(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikVlanUpdateRequest>,
) -> Result<StatusCode, AppError> {
    validate_vlan(body.vlan_id, body.mtu)?;
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("VLAN ID parameter is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = VlanWriteRequest {
        name: body.name,
        interface: body.interface,
        vlan_id: body.vlan_id.map(|v| v.to_string()),
        mtu: body.mtu.map(|v| v.to_string()),
    };

    client.update_vlan(id, &req).await.map_err(|e| {
        tracing::error!("MikroTik VLAN update error: {e}");
        write_error(e)
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/mikrotik/vlans/:id
pub async fn delete_vlan(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("VLAN ID parameter is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    client.delete_vlan(id).await.map_err(|e| {
        tracing::error!("MikroTik VLAN delete error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/v1/mikrotik/routes
pub async fn routes(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikRouteResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("routes") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let routes = client.ip_routes().await.map_err(|e| {
        tracing::error!("MikroTik routes error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikRouteResponse> = routes
        .into_iter()
        .map(|r| MikrotikRouteResponse {
            dst_address: r.dst_address.unwrap_or_default(),
            gateway: r.gateway,
            distance: r.distance,
            routing_table: r.routing_table,
            active: is_true(&r.active),
            dynamic: is_true(&r.dynamic),
            disabled: is_true(&r.disabled),
            comment: r.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("routes".into(), val);
    }
    Ok(Json(result))
}

/// GET /api/v1/mikrotik/dhcp-leases
pub async fn dhcp_leases(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikDhcpLeaseResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("dhcp-leases") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let leases = client.dhcp_leases().await.map_err(|e| {
        tracing::error!("MikroTik DHCP leases error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikDhcpLeaseResponse> = leases
        .into_iter()
        .map(|l| MikrotikDhcpLeaseResponse {
            address: l.address.unwrap_or_default(),
            mac_address: l.mac_address,
            host_name: l.host_name,
            status: l.status,
            expires_after: l.expires_after,
            server: l.server,
            dynamic: is_true(&l.dynamic),
            disabled: is_true(&l.disabled),
            comment: l.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dhcp-leases".into(), val);
    }
    Ok(Json(result))
}

/// GET /api/v1/mikrotik/firewall
pub async fn firewall(
    State(state): State<AppState>,
) -> Result<Json<MikrotikFirewallResponse>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("firewall") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let filter = client.firewall_filter().await.unwrap_or_default();
    let nat = client.firewall_nat().await.unwrap_or_default();
    let addr_list = client.firewall_address_list().await.unwrap_or_default();

    let filter_rules: Vec<MikrotikFirewallRule> = filter
        .into_iter()
        .map(|f| MikrotikFirewallRule {
            id: f.id,
            chain: f.chain,
            action: f.action,
            protocol: f.protocol,
            src_address: f.src_address,
            dst_address: f.dst_address,
            src_port: f.src_port,
            dst_port: f.dst_port,
            in_interface: f.in_interface,
            out_interface: f.out_interface,
            comment: f.comment,
            disabled: is_true(&f.disabled),
            bytes: f.bytes,
            packets: f.packets,
            time: f.time,
        })
        .collect();

    let nat_rules: Vec<MikrotikNatRule> = nat
        .into_iter()
        .map(|n| MikrotikNatRule {
            id: n.id,
            chain: n.chain,
            action: n.action,
            protocol: n.protocol,
            src_address: n.src_address,
            dst_address: n.dst_address,
            dst_port: n.dst_port,
            to_addresses: n.to_addresses,
            to_ports: n.to_ports,
            in_interface: n.in_interface,
            out_interface: n.out_interface,
            comment: n.comment,
            disabled: is_true(&n.disabled),
        })
        .collect();

    let address_lists: Vec<MikrotikAddressListEntry> = addr_list
        .into_iter()
        .map(|a| MikrotikAddressListEntry {
            id: a.id,
            list: a.list,
            address: a.address,
            comment: a.comment,
            disabled: is_true(&a.disabled),
            dynamic: is_true(&a.dynamic),
        })
        .collect();

    let result = MikrotikFirewallResponse {
        filter_rules,
        nat_rules,
        address_lists,
    };

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("firewall".into(), val);
    }
    Ok(Json(result))
}

/// GET /api/v1/mikrotik/dns
pub async fn dns(State(state): State<AppState>) -> Result<Json<MikrotikDnsResponse>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("dns") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let dns = client.dns().await.map_err(|e| {
        tracing::error!("MikroTik DNS error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let servers: Vec<String> = dns
        .servers
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let result = MikrotikDnsResponse {
        servers,
        allow_remote_requests: is_true(&dns.allow_remote_requests),
        cache_size: dns.cache_size,
        cache_used: dns.cache_used,
    };

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dns".into(), val);
    }
    Ok(Json(result))
}

/// GET /api/v1/mikrotik/wireguard
pub async fn wireguard(
    State(state): State<AppState>,
) -> Result<Json<MikrotikWireguardResponse>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("wireguard") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    // WireGuard may not be available on all RouterOS installations.
    // Gracefully return empty if the endpoint fails.
    let wg_ifaces = client.wireguard_interfaces().await.unwrap_or_default();
    let wg_peers = client.wireguard_peers().await.unwrap_or_default();

    let interfaces: Vec<MikrotikWgInterface> = wg_ifaces
        .into_iter()
        .map(|iface| {
            let name = iface.name.clone().unwrap_or_default();
            let peers: Vec<MikrotikWgPeer> = wg_peers
                .iter()
                .filter(|p| p.interface.as_deref() == Some(&name))
                .map(|p| {
                    let endpoint = match (&p.current_endpoint_address, &p.current_endpoint_port) {
                        (Some(addr), Some(port)) => Some(format!("{addr}:{port}")),
                        (Some(addr), None) => Some(addr.clone()),
                        _ => None,
                    };
                    MikrotikWgPeer {
                        public_key: p.public_key.clone(),
                        endpoint,
                        allowed_address: p.allowed_address.clone(),
                        rx: p.rx.clone(),
                        tx: p.tx.clone(),
                        last_handshake: p.last_handshake.clone(),
                        disabled: is_true(&p.disabled),
                        comment: p.comment.clone(),
                    }
                })
                .collect();

            MikrotikWgInterface {
                name,
                listen_port: iface.listen_port,
                public_key: iface.public_key,
                mtu: iface.mtu,
                disabled: is_true(&iface.disabled),
                running: is_true(&iface.running),
                peers,
            }
        })
        .collect();

    let result = MikrotikWireguardResponse { interfaces };

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("wireguard".into(), val);
    }
    Ok(Json(result))
}

// ── Firewall Filter CRUD ──────────────────────────────────

fn to_filter_write(body: &MikrotikFirewallFilterRequest) -> FirewallFilterWriteRequest {
    FirewallFilterWriteRequest {
        chain: body.chain.clone(),
        action: body.action.clone(),
        protocol: body.protocol.clone(),
        src_address: body.src_address.clone(),
        dst_address: body.dst_address.clone(),
        src_port: body.src_port.clone(),
        dst_port: body.dst_port.clone(),
        in_interface: body.in_interface.clone(),
        out_interface: body.out_interface.clone(),
        comment: body.comment.clone(),
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
        time: body.time.clone(),
    }
}

/// POST /api/v1/mikrotik/firewall/filter
pub async fn create_firewall_filter(
    State(state): State<AppState>,
    Json(body): Json<MikrotikFirewallFilterRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("Chain", body.chain.as_deref()),
        ("Action", body.action.as_deref()),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = to_filter_write(&body);
    let desc = format!(
        "Create MikroTik filter rule: chain={} action={}",
        body.chain.as_deref().unwrap_or_default(),
        body.action.as_deref().unwrap_or_default()
    );
    let cmds = vec![format!(
        "PUT /ip/firewall/filter chain={}",
        body.chain.as_deref().unwrap_or_default()
    )];

    match client.create_firewall_filter(&req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_filter_create", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_filter_create",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall filter create error: {e}");
            Err(write_error(e))
        }
    }
}

/// PATCH /api/v1/mikrotik/firewall/filter/:id
pub async fn update_firewall_filter(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikFirewallFilterRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Filter rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = to_filter_write(&body);
    let desc = format!("Update MikroTik filter rule {id}");
    let cmds = vec![update_command("/ip/firewall/filter", id, &req)?];

    match client.update_firewall_filter(id, &req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_filter_update", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_filter_update",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall filter update error: {e}");
            Err(write_error(e))
        }
    }
}

/// DELETE /api/v1/mikrotik/firewall/filter/:id
pub async fn delete_firewall_filter(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Filter rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let desc = format!("Delete MikroTik filter rule {id}");
    let cmds = vec![format!("DELETE /ip/firewall/filter/{id}")];

    match client.delete_firewall_filter(id).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_filter_delete", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_filter_delete",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall filter delete error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

/// POST /api/v1/mikrotik/firewall/filter/:id/toggle
pub async fn toggle_firewall_filter(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikToggleRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Filter rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let label = if body.disabled { "disable" } else { "enable" };
    let desc = format!("{label} MikroTik filter rule {id}");
    let cmds = vec![format!(
        "PATCH /ip/firewall/filter/{id} disabled={}",
        body.disabled
    )];

    match client.toggle_firewall_filter(id, body.disabled).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_filter_toggle", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_filter_toggle",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall filter toggle error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

/// POST /api/v1/mikrotik/firewall/filter/move
pub async fn move_filter(
    State(state): State<AppState>,
    Json(body): Json<MoveFilterRequest>,
) -> Result<StatusCode, AppError> {
    if body.id.is_empty() {
        return Err(AppError::Validation("Filter rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let dest_label = body.destination.as_deref().unwrap_or("end");
    let desc = format!("move MikroTik filter rule {} before {dest_label}", body.id);
    let cmds = vec![format!(
        "POST /ip/firewall/filter/move .id={} destination={dest_label}",
        body.id
    )];

    let req = crate::mikrotik::types::FirewallFilterMoveRequest {
        id: body.id.clone(),
        destination: body.destination.clone(),
    };

    match client.move_firewall_filter(&req).await {
        Ok(()) => {
            state.mikrotik_cache.clear();
            audit::log_success(&state.db, "mikrotik_firewall_filter_move", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_filter_move",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall filter move error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

// ── Firewall NAT CRUD ─────────────────────────────────────

fn to_nat_write(body: &MikrotikFirewallNatRequest) -> FirewallNatWriteRequest {
    FirewallNatWriteRequest {
        chain: body.chain.clone(),
        action: body.action.clone(),
        protocol: body.protocol.clone(),
        src_address: body.src_address.clone(),
        dst_address: body.dst_address.clone(),
        dst_port: body.dst_port.clone(),
        to_addresses: body.to_addresses.clone(),
        to_ports: body.to_ports.clone(),
        in_interface: body.in_interface.clone(),
        out_interface: body.out_interface.clone(),
        comment: body.comment.clone(),
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
    }
}

/// POST /api/v1/mikrotik/firewall/nat
pub async fn create_firewall_nat(
    State(state): State<AppState>,
    Json(body): Json<MikrotikFirewallNatRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("Chain", body.chain.as_deref()),
        ("Action", body.action.as_deref()),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = to_nat_write(&body);
    let desc = format!(
        "Create MikroTik NAT rule: chain={} action={}",
        body.chain.as_deref().unwrap_or_default(),
        body.action.as_deref().unwrap_or_default()
    );
    let cmds = vec![format!(
        "PUT /ip/firewall/nat chain={}",
        body.chain.as_deref().unwrap_or_default()
    )];

    match client.create_firewall_nat(&req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_nat_create", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_nat_create",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall NAT create error: {e}");
            Err(write_error(e))
        }
    }
}

/// PATCH /api/v1/mikrotik/firewall/nat/:id
pub async fn update_firewall_nat(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikFirewallNatRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("NAT rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = to_nat_write(&body);
    let desc = format!("Update MikroTik NAT rule {id}");
    let cmds = vec![update_command("/ip/firewall/nat", id, &req)?];

    match client.update_firewall_nat(id, &req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_nat_update", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_nat_update",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall NAT update error: {e}");
            Err(write_error(e))
        }
    }
}

/// DELETE /api/v1/mikrotik/firewall/nat/:id
pub async fn delete_firewall_nat(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("NAT rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let desc = format!("Delete MikroTik NAT rule {id}");
    let cmds = vec![format!("DELETE /ip/firewall/nat/{id}")];

    match client.delete_firewall_nat(id).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_nat_delete", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_nat_delete",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall NAT delete error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

/// POST /api/v1/mikrotik/firewall/nat/:id/toggle
pub async fn toggle_firewall_nat(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikToggleRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("NAT rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let label = if body.disabled { "disable" } else { "enable" };
    let desc = format!("{label} MikroTik NAT rule {id}");
    let cmds = vec![format!(
        "PATCH /ip/firewall/nat/{id} disabled={}",
        body.disabled
    )];

    match client.toggle_firewall_nat(id, body.disabled).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_firewall_nat_toggle", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_nat_toggle",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik firewall NAT toggle error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

// ── Address List CRUD ─────────────────────────────────────

/// POST /api/v1/mikrotik/firewall/address-list
pub async fn create_address_list(
    State(state): State<AppState>,
    Json(body): Json<MikrotikAddressListRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("List name", body.list.as_deref()),
        ("Address", body.address.as_deref()),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = FirewallAddressListWriteRequest {
        list: body.list.clone(),
        address: body.address.clone(),
        comment: body.comment.clone(),
        disabled: None,
    };

    let desc = format!(
        "Add {} to MikroTik address list '{}'",
        body.address.as_deref().unwrap_or_default(),
        body.list.as_deref().unwrap_or_default()
    );
    let cmds = vec![format!(
        "PUT /ip/firewall/address-list list={} address={}",
        body.list.as_deref().unwrap_or_default(),
        body.address.as_deref().unwrap_or_default()
    )];

    match client.create_firewall_address_list(&req).await {
        Ok(()) => {
            audit::log_success(
                &state.db,
                "mikrotik_firewall_address_list_create",
                &desc,
                &cmds,
            )
            .await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_address_list_create",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik address list create error: {e}");
            Err(write_error(e))
        }
    }
}

/// PATCH /api/v1/mikrotik/firewall/address-list/:id
pub async fn update_address_list(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikAddressListRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation(
            "Address list entry ID is required".into(),
        ));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = FirewallAddressListWriteRequest {
        list: body.list.clone(),
        address: body.address.clone(),
        comment: body.comment.clone(),
        disabled: None,
    };

    let desc = format!("Update MikroTik address list entry {id}");
    let cmds = vec![update_command("/ip/firewall/address-list", id, &req)?];

    match client.update_firewall_address_list(id, &req).await {
        Ok(()) => {
            audit::log_success(
                &state.db,
                "mikrotik_firewall_address_list_update",
                &desc,
                &cmds,
            )
            .await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_address_list_update",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik address list update error: {e}");
            Err(write_error(e))
        }
    }
}

/// POST /api/v1/mikrotik/firewall/address-list/:id/toggle
pub async fn toggle_address_list(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikToggleRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation(
            "Address list entry ID is required".into(),
        ));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let label = if body.disabled { "disable" } else { "enable" };
    let desc = format!("{label} MikroTik address list entry {id}");
    let cmds = vec![format!(
        "PATCH /ip/firewall/address-list/{id} disabled={}",
        body.disabled
    )];

    match client.toggle_firewall_address_list(id, body.disabled).await {
        Ok(()) => {
            audit::log_success(
                &state.db,
                "mikrotik_firewall_address_list_toggle",
                &desc,
                &cmds,
            )
            .await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_address_list_toggle",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik address list toggle error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

/// DELETE /api/v1/mikrotik/firewall/address-list/:id
pub async fn delete_address_list(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation(
            "Address list entry ID is required".into(),
        ));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let desc = format!("Delete MikroTik address list entry {id}");
    let cmds = vec![format!("DELETE /ip/firewall/address-list/{id}")];

    match client.delete_firewall_address_list(id).await {
        Ok(()) => {
            audit::log_success(
                &state.db,
                "mikrotik_firewall_address_list_delete",
                &desc,
                &cmds,
            )
            .await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_firewall_address_list_delete",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik address list delete error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

/// POST /api/v1/mikrotik/dhcp-static-mappings
pub async fn create_dhcp_static_mapping(
    State(state): State<AppState>,
    Json(body): Json<MikrotikCreateDhcpStaticRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("Address", Some(body.address.as_str())),
        ("MAC address", Some(body.mac_address.as_str())),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = DhcpStaticLeaseWriteRequest {
        address: body.address.clone(),
        mac_address: body.mac_address.clone(),
        comment: body.comment.clone(),
    };

    let desc = format!(
        "Create MikroTik static DHCP mapping: {} -> {}",
        body.mac_address, body.address
    );
    let cmds = vec![format!(
        "PUT /ip/dhcp-server/lease address={} mac-address={}",
        body.address, body.mac_address
    )];

    match client.create_dhcp_static_lease(&req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_static_create", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_dhcp_static_create", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik DHCP static mapping create error: {e}");
            Err(write_error(e))
        }
    }
}

/// DELETE /api/v1/mikrotik/dhcp-leases/:id
pub async fn delete_dhcp_lease(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("DHCP lease ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let desc = format!("Delete MikroTik DHCP lease {id}");
    let cmds = vec![format!("DELETE /ip/dhcp-server/lease/{id}")];

    match client.delete_dhcp_lease(id).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_lease_delete", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_dhcp_lease_delete", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik DHCP lease delete error: {e}");
            Err(AppError::BadGateway(msg))
        }
    }
}

// ── DHCP Server Pool Configuration ────────────────────────

/// GET /api/v1/mikrotik/dhcp/servers
pub async fn dhcp_servers(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikDhcpServerResponse>>, StatusCode> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    if let Some(cached) = state.mikrotik_cache.get("dhcp-servers") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let servers = client.dhcp_servers().await.map_err(|e| {
        tracing::error!("MikroTik DHCP servers error: {e}");
        StatusCode::BAD_GATEWAY
    })?;

    let result: Vec<MikrotikDhcpServerResponse> = servers
        .into_iter()
        .map(|s| MikrotikDhcpServerResponse {
            id: s.id,
            name: s.name,
            interface: s.interface,
            address_pool: s.address_pool,
            lease_time: s.lease_time,
            disabled: is_true(&s.disabled),
            authoritative: s.authoritative,
            dynamic: is_true(&s.dynamic),
            invalid: is_true(&s.invalid),
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dhcp-servers".into(), val);
    }
    Ok(Json(result))
}

/// PATCH /api/v1/mikrotik/dhcp/servers/:id
pub async fn update_dhcp_server(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikUpdateDhcpServerRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Entry ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = DhcpServerWriteRequest {
        name: None,
        interface: None,
        address_pool: body.address_pool.clone(),
        lease_time: body.lease_time.clone(),
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
        authoritative: body.authoritative.clone(),
    };

    let desc = format!("Update MikroTik DHCP server {id}");
    let cmds = vec![update_command("/ip/dhcp-server", id, &req)?];

    match client.update_dhcp_server(id, &req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_server_update", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_dhcp_server_update", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik DHCP server update error: {e}");
            Err(write_error(e))
        }
    }
}

/// GET /api/v1/mikrotik/dhcp/networks
pub async fn dhcp_networks(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikDhcpNetworkResponse>>, StatusCode> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    if let Some(cached) = state.mikrotik_cache.get("dhcp-networks") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let networks = client.dhcp_networks().await.map_err(|e| {
        tracing::error!("MikroTik DHCP networks error: {e}");
        StatusCode::BAD_GATEWAY
    })?;

    let result: Vec<MikrotikDhcpNetworkResponse> = networks
        .into_iter()
        .map(|n| MikrotikDhcpNetworkResponse {
            id: n.id,
            address: n.address,
            gateway: n.gateway,
            dns_server: n.dns_server,
            domain: n.domain,
            ntp_server: n.ntp_server,
            comment: n.comment,
            dynamic: is_true(&n.dynamic),
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dhcp-networks".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/dhcp/networks
pub async fn create_dhcp_network(
    State(state): State<AppState>,
    Json(body): Json<MikrotikDhcpNetworkRequest>,
) -> Result<StatusCode, AppError> {
    require(&[("Network address", body.address.as_deref())])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = DhcpNetworkWriteRequest {
        address: body.address.clone(),
        gateway: body.gateway.clone(),
        dns_server: body.dns_server.clone(),
        domain: body.domain.clone(),
        ntp_server: body.ntp_server.clone(),
        comment: body.comment.clone(),
    };

    let desc = format!(
        "Create MikroTik DHCP network: {}",
        body.address.as_deref().unwrap_or_default()
    );
    let cmds = vec![format!(
        "PUT /ip/dhcp-server/network address={}",
        body.address.as_deref().unwrap_or_default()
    )];

    match client.create_dhcp_network(&req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_network_create", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_dhcp_network_create",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik DHCP network create error: {e}");
            Err(write_error(e))
        }
    }
}

/// PATCH /api/v1/mikrotik/dhcp/networks/:id
pub async fn update_dhcp_network(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikDhcpNetworkRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Entry ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = DhcpNetworkWriteRequest {
        address: body.address.clone(),
        gateway: body.gateway.clone(),
        dns_server: body.dns_server.clone(),
        domain: body.domain.clone(),
        ntp_server: body.ntp_server.clone(),
        comment: body.comment.clone(),
    };

    let desc = format!("Update MikroTik DHCP network {id}");
    let cmds = vec![update_command("/ip/dhcp-server/network", id, &req)?];

    match client.update_dhcp_network(id, &req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_network_update", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_dhcp_network_update",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik DHCP network update error: {e}");
            Err(write_error(e))
        }
    }
}

/// DELETE /api/v1/mikrotik/dhcp/networks/:id
pub async fn delete_dhcp_network(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, StatusCode> {
    let id = id.trim();
    if id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let desc = format!("Delete MikroTik DHCP network {id}");
    let cmds = vec![format!("DELETE /ip/dhcp-server/network/{id}")];

    match client.delete_dhcp_network(id).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_dhcp_network_delete", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(
                &state.db,
                "mikrotik_dhcp_network_delete",
                &desc,
                &cmds,
                &msg,
            )
            .await;
            tracing::error!("MikroTik DHCP network delete error: {e}");
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

/// GET /api/v1/mikrotik/dhcp/pools
pub async fn dhcp_pools(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikIpPoolResponse>>, StatusCode> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    if let Some(cached) = state.mikrotik_cache.get("dhcp-pools") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let pools = client.ip_pools().await.map_err(|e| {
        tracing::error!("MikroTik IP pools error: {e}");
        StatusCode::BAD_GATEWAY
    })?;

    let result: Vec<MikrotikIpPoolResponse> = pools
        .into_iter()
        .map(|p| MikrotikIpPoolResponse {
            id: p.id,
            name: p.name,
            ranges: p.ranges,
            comment: p.comment,
            dynamic: is_true(&p.dynamic),
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dhcp-pools".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/dhcp/pools
pub async fn create_dhcp_pool(
    State(state): State<AppState>,
    Json(body): Json<MikrotikIpPoolRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("Pool name", body.name.as_deref()),
        ("IP ranges", body.ranges.as_deref()),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = IpPoolWriteRequest {
        name: body.name.clone(),
        ranges: body.ranges.clone(),
        comment: body.comment.clone(),
    };

    let desc = format!(
        "Create MikroTik IP pool: {} ranges={}",
        body.name.as_deref().unwrap_or_default(),
        body.ranges.as_deref().unwrap_or_default()
    );
    let cmds = vec![format!(
        "PUT /ip/pool name={} ranges={}",
        body.name.as_deref().unwrap_or_default(),
        body.ranges.as_deref().unwrap_or_default()
    )];

    match client.create_ip_pool(&req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_ip_pool_create", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_ip_pool_create", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik IP pool create error: {e}");
            Err(write_error(e))
        }
    }
}

/// PUT /api/v1/mikrotik/dhcp/pools/:id
pub async fn update_dhcp_pool(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(body): Json<MikrotikIpPoolRequest>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Entry ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = IpPoolWriteRequest {
        name: body.name.clone(),
        ranges: body.ranges.clone(),
        comment: body.comment.clone(),
    };

    let desc = format!("Update MikroTik IP pool {id}");
    let cmds = vec![update_command("/ip/pool", id, &req)?];

    match client.update_ip_pool(id, &req).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_ip_pool_update", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_ip_pool_update", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik IP pool update error: {e}");
            Err(write_error(e))
        }
    }
}

/// DELETE /api/v1/mikrotik/dhcp/pools/:id
pub async fn delete_dhcp_pool(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, StatusCode> {
    let id = id.trim();
    if id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let desc = format!("Delete MikroTik IP pool {id}");
    let cmds = vec![format!("DELETE /ip/pool/{id}")];

    match client.delete_ip_pool(id).await {
        Ok(()) => {
            audit::log_success(&state.db, "mikrotik_ip_pool_delete", &desc, &cmds).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            let msg = e.to_string();
            audit::log_failure(&state.db, "mikrotik_ip_pool_delete", &desc, &cmds, &msg).await;
            tracing::error!("MikroTik IP pool delete error: {e}");
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

/// GET /api/v1/mikrotik/dhcp/logs
pub async fn dhcp_logs(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikDhcpLogEntry>>, StatusCode> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let logs = client.dhcp_logs().await.map_err(|e| {
        tracing::error!("MikroTik DHCP logs error: {e}");
        StatusCode::BAD_GATEWAY
    })?;

    let result: Vec<MikrotikDhcpLogEntry> = logs
        .into_iter()
        .map(|l| MikrotikDhcpLogEntry {
            id: l.id,
            time: l.time,
            topics: l.topics,
            message: l.message,
        })
        .collect();

    Ok(Json(result))
}

// ── Advanced Routing: Policy-Based Routing (Mangle + Routing Rules) ──

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikMangleResponse {
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub protocol: Option<String>,
    pub dst_port: Option<String>,
    pub src_port: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub new_routing_mark: Option<String>,
    pub new_connection_mark: Option<String>,
    pub new_packet_mark: Option<String>,
    pub passthrough: bool,
    pub disabled: bool,
    pub bytes: Option<String>,
    pub packets: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikMangleRequest {
    pub chain: String,
    pub action: String,
    pub src_address: Option<String>,
    pub dst_address: Option<String>,
    pub protocol: Option<String>,
    pub dst_port: Option<String>,
    pub src_port: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    pub new_routing_mark: Option<String>,
    pub new_connection_mark: Option<String>,
    pub new_packet_mark: Option<String>,
    pub passthrough: Option<bool>,
    pub comment: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikRoutingRuleResponse {
    pub id: Option<String>,
    pub dst_address: Option<String>,
    pub src_address: Option<String>,
    pub routing_mark: Option<String>,
    pub action: Option<String>,
    pub table: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikRoutingRuleRequest {
    pub dst_address: Option<String>,
    pub src_address: Option<String>,
    pub routing_mark: Option<String>,
    pub action: String,
    pub table: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikRoutingTableResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub fib: bool,
    pub disabled: bool,
    pub comment: Option<String>,
}

/// GET /api/v1/mikrotik/routing/mangle
pub async fn routing_mangle(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikMangleResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("mangle") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let rules = client.firewall_mangle().await.map_err(|e| {
        tracing::error!("MikroTik mangle rules error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikMangleResponse> = rules
        .into_iter()
        .map(|r| MikrotikMangleResponse {
            id: r.id,
            chain: r.chain,
            action: r.action,
            src_address: r.src_address,
            dst_address: r.dst_address,
            protocol: r.protocol,
            dst_port: r.dst_port,
            src_port: r.src_port,
            in_interface: r.in_interface,
            out_interface: r.out_interface,
            new_routing_mark: r.new_routing_mark,
            new_connection_mark: r.new_connection_mark,
            new_packet_mark: r.new_packet_mark,
            passthrough: is_true(&r.passthrough),
            disabled: is_true(&r.disabled),
            bytes: r.bytes,
            packets: r.packets,
            comment: r.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("mangle".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/routing/mangle
pub async fn create_mangle(
    State(state): State<AppState>,
    Json(body): Json<MikrotikMangleRequest>,
) -> Result<StatusCode, AppError> {
    require(&[
        ("Chain", Some(body.chain.as_str())),
        ("Action", Some(body.action.as_str())),
    ])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = FirewallMangleWriteRequest {
        chain: body.chain.clone(),
        action: body.action.clone(),
        src_address: body.src_address,
        dst_address: body.dst_address,
        protocol: body.protocol,
        dst_port: body.dst_port,
        src_port: body.src_port,
        in_interface: body.in_interface,
        out_interface: body.out_interface,
        new_routing_mark: body.new_routing_mark,
        new_connection_mark: body.new_connection_mark,
        new_packet_mark: body.new_packet_mark,
        passthrough: body
            .passthrough
            .map(|p| if p { "true" } else { "false" }.to_string()),
        comment: body.comment,
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
    };

    client.create_firewall_mangle(&req).await.map_err(|e| {
        tracing::error!("MikroTik mangle create error: {e}");
        write_error(e)
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/mikrotik/routing/mangle/:id
pub async fn delete_mangle(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Mangle rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    client.delete_firewall_mangle(id).await.map_err(|e| {
        tracing::error!("MikroTik mangle delete error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/v1/mikrotik/routing/rules
pub async fn routing_rules(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikRoutingRuleResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("routing-rules") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let rules = client.routing_rules().await.map_err(|e| {
        tracing::error!("MikroTik routing rules error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikRoutingRuleResponse> = rules
        .into_iter()
        .map(|r| MikrotikRoutingRuleResponse {
            id: r.id,
            dst_address: r.dst_address,
            src_address: r.src_address,
            routing_mark: r.routing_mark,
            action: r.action,
            table: r.table,
            disabled: is_true(&r.disabled),
            comment: r.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("routing-rules".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/routing/rules
pub async fn create_routing_rule(
    State(state): State<AppState>,
    Json(body): Json<MikrotikRoutingRuleRequest>,
) -> Result<StatusCode, AppError> {
    require(&[("Action", Some(body.action.as_str()))])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = RoutingRuleWriteRequest {
        dst_address: body.dst_address,
        src_address: body.src_address,
        routing_mark: body.routing_mark,
        action: body.action,
        table: body.table,
        comment: body.comment,
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
    };

    client.create_routing_rule(&req).await.map_err(|e| {
        tracing::error!("MikroTik routing rule create error: {e}");
        write_error(e)
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/mikrotik/routing/rules/:id
pub async fn delete_routing_rule(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Routing rule ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    client.delete_routing_rule(id).await.map_err(|e| {
        tracing::error!("MikroTik routing rule delete error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/v1/mikrotik/routing/tables
pub async fn routing_tables(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikRoutingTableResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("routing-tables") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let tables = client.routing_tables().await.map_err(|e| {
        tracing::error!("MikroTik routing tables error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikRoutingTableResponse> = tables
        .into_iter()
        .map(|t| MikrotikRoutingTableResponse {
            id: t.id,
            name: t.name,
            fib: is_true(&t.fib),
            disabled: is_true(&t.disabled),
            comment: t.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("routing-tables".into(), val);
    }
    Ok(Json(result))
}

// ── Gateway Monitoring (Netwatch) ─────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikNetwatchResponse {
    pub id: Option<String>,
    pub host: Option<String>,
    pub check_type: Option<String>,
    pub interval: Option<String>,
    pub timeout: Option<String>,
    pub status: Option<String>,
    pub since: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MikrotikNetwatchRequest {
    pub host: String,
    pub check_type: Option<String>,
    pub interval: Option<String>,
    pub timeout: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<bool>,
}

/// GET /api/v1/mikrotik/routing/netwatch
pub async fn routing_netwatch(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikNetwatchResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("netwatch") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let entries = client.netwatch().await.map_err(|e| {
        tracing::error!("MikroTik netwatch error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikNetwatchResponse> = entries
        .into_iter()
        .map(|n| MikrotikNetwatchResponse {
            id: n.id,
            host: n.host,
            check_type: n.check_type,
            interval: n.interval,
            timeout: n.timeout,
            status: n.status,
            since: n.since,
            disabled: is_true(&n.disabled),
            comment: n.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("netwatch".into(), val);
    }
    Ok(Json(result))
}

/// POST /api/v1/mikrotik/routing/netwatch
pub async fn create_netwatch(
    State(state): State<AppState>,
    Json(body): Json<MikrotikNetwatchRequest>,
) -> Result<StatusCode, AppError> {
    require(&[("Host", Some(body.host.as_str()))])?;
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    let req = NetwatchWriteRequest {
        host: body.host,
        check_type: body.check_type,
        interval: body.interval,
        timeout: body.timeout,
        comment: body.comment,
        disabled: body
            .disabled
            .map(|d| if d { "true" } else { "false" }.to_string()),
    };

    client.create_netwatch(&req).await.map_err(|e| {
        tracing::error!("MikroTik netwatch create error: {e}");
        write_error(e)
    })?;

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/mikrotik/routing/netwatch/:id
pub async fn delete_netwatch(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Netwatch entry ID is required".into()));
    }

    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    client.delete_netwatch(id).await.map_err(|e| {
        tracing::error!("MikroTik netwatch delete error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    Ok(StatusCode::NO_CONTENT)
}

// ── Dynamic Routing: BGP + OSPF ───────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikBgpConnectionResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub remote_address: Option<String>,
    pub remote_as: Option<String>,
    pub local_role: Option<String>,
    pub local_as: Option<String>,
    pub routing_table: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikOspfInstanceResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub router_id: Option<String>,
    pub version: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikOspfAreaResponse {
    pub id: Option<String>,
    pub name: Option<String>,
    pub area_id: Option<String>,
    pub instance: Option<String>,
    pub disabled: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikDynamicRoutingResponse {
    pub bgp_connections: Vec<MikrotikBgpConnectionResponse>,
    pub ospf_instances: Vec<MikrotikOspfInstanceResponse>,
    pub ospf_areas: Vec<MikrotikOspfAreaResponse>,
}

/// GET /api/v1/mikrotik/routing/dynamic
pub async fn routing_dynamic(
    State(state): State<AppState>,
) -> Result<Json<MikrotikDynamicRoutingResponse>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("dynamic-routing") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    // BGP connections — may fail on routers without routing package
    let bgp = client.bgp_connections().await.unwrap_or_default();
    let ospf_inst = client.ospf_instances().await.unwrap_or_default();
    let ospf_area = client.ospf_areas().await.unwrap_or_default();

    let result = MikrotikDynamicRoutingResponse {
        bgp_connections: bgp
            .into_iter()
            .map(|b| MikrotikBgpConnectionResponse {
                id: b.id,
                name: b.name,
                remote_address: b.remote_address,
                remote_as: b.remote_as,
                local_role: b.local_role,
                local_as: b.local_as,
                routing_table: b.routing_table,
                disabled: is_true(&b.disabled),
                comment: b.comment,
            })
            .collect(),
        ospf_instances: ospf_inst
            .into_iter()
            .map(|o| MikrotikOspfInstanceResponse {
                id: o.id,
                name: o.name,
                router_id: o.router_id,
                version: o.version,
                disabled: is_true(&o.disabled),
                comment: o.comment,
            })
            .collect(),
        ospf_areas: ospf_area
            .into_iter()
            .map(|a| MikrotikOspfAreaResponse {
                id: a.id,
                name: a.name,
                area_id: a.area_id,
                instance: a.instance,
                disabled: is_true(&a.disabled),
                comment: a.comment,
            })
            .collect(),
    };

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("dynamic-routing".into(), val);
    }
    Ok(Json(result))
}

// ── IPv6 Router Advertisements ────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MikrotikIpv6NdResponse {
    pub id: Option<String>,
    pub interface: Option<String>,
    pub ra_interval: Option<String>,
    pub ra_delay: Option<String>,
    pub ra_lifetime: Option<String>,
    pub managed: bool,
    pub other: bool,
    pub disabled: bool,
    pub comment: Option<String>,
}

/// GET /api/v1/mikrotik/routing/ipv6-nd
pub async fn routing_ipv6_nd(
    State(state): State<AppState>,
) -> Result<Json<Vec<MikrotikIpv6NdResponse>>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;

    if let Some(cached) = state.mikrotik_cache.get("ipv6-nd") {
        if let Ok(resp) = serde_json::from_value(cached) {
            return Ok(Json(resp));
        }
    }

    let entries = client.ipv6_nd().await.map_err(|e| {
        tracing::error!("MikroTik IPv6 ND error: {e}");
        AppError::BadGateway(e.to_string())
    })?;

    let result: Vec<MikrotikIpv6NdResponse> = entries
        .into_iter()
        .map(|n| MikrotikIpv6NdResponse {
            id: n.id,
            interface: n.interface,
            ra_interval: n.ra_interval,
            ra_delay: n.ra_delay,
            ra_lifetime: n.ra_lifetime,
            managed: is_true(&n.managed),
            other: is_true(&n.other),
            disabled: is_true(&n.disabled),
            comment: n.comment,
        })
        .collect();

    if let Ok(val) = serde_json::to_value(&result) {
        state.mikrotik_cache.set("ipv6-nd".into(), val);
    }
    Ok(Json(result))
}
