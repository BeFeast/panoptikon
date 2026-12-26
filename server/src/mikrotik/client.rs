//! MikroTik RouterOS REST API client.
//!
//! Communicates with a MikroTik router using its native REST API (RouterOS v7+).
//! Auth is via HTTP Basic auth. All responses are JSON.

use anyhow::{Context, Result};
use dashmap::DashMap;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Map, Value};
use std::time::{Duration, Instant};

use super::types::*;

/// Default TTL for cached responses (30 seconds).
const CACHE_TTL: Duration = Duration::from_secs(30);

/// Build the shared `reqwest::Client` for MikroTik API calls.
///
/// MikroTik routers may use self-signed certs, so we accept invalid certs.
/// Connection pooling with keep-alive reuses TCP connections across requests.
pub fn shared_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .expect("failed to build shared reqwest client for MikroTik")
}

/// A cache entry: the JSON value and the instant it was stored.
struct CacheEntry {
    value: Value,
    inserted: Instant,
}

/// Thread-safe TTL cache for MikroTik API responses.
pub struct MikrotikCache {
    map: DashMap<String, CacheEntry>,
    ttl: Duration,
}

impl MikrotikCache {
    pub fn new() -> Self {
        Self {
            map: DashMap::new(),
            ttl: CACHE_TTL,
        }
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        let entry = self.map.get(key)?;
        if entry.inserted.elapsed() < self.ttl {
            Some(entry.value.clone())
        } else {
            drop(entry);
            self.map.remove(key);
            None
        }
    }

    pub fn set(&self, key: String, value: Value) {
        self.map.insert(
            key,
            CacheEntry {
                value,
                inserted: Instant::now(),
            },
        );
    }

    pub fn clear(&self) {
        self.map.clear();
    }
}

impl Default for MikrotikCache {
    fn default() -> Self {
        Self::new()
    }
}

/// How a RouterOS property is removed with `set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    /// `!name`: the property is absent afterwards. An empty value is an error
    /// for an address or a port, so matchers need this form.
    Unset,
    /// `name=""`: the empty string is the "not set" value of the property.
    EmptyValue,
}

/// A write that is refused here, before any request to the router.
#[derive(Debug)]
pub struct InvalidWrite(String);

impl std::fmt::Display for InvalidWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; nothing was changed", self.0)
    }
}

impl std::error::Error for InvalidWrite {}

/// How `field` of `menu` is removed. `None` for a field that always has a
/// value, such as `chain` or `lease-time`.
fn removal(menu: &str, field: &str) -> Option<Removal> {
    match (menu, field) {
        (_, "comment") => Some(Removal::EmptyValue),
        ("/ip/dhcp-server/network", "gateway" | "dns-server" | "domain" | "ntp-server")
        | ("/queue/tree", "packet-mark") => Some(Removal::EmptyValue),
        (
            "/ip/firewall/filter" | "/ip/firewall/nat" | "/ip/firewall/mangle",
            "protocol" | "src-address" | "dst-address" | "src-port" | "dst-port" | "in-interface"
            | "out-interface" | "time" | "to-addresses" | "to-ports",
        ) => Some(Removal::Unset),
        _ => None,
    }
}

/// Only a zero-length value asks for a removal. Spaces are more likely a
/// mistake, and must not remove a restriction from a firewall rule.
fn is_empty(field: &str, value: &Value) -> Result<bool, InvalidWrite> {
    match value.as_str() {
        Some("") => Ok(true),
        Some(v) if v.trim().is_empty() => {
            Err(InvalidWrite(format!("{field} cannot be only spaces")))
        }
        _ => Ok(false),
    }
}

fn to_object<B: Serialize + ?Sized>(req: &B) -> Result<Map<String, Value>> {
    match serde_json::to_value(req).context("failed to serialize MikroTik request")? {
        Value::Object(map) => Ok(map),
        _ => anyhow::bail!("MikroTik request is not a JSON object"),
    }
}

/// The body of a `set`, and the fields that it removes.
struct WriteBody {
    body: Map<String, Value>,
    removed: Vec<(String, Removal)>,
}

fn write_body<B: Serialize + ?Sized>(menu: &str, req: &B) -> Result<WriteBody> {
    let mut body = Map::new();
    let mut removed = Vec::new();
    for (field, value) in to_object(req)? {
        if !is_empty(&field, &value)? {
            body.insert(field, value);
            continue;
        }
        let how = removal(menu, &field)
            .ok_or_else(|| InvalidWrite(format!("{field} cannot be empty")))?;
        let key = match how {
            Removal::Unset => format!("!{field}"),
            Removal::EmptyValue => field.clone(),
        };
        body.insert(key, Value::from(""));
        removed.push((field, how));
    }
    if body.is_empty() {
        return Err(InvalidWrite("no field to change was sent".into()).into());
    }
    Ok(WriteBody { body, removed })
}

/// Check an update without sending it, and name the fields that it removes.
pub fn removed_fields<B: Serialize + ?Sized>(menu: &str, req: &B) -> Result<Vec<String>> {
    let write = write_body(menu, req)?;
    Ok(write.removed.into_iter().map(|(field, _)| field).collect())
}

/// The fields of `removed` that `entry` still has, as `name=value`. `None` if
/// `entry` is not the entry `id`, so it says nothing about the fields.
fn kept_values(entry: &Value, id: &str, removed: &[(String, Removal)]) -> Option<Vec<String>> {
    let entry = entry.as_object()?;
    if entry.get(".id")?.as_str()? != id {
        return None;
    }
    let kept = removed.iter().filter_map(|(field, how)| {
        let value = entry.get(field)?;
        // An unset matcher is absent, never empty.
        if *how == Removal::EmptyValue && value == "" {
            return None;
        }
        let shown = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        Some(format!("{field}={shown}"))
    });
    Some(kept.collect())
}

/// A lightweight client for the MikroTik RouterOS REST API.
#[derive(Debug, Clone)]
pub struct MikrotikClient {
    base_url: String,
    username: String,
    password: String,
    http: reqwest::Client,
}

impl MikrotikClient {
    /// Create a MikroTik client reusing an existing `reqwest::Client`.
    pub fn with_http(
        base_url: &str,
        username: &str,
        password: &str,
        http: reqwest::Client,
    ) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            username: username.to_string(),
            password: password.to_string(),
            http,
        }
    }

    /// GET a MikroTik REST endpoint and parse the JSON response.
    async fn get(&self, path: &str) -> Result<Value> {
        let url = format!("{}/rest{}", self.base_url, path);

        let start = Instant::now();
        let resp = self
            .http
            .get(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .context("MikroTik API request failed")?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .context("failed to read MikroTik API response body")?;

        let elapsed = start.elapsed();
        tracing::info!(
            path,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            "MikroTik API response"
        );

        if !status.is_success() {
            anyhow::bail!("MikroTik API returned HTTP {status}: {body}");
        }

        let parsed: Value =
            serde_json::from_str(&body).context("failed to parse MikroTik API response JSON")?;

        Ok(parsed)
    }

    /// Send a mutating request with a JSON body.
    async fn send_json<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: &B,
    ) -> Result<()> {
        let url = format!("{}/rest{}", self.base_url, path);

        let start = Instant::now();
        let resp = self
            .http
            .request(method.clone(), &url)
            .basic_auth(&self.username, Some(&self.password))
            .json(body)
            .send()
            .await
            .context("MikroTik API request failed")?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .context("failed to read MikroTik API response body")?;
        let elapsed = start.elapsed();

        tracing::info!(
            method = %method,
            path,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            "MikroTik API response"
        );

        if !status.is_success() {
            anyhow::bail!("MikroTik API returned HTTP {status}: {text}");
        }

        Ok(())
    }

    /// Create an entry: `PUT` on the menu is the console command `add`.
    /// Empty optional values are left out, so the router uses its defaults.
    async fn create<B: Serialize + ?Sized>(&self, menu: &str, req: &B) -> Result<()> {
        let mut body = Map::new();
        for (field, value) in to_object(req)? {
            if !is_empty(&field, &value)? {
                body.insert(field, value);
            }
        }
        self.send_json(Method::PUT, menu, &body).await
    }

    /// Change an entry: `PATCH` on the entry is the console command `set`.
    ///
    /// A field that `req` leaves out keeps its value. A field that is sent
    /// empty is removed from the entry, and the entry is then read back,
    /// because the router can answer `200` and keep the old value.
    async fn update<B: Serialize + ?Sized>(&self, menu: &str, id: &str, req: &B) -> Result<()> {
        let WriteBody { body, removed } = write_body(menu, req)?;
        let path = format!("{menu}/{id}");
        self.send_json(Method::PATCH, &path, &body).await?;
        if removed.is_empty() {
            return Ok(());
        }

        let unchecked = || {
            let names: Vec<&str> = removed.iter().map(|(field, _)| field.as_str()).collect();
            format!(
                "MikroTik accepted the update, but it could not be checked that these values \
                 were removed: {}",
                names.join(", ")
            )
        };
        let entry = self.get(&path).await.with_context(unchecked)?;
        let kept = kept_values(&entry, id, &removed).with_context(unchecked)?;
        if !kept.is_empty() {
            anyhow::bail!(
                "MikroTik accepted the update, but kept these values: {}",
                kept.join(", ")
            );
        }
        Ok(())
    }

    /// Send a mutating request without a JSON body.
    async fn send_no_body(&self, method: Method, path: &str) -> Result<()> {
        let url = format!("{}/rest{}", self.base_url, path);

        let start = Instant::now();
        let resp = self
            .http
            .request(method.clone(), &url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .context("MikroTik API request failed")?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .context("failed to read MikroTik API response body")?;
        let elapsed = start.elapsed();

        tracing::info!(
            method = %method,
            path,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            "MikroTik API response"
        );

        if !status.is_success() {
            anyhow::bail!("MikroTik API returned HTTP {status}: {text}");
        }

        Ok(())
    }

    /// POST a MikroTik REST command with a JSON body, returning parsed JSON.
    async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}/rest{}", self.base_url, path);

        let start = Instant::now();
        let resp = self
            .http
            .post(&url)
            .basic_auth(&self.username, Some(&self.password))
            .json(body)
            .send()
            .await
            .context("MikroTik API POST request failed")?;

        let status = resp.status();
        let resp_body = resp
            .text()
            .await
            .context("failed to read MikroTik API POST response body")?;

        let elapsed = start.elapsed();
        tracing::debug!(
            path,
            http_status = %status,
            elapsed_ms = elapsed.as_millis() as u64,
            "MikroTik API POST response"
        );

        if !status.is_success() {
            anyhow::bail!("MikroTik API POST returned HTTP {status}: {resp_body}");
        }

        let parsed: Value = serde_json::from_str(&resp_body)
            .context("failed to parse MikroTik API POST response JSON")?;

        Ok(parsed)
    }

    /// Fetch system resource info (CPU, RAM, uptime, version).
    pub async fn system_resource(&self) -> Result<SystemResource> {
        let val = self.get("/system/resource").await?;
        let res: SystemResource =
            serde_json::from_value(val).context("failed to parse system resource")?;
        Ok(res)
    }

    /// Fetch all interfaces.
    pub async fn interfaces(&self) -> Result<Vec<MtInterface>> {
        let val = self.get("/interface").await?;
        let res: Vec<MtInterface> =
            serde_json::from_value(val).context("failed to parse interfaces")?;
        Ok(res)
    }

    /// Fetch all VLAN interfaces.
    pub async fn vlans(&self) -> Result<Vec<VlanInterface>> {
        let val = self.get("/interface/vlan").await?;
        let res: Vec<VlanInterface> =
            serde_json::from_value(val).context("failed to parse VLAN interfaces")?;
        Ok(res)
    }

    /// Fetch IP addresses assigned to interfaces.
    pub async fn ip_addresses(&self) -> Result<Vec<IpAddress>> {
        let val = self.get("/ip/address").await?;
        let res: Vec<IpAddress> =
            serde_json::from_value(val).context("failed to parse IP addresses")?;
        Ok(res)
    }

    /// Fetch the IP routing table.
    pub async fn ip_routes(&self) -> Result<Vec<IpRoute>> {
        let val = self.get("/ip/route").await?;
        let res: Vec<IpRoute> = serde_json::from_value(val).context("failed to parse IP routes")?;
        Ok(res)
    }

    /// Fetch DHCP server leases.
    pub async fn dhcp_leases(&self) -> Result<Vec<DhcpLease>> {
        let val = self.get("/ip/dhcp-server/lease").await?;
        let res: Vec<DhcpLease> =
            serde_json::from_value(val).context("failed to parse DHCP leases")?;
        Ok(res)
    }

    /// Create a static DHCP lease (reservation).
    pub async fn create_dhcp_static_lease(&self, req: &DhcpStaticLeaseWriteRequest) -> Result<()> {
        self.create("/ip/dhcp-server/lease", req).await
    }

    /// Delete a DHCP lease by RouterOS `.id`.
    pub async fn delete_dhcp_lease(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/dhcp-server/lease/{id}"))
            .await
    }

    /// Fetch DHCP servers.
    pub async fn dhcp_servers(&self) -> Result<Vec<DhcpServer>> {
        let val = self.get("/ip/dhcp-server").await?;
        let res: Vec<DhcpServer> =
            serde_json::from_value(val).context("failed to parse DHCP servers")?;
        Ok(res)
    }

    /// Update a DHCP server by RouterOS `.id`.
    pub async fn update_dhcp_server(&self, id: &str, req: &DhcpServerWriteRequest) -> Result<()> {
        self.update("/ip/dhcp-server", id, req).await
    }

    /// Fetch DHCP networks (options sent to clients).
    pub async fn dhcp_networks(&self) -> Result<Vec<DhcpNetwork>> {
        let val = self.get("/ip/dhcp-server/network").await?;
        let res: Vec<DhcpNetwork> =
            serde_json::from_value(val).context("failed to parse DHCP networks")?;
        Ok(res)
    }

    /// Create a DHCP network.
    pub async fn create_dhcp_network(&self, req: &DhcpNetworkWriteRequest) -> Result<()> {
        self.create("/ip/dhcp-server/network", req).await
    }

    /// Update a DHCP network by RouterOS `.id`.
    pub async fn update_dhcp_network(&self, id: &str, req: &DhcpNetworkWriteRequest) -> Result<()> {
        self.update("/ip/dhcp-server/network", id, req).await
    }

    /// Delete a DHCP network by RouterOS `.id`.
    pub async fn delete_dhcp_network(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/dhcp-server/network/{id}"))
            .await
    }

    /// Fetch IP address pools.
    pub async fn ip_pools(&self) -> Result<Vec<IpPool>> {
        let val = self.get("/ip/pool").await?;
        let res: Vec<IpPool> = serde_json::from_value(val).context("failed to parse IP pools")?;
        Ok(res)
    }

    /// Create an IP pool.
    pub async fn create_ip_pool(&self, req: &IpPoolWriteRequest) -> Result<()> {
        self.create("/ip/pool", req).await
    }

    /// Update an IP pool by RouterOS `.id`.
    pub async fn update_ip_pool(&self, id: &str, req: &IpPoolWriteRequest) -> Result<()> {
        self.update("/ip/pool", id, req).await
    }

    /// Delete an IP pool by RouterOS `.id`.
    pub async fn delete_ip_pool(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/pool/{id}"))
            .await
    }

    /// Fetch DHCP-specific log entries.
    pub async fn dhcp_logs(&self) -> Result<Vec<LogEntry>> {
        let val = self.get("/log?topics=dhcp").await?;
        let res: Vec<LogEntry> =
            serde_json::from_value(val).context("failed to parse DHCP logs")?;
        Ok(res)
    }

    /// Fetch firewall filter rules.
    pub async fn firewall_filter(&self) -> Result<Vec<FirewallFilter>> {
        let val = self.get("/ip/firewall/filter").await?;
        let res: Vec<FirewallFilter> =
            serde_json::from_value(val).context("failed to parse firewall filter rules")?;
        Ok(res)
    }

    /// Fetch firewall NAT rules.
    pub async fn firewall_nat(&self) -> Result<Vec<FirewallNat>> {
        let val = self.get("/ip/firewall/nat").await?;
        let res: Vec<FirewallNat> =
            serde_json::from_value(val).context("failed to parse firewall NAT rules")?;
        Ok(res)
    }

    /// Fetch DNS settings.
    pub async fn dns(&self) -> Result<DnsSettings> {
        let val = self.get("/ip/dns").await?;
        let res: DnsSettings = serde_json::from_value(val).context("failed to parse DNS")?;
        Ok(res)
    }

    /// Fetch bridge host table (MAC forwarding database).
    pub async fn bridge_hosts(&self) -> Result<Vec<BridgeHost>> {
        let val = self.get("/interface/bridge/host").await?;
        let res: Vec<BridgeHost> =
            serde_json::from_value(val).context("failed to parse bridge hosts")?;
        Ok(res)
    }

    /// Fetch the OpenVPN servers.
    pub async fn ovpn_servers(&self) -> Result<OvpnServers> {
        let val = self.get("/interface/ovpn-server/server").await?;
        let servers = if val.is_array() {
            serde_json::from_value(val).map(OvpnServers::Records)
        } else {
            serde_json::from_value(val).map(OvpnServers::Single)
        };
        servers.context("failed to parse OpenVPN servers")
    }

    /// Update an OpenVPN server by RouterOS `.id`.
    pub async fn update_ovpn_server(&self, id: &str, req: &OvpnServerWriteRequest) -> Result<()> {
        self.update("/interface/ovpn-server/server", id, req).await
    }

    /// Fetch active OpenVPN server connections (bindings).
    pub async fn ovpn_server_bindings(&self) -> Result<Vec<OvpnServerBinding>> {
        let val = self.get("/interface/ovpn-server").await?;
        let res: Vec<OvpnServerBinding> =
            serde_json::from_value(val).context("failed to parse OVPN server bindings")?;
        Ok(res)
    }

    /// Fetch PPP secrets (VPN user accounts).
    pub async fn ppp_secrets(&self) -> Result<Vec<PppSecret>> {
        let val = self.get("/ppp/secret").await?;
        let res: Vec<PppSecret> =
            serde_json::from_value(val).context("failed to parse PPP secrets")?;
        Ok(res)
    }

    /// Fetch active PPP connections.
    pub async fn ppp_active(&self) -> Result<Vec<PppActive>> {
        let val = self.get("/ppp/active").await?;
        let res: Vec<PppActive> =
            serde_json::from_value(val).context("failed to parse PPP active connections")?;
        Ok(res)
    }

    /// Fetch MikroTik certificates.
    pub async fn certificates(&self) -> Result<Vec<MtCertificate>> {
        let val = self.get("/certificate").await?;
        let res: Vec<MtCertificate> =
            serde_json::from_value(val).context("failed to parse certificates")?;
        Ok(res)
    }

    /// Fetch WireGuard interfaces.
    pub async fn wireguard_interfaces(&self) -> Result<Vec<WgInterface>> {
        let val = self.get("/interface/wireguard").await?;
        let res: Vec<WgInterface> =
            serde_json::from_value(val).context("failed to parse WireGuard interfaces")?;
        Ok(res)
    }

    /// Monitor traffic on a specific interface (returns instantaneous bps).
    ///
    /// Uses `POST /rest/interface/monitor-traffic` with `once` to get a single
    /// snapshot of rx/tx bits-per-second.
    pub async fn monitor_traffic(&self, interface: &str) -> Result<Vec<MonitorTrafficResult>> {
        let body = serde_json::json!({
            "interface": interface,
            "once": ""
        });
        let val = self.post("/interface/monitor-traffic", &body).await?;
        let res: Vec<MonitorTrafficResult> =
            serde_json::from_value(val).context("failed to parse monitor-traffic result")?;
        Ok(res)
    }

    /// Fetch WireGuard peers.
    pub async fn wireguard_peers(&self) -> Result<Vec<WgPeer>> {
        let val = self.get("/interface/wireguard/peers").await?;
        let res: Vec<WgPeer> =
            serde_json::from_value(val).context("failed to parse WireGuard peers")?;
        Ok(res)
    }

    /// Create a VLAN interface.
    pub async fn create_vlan(&self, req: &VlanWriteRequest) -> Result<()> {
        self.create("/interface/vlan", req).await
    }

    /// Update a VLAN interface by RouterOS `.id`.
    pub async fn update_vlan(&self, id: &str, req: &VlanWriteRequest) -> Result<()> {
        self.update("/interface/vlan", id, req).await
    }

    /// Delete a VLAN interface by RouterOS `.id`.
    pub async fn delete_vlan(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/interface/vlan/{id}"))
            .await
    }

    /// Fetch all simple queues.
    pub async fn simple_queues(&self) -> Result<Vec<SimpleQueue>> {
        let val = self.get("/queue/simple").await?;
        let res: Vec<SimpleQueue> =
            serde_json::from_value(val).context("failed to parse simple queues")?;
        Ok(res)
    }

    /// Create a simple queue.
    pub async fn create_simple_queue(&self, req: &SimpleQueueWriteRequest) -> Result<()> {
        self.create("/queue/simple", req).await
    }

    /// Update a simple queue by RouterOS `.id`.
    pub async fn update_simple_queue(&self, id: &str, req: &SimpleQueueWriteRequest) -> Result<()> {
        self.update("/queue/simple", id, req).await
    }

    /// Delete a simple queue by RouterOS `.id`.
    pub async fn delete_simple_queue(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/queue/simple/{id}"))
            .await
    }

    /// Fetch firewall address list entries.
    pub async fn firewall_address_list(&self) -> Result<Vec<FirewallAddressList>> {
        let val = self.get("/ip/firewall/address-list").await?;
        let res: Vec<FirewallAddressList> =
            serde_json::from_value(val).context("failed to parse firewall address list")?;
        Ok(res)
    }

    /// Create a firewall filter rule.
    pub async fn create_firewall_filter(&self, req: &FirewallFilterWriteRequest) -> Result<()> {
        self.create("/ip/firewall/filter", req).await
    }

    /// Update a firewall filter rule by RouterOS `.id`.
    pub async fn update_firewall_filter(
        &self,
        id: &str,
        req: &FirewallFilterWriteRequest,
    ) -> Result<()> {
        self.update("/ip/firewall/filter", id, req).await
    }

    /// Delete a firewall filter rule by RouterOS `.id`.
    pub async fn delete_firewall_filter(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/firewall/filter/{id}"))
            .await
    }

    /// Move a firewall filter rule to a new position.
    pub async fn move_firewall_filter(&self, req: &FirewallFilterMoveRequest) -> Result<()> {
        self.send_json(Method::POST, "/ip/firewall/filter/move", req)
            .await
    }

    /// Toggle a firewall filter rule's disabled state.
    pub async fn toggle_firewall_filter(&self, id: &str, disabled: bool) -> Result<()> {
        let body = serde_json::json!({
            "disabled": if disabled { "true" } else { "false" }
        });
        self.send_json(Method::PATCH, &format!("/ip/firewall/filter/{id}"), &body)
            .await
    }

    /// Create a firewall NAT rule.
    pub async fn create_firewall_nat(&self, req: &FirewallNatWriteRequest) -> Result<()> {
        self.create("/ip/firewall/nat", req).await
    }

    /// Update a firewall NAT rule by RouterOS `.id`.
    pub async fn update_firewall_nat(&self, id: &str, req: &FirewallNatWriteRequest) -> Result<()> {
        self.update("/ip/firewall/nat", id, req).await
    }

    /// Delete a firewall NAT rule by RouterOS `.id`.
    pub async fn delete_firewall_nat(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/firewall/nat/{id}"))
            .await
    }

    /// Toggle a firewall NAT rule's disabled state.
    pub async fn toggle_firewall_nat(&self, id: &str, disabled: bool) -> Result<()> {
        let body = serde_json::json!({
            "disabled": if disabled { "true" } else { "false" }
        });
        self.send_json(Method::PATCH, &format!("/ip/firewall/nat/{id}"), &body)
            .await
    }

    /// Create a firewall address list entry.
    pub async fn create_firewall_address_list(
        &self,
        req: &FirewallAddressListWriteRequest,
    ) -> Result<()> {
        self.create("/ip/firewall/address-list", req).await
    }

    /// Update a firewall address list entry by RouterOS `.id`.
    pub async fn update_firewall_address_list(
        &self,
        id: &str,
        req: &FirewallAddressListWriteRequest,
    ) -> Result<()> {
        self.update("/ip/firewall/address-list", id, req).await
    }

    /// Delete a firewall address list entry by RouterOS `.id`.
    pub async fn delete_firewall_address_list(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/firewall/address-list/{id}"))
            .await
    }

    /// Toggle a firewall address list entry's disabled state.
    pub async fn toggle_firewall_address_list(&self, id: &str, disabled: bool) -> Result<()> {
        let body = serde_json::json!({
            "disabled": if disabled { "true" } else { "false" }
        });
        self.send_json(
            Method::PATCH,
            &format!("/ip/firewall/address-list/{id}"),
            &body,
        )
        .await
    }

    /// Fetch firewall mangle rules (used for policy-based routing).
    pub async fn firewall_mangle(&self) -> Result<Vec<FirewallMangle>> {
        let val = self.get("/ip/firewall/mangle").await?;
        let res: Vec<FirewallMangle> =
            serde_json::from_value(val).context("failed to parse firewall mangle rules")?;
        Ok(res)
    }

    /// Create a firewall mangle rule.
    pub async fn create_firewall_mangle(&self, req: &FirewallMangleWriteRequest) -> Result<()> {
        self.create("/ip/firewall/mangle", req).await
    }

    /// Update a firewall mangle rule by RouterOS `.id`.
    pub async fn update_firewall_mangle(
        &self,
        id: &str,
        req: &FirewallMangleWriteRequest,
    ) -> Result<()> {
        self.update("/ip/firewall/mangle", id, req).await
    }

    /// Delete a firewall mangle rule by RouterOS `.id`.
    pub async fn delete_firewall_mangle(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/ip/firewall/mangle/{id}"))
            .await
    }

    /// Fetch routing rules (policy routing).
    pub async fn routing_rules(&self) -> Result<Vec<RoutingRule>> {
        let val = self.get("/routing/rule").await?;
        let res: Vec<RoutingRule> =
            serde_json::from_value(val).context("failed to parse routing rules")?;
        Ok(res)
    }

    /// Create a routing rule.
    pub async fn create_routing_rule(&self, req: &RoutingRuleWriteRequest) -> Result<()> {
        self.create("/routing/rule", req).await
    }

    /// Delete a routing rule by RouterOS `.id`.
    pub async fn delete_routing_rule(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/routing/rule/{id}"))
            .await
    }

    /// Fetch routing tables.
    pub async fn routing_tables(&self) -> Result<Vec<RoutingTable>> {
        let val = self.get("/routing/table").await?;
        let res: Vec<RoutingTable> =
            serde_json::from_value(val).context("failed to parse routing tables")?;
        Ok(res)
    }

    /// Fetch netwatch entries (gateway monitoring).
    pub async fn netwatch(&self) -> Result<Vec<Netwatch>> {
        let val = self.get("/tool/netwatch").await?;
        let res: Vec<Netwatch> =
            serde_json::from_value(val).context("failed to parse netwatch entries")?;
        Ok(res)
    }

    /// Create a netwatch entry.
    pub async fn create_netwatch(&self, req: &NetwatchWriteRequest) -> Result<()> {
        self.create("/tool/netwatch", req).await
    }

    /// Delete a netwatch entry by RouterOS `.id`.
    pub async fn delete_netwatch(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/tool/netwatch/{id}"))
            .await
    }

    /// Fetch BGP connections.
    pub async fn bgp_connections(&self) -> Result<Vec<BgpConnection>> {
        let val = self.get("/routing/bgp/connection").await?;
        let res: Vec<BgpConnection> =
            serde_json::from_value(val).context("failed to parse BGP connections")?;
        Ok(res)
    }

    /// Fetch OSPF instances.
    pub async fn ospf_instances(&self) -> Result<Vec<OspfInstance>> {
        let val = self.get("/routing/ospf/instance").await?;
        let res: Vec<OspfInstance> =
            serde_json::from_value(val).context("failed to parse OSPF instances")?;
        Ok(res)
    }

    /// Fetch OSPF areas.
    pub async fn ospf_areas(&self) -> Result<Vec<OspfArea>> {
        let val = self.get("/routing/ospf/area").await?;
        let res: Vec<OspfArea> =
            serde_json::from_value(val).context("failed to parse OSPF areas")?;
        Ok(res)
    }

    /// Fetch IPv6 neighbor discovery (RA) interfaces.
    pub async fn ipv6_nd(&self) -> Result<Vec<Ipv6Nd>> {
        let val = self.get("/ipv6/nd").await?;
        let res: Vec<Ipv6Nd> =
            serde_json::from_value(val).context("failed to parse IPv6 ND entries")?;
        Ok(res)
    }

    /// Fetch all queue tree entries.
    pub async fn queue_tree(&self) -> Result<Vec<QueueTree>> {
        let val = self.get("/queue/tree").await?;
        let res: Vec<QueueTree> =
            serde_json::from_value(val).context("failed to parse queue tree")?;
        Ok(res)
    }

    /// Create a queue tree entry.
    pub async fn create_queue_tree(&self, req: &QueueTreeWriteRequest) -> Result<()> {
        self.create("/queue/tree", req).await
    }

    /// Update a queue tree entry by RouterOS `.id`.
    pub async fn update_queue_tree(&self, id: &str, req: &QueueTreeWriteRequest) -> Result<()> {
        self.update("/queue/tree", id, req).await
    }

    /// Delete a queue tree entry by RouterOS `.id`.
    pub async fn delete_queue_tree(&self, id: &str) -> Result<()> {
        self.send_no_body(Method::DELETE, &format!("/queue/tree/{id}"))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_get_returns_none_when_empty() {
        let cache = MikrotikCache::new();
        assert!(cache.get("interfaces").is_none());
    }

    #[test]
    fn cache_set_then_get_returns_value() {
        let cache = MikrotikCache::new();
        let val = serde_json::json!([{"name": "ether1"}]);
        cache.set("interfaces".into(), val.clone());
        assert_eq!(cache.get("interfaces"), Some(val));
    }

    #[test]
    fn cache_clear_removes_everything() {
        let cache = MikrotikCache::new();
        cache.set("a".into(), Value::Null);
        cache.set("b".into(), Value::Null);
        cache.clear();
        assert!(cache.get("a").is_none());
        assert!(cache.get("b").is_none());
    }
}
