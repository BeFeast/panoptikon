//! Deserialization types for MikroTik RouterOS REST API responses.

use serde::{Deserialize, Serialize};

/// MikroTik system resource (`/rest/system/resource`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemResource {
    pub uptime: Option<String>,
    pub version: Option<String>,
    #[serde(rename = "cpu-load")]
    pub cpu_load: Option<String>,
    #[serde(rename = "free-memory")]
    pub free_memory: Option<String>,
    #[serde(rename = "total-memory")]
    pub total_memory: Option<String>,
    #[serde(rename = "cpu")]
    pub cpu: Option<String>,
    #[serde(rename = "cpu-count")]
    pub cpu_count: Option<String>,
    #[serde(rename = "board-name")]
    pub board_name: Option<String>,
    pub architecture: Option<String>,
    #[serde(rename = "platform")]
    pub platform: Option<String>,
    #[serde(rename = "free-hdd-space")]
    pub free_hdd_space: Option<String>,
    #[serde(rename = "total-hdd-space")]
    pub total_hdd_space: Option<String>,
}

/// MikroTik interface (`/rest/interface`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtInterface {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub iface_type: Option<String>,
    pub mtu: Option<String>,
    #[serde(rename = "mac-address")]
    pub mac_address: Option<String>,
    pub disabled: Option<String>,
    pub running: Option<String>,
    pub comment: Option<String>,
    #[serde(rename = "tx-byte")]
    pub tx_byte: Option<String>,
    #[serde(rename = "rx-byte")]
    pub rx_byte: Option<String>,
    #[serde(rename = "last-link-up-time")]
    pub last_link_up_time: Option<String>,
}

/// MikroTik VLAN interface (`/rest/interface/vlan`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VlanInterface {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub interface: Option<String>,
    #[serde(rename = "vlan-id")]
    pub vlan_id: Option<String>,
    pub mtu: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik VLAN write payload.
#[derive(Debug, Clone, Serialize)]
pub struct VlanWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "vlan-id")]
    pub vlan_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtu: Option<String>,
}

/// MikroTik IP address (`/rest/ip/address`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpAddress {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub address: Option<String>,
    pub network: Option<String>,
    pub interface: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik IP route (`/rest/ip/route`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpRoute {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    #[serde(rename = "dst-address")]
    pub dst_address: Option<String>,
    pub gateway: Option<String>,
    #[serde(rename = "gateway-status")]
    pub gateway_status: Option<String>,
    pub distance: Option<String>,
    pub scope: Option<String>,
    #[serde(rename = "routing-table")]
    pub routing_table: Option<String>,
    pub active: Option<String>,
    pub disabled: Option<String>,
    pub dynamic: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik DHCP lease (`/rest/ip/dhcp-server/lease`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DhcpLease {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub address: Option<String>,
    #[serde(rename = "mac-address")]
    pub mac_address: Option<String>,
    #[serde(rename = "host-name")]
    pub host_name: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "expires-after")]
    pub expires_after: Option<String>,
    #[serde(rename = "last-seen")]
    pub last_seen: Option<String>,
    pub server: Option<String>,
    pub dynamic: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik DHCP static mapping (`/rest/ip/dhcp-server/lease` with `dynamic=false`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DhcpStaticLease {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub address: Option<String>,
    #[serde(rename = "mac-address")]
    pub mac_address: Option<String>,
    #[serde(rename = "host-name")]
    pub host_name: Option<String>,
    pub server: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    pub dynamic: Option<String>,
}

/// MikroTik DHCP static lease write payload.
#[derive(Debug, Clone, Serialize)]
pub struct DhcpStaticLeaseWriteRequest {
    pub address: String,
    #[serde(rename = "mac-address")]
    pub mac_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// MikroTik DHCP server (`/rest/ip/dhcp-server`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DhcpServer {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub interface: Option<String>,
    #[serde(rename = "address-pool")]
    pub address_pool: Option<String>,
    #[serde(rename = "lease-time")]
    pub lease_time: Option<String>,
    pub disabled: Option<String>,
    #[serde(rename = "authoritative")]
    pub authoritative: Option<String>,
    pub dynamic: Option<String>,
    pub invalid: Option<String>,
}

/// MikroTik DHCP server write payload.
#[derive(Debug, Clone, Serialize)]
pub struct DhcpServerWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "address-pool")]
    pub address_pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "lease-time")]
    pub lease_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authoritative: Option<String>,
}

/// MikroTik DHCP network (`/rest/ip/dhcp-server/network`).
/// Configures options sent to clients: gateway, DNS, domain, NTP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DhcpNetwork {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub address: Option<String>,
    pub gateway: Option<String>,
    #[serde(rename = "dns-server")]
    pub dns_server: Option<String>,
    pub domain: Option<String>,
    #[serde(rename = "ntp-server")]
    pub ntp_server: Option<String>,
    pub comment: Option<String>,
    pub dynamic: Option<String>,
}

/// MikroTik DHCP network write payload.
#[derive(Debug, Clone, Serialize)]
pub struct DhcpNetworkWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dns-server")]
    pub dns_server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "ntp-server")]
    pub ntp_server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// MikroTik IP pool (`/rest/ip/pool`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpPool {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub ranges: Option<String>,
    pub comment: Option<String>,
    pub dynamic: Option<String>,
}

/// MikroTik IP pool write payload.
#[derive(Debug, Clone, Serialize)]
pub struct IpPoolWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranges: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// MikroTik log entry (`/rest/log`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub time: Option<String>,
    pub topics: Option<String>,
    pub message: Option<String>,
}

/// MikroTik firewall filter rule (`/rest/ip/firewall/filter`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirewallFilter {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    #[serde(rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(rename = "src-port")]
    pub src_port: Option<String>,
    #[serde(rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(rename = "out-interface")]
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    pub bytes: Option<String>,
    pub packets: Option<String>,
    /// Time-based schedule string, e.g. "08:00:00-17:00:00,mon,tue,wed,thu,fri"
    pub time: Option<String>,
}

/// MikroTik firewall filter write payload.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallFilterWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-port")]
    pub src_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "out-interface")]
    pub out_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
    /// Time-based schedule, e.g. "08:00:00-17:00:00,mon,tue,wed,thu,fri"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

/// Payload for MikroTik firewall filter move operation.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallFilterMoveRequest {
    /// The `.id` of the rule to move.
    #[serde(rename = ".id")]
    pub id: String,
    /// The `.id` of the rule to place before, or empty for end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// MikroTik firewall NAT rule (`/rest/ip/firewall/nat`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirewallNat {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    pub protocol: Option<String>,
    #[serde(rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(rename = "to-addresses")]
    pub to_addresses: Option<String>,
    #[serde(rename = "to-ports")]
    pub to_ports: Option<String>,
    #[serde(rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(rename = "out-interface")]
    pub out_interface: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik firewall NAT write payload.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallNatWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "to-addresses")]
    pub to_addresses: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "to-ports")]
    pub to_ports: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "out-interface")]
    pub out_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik firewall address list entry (`/rest/ip/firewall/address-list`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirewallAddressList {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub list: Option<String>,
    pub address: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    pub dynamic: Option<String>,
}

/// MikroTik firewall address list write payload.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallAddressListWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik DNS settings (`/rest/ip/dns`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsSettings {
    pub servers: Option<String>,
    #[serde(rename = "allow-remote-requests")]
    pub allow_remote_requests: Option<String>,
    #[serde(rename = "cache-size")]
    pub cache_size: Option<String>,
    #[serde(rename = "cache-used")]
    pub cache_used: Option<String>,
}

/// MikroTik bridge host entry (`/rest/interface/bridge/host`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeHost {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    #[serde(rename = "mac-address")]
    pub mac_address: Option<String>,
    pub interface: Option<String>,
    pub bridge: Option<String>,
    pub on_interface: Option<String>,
    pub dynamic: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik WireGuard interface (`/rest/interface/wireguard`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WgInterface {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "listen-port")]
    pub listen_port: Option<String>,
    #[serde(rename = "public-key")]
    pub public_key: Option<String>,
    #[serde(rename = "private-key")]
    pub private_key: Option<String>,
    pub mtu: Option<String>,
    pub disabled: Option<String>,
    pub running: Option<String>,
}

/// MikroTik interface monitor-traffic result (`/rest/interface/monitor-traffic`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorTrafficResult {
    #[serde(rename = "rx-bits-per-second")]
    pub rx_bits_per_second: Option<String>,
    #[serde(rename = "tx-bits-per-second")]
    pub tx_bits_per_second: Option<String>,
}

/// MikroTik simple queue (`/rest/queue/simple`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimpleQueue {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub target: Option<String>,
    #[serde(rename = "max-limit")]
    pub max_limit: Option<String>,
    #[serde(rename = "burst-limit")]
    pub burst_limit: Option<String>,
    #[serde(rename = "burst-threshold")]
    pub burst_threshold: Option<String>,
    #[serde(rename = "burst-time")]
    pub burst_time: Option<String>,
    pub priority: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    #[serde(rename = "total-queue")]
    pub total_queue: Option<String>,
    pub parent: Option<String>,
    pub bytes: Option<String>,
    pub packets: Option<String>,
    #[serde(rename = "queued-bytes")]
    pub queued_bytes: Option<String>,
    #[serde(rename = "queued-packets")]
    pub queued_packets: Option<String>,
    pub rate: Option<String>,
    #[serde(rename = "packet-rate")]
    pub packet_rate: Option<String>,
    pub invalid: Option<String>,
    pub dynamic: Option<String>,
}

/// MikroTik simple queue write payload.
#[derive(Debug, Clone, Serialize)]
pub struct SimpleQueueWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "max-limit")]
    pub max_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-limit")]
    pub burst_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-threshold")]
    pub burst_threshold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-time")]
    pub burst_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// MikroTik queue tree entry (`/rest/queue/tree`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueTree {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub parent: Option<String>,
    #[serde(rename = "packet-mark")]
    pub packet_mark: Option<String>,
    pub priority: Option<String>,
    #[serde(rename = "max-limit")]
    pub max_limit: Option<String>,
    #[serde(rename = "burst-limit")]
    pub burst_limit: Option<String>,
    #[serde(rename = "burst-threshold")]
    pub burst_threshold: Option<String>,
    #[serde(rename = "burst-time")]
    pub burst_time: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    pub bytes: Option<String>,
    pub packets: Option<String>,
    pub rate: Option<String>,
    #[serde(rename = "packet-rate")]
    pub packet_rate: Option<String>,
    pub invalid: Option<String>,
    pub dynamic: Option<String>,
    #[serde(rename = "queued-bytes")]
    pub queued_bytes: Option<String>,
}

/// MikroTik queue tree write payload.
#[derive(Debug, Clone, Serialize)]
pub struct QueueTreeWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "packet-mark")]
    pub packet_mark: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "max-limit")]
    pub max_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-limit")]
    pub burst_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-threshold")]
    pub burst_threshold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "burst-time")]
    pub burst_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik firewall mangle rule (`/rest/ip/firewall/mangle`).
/// Used for policy-based routing (marking packets with routing marks).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirewallMangle {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub chain: Option<String>,
    pub action: Option<String>,
    #[serde(rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(rename = "dst-address")]
    pub dst_address: Option<String>,
    pub protocol: Option<String>,
    #[serde(rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(rename = "src-port")]
    pub src_port: Option<String>,
    #[serde(rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(rename = "out-interface")]
    pub out_interface: Option<String>,
    #[serde(rename = "new-routing-mark")]
    pub new_routing_mark: Option<String>,
    #[serde(rename = "new-connection-mark")]
    pub new_connection_mark: Option<String>,
    #[serde(rename = "new-packet-mark")]
    pub new_packet_mark: Option<String>,
    pub passthrough: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
    pub bytes: Option<String>,
    pub packets: Option<String>,
}

/// MikroTik firewall mangle write payload.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallMangleWriteRequest {
    pub chain: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-port")]
    pub dst_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-port")]
    pub src_port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "in-interface")]
    pub in_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "out-interface")]
    pub out_interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "new-routing-mark")]
    pub new_routing_mark: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "new-connection-mark"
    )]
    pub new_connection_mark: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "new-packet-mark")]
    pub new_packet_mark: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passthrough: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik routing rule (`/rest/routing/rule`).
/// Used for policy routing — directing traffic to specific routing tables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingRule {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    #[serde(rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(rename = "routing-mark")]
    pub routing_mark: Option<String>,
    pub action: Option<String>,
    pub table: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik routing rule write payload.
#[derive(Debug, Clone, Serialize)]
pub struct RoutingRuleWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none", rename = "dst-address")]
    pub dst_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "src-address")]
    pub src_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "routing-mark")]
    pub routing_mark: Option<String>,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik netwatch entry (`/rest/tool/netwatch`).
/// Used for gateway health monitoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Netwatch {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub host: Option<String>,
    #[serde(rename = "type")]
    pub check_type: Option<String>,
    pub interval: Option<String>,
    pub timeout: Option<String>,
    pub status: Option<String>,
    pub since: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik netwatch write payload.
#[derive(Debug, Clone, Serialize)]
pub struct NetwatchWriteRequest {
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "type")]
    pub check_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
}

/// MikroTik routing table (`/rest/routing/table`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingTable {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub fib: Option<String>,
    pub comment: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik BGP connection (`/rest/routing/bgp/connection`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgpConnection {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "remote.address")]
    pub remote_address: Option<String>,
    #[serde(rename = "remote.as")]
    pub remote_as: Option<String>,
    #[serde(rename = "local.role")]
    pub local_role: Option<String>,
    #[serde(rename = "routing-table")]
    pub routing_table: Option<String>,
    #[serde(rename = "as")]
    pub local_as: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik OSPF instance (`/rest/routing/ospf/instance`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OspfInstance {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "router-id")]
    pub router_id: Option<String>,
    pub version: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik OSPF area (`/rest/routing/ospf/area`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OspfArea {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "area-id")]
    pub area_id: Option<String>,
    pub instance: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik IPv6 ND interface (`/rest/ipv6/nd`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ipv6Nd {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub interface: Option<String>,
    #[serde(rename = "ra-interval")]
    pub ra_interval: Option<String>,
    #[serde(rename = "ra-delay")]
    pub ra_delay: Option<String>,
    #[serde(rename = "ra-lifetime")]
    pub ra_lifetime: Option<String>,
    pub managed: Option<String>,
    pub other: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// A MikroTik OpenVPN server (`/rest/interface/ovpn-server/server`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvpnServer {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    /// Set on a record.
    pub disabled: Option<String>,
    /// Set on the single settings object of older versions.
    pub enabled: Option<String>,
    pub port: Option<String>,
    pub mode: Option<String>,
    #[serde(rename = "default-profile")]
    pub default_profile: Option<String>,
    pub certificate: Option<String>,
    #[serde(rename = "require-client-certificate")]
    pub require_client_certificate: Option<String>,
    pub auth: Option<String>,
    pub cipher: Option<String>,
    pub protocol: Option<String>,
    #[serde(rename = "netmask")]
    pub netmask: Option<String>,
}

impl OvpnServer {
    pub fn is_enabled(&self) -> bool {
        let yes = |v: &String| v == "true" || v == "yes";
        match (&self.enabled, &self.disabled) {
            (Some(enabled), _) => yes(enabled),
            (None, Some(disabled)) => !yes(disabled),
            (None, None) => false,
        }
    }
}

/// The answer to `GET /rest/interface/ovpn-server/server`.
#[derive(Debug, Clone)]
pub enum OvpnServers {
    /// Current RouterOS: a list of servers, each with an ID.
    Records(Vec<OvpnServer>),
    /// Older RouterOS: one settings object without an ID.
    Single(Box<OvpnServer>),
}

impl OvpnServers {
    pub fn into_vec(self) -> Vec<OvpnServer> {
        match self {
            Self::Records(servers) => servers,
            Self::Single(server) => vec![*server],
        }
    }
}

/// MikroTik OpenVPN server write payload, for a record.
#[derive(Debug, Clone, Serialize)]
pub struct OvpnServerWriteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "default-profile")]
    pub default_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cipher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

/// Active OpenVPN server connection/interface (`/rest/interface/ovpn-server`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvpnServerBinding {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "client-address")]
    pub client_address: Option<String>,
    pub uptime: Option<String>,
    pub encoding: Option<String>,
    pub user: Option<String>,
    pub running: Option<String>,
    pub disabled: Option<String>,
}

/// MikroTik PPP secret (`/rest/ppp/secret`) — used for OpenVPN user auth.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PppSecret {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub service: Option<String>,
    pub profile: Option<String>,
    #[serde(rename = "local-address")]
    pub local_address: Option<String>,
    #[serde(rename = "remote-address")]
    pub remote_address: Option<String>,
    pub routes: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}

/// MikroTik PPP active connections (`/rest/ppp/active`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PppActive {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    pub service: Option<String>,
    #[serde(rename = "caller-id")]
    pub caller_id: Option<String>,
    pub address: Option<String>,
    pub uptime: Option<String>,
    pub encoding: Option<String>,
}

/// MikroTik certificate (`/rest/certificate`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtCertificate {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "common-name")]
    pub common_name: Option<String>,
    pub fingerprint: Option<String>,
    #[serde(rename = "key-type")]
    pub key_type: Option<String>,
    #[serde(rename = "key-size")]
    pub key_size: Option<String>,
    #[serde(rename = "days-valid")]
    pub days_valid: Option<String>,
    #[serde(rename = "trusted")]
    pub trusted: Option<String>,
    #[serde(rename = "invalid-before")]
    pub invalid_before: Option<String>,
    #[serde(rename = "invalid-after")]
    pub invalid_after: Option<String>,
    #[serde(rename = "expires-after")]
    pub expires_after: Option<String>,
    #[serde(rename = "private-key")]
    pub private_key: Option<String>,
    pub ca: Option<String>,
    pub issuer: Option<String>,
    #[serde(rename = "serial-number")]
    pub serial_number: Option<String>,
    #[serde(rename = "subject-alt-name")]
    pub subject_alt_name: Option<String>,
    #[serde(rename = "authority-key-id")]
    pub authority_key_id: Option<String>,
    #[serde(rename = "subject-key-id")]
    pub subject_key_id: Option<String>,
}

/// MikroTik WireGuard peer (`/rest/interface/wireguard/peers`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WgPeer {
    #[serde(rename = ".id")]
    pub id: Option<String>,
    pub interface: Option<String>,
    #[serde(rename = "public-key")]
    pub public_key: Option<String>,
    #[serde(rename = "endpoint-address")]
    pub endpoint_address: Option<String>,
    #[serde(rename = "endpoint-port")]
    pub endpoint_port: Option<String>,
    #[serde(rename = "allowed-address")]
    pub allowed_address: Option<String>,
    #[serde(rename = "current-endpoint-address")]
    pub current_endpoint_address: Option<String>,
    #[serde(rename = "current-endpoint-port")]
    pub current_endpoint_port: Option<String>,
    pub rx: Option<String>,
    pub tx: Option<String>,
    #[serde(rename = "last-handshake")]
    pub last_handshake: Option<String>,
    pub disabled: Option<String>,
    pub comment: Option<String>,
}
