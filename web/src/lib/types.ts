/**
 * Shared TypeScript types for Panoptikon frontend.
 * These mirror the Rust server's API response shapes.
 */

// ─── Devices ────────────────────────────────────────────

export interface Device {
  id: string;
  mac: string;
  name: string | null;
  hostname: string | null;
  vendor: string | null;
  icon: string;
  notes: string | null;
  is_known: boolean;
  is_favorite: boolean;
  first_seen_at: string;
  last_seen_at: string;
  is_online: boolean;
  /** Current IP addresses — backend returns plain strings. */
  ips: string[];
  ip_seen_at?: Record<string, string>;
  /** mDNS/Bonjour discovered service types (comma-separated). */
  mdns_services?: string | null;
  agent?: AgentSummary | null;
  /** Muted until timestamp (if device is muted). */
  muted_until?: string | null;
  /** OS family (e.g. "iOS", "Android", "Windows", "Linux", "macOS"). */
  os_family?: string | null;
  /** OS version string (if known). */
  os_version?: string | null;
  /** Device type (e.g. "phone", "laptop", "router", "printer"). */
  device_type?: string | null;
  /** Device model name (e.g. "iPhone SE 2022"). */
  device_model?: string | null;
  /** Device brand (e.g. "Apple", "Samsung"). */
  device_brand?: string | null;
  /** Which enrichment source provided the identification. */
  enrichment_source?: string | null;
  /** Whether user has manually corrected the enrichment. */
  enrichment_corrected?: boolean | null;
  /** Whether the MAC address is locally administered (randomized). */
  is_randomized_mac?: boolean | null;
  /** Custom name override (user-defined). */
  custom_name?: string | null;
  /** Custom device type override. */
  custom_type?: string | null;
  /** Custom OS override. */
  custom_os?: string | null;
  /** Custom vendor/manufacturer override. */
  custom_vendor?: string | null;
  /** Custom model override. */
  custom_model?: string | null;
  /** Icon override (user-picked). */
  icon_override?: string | null;
  /** Whether this device was manually created (not auto-discovered). */
  is_manual?: boolean | null;
  /** Physical location. */
  location?: string | null;
  /** Asset owner. */
  owner?: string | null;
  /** Comma-separated tags. */
  tags?: string | null;
  /** Manual CPU spec entry. */
  cpu_manual?: string | null;
  /** Manual RAM spec entry. */
  ram_manual?: string | null;
  /** Manual disk spec entry. */
  disk_manual?: string | null;
  /** Purchase date. */
  purchase_date?: string | null;
  /** Warranty expiry date. */
  warranty_expiry?: string | null;
  /** Serial number (manual entry). */
  serial_number?: string | null;
  /** Critical/pinned flag for infrastructure health. null=auto, true=pinned, false=excluded. */
  is_critical?: boolean | null;
  /** 24-hour online/offline timeline (one boolean per hour, oldest first). */
  status_timeline?: boolean[] | null;
}

// ─── Device Sysinfo (hardware inventory from agent) ───

export interface DeviceSysinfo {
  device_id: string;
  reported_at: string;
  os_name: string | null;
  os_version: string | null;
  os_build: string | null;
  hardware_model: string | null;
  cpu_name: string | null;
  cpu_cores: number | null;
  cpu_speed: string | null;
  ram_total: string | null;
  gpu_name: string | null;
  disk_name: string | null;
  disk_size: string | null;
  serial_number: string | null;
  hostname: string | null;
  uptime_seconds: number | null;
  // Fastfetch-enriched fields
  bios_vendor: string | null;
  bios_version: string | null;
  motherboard_name: string | null;
  ram_type: string | null;
  ram_speed: string | null;
  gpu_vram: string | null;
}

export interface AgentSummary {
  id: string;
  name: string | null;
  cpu_percent: number | null;
  memory_percent: number | null;
  is_online: boolean;
}

// ─── Agents ─────────────────────────────────────────────

export interface Agent {
  id: string;
  name: string | null;
  hostname: string | null;
  os_name: string | null;
  os_version: string | null;
  platform: string | null;
  version: string | null;
  is_online: boolean;
  last_report_at: string | null;
  created_at: string;
  // Hardware inventory (from device_sysinfo)
  hardware_model?: string | null;
  cpu_name?: string | null;
  cpu_cores?: number | null;
  cpu_speed?: string | null;
  gpu_name?: string | null;
  disk_name?: string | null;
  disk_size?: string | null;
  serial_number?: string | null;
  uptime_seconds?: number | null;
  // Fastfetch-enriched fields
  bios_vendor?: string | null;
  bios_version?: string | null;
  motherboard_name?: string | null;
  ram_type?: string | null;
  ram_speed?: string | null;
  gpu_vram?: string | null;
}

// Fastfetch rich hardware info (raw from agent)
export interface FastfetchInfo {
  cpu?: {
    name?: string | null;
    vendor?: string | null;
    cores_physical?: number | null;
    cores_logical?: number | null;
    freq_base_mhz?: number | null;
    freq_max_mhz?: number | null;
    temperature?: number | null;
  } | null;
  gpu?: Array<{
    name?: string | null;
    vendor?: string | null;
    driver?: string | null;
    type?: string | null;
    vram_mb?: number | null;
    temperature?: number | null;
  }> | null;
  memory?: {
    total_bytes?: number | null;
    used_bytes?: number | null;
  } | null;
  storage?: Array<{
    name?: string | null;
    mountpoint?: string | null;
    filesystem?: string | null;
    total_bytes?: number | null;
    used_bytes?: number | null;
  }> | null;
  os?: {
    name?: string | null;
    version?: string | null;
    id?: string | null;
    pretty_name?: string | null;
  } | null;
  host?: {
    name?: string | null;
    vendor?: string | null;
    version?: string | null;
    serial?: string | null;
  } | null;
  bios?: {
    vendor?: string | null;
    version?: string | null;
    date?: string | null;
    bios_type?: string | null;
  } | null;
  kernel?: {
    name?: string | null;
    release?: string | null;
    architecture?: string | null;
  } | null;
  battery?: Array<{
    capacity?: number | null;
    status?: string | null;
  }> | null;
  physical_memory?: Array<{
    size_bytes?: number | null;
    speed_mts?: number | null;
    mem_type?: string | null;
    bank_locator?: string | null;
  }> | null;
}

export interface AgentCreateResponse {
  id: string;
  api_key: string;
}

export interface AgentReport {
  id: number;
  cpu_percent: number | null;
  mem_used: number | null;
  mem_total: number | null;
  reported_at: string;
}

// ─── Alerts ─────────────────────────────────────────────

export interface Alert {
  id: string;
  type:
    | "device_online"
    | "device_offline"
    | "new_device"
    | "high_bandwidth"
    | "agent_offline"
    | "certificate_expiring";
  device_id: string | null;
  agent_id: string | null;
  message: string;
  details: string | null;
  is_read: boolean;
  severity: "INFO" | "WARNING" | "CRITICAL";
  acknowledged_at: string | null;
  acknowledged_by: string | null;
  created_at: string;
  /** When the problem of this alert was over. */
  resolved_at?: string | null;
}

/** Numbers over all alerts (of one device); each alert is in one of them. */
export interface AlertCounts {
  total: number;
  /** Open problems: not acknowledged and not over. */
  critical: number;
  warning: number;
  info: number;
  /** Problems that are over and were not acknowledged. */
  solved: number;
  acknowledged: number;
}

// ─── Dashboard / Stats ──────────────────────────────────

/** Shape returned by the /api/v1/dashboard/stats endpoint. */
export type DashboardRouterType = "mikrotik" | "pfsense" | "none";

export interface DashboardStats {
  router_status: string;
  router_type: DashboardRouterType;
  devices_online: number;
  devices_total: number;
  alerts_unread: number;
  wan_rx_bps: number;
  wan_tx_bps: number;
  /** Number of critical (infra) devices currently online. */
  critical_online: number;
  /** Total number of critical (infra) devices. */
  critical_total: number;
}

/** A single critical device returned by /api/v1/dashboard/critical-devices. */
export interface CriticalDevice {
  id: string;
  name: string | null;
  hostname: string | null;
  ip: string | null;
  vendor: string | null;
  device_type: string | null;
  is_online: boolean;
  last_seen_at: string | null;
  /** "pinned" or "auto" */
  classification: string;
}

export interface TopDevice {
  id: string;
  name: string | null;
  hostname: string | null;
  ip: string | null;
  vendor: string | null;
  rx_bps: number;
  tx_bps: number;
}

/** Shape returned by /api/v1/dashboard/critical-devices. */
export interface CriticalDevice {
  id: string;
  name: string | null;
  hostname: string | null;
  ip: string | null;
  vendor: string | null;
  device_type: string | null;
  is_online: boolean;
  last_seen_at: string | null;
  /** How the device was classified: "pinned" or "auto". */
  classification: string;
}

// ─── Topology Graph ─────────────────────────────────────

/** A device node in the topology graph (lighter than full Device). */
export interface TopologyDevice {
  id: string;
  mac: string;
  name: string | null;
  hostname: string | null;
  vendor: string | null;
  is_online: boolean;
  ips: string[];
  custom_name: string | null;
  custom_type: string | null;
  custom_vendor: string | null;
  device_type: string | null;
  device_model: string | null;
  device_brand: string | null;
  mdns_services: string | null;
  icon: string;
  first_seen_at: string;
  last_seen_at: string;
  os_family: string | null;
  os_version: string | null;
  location: string | null;
  owner: string | null;
  tags: string | null;
  rx_bps: number;
  tx_bps: number;
  /** DHCP lease status (e.g. "bound", "active") */
  dhcp_lease_status?: string | null;
  /** DHCP server / pool that issued the lease */
  dhcp_server?: string | null;
  /** DHCP lease expiry / remaining time */
  dhcp_expires?: string | null;
  /** DHCP hostname (reported by the client) */
  dhcp_hostname?: string | null;
  /** Bridge port the device was last seen on */
  bridge_port?: string | null;
  /** Bridge name (from MikroTik bridge host table) */
  bridge_name?: string | null;
}

/** Router hub node in the topology graph. */
export interface TopologyRouter {
  /** With Lab off: "gateway" (see gateway_ip) or "none" (no source names the router). */
  router_type: DashboardRouterType | "unknown" | "gateway" | "none";
  is_online: boolean;
  wan_ip: string | null;
  hostname: string | null;
  version: string | null;
  /** Default gateway of its own subnet; the router of other subnets is not known. */
  gateway_ip?: string;
}

/** Saved node position for the topology layout. */
export interface NodePosition {
  node_id: string;
  x: number;
  y: number;
  pinned: boolean;
}

/** Complete topology graph response from /api/v1/topology/graph. */
export interface TopologyGraph {
  devices: TopologyDevice[];
  router: TopologyRouter;
  positions: NodePosition[];
}

// ─── Traffic ────────────────────────────────────────────

export interface TrafficHistoryPoint {
  minute: string;
  rx_bps: number;
  tx_bps: number;
}

export interface DeviceTrafficPoint {
  time: string;
  rx_bps: number;
  tx_bps: number;
  max_rx_bps: number | null;
  max_tx_bps: number | null;
}

// ─── NetFlow ────────────────────────────────────────────

export interface NetflowStatus {
  enabled: boolean;
  port: number;
  flows_received: number;
}

// ─── Router ─────────────────────────────────────────────

export interface RouterStatus {
  configured: boolean;
  reachable: boolean;
  version: string | null;
  uptime: string | null;
  hostname: string | null;
}

export interface SpeedTestResult {
  download_mbps: number;
  upload_mbps: number;
  ping_ms: number;
  jitter_ms: number;
  packet_loss: number;
  isp: string;
  server: string;
  result_url: string | null;
  tested_at: string;
  error: string | null;
}


// ─── DHCP Static Mappings ──────────────────────────────

export interface DhcpStaticMapping {
  network: string;
  subnet: string;
  name: string;
  mac: string;
  ip: string;
}

// ─── DHCP Server Config ────────────────────────────────

export interface DhcpPoolRange {
  name: string;
  start: string;
  stop: string;
}

export interface DhcpSubnetConfig {
  subnet: string;
  default_router: string | null;
  name_server: string | null;
  domain_name: string | null;
  lease: string | null;
  ntp_server: string | null;
  ranges: DhcpPoolRange[];
  static_mapping_count: number;
  disabled: boolean;
}

export interface DhcpSharedNetwork {
  name: string;
  subnets: DhcpSubnetConfig[];
}

export interface DhcpServerConfig {
  shared_networks: DhcpSharedNetwork[];
}

export interface UpdateDhcpSubnetRequest {
  default_router?: string;
  name_server?: string;
  domain_name?: string;
  lease?: number;
  ntp_server?: string;
}

export interface CreateDhcpSubnetRequest {
  network: string;
  subnet: string;
  default_router?: string;
  name_server?: string;
  domain_name?: string;
  lease?: number;
  range_start?: string;
  range_stop?: string;
}

export interface DhcpPoolRangeRequest {
  start: string;
  stop: string;
}

// ─── NAT Destination (Port Forwarding) ──────────────────

export interface NatDestinationRule {
  rule: number;
  description: string | null;
  inbound_interface: string | null;
  external_port: string | null;
  internal_ip: string | null;
  internal_port: string | null;
  protocol: string | null;
}

// ─── Firewall ───────────────────────────────────────────

export interface FirewallRule {
  number: number;
  action: string;
  source: string | null;
  destination: string | null;
  protocol: string | null;
  state: string | null;
  description: string | null;
  disabled: boolean;
}

export interface FirewallChain {
  name: string;
  default_action: string;
  rules: FirewallRule[];
  /** Config path components: [ip_version, direction, filter_type] */
  path: string[];
}

export interface FirewallRuleRequest {
  number: number;
  action: string;
  protocol?: string;
  source_address?: string;
  source_port?: string;
  destination_address?: string;
  destination_port?: string;
  description?: string;
  state?: string[];
  disabled: boolean;
}

export interface FirewallConfig {
  chains: FirewallChain[];
}

export interface FirewallAddressGroup {
  name: string;
  description: string | null;
  members: string[];
}

export interface FirewallNetworkGroup {
  name: string;
  description: string | null;
  members: string[];
}

export interface FirewallPortGroup {
  name: string;
  description: string | null;
  members: string[];
}

export interface FirewallGroups {
  address_groups: FirewallAddressGroup[];
  network_groups: FirewallNetworkGroup[];
  port_groups: FirewallPortGroup[];
}

export interface SpeedTestHistoryEntry {
  id: number;
  tested_at: string;
  download_mbps: number;
  upload_mbps: number;
  ping_ms: number;
  jitter_ms: number;
  packet_loss: number;
  isp: string;
  server_name: string;
  result_url: string | null;
}

export interface SpeedTestHistoryResponse {
  items: SpeedTestHistoryEntry[];
  total: number;
}

/** Summary returned by POST /api/v1/scanner/trigger. */
export interface ScanSummary {
  new_devices: number;
  updated_devices: number;
  offline_devices: number;
  total_scanned: number;
  sources: string[];
}

export interface GatewayConnectionSettings {
  gateway_api_url: string | null;
  gateway_api_client_cert_path: string | null;
  gateway_api_client_key_path: string | null;
  gateway_api_ca_cert_path: string | null;
  gateway_api_server_pins: string | null;
}

export interface SettingsData extends GatewayConnectionSettings {
  webhook_url: string | null;
  // Network Scanner
  scan_interval_seconds: number | null;
  scan_subnets: string | null;
  ping_sweep_enabled: boolean | null;
  nmap_scan_enabled: boolean;
  netbios_scan_enabled: boolean;
  snmp_scan_enabled: boolean;
  http_fingerprint_enabled: boolean;
  // Data Retention
  retention_traffic_hours: number | null;
  retention_alerts_days: number | null;
  retention_agent_reports_days: number | null;
  // Speed Test
  speedtest_retention_days: number | null;
  speedtest_auto_interval_hours: number | null;
  // Nginx Proxy Manager
  npm_url: string | null;
  npm_email: string | null;
  npm_password_set: boolean;
  // MikroTik
  mikrotik_url: string | null;
  mikrotik_user: string | null;
  mikrotik_password_set: boolean;
  mikrotik_enabled: boolean;
  // Unbound DNS
  unbound_control_path: string | null;
  // Caddy Reverse Proxy
  caddy_admin_url: string | null;
  // Xiaomi Mesh
  xiaomi_mesh_enabled: boolean;
  xiaomi_mesh_ip: string | null;
  xiaomi_mesh_password_set: boolean;
  xiaomi_mesh_poll_interval: number | null;
  xiaomi_mesh_proxy_host: string | null;
  // Cloudflare Tunnel
  cloudflare_api_token_set: boolean;
  cloudflare_account_id: string | null;
  cloudflare_tunnel_id: string | null;
  // pfSense
  pfsense_enabled: boolean;
  pfsense_host: string | null;
  pfsense_port: number | null;
  pfsense_username: string | null;
  pfsense_auth_type: string | null;
  pfsense_password_set: boolean;
  pfsense_private_key_set: boolean;
  // SMTP Email
  smtp_host: string | null;
  smtp_port: number | null;
  smtp_username: string | null;
  smtp_password_set: boolean;
  smtp_from_email: string | null;
  smtp_to_email: string | null;
  smtp_tls_enabled: boolean;
  // SNMP
  snmp_community: string | null;
  snmp_version: string | null;
  snmp_port: number | null;
  snmp_timeout_seconds: number | null;
  snmp_retries: number | null;
  default_router: string | null;
  // Advanced / Legacy
  show_legacy_routers: boolean;
  ui_lab_enabled: boolean;
}

// ─── Nginx Proxy Manager ─────────────────────────────────

export interface NpmConnectionStatus {
  configured: boolean;
  reachable: boolean;
  host_count: number | null;
}

export interface NpmProxyHost {
  id: number;
  domain_names: string[];
  forward_host: string;
  forward_port: number;
  forward_scheme: string;
  enabled: boolean;
  ssl_forced: boolean;
  certificate_id: number | string | null;
  access_list_id: number | string | null;
  hsts_enabled: boolean;
  http2_support: boolean;
  block_exploits: boolean;
  allow_websocket_upgrade: boolean;
  advanced_config: string | null;
}

export interface NpmProxyHostRequest {
  domain_names: string[];
  forward_host: string;
  forward_port: number;
  forward_scheme: string;
  certificate_id: number | string;
  access_list_id: number | string;
  ssl_forced: boolean;
  hsts_enabled: boolean;
  http2_support: boolean;
  block_exploits: boolean;
  allow_websocket_upgrade: boolean;
  advanced_config: string;
}

export interface NpmCertificate {
  id: number;
  provider: string;
  nice_name: string;
  domain_names: string[];
  expires_on: string | null;
  created_on: string | null;
  status: "valid" | "expiring" | "expired" | "unknown";
  days_remaining: number | null;
}

export interface NpmRedirectionHost {
  id: number;
  domain_names: string[];
  forward_http_code: number;
  forward_scheme: string;
  forward_domain_name: string;
  preserve_path: boolean;
  ssl_forced: boolean;
  block_exploits: boolean;
  enabled: boolean;
}

export interface NpmStream {
  id: number;
  incoming_port: number;
  forwarding_host: string;
  forwarding_port: number;
  tcp_forwarding: boolean;
  udp_forwarding: boolean;
  enabled: boolean;
}

export interface NpmDeadHost {
  id: number;
  domain_names: string[];
  ssl_forced: boolean;
  enabled: boolean;
}

export interface NpmAccessListClient {
  address: string;
  directive: string;
}

export interface NpmAccessList {
  id: number;
  name: string;
  satisfy_any: boolean;
  pass_auth: boolean;
  clients: NpmAccessListClient[];
  client_count: number;
  created_on: string | null;
  modified_on: string | null;
}

export interface NpmAccessListRequest {
  name: string;
  satisfy_any: boolean;
  pass_auth: boolean;
  clients: NpmAccessListClient[];
}

export interface DbSizeData {
  size_bytes: number;
}

// ─── Search ─────────────────────────────────────────────

export interface SearchDevice {
  id: string;
  ip_address: string | null;
  hostname: string | null;
  name: string | null;
  mac_address: string;
  vendor: string | null;
  is_online: boolean;
}

export interface SearchAgent {
  id: string;
  name: string | null;
  hostname: string | null;
  is_online: boolean;
}

export interface SearchAlert {
  id: string;
  message: string;
  severity: "INFO" | "WARNING" | "CRITICAL";
  created_at: string;
}

export interface SearchSshTarget {
  id: string;
  name: string;
  host: string;
  username: string;
  is_online: boolean;
}

export interface SearchAsset {
  id: string;
  name: string;
  asset_type: string;
  location: string | null;
  serial_number: string | null;
}

export interface SearchResponse {
  devices: SearchDevice[];
  agents: SearchAgent[];
  alerts: SearchAlert[];
  ssh_targets: SearchSshTarget[];
  assets: SearchAsset[];
}

// ─── Audit Log ─────────────────────────────────────────

export interface AuditLogEntry {
  id: number;
  created_at: string;
  action: string;
  description: string;
  commands: string;
  success: boolean;
  error_msg: string | null;
}

export interface AuditLogListResponse {
  items: AuditLogEntry[];
  total: number;
  page: number;
  per_page: number;
}

// ─── DNS Forwarding ─────────────────────────────────────

export interface DnsForwardingConfig {
  name_servers: string[];
  domain_overrides: DnsDomainOverride[];
  listen_addresses: string[];
  allow_from: string[];
  cache_size: number | null;
}

export interface DnsDomainOverride {
  domain: string;
  server: string;
}

// ─── WireGuard VPN ──────────────────────────────────────

export interface WireguardPeer {
  name: string;
  public_key: string | null;
  allowed_ips: string[];
  endpoint: string | null;
  persistent_keepalive: number | null;
  last_handshake: number | null;
  rx_bytes: number | null;
  tx_bytes: number | null;
}

export interface WireguardInterface {
  name: string;
  address: string | null;
  port: number | null;
  public_key: string | null;
  peers: WireguardPeer[];
  status: string | null;
}

export interface WireguardKeyPair {
  private_key: string;
  public_key: string;
}

export interface ClientConfigResponse {
  config: string;
  private_key: string;
  public_key: string;
}

// ─── OpenVPN ────────────────────────────────────────────

export interface OpenVpnConnectedClient {
  common_name: string;
  real_address: string | null;
  virtual_address: string | null;
  bytes_received: number | null;
  bytes_sent: number | null;
  connected_since: string | null;
}

export interface OpenVpnInterface {
  name: string;
  mode: string | null;
  protocol: string | null;
  local_port: number | null;
  local_address: string | null;
  remote_host: string | null;
  remote_port: number | null;
  encryption: string | null;
  hash: string | null;
  subnet: string | null;
  description: string | null;
  status: string | null;
  tls_ca_cert: string | null;
  tls_cert: string | null;
  tls_key: string | null;
  tls_dh: string | null;
  push_routes: string[];
  clients: OpenVpnConnectedClient[];
  disabled: boolean;
}

export interface CreateOpenVpnInterfaceRequest {
  name: string;
  mode: string;
  protocol?: string;
  local_port?: number;
  local_address?: string;
  remote_host?: string;
  remote_port?: number;
  encryption?: string;
  hash?: string;
  subnet?: string;
  description?: string;
  tls_ca_cert?: string;
  tls_cert?: string;
  tls_key?: string;
  tls_dh?: string;
  push_routes?: string[];
}

// ─── System Info ───────────────────────────────────────

export interface CpuLoad {
  load1: number;
  load5: number;
  load15: number;
}

export interface MemoryUsage {
  total: number;
  used: number;
  free: number;
  percent: number;
}

export interface DiskUsage {
  filesystem: string;
  size: string;
  used: string;
  available: string;
  percent: number;
  mount: string;
}

export interface SystemInfo {
  version: string | null;
  uptime: string | null;
  cpu_load: CpuLoad | null;
  memory: MemoryUsage | null;
  disk: DiskUsage[];
}

export interface SyslogResponse {
  lines: string[];
}

// ─── Auth ───────────────────────────────────────────────

export interface AuthStatus {
  authenticated: boolean;
  needs_setup: boolean;
  sso_enabled: boolean;
  sso_login_url: string | null;
}

export interface LoginResponse {
  message: string;
}

// ─── Services Wizard (Caddy + MikroTik) ────────────────

export interface AddServiceRequest {
  name: string;
  description?: string;
  internal_ip: string;
  internal_port: number;
  forward_scheme?: string;
  /** Domain for Caddy reverse proxy entry. */
  domain?: string;
  /** Enable automatic TLS via Caddy. */
  tls_enabled?: boolean;
  /** If true, create a MikroTik dst-nat rule for port forwarding. */
  create_port_forward?: boolean;
  /** External port for port-forward rule. */
  external_port?: number;
  /** Protocol for port-forward rule (default: "tcp"). */
  protocol?: string;
  /** Comment for MikroTik rule. */
  mikrotik_comment?: string;
}

export interface StepResult {
  step: string;
  success: boolean;
  message: string;
  resource_id: string | null;
}

export interface AddServiceResponse {
  success: boolean;
  steps: StepResult[];
}

export interface RemoveResource {
  /** "caddy_proxy_host" or "mikrotik_port_forward" */
  resource_type: string;
  resource_id: string;
}

export interface RemoveServiceRequest {
  name: string;
  resources: RemoveResource[];
}

export interface RemoveServiceResponse {
  success: boolean;
  steps: StepResult[];
}

// ─── Assets (IT inventory) ───────────────────────────────

export type AssetType =
  | "server"
  | "workstation"
  | "vm"
  | "container"
  | "nas"
  | "router"
  | "access_point"
  | "switch"
  | "iot"
  | "phone"
  | "printer"
  | "unknown";

export type AssetStatus =
  | "active"
  | "inactive"
  | "maintenance"
  | "retired"
  | "disposed";

export interface Asset {
  id: string;
  name: string;
  asset_type: AssetType;
  status: AssetStatus;
  location: string | null;
  owner: string | null;
  tags: string | null;
  notes: string | null;
  purchase_date: string | null;
  serial_number: string | null;
  device_id: string | null;
  agent_id: string | null;
  ssh_target_id: string | null;
  created_at: string;
  updated_at: string;
  // Linked device data
  ip: string | null;
  mac: string | null;
  device_online: boolean | null;
  device_last_seen: string | null;
  // Linked agent data
  agent_name: string | null;
  agent_os: string | null;
  agent_online: boolean | null;
  // Linked SSH target data
  ssh_name: string | null;
  ssh_os: string | null;
  ssh_online: boolean | null;
}

export interface AssetRequest {
  name?: string;
  asset_type?: AssetType;
  status?: AssetStatus;
  location?: string;
  owner?: string;
  tags?: string;
  notes?: string;
  purchase_date?: string;
  serial_number?: string;
  device_id?: string;
  agent_id?: string;
  ssh_target_id?: string;
}

export interface AssetImportRow {
  name: string;
  asset_type?: string;
  status?: string;
  location?: string;
  owner?: string;
  tags?: string;
  notes?: string;
  purchase_date?: string;
  serial_number?: string;
}

export interface AssetImportResponse {
  imported: number;
  skipped: number;
  errors: string[];
}

export interface AssetAutoLinkResponse {
  linked: number;
  details: string[];
}

export interface AssetSyncFromDevicesResponse {
  created: number;
  skipped: number;
  details: string[];
}

// ─── SSH Targets (agentless monitoring) ─────────────────

export interface SshTarget {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  auth_type: "password" | "key";
  has_password: boolean;
  has_private_key: boolean;
  poll_interval_secs: number;
  enabled: boolean;
  created_at: string;
  // Latest report data:
  hostname: string | null;
  os_name: string | null;
  os_version: string | null;
  cpu_percent: number | null;
  mem_total: number | null;
  mem_used: number | null;
  disk_total: number | null;
  disk_used: number | null;
  uptime_seconds: number | null;
  last_report_at: string | null;
  is_online: boolean;
}

export interface SshTargetRequest {
  name: string;
  host: string;
  port: number;
  username: string;
  auth_type: "password" | "key";
  password?: string;
  private_key?: string;
  poll_interval_secs: number;
  enabled: boolean;
}

export interface SshReport {
  id: number;
  hostname: string | null;
  os_name: string | null;
  os_version: string | null;
  cpu_percent: number | null;
  mem_total: number | null;
  mem_used: number | null;
  disk_total: number | null;
  disk_used: number | null;
  uptime_seconds: number | null;
  reported_at: string;
}

export interface SshTestConnectionResponse {
  success: boolean;
  message: string;
}

// ─── MikroTik ──────────────────────────────────────────

export interface MikrotikStatus {
  configured: boolean;
  reachable: boolean;
  version: string | null;
  uptime: string | null;
  cpu_load: string | null;
  total_memory: string | null;
  free_memory: string | null;
  board_name: string | null;
  architecture: string | null;
  platform: string | null;
}

export interface MikrotikInterface {
  name: string;
  iface_type: string | null;
  mac: string | null;
  ip_address: string | null;
  mtu: string | null;
  disabled: boolean;
  running: boolean;
  comment: string | null;
  tx_bytes: string | null;
  rx_bytes: string | null;
}

export interface MikrotikVlan {
  id: string | null;
  vlan_id: string | null;
  name: string | null;
  interface: string | null;
  mtu: string | null;
}

export interface MikrotikVlanRequest {
  vlan_id: number;
  name: string;
  interface: string;
  mtu: number | null;
}

export interface MikrotikRoute {
  dst_address: string;
  gateway: string | null;
  distance: string | null;
  routing_table: string | null;
  active: boolean;
  dynamic: boolean;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikDhcpLease {
  address: string;
  mac_address: string | null;
  host_name: string | null;
  status: string | null;
  expires_after: string | null;
  server: string | null;
  dynamic: boolean;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikDhcpStaticMappingRequest {
  address: string;
  mac_address: string;
  comment?: string;
}

// DHCP Server Pool Configuration types
export interface MikrotikDhcpServer {
  id: string | null;
  name: string | null;
  interface: string | null;
  address_pool: string | null;
  lease_time: string | null;
  disabled: boolean;
  authoritative: string | null;
  dynamic: boolean;
  invalid: boolean;
}

export interface MikrotikDhcpServerUpdateRequest {
  lease_time?: string;
  address_pool?: string;
  disabled?: boolean;
  authoritative?: string;
}

export interface MikrotikDhcpNetwork {
  id: string | null;
  address: string | null;
  gateway: string | null;
  dns_server: string | null;
  domain: string | null;
  ntp_server: string | null;
  comment: string | null;
  dynamic: boolean;
}

export interface MikrotikDhcpNetworkRequest {
  address: string;
  gateway?: string;
  dns_server?: string;
  domain?: string;
  ntp_server?: string;
  comment?: string;
}

export interface MikrotikIpPool {
  id: string | null;
  name: string | null;
  ranges: string | null;
  comment: string | null;
  dynamic: boolean;
}

export interface MikrotikIpPoolRequest {
  name: string;
  ranges: string;
  comment?: string;
}

export interface MikrotikDhcpLogEntry {
  id: string | null;
  time: string | null;
  topics: string | null;
  message: string | null;
}

export interface MikrotikFirewallRule {
  id: string | null;
  chain: string | null;
  action: string | null;
  protocol: string | null;
  src_address: string | null;
  dst_address: string | null;
  src_port: string | null;
  dst_port: string | null;
  in_interface: string | null;
  out_interface: string | null;
  comment: string | null;
  disabled: boolean;
  bytes: string | null;
  packets: string | null;
  time: string | null;
}

export interface MikrotikNatRule {
  id: string | null;
  chain: string | null;
  action: string | null;
  protocol: string | null;
  src_address: string | null;
  dst_address: string | null;
  dst_port: string | null;
  to_addresses: string | null;
  to_ports: string | null;
  in_interface: string | null;
  out_interface: string | null;
  comment: string | null;
  disabled: boolean;
}

export interface MikrotikAddressListEntry {
  id: string | null;
  list: string | null;
  address: string | null;
  comment: string | null;
  disabled: boolean;
  dynamic: boolean;
}

export interface MikrotikFirewall {
  filter_rules: MikrotikFirewallRule[];
  nat_rules: MikrotikNatRule[];
  address_lists: MikrotikAddressListEntry[];
}

export interface MikrotikFirewallFilterRequest {
  chain: string;
  action: string;
  protocol?: string;
  src_address?: string;
  dst_address?: string;
  src_port?: string;
  dst_port?: string;
  in_interface?: string;
  out_interface?: string;
  comment?: string;
  disabled?: boolean;
  time?: string;
}

export interface MikrotikFirewallNatRequest {
  chain: string;
  action: string;
  protocol?: string;
  src_address?: string;
  dst_address?: string;
  dst_port?: string;
  to_addresses?: string;
  to_ports?: string;
  in_interface?: string;
  out_interface?: string;
  comment?: string;
  disabled?: boolean;
}

export interface MikrotikAddressListRequest {
  list: string;
  address: string;
  comment?: string;
}

export interface MikrotikDns {
  servers: string[];
  allow_remote_requests: boolean;
  cache_size: string | null;
  cache_used: string | null;
}

export interface MikrotikWgPeer {
  public_key: string | null;
  endpoint: string | null;
  allowed_address: string | null;
  rx: string | null;
  tx: string | null;
  last_handshake: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikWgInterface {
  name: string;
  listen_port: string | null;
  public_key: string | null;
  mtu: string | null;
  disabled: boolean;
  running: boolean;
  peers: MikrotikWgPeer[];
}

export interface MikrotikWireguard {
  interfaces: MikrotikWgInterface[];
}

// ─── MikroTik Advanced Routing ───────────────────────────

export interface MikrotikMangleRule {
  id: string | null;
  chain: string | null;
  action: string | null;
  src_address: string | null;
  dst_address: string | null;
  protocol: string | null;
  dst_port: string | null;
  src_port: string | null;
  in_interface: string | null;
  out_interface: string | null;
  new_routing_mark: string | null;
  new_connection_mark: string | null;
  new_packet_mark: string | null;
  passthrough: boolean;
  disabled: boolean;
  bytes: string | null;
  packets: string | null;
  comment: string | null;
}

export interface MikrotikMangleRequest {
  chain: string;
  action: string;
  src_address?: string;
  dst_address?: string;
  protocol?: string;
  dst_port?: string;
  src_port?: string;
  in_interface?: string;
  out_interface?: string;
  new_routing_mark?: string;
  new_connection_mark?: string;
  new_packet_mark?: string;
  passthrough?: boolean;
  comment?: string;
  disabled?: boolean;
}

export interface MikrotikRoutingRule {
  id: string | null;
  dst_address: string | null;
  src_address: string | null;
  routing_mark: string | null;
  action: string | null;
  table: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikRoutingRuleRequest {
  dst_address?: string;
  src_address?: string;
  routing_mark?: string;
  action: string;
  table?: string;
  comment?: string;
  disabled?: boolean;
}

export interface MikrotikRoutingTable {
  id: string | null;
  name: string | null;
  fib: boolean;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikNetwatchEntry {
  id: string | null;
  host: string | null;
  check_type: string | null;
  interval: string | null;
  timeout: string | null;
  status: string | null;
  since: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikNetwatchRequest {
  host: string;
  check_type?: string;
  interval?: string;
  timeout?: string;
  comment?: string;
  disabled?: boolean;
}

export interface MikrotikBgpConnection {
  id: string | null;
  name: string | null;
  remote_address: string | null;
  remote_as: string | null;
  local_role: string | null;
  local_as: string | null;
  routing_table: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikOspfInstance {
  id: string | null;
  name: string | null;
  router_id: string | null;
  version: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikOspfArea {
  id: string | null;
  name: string | null;
  area_id: string | null;
  instance: string | null;
  disabled: boolean;
  comment: string | null;
}

export interface MikrotikDynamicRouting {
  bgp_connections: MikrotikBgpConnection[];
  ospf_instances: MikrotikOspfInstance[];
  ospf_areas: MikrotikOspfArea[];
}

export interface MikrotikIpv6Nd {
  id: string | null;
  interface: string | null;
  ra_interval: string | null;
  ra_delay: string | null;
  ra_lifetime: string | null;
  managed: boolean;
  other: boolean;
  disabled: boolean;
  comment: string | null;
}

// ─── Alert Rules ─────────────────────────────────────────

export interface AlertRule {
  id: string;
  rule_type: "device_offline" | "bandwidth_threshold" | "new_device";
  enabled: boolean;
  threshold_value: number | null;
  notify_telegram: boolean;
  notify_email: boolean;
  notify_in_app: boolean;
  created_at: string;
  updated_at: string;
}

export interface CreateAlertRuleRequest {
  rule_type: "device_offline" | "bandwidth_threshold" | "new_device";
  enabled?: boolean;
  threshold_value?: number | null;
  notify_telegram?: boolean;
  notify_email?: boolean;
  notify_in_app?: boolean;
}

export interface UpdateAlertRuleRequest {
  enabled?: boolean;
  threshold_value?: number | null;
  notify_telegram?: boolean;
  notify_email?: boolean;
  notify_in_app?: boolean;
}

// ─── Caddy Reverse Proxy ─────────────────────────────────

export interface CaddyPathRoute {
  path: string;
  kind: "proxy" | "redirect";
  upstream?: string;
  scheme?: "http" | "https";
  strip_prefix?: boolean;
  redirect_to?: string;
  status_code?: number | null;
  upstream_host_header?: string;
  upstream_sni?: string;
  upstream_read_timeout_ms?: number;
  upstream_write_timeout_ms?: number;
}

export interface CaddyProxyHost {
  id: string;
  domain: string;
  forward_host: string;
  forward_port: number;
  forward_scheme: string;
  enabled: boolean;
  tls_enabled: boolean;
  kind: "proxy" | "redirect";
  aliases: string[];
  path_routes: CaddyPathRoute[];
  force_https: boolean;
  hsts: boolean;
  hsts_subdomains: boolean;
  upstream_tls_insecure: boolean;
  upstream_sni: string | null;
  upstream_host_header: string | null;
  upstream_read_timeout_ms?: number | null;
  upstream_write_timeout_ms?: number | null;
  fallback_upstream: string | null;
  fallback_host_header: string | null;
  request_headers: Record<string, string>;
  request_headers_delete: string[];
  extra_headers: Record<string, string>;
  response_headers_delete: string[];
  max_body_bytes: number | null;
  flush_immediately: boolean;
  block_exploits: boolean;
  access_list_id: string | null;
  redirect_to: string | null;
  redirect_code: number;
  redirect_preserve_path: boolean;
  custom_routes: unknown[];
  tags: string[];
  notes: string | null;
  source: "manual" | "npm-import" | string;
  npm_id: number | null;
  npm_kind: string | null;
  npm_advanced_config: string | null;
  needs_review: boolean;
  review_reasons: string[];
  created_at: string;
  updated_at: string;
}

/** Create/update body. Only domain + upstream are required (v1 shape). */
export type CaddyProxyHostRequest = {
  domain: string;
  forward_host: string;
  forward_port: number;
  forward_scheme: string;
  tls_enabled: boolean;
} & Partial<
  Omit<
    CaddyProxyHost,
    | "id"
    | "domain"
    | "forward_host"
    | "forward_port"
    | "forward_scheme"
    | "tls_enabled"
    | "enabled"
    | "source"
    | "npm_id"
    | "npm_kind"
    | "npm_advanced_config"
    | "review_reasons"
    | "created_at"
    | "updated_at"
  >
>;

/** Full PUT body from a stored host (PUT replaces the whole definition). */
export function hostToRequest(h: CaddyProxyHost): CaddyProxyHostRequest {
  return {
    domain: h.domain,
    forward_host: h.forward_host,
    forward_port: h.forward_port,
    forward_scheme: h.forward_scheme,
    tls_enabled: h.tls_enabled,
    kind: h.kind,
    aliases: h.aliases,
    path_routes: h.path_routes,
    force_https: h.force_https,
    hsts: h.hsts,
    hsts_subdomains: h.hsts_subdomains,
    upstream_tls_insecure: h.upstream_tls_insecure,
    upstream_sni: h.upstream_sni,
    upstream_host_header: h.upstream_host_header,
    upstream_read_timeout_ms: h.upstream_read_timeout_ms,
    upstream_write_timeout_ms: h.upstream_write_timeout_ms,
    fallback_upstream: h.fallback_upstream,
    fallback_host_header: h.fallback_host_header,
    request_headers: h.request_headers,
    request_headers_delete: h.request_headers_delete,
    extra_headers: h.extra_headers,
    response_headers_delete: h.response_headers_delete,
    max_body_bytes: h.max_body_bytes,
    flush_immediately: h.flush_immediately,
    block_exploits: h.block_exploits,
    access_list_id: h.access_list_id,
    redirect_to: h.redirect_to,
    redirect_code: h.redirect_code,
    redirect_preserve_path: h.redirect_preserve_path,
    custom_routes: h.custom_routes,
    tags: h.tags,
    notes: h.notes,
  };
}

export interface CaddyAccessList {
  id: string;
  name: string;
  allow_cidrs: string[];
  deny_cidrs: string[];
  users: string[];
  satisfy_any: boolean;
  npm_id: number | null;
  host_count: number;
}

export interface CaddyHostRevision {
  id: number;
  host_id: string;
  domain: string;
  action: string;
  actor: string;
  diff: string;
  created_at: string;
  restorable: boolean;
  /** Definition before this change (null on create). */
  before?: CaddyProxyHost | null;
}

export interface CaddyImportCoverageRow {
  feature: string;
  caddy: string;
  hosts: number;
  status: "mapped" | "caddy-default" | "dropped" | "review" | "blocker";
}

export interface CaddyNpmImportReport {
  dry_run: boolean;
  npm_proxy_hosts: number;
  npm_redirection_hosts: number;
  npm_access_lists: number;
  npm_streams: number;
  npm_dead_hosts: number;
  created: number;
  updated: number;
  recreated: { npm_kind: string; npm_id: number; domain: string }[];
  skipped: {
    npm_kind: string;
    npm_id: number;
    domain: string;
    reason: string;
    existing_forward: string | null;
  }[];
  needs_review: {
    npm_kind: string;
    npm_id: number;
    domain: string;
    reasons: string[];
  }[];
  access_lists_created: number;
  access_lists_updated: number;
  coverage: CaddyImportCoverageRow[];
  blockers: string[];
  zones_missing: string[];
}

export interface CaddyStatus {
  configured: boolean;
  reachable: boolean;
  managed: boolean;
  auth_enabled: boolean;
  gate_change_pending: boolean;
  last_sync_ok: boolean | null;
  last_sync_at: string | null;
  last_sync_error: string | null;
  last_sync_route_count: number | null;
  last_sync_locked_out: boolean;
}

/** Caddy ownership settings (GET/PUT /api/v1/caddy/settings). Secrets are write-only. */
export interface CaddySettings {
  caddy_managed: boolean;
  caddy_admin_url: string;
  caddy_admin_resolve_ip: string;
  caddy_admin_user: string;
  caddy_admin_password_set: boolean;
  caddy_admin_password_rotation_pending: boolean;
  caddy_admin_listen: string;
  caddy_lan_ip: string;
  caddy_admin_gate_port: number;
  caddy_admin_gate_host: string;
  caddy_admin_allowed_ranges: string;
  caddy_acme_email: string;
  caddy_acme_ca: string;
  caddy_acme_zones: string;
  caddy_dns_provider: string;
  caddy_dns_token_placeholder: string;
  caddy_dns_resolvers: string;
  caddy_dns_propagation_delay: string;
  caddy_dns_propagation_timeout: string;
  caddy_lane_zone: string;
  caddy_cert_probe_host: string;
  caddy_cert_probe_port: string;
  caddy_cert_probe_interval_secs: string;
  caddy_cert_expiry_threshold_days: string;
  caddy_access_log_target: string;
  caddy_access_log_listen: string;
}

export type CaddySettingsUpdate = Partial<
  Omit<
    CaddySettings,
    "caddy_admin_password_set" | "caddy_admin_password_rotation_pending"
  >
> & { caddy_admin_password?: string };

export interface CaddyCertificate {
  domain: string;
  via: "caddy" | "dns" | string;
  endpoint: string | null;
  proxy_host_id: string | null;
  issuer: string | null;
  subject: string | null;
  sans: string[];
  not_before: string | null;
  not_after: string | null;
  serial: string | null;
  fingerprint_sha256: string | null;
  chain_valid: boolean | null;
  days_remaining: number | null;
  status: "ok" | "expiring" | "expired" | "error";
  error: string | null;
  probed_at: string;
}

export interface CaddyCertificatesResponse {
  probe_running: boolean;
  last_probe_at: string | null;
  interval_secs: number;
  probe_host: string;
  probe_port: number;
  threshold_days: number;
  certificates: CaddyCertificate[];
}

export interface CaddyHealth {
  reachable: boolean;
  latency_ms: number | null;
  error: string | null;
  checked_at: string;
}

export interface CaddyServedBy {
  state: "caddy" | "npm" | "other" | "unresolved";
  ips: string[];
}

export interface CaddyHttpProbe {
  ok: boolean;
  url: string;
  status: number | null;
  latency_ms: number | null;
  error: string | null;
}

export interface CaddyCertSummary {
  issuer: string | null;
  days_remaining: number | null;
  chain_valid: boolean | null;
  covers_name: boolean;
  error: string | null;
}

export interface CaddyHostCheck {
  host_id: string;
  domain: string;
  checked_at: string;
  upstream: CaddyHealth;
  upstream_http: CaddyHttpProbe | null;
  via_caddy: CaddyHttpProbe | null;
  via_caddy_cert: CaddyCertSummary | null;
  lane: CaddyHttpProbe | null;
  served_by: CaddyServedBy;
  caddy_ready: boolean;
}

export interface CaddyOverviewHost {
  id: string;
  health: CaddyHealth | null;
  served_by: CaddyServedBy | null;
  lane_name: string | null;
  last_check: CaddyHostCheck | null;
  cert: {
    via: string;
    status: "ok" | "expiring" | "expired" | "error";
    issuer: string | null;
    days_remaining: number | null;
    error: string | null;
  } | null;
}

export interface CaddyOverview {
  caddy_ip: string;
  npm_ip: string | null;
  lane_zone: string;
  hosts: CaddyOverviewHost[];
}

export interface CaddyRouteView {
  generated: unknown;
  live: unknown | null;
  live_error: string | null;
  diff: string;
}

export interface CaddyTestResult {
  valid: boolean;
  error: string | null;
  upstream: CaddyHealth | null;
  upstream_http: CaddyHttpProbe | null;
  caddy_cert: CaddyCertSummary | null;
  lane_cert: CaddyCertSummary | null;
  lane_name: string | null;
  route: CaddyRouteView | null;
}

/** How one name gets its certificate (`POST /caddy/precheck`). */
export interface CaddyTlsPlan {
  name: string;
  mode: "acme" | "internal" | "http" | "uncovered" | "invalid";
  subject: string | null;
  zone: string | null;
  /** Other TLS hosts already using `subject`. */
  subject_hosts: number;
}

export interface CaddyNameClash {
  name: string;
  host_id: string;
  host_domain: string;
}

export interface CaddyPrecheck {
  names: string[];
  clashes: CaddyNameClash[];
  tls: CaddyTlsPlan[];
  lane_name: string | null;
  error: string | null;
}

export interface CaddyUpstreamCandidate {
  device_id: string;
  name: string;
  ip: string;
  online: boolean;
  ports: { port: number; service: string }[];
  used_ports: number[];
}

export interface CaddyAccessLine {
  ts: number;
  host: string;
  method: string;
  uri: string;
  status: number;
  duration_ms: number;
  size: number;
  remote_ip: string;
}

export interface CaddyMinuteStats {
  minute: number;
  count: number;
  s2xx: number;
  s3xx: number;
  s4xx: number;
  s5xx: number;
  p50_ms: number;
  p95_ms: number;
}

export interface CaddyHostLogs {
  listening: boolean;
  target: string | null;
  received_total: number;
  names: string[];
  lines: CaddyAccessLine[];
  minutes: CaddyMinuteStats[];
}

export interface CaddySyncReport {
  ok: boolean;
  skipped: boolean;
  route_count: number;
  error: string | null;
  gate_change_pending: boolean;
  removes_live_routes: string[];
  locked_out: boolean;
  http_status: number | null;
}

export interface CaddyPlanChanges {
  admin_changed: boolean;
  gate_changed: boolean;
  tls_changed: boolean;
  added_hosts: string[];
  removed_hosts: string[];
  changed_hosts: string[];
  unchanged: boolean;
}

export interface CaddyHostDiff {
  host: string;
  change: "added" | "changed" | "removed";
  diff: string;
}

/** GET /api/v1/caddy/plan — what a push would change (hashes redacted). */
export interface CaddyPlan {
  managed: boolean;
  config_error: string | null;
  live_error: string | null;
  generated: unknown | null;
  live: unknown | null;
  changes: CaddyPlanChanges | null;
  diff: string | null;
  host_diffs: CaddyHostDiff[];
}

export interface CaddyAdoptResponse {
  adopted: string[];
  skipped: string[];
  message: string;
}

export interface CaddyTestConnectionResponse {
  success: boolean;
  message: string;
}

// ─── DNS Query Log ──────────────────────────────────────

export interface DnsQueryEntry {
  id: number;
  device_id: string | null;
  client_ip: string;
  domain: string;
  query_type: string;
  response_code: string;
  blocked: boolean;
  response_time_ms: number | null;
  upstream: string | null;
  queried_at: string;
  device_name: string | null;
}

export interface DnsQueriesResponse {
  items: DnsQueryEntry[];
  total: number;
  page: number;
  per_page: number;
}

// Response for /api/v1/dns-logs
export interface DnsQueryLogResponse {
  entries: DnsQueryLogEntry[];
  total: number;
}

export interface DnsDomainCount {
  domain: string;
  count: number;
}

export interface DnsDeviceQueryStats {
  device_id: string | null;
  client_ip: string;
  device_name: string | null;
  total_queries: number;
  blocked_queries: number;
}

export interface DnsTimeSeriesPoint {
  time: string;
  total: number;
  blocked: number;
}

export interface DnsQueryStats {
  total_queries: number;
  blocked_queries: number;
  unique_domains: number;
  unique_clients: number;
  top_queried_domains: DnsDomainCount[];
  top_blocked_domains: DnsDomainCount[];
  per_device_stats: DnsDeviceQueryStats[];
  queries_over_time: DnsTimeSeriesPoint[];
}

// ─── Unbound DNS ─────────────────────────────────────────

export interface UnboundDnsRecord {
  id: string;
  hostname: string;
  ip_address: string;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UnboundDnsRecordRequest {
  hostname: string;
  ip_address: string;
}

export interface UnboundTestConnectionResponse {
  success: boolean;
  message: string;
}

// ─── DNS Logs (simpler log viewer) ──────────────────────

export interface DnsQueryLogEntry {
  id: number;
  device_id: string | null;
  client_ip: string;
  domain: string;
  query_type: string;
  result: string;
  blocked: boolean;
  response_time_ms: number | null;
  queried_at: string;
  device_name: string | null;
}

export interface DnsTopDomain {
  domain: string;
  count: number;
}

export interface DnsDeviceStats {
  device_id: string | null;
  client_ip: string;
  device_name: string | null;
  total_queries: number;
  blocked_queries: number;
  unique_domains: number;
}

export interface DnsStatsResponse {
  total_queries: number;
  total_blocked: number;
  unique_domains: number;
  unique_clients: number;
  top_queried: DnsTopDomain[];
  top_blocked: DnsTopDomain[];
  device_stats: DnsDeviceStats[];
}

export interface DnsIngestEntry {
  client_ip: string;
  domain: string;
  query_type?: string;
  result?: string;
  blocked?: boolean;
  response_time_ms?: number;
}

export interface DnsIngestResponse {
  inserted: number;
  total: number;
}

export interface DnsPurgeResponse {
  deleted: number;
}

// ─── DNS Blocklists ─────────────────────────────────────

export interface DnsBlocklist {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  format: string;
  domain_count: number;
  last_downloaded_at: string | null;
  last_error: string | null;
  refresh_interval_hours: number;
  created_at: string;
  updated_at: string;
}

export interface DnsBlocklistRequest {
  name: string;
  url: string;
  enabled: boolean;
  format: string;
  refresh_interval_hours: number;
}

export interface DnsBlocklistDomainOverride {
  id: string;
  domain: string;
  action: "whitelist" | "blacklist";
  created_at: string;
}

export interface DnsBlocklistDomainOverrideRequest {
  domain: string;
  action: "whitelist" | "blacklist";
}

export interface DnsBlocklistStats {
  total_blocklists: number;
  enabled_blocklists: number;
  total_blocked_domains: number;
  whitelist_count: number;
  blacklist_count: number;
  last_updated: string | null;
}

export interface DnsBlocklistDownloadResponse {
  success: boolean;
  message: string;
  domain_count: number;
}

export interface DnsUnboundConfigResponse {
  config: string;
  domain_count: number;
}

// ─── QoS / Traffic Shaping ──────────────────────────────────

export interface MikrotikSimpleQueue {
  id: string | null;
  name: string;
  target: string;
  max_limit: string | null;
  burst_limit: string | null;
  burst_threshold: string | null;
  burst_time: string | null;
  priority: string | null;
  comment: string | null;
  disabled: boolean;
  parent: string | null;
  bytes: string | null;
  packets: string | null;
  rate: string | null;
  packet_rate: string | null;
  dynamic: boolean;
}

export interface MikrotikSimpleQueueRequest {
  name: string;
  target: string;
  max_limit: string;
  burst_limit?: string;
  burst_threshold?: string;
  burst_time?: string;
  priority?: string;
  comment?: string;
  disabled?: boolean;
  parent?: string;
}

export interface MikrotikQueueTree {
  id: string | null;
  name: string;
  parent: string | null;
  packet_mark: string | null;
  priority: string | null;
  max_limit: string | null;
  burst_limit: string | null;
  burst_threshold: string | null;
  burst_time: string | null;
  comment: string | null;
  disabled: boolean;
  bytes: string | null;
  packets: string | null;
  rate: string | null;
  packet_rate: string | null;
  dynamic: boolean;
}

export interface MikrotikQueueTreeRequest {
  name: string;
  parent: string;
  packet_mark?: string;
  priority?: string;
  max_limit?: string;
  burst_limit?: string;
  burst_threshold?: string;
  burst_time?: string;
  comment?: string;
  disabled?: boolean;
}

// ─── VPN Status Dashboard ───────────────────────────────────

export interface VpnPeerStatus {
  name: string;
  public_key: string | null;
  endpoint: string | null;
  allowed_ips: string[];
  last_handshake: number | null;
  rx_bytes: number | null;
  tx_bytes: number | null;
  /** "online" if handshake within last 3 minutes, "offline" otherwise. */
  connectivity: string;
  /** For OpenVPN clients: uptime string. */
  uptime?: string | null;
}

export interface VpnInterfaceStatus {
  name: string;
  address: string | null;
  port: number | null;
  public_key: string | null;
  status: string | null;
  peers: VpnPeerStatus[];
  peers_online: number;
  peers_total: number;
  /** "mikrotik" for WireGuard, "mikrotik-openvpn" for OpenVPN */
  source: string;
  /** "wireguard" or "openvpn" */
  vpn_type?: string | null;
}

export interface VpnStatusResponse {
  mikrotik_available: boolean;
  openvpn_available: boolean;
  interfaces: VpnInterfaceStatus[];
  total_peers: number;
  online_peers: number;
  total_rx_bytes: number;
  total_tx_bytes: number;
}

export interface OvpnServer {
  /** RouterOS ID. A server without one cannot be changed. */
  id: string | null;
  name: string | null;
  enabled: boolean;
  port: number | null;
  mode: string | null;
  protocol: string | null;
  certificate: string | null;
  auth: string | null;
  cipher: string | null;
  default_profile: string | null;
}

export interface OvpnServersResponse {
  /** False when MikroTik is not configured. */
  available: boolean;
  /** False when the router has one settings object instead of records. */
  editable: boolean;
  servers: OvpnServer[];
}

export interface OvpnServerUpdateRequest {
  enabled: boolean;
  port: number;
  mode: string;
  protocol: string;
  certificate: string;
  auth: string;
  cipher: string;
  default_profile: string;
}

export interface OvpnConnectedClient {
  name: string;
  client_address: string | null;
  uptime: string | null;
  encoding: string | null;
  caller_id: string | null;
}

export interface OvpnClientsResponse {
  available: boolean;
  clients: OvpnConnectedClient[];
}

export interface OvpnCertificate {
  name: string | null;
  common_name: string | null;
  fingerprint: string | null;
  key_type: string | null;
  expires_after: string | null;
  trusted: boolean;
  has_private_key: boolean;
  ca: boolean;
}

export interface OvpnCertificatesResponse {
  available: boolean;
  certificates: OvpnCertificate[];
}

export interface OvpnClientConfigResponse {
  config: string;
}

export interface QosSummary {
  mikrotik_available: boolean;
  mikrotik_simple_queue_count: number;
  mikrotik_queue_tree_count: number;
}

// ─── Dynamic DNS (DDNS) ─────────────────────────────────

export interface DdnsEntry {
  id: string;
  provider: string;
  hostname: string;
  username: string | null;
  has_password: boolean;
  has_api_token: boolean;
  zone: string | null;
  interface_name: string | null;
  ip_source: string;
  protocol: string;
  enabled: boolean;
  router_type: string;
  last_status: string;
  last_ip: string | null;
  last_updated_at: string | null;
  last_error: string | null;
  created_at: string;
  updated_at: string;
}

export interface DdnsEntryRequest {
  provider: string;
  hostname: string;
  username?: string;
  password?: string;
  api_token?: string;
  zone?: string;
  interface_name?: string;
  ip_source: string;
  protocol: string;
  enabled: boolean;
  router_type: string;
}

export interface DdnsStatus {
  total: number;
  enabled: number;
  healthy: number;
  failing: number;
  mikrotik_configured: boolean;
}

// ─── DNS Security (DoT + DNSSEC) ────────────────────────────

export interface DotServer {
  address: string;
  port: number;
  name: string;
  enabled: boolean;
}

export interface DnsSecuritySettings {
  dot_enabled: boolean;
  dot_servers: DotServer[];
  dnssec_enabled: boolean;
}

export interface DnsSecurityUpdateRequest {
  dot_enabled?: boolean;
  dot_servers?: DotServer[];
  dnssec_enabled?: boolean;
}

// ─── NAT Management ─────────────────────────────────────────

export interface NatSummary {
  mikrotik_available: boolean;
  mikrotik_rule_count: number;
  dnat_count: number;
  snat_count: number;
}

export interface NatRuleResponse {
  success: boolean;
  message: string;
}

export interface MikrotikNatRuleWithId {
  id: string | null;
  chain: string | null;
  action: string | null;
  protocol: string | null;
  src_address: string | null;
  dst_address: string | null;
  dst_port: string | null;
  to_addresses: string | null;
  to_ports: string | null;
  out_interface: string | null;
  comment: string | null;
  disabled: boolean;
}

export interface CreateMikrotikNatRuleRequest {
  chain: string;
  action: string;
  protocol?: string;
  src_address?: string;
  dst_address?: string;
  dst_port?: string;
  to_addresses?: string;
  to_ports?: string;
  in_interface?: string;
  out_interface?: string;
  comment?: string;
  disabled?: boolean;
}

// ─── Mesh Topology (Xiaomi) ─────────────────────────────────

export interface MeshNode {
  ip: string;
  mac: string;
  name: string;
  model: string;
  hardware: string;
  is_main: boolean;
  online_devices: number;
  backhaul_type: string;
  parent_mac: string;
  signal: number;
  is_online: boolean;
}

export interface MeshTopologyResponse {
  nodes: MeshNode[];
  main_ip: string;
  total_devices: number;
}

// ─── pfSense ───────────────────────────────────────────

export interface PfsenseStatus {
  configured: boolean;
  reachable: boolean;
  hostname: string | null;
  domain: string | null;
  version: string | null;
  uptime: string | null;
  cpu_usage: number | null;
  memory_total: number | null;
  memory_used: number | null;
  platform: string | null;
}

export interface PfsenseInterface {
  name: string;
  descr: string | null;
  iface_type: string;
  status: string;
  ip_address: string | null;
  subnet: string | null;
  mac: string | null;
  mtu: number | null;
  media: string | null;
}

export interface PfsenseFirewallRule {
  id: string;
  action: "pass" | "block" | "reject";
  interface: string;
  protocol: string | null;
  source: string;
  destination: string;
  port: string | null;
  description: string | null;
  disabled: boolean;
  log: boolean;
  tracker: string | null;
}

export interface PfsenseNatRule {
  id: string;
  interface: string;
  protocol: string | null;
  source: string;
  destination: string;
  target: string;
  local_port: string | null;
  description: string | null;
  disabled: boolean;
}

export interface PfsenseAlias {
  name: string;
  alias_type: string;
  address: string;
  description: string | null;
  detail: string | null;
}

export interface PfsenseDhcpLease {
  ip: string;
  mac: string;
  hostname: string | null;
  start: string | null;
  end: string | null;
  status: string;
  interface: string;
}

export interface PfsenseDhcpStaticMapping {
  id: string;
  mac: string;
  ip: string;
  hostname: string | null;
  description: string | null;
  interface: string;
}

export interface PfsenseGateway {
  name: string;
  interface: string;
  gateway_ip: string;
  monitor_ip: string | null;
  status: string;
  delay: string | null;
  stddev: string | null;
  loss: string | null;
}

export interface PfsenseRoute {
  network: string;
  gateway: string;
  interface: string | null;
  flags: string | null;
}

export interface PfsenseDnsConfig {
  resolver_enabled: boolean | null;
  servers: string[] | null;
}

export interface PfsenseDnsOverride {
  id: string;
  host: string;
  domain: string;
  ip: string;
  description: string | null;
}

export interface PfsenseFirewall {
  rules: PfsenseFirewallRule[];
  nat: PfsenseNatRule[];
  aliases: PfsenseAlias[];
}

export interface PfsenseConfigSnapshot {
  id: string;
  timestamp: string;
  description: string | null;
  size_bytes: number;
}

export interface PfsenseConfigDiff {
  before: string;
  after: string;
  diff: string;
}

export interface PfsenseAuditEntry {
  id: number;
  timestamp: string;
  action: string;
  description: string;
  commands: string | null;
  success: boolean;
  error: string | null;
}

export interface PfsenseService {
  name: string;
  description: string;
  running: boolean;
}

// ─── Xiaomi MiWiFi ──────────────────────────────────────

export interface XiaomiStatus {
  configured: boolean;
  reachable: boolean;
  cpu_cores: number | null;
  cpu_freq: string | null;
  cpu_load: number | null;
  mem_usage: number | null;
  mem_total: string | null;
  mem_type: string | null;
  temperature: number | null;
  wan_download: string | null;
  wan_upload: string | null;
  devices_online: number | null;
  devices_total: number | null;
  uptime: string | null;
}

export interface XiaomiTopoNode {
  mac: string | null;
  name: string | null;
  locale: string | null;
  ip: string | null;
  online: number | null;
  hardware: string | null;
  model: string | null;
}

export interface XiaomiTopoLeaf {
  mac: string | null;
  ip: string | null;
  name: string | null;
  online: number | null;
  parent_id: string | null;
}

export interface XiaomiTopology {
  nodes: XiaomiTopoNode[];
  leafs: XiaomiTopoLeaf[];
}

export interface XiaomiDevice {
  mac: string | null;
  name: string | null;
  ip: string | null;
  download_speed: string | null;
  upload_speed: string | null;
  online: boolean;
  device_type: number | null;
  parent_id: string | null;
}

export interface XiaomiWifiDevice {
  mac: string | null;
  ip: string | null;
  name: string | null;
  signal: number | null;
  band: string | null;
}

export interface XiaomiWanInfo {
  ip: string | null;
  gateway: string | null;
  dns: string | null;
  wan_type: string | null;
  mask: string | null;
  ipv6_status: string | null;
}

export interface XiaomiLanPort {
  port: number | null;
  link_status: string | null;
  speed: string | null;
}

export interface XiaomiLanInfo {
  ip: string | null;
  mask: string | null;
  ports: XiaomiLanPort[];
}

export interface XiaomiNewStatus {
  mac: string | null;
  platform: string | null;
  version: string | null;
  sn: string | null;
  devices_online: number | null;
  devices_total: number | null;
}

export interface XiaomiWifiBand {
  /** Explicit band label emitted by the server: "2.4GHz" | "5GHz" | "6GHz".
   *  Added in #545 so the UI does not re-derive band from channel numbers
   *  (which are "0" in auto-channel / band-steering mode on BE3600). */
  band: string;
  ssid: string | null;
  channel: string | null;
  bandwidth: string | null;
  encryption: string | null;
  signal: number | null;
  status: string | null;
  band_steering: string | null;
}

export interface XiaomiFirmware {
  configured: boolean;
  reachable: boolean;
  router_name: string | null;
  language: string | null;
  rom_version: string | null;
  hardware: string | null;
  model: string | null;
  country_code: string | null;
  update_available: boolean;
  update_version: string | null;
}

// ─── Xiaomi Mesh Settings ────────────────────────────────

export interface XiaomiMeshTestConnectionResponse {
  success: boolean;
  message: string;
  router_model: string | null;
  hardware: string | null;
  firmware: string | null;
  router_name: string | null;
}

// ─── Device WiFi Info (merged from wifi-devices + devices) ──

/** Merged WiFi info for a single device (built client-side from Xiaomi APIs). */
export interface DeviceWifiInfo {
  mac: string;
  signal_dbm: number | null;
  band: string | null;
  connection_type: string;
  mesh_node: string | null;
  router_name: string | null;
  upload_bps: number | null;
  download_bps: number | null;
  is_online: boolean;
}

// ─── Cloudflare Tunnel ──────────────────────────────────────

export interface CloudflareTunnelConnection {
  colo_name: string | null;
  is_pending_reconnect: boolean;
  origin_ip: string | null;
  opened_at: string | null;
}

export interface CloudflareTunnelStatus {
  configured: boolean;
  connected: boolean;
  tunnel_id: string | null;
  tunnel_name: string | null;
  created_at: string | null;
  connections: CloudflareTunnelConnection[];
}

export interface CloudflareTunnelRoute {
  hostname: string;
  service: string;
  path: string | null;
  dns?: CloudflareTunnelRouteDns | null;
}

export interface CloudflareTunnelRouteDns {
  configured: boolean;
  status: string;
  message: string;
  zone_name: string | null;
  record_type: string | null;
  proxied: boolean | null;
  target: string | null;
  /** The wildcard record that gave this state, when the host has no own record. */
  wildcard?: string;
}

export interface CloudflareTunnelRoutesResponse {
  routes: CloudflareTunnelRoute[];
}

export interface CloudflareTunnelWriteResponse {
  success: boolean;
  message: string;
}

export interface AddCloudflareRouteRequest {
  hostname: string;
  service: string;
  path?: string;
}

export interface UpdateCloudflareRouteRequest {
  hostname: string;
  service: string;
  path?: string;
}

// ─── Tailscale ──────────────────────────────────────────────

export interface TailscalePeer {
  hostname: string;
  dns_name: string;
  os: string;
  tailscale_ips: string[];
  online: boolean;
  active: boolean;
  exit_node: boolean;
  exit_node_option: boolean;
  rx_bytes: number;
  tx_bytes: number;
  last_seen: string | null;
}

export interface TailscaleStatusResponse {
  connected: boolean;
  backend_state: string;
  hostname: string;
  dns_name: string;
  tailscale_ips: string[];
  os: string;
  exit_node: boolean;
  exit_node_option: boolean;
  subnet_routes: string[];
  magic_dns_suffix: string;
  peers: TailscalePeer[];
  online_peers: number;
  total_peers: number;
}

// ─── Device Resolution ─────────────────────────────────

/** Result of a device identity resolution operation. */
export interface ResolveResult {
  /** Number of devices updated with a new hostname. */
  resolved: number;
  /** Total number of candidate devices (no hostname). */
  candidates: number;
  /** Which sources were successfully queried. */
  sources_queried: string[];
}

// ─── Users (RBAC) ────────────────────────────────────────

export interface User {
  id: string;
  username: string;
  role: "admin" | "read-only" | "operator";
  email: string | null;
  created_at: string;
  updated_at: string;
}

export interface CreateUserRequest {
  username: string;
  password: string;
  role?: "admin" | "read-only" | "operator";
  email?: string;
}

export interface UpdateUserRequest {
  username?: string;
  password?: string;
  role?: "admin" | "read-only" | "operator";
  email?: string;
}

// ─── SNMP Management ─────────────────────────────────────

export interface SnmpConfig {
  enabled: boolean;
  community: string;
  version: string;
  port: number;
  timeout_seconds: number;
  retries: number;
}

export interface SnmpStatus {
  available: boolean;
  config: SnmpConfig;
}

// ─── Xiaomi mesh management (#941) ──────────────────────────

export type MeshNodeClass = "ok" | "slow" | "alive" | "dead" | "unknown";

export interface MeshRadioTarget {
  band5_on: boolean;
  band5_bandwidth: string;
  band5_channel: string;
  band5_txpwr: string;
  band24_on: boolean;
}

export interface MeshRadioActual {
  band5_on: boolean | null;
  band5_bandwidth: string | null;
  band5_channel: string | null;
  band5_txpwr: string | null;
  band24_on: boolean | null;
}

export interface MeshNodeException {
  ignore?: boolean;
  band5_on?: boolean | null;
  band5_bandwidth?: string | null;
  band5_channel?: string | null;
  band5_txpwr?: string | null;
  band24_on?: boolean | null;
}

export interface MeshDesiredState {
  expected_satellites: number;
  require_wired_backhaul: boolean;
  mlo_off_on_primary: boolean;
  radio: MeshRadioTarget;
  exceptions: Record<string, MeshNodeException>;
}

export interface MeshManageConfig {
  manage_enabled: boolean;
  monitor_enabled: boolean;
  poll_interval_minutes: number;
  login_budget_per_day: number;
  quiet_window: string;
  desired: MeshDesiredState;
}

export interface MeshDriftItem {
  field: string;
  want: string;
  got: string;
  fixable: boolean;
}

export interface MeshGuardView {
  allowed: boolean;
  code: string | null;
  reason: string | null;
  cooldown_until: string | null;
}

export interface MeshManagedNode {
  ip: string;
  mac: string | null;
  auth_mac?: string | null;
  name: string | null;
  is_primary: boolean;
  class: MeshNodeClass;
  prev_class: MeshNodeClass | null;
  api_ok: boolean;
  tcp80: boolean | null;
  status_ms: number | null;
  uptime_s: number | null;
  backhaul: string | null;
  radio: MeshRadioActual | null;
  target: MeshRadioTarget;
  /** Every field a Fix of this node writes (empty: nothing to fix). */
  fix_plan?: MeshPlannedWrite[];
  mlo: string | null;
  drift: MeshDriftItem[];
  ignored: boolean;
  last_login_s: number | null;
  last_login_at: string | null;
  error: string | null;
  login_budget: MeshLoginBudget;
  reboot: MeshGuardView;
  last_reboot_at: string | null;
}

/** One field a Fix writes to one band; the dialog lists and sends back all of them. */
export interface MeshPlannedWrite {
  band: "5g" | "24g";
  field: "on" | "channel" | "bandwidth" | "txpwr";
  before: string;
  after: string;
}

export interface MeshLoginBudget {
  /** Login POSTs today (UTC day) and the daily limit. */
  used: number;
  limit: number;
  remaining: number;
  refused: number;
  /** Login POSTs in the rolling hour (null: unknown) and the hourly cap. */
  hourly_used?: number | null;
  hourly_limit?: number;
}

export interface MeshAction {
  id: number;
  kind: "fix" | "reboot";
  node_ip: string;
  requested_at: string;
  finished_at: string | null;
  state: "running" | "ok" | "failed" | "skipped" | "refused";
  reboot_sent: boolean;
  note: string | null;
}

export interface MeshManageState {
  /** Server build allows AP writes (PANOPTIKON_MESH_WRITES_EXPERIMENTAL). */
  writes_enabled?: boolean;
  configured: boolean;
  config: MeshManageConfig;
  polled_at: string | null;
  topology_ok: boolean | null;
  topology_error: string | null;
  expected_satellites: number;
  satellites_seen: number | null;
  mesh_drift: MeshDriftItem[];
  nodes: MeshManagedNode[];
  fixable_nodes: string[];
  /** Topology entries that failed the identity check (never polled). */
  untrusted_nodes?: { ip: string; reason: string }[];
  fix: MeshGuardView;
  running_action: { kind: string; nodes: string[]; started_at: string } | null;
  recent_actions: MeshAction[];
  /** Logins of today's budget a Fix / Reboot of one node needs. */
  fix_logins_needed?: number;
  reboot_logins_needed?: number;
  /** Seconds to confirm a Fix before the previous radio settings return. */
  fix_confirm_secs?: number;
  /** The change (any module) waiting for Confirm; actions wait for it. */
  pending_change?: import("./changes").Change | null;
}

export interface MeshClient {
  mac: string | null;
  ip: string | null;
  name: string | null;
  signal: number | null;
  band: string | null;
}

export interface MeshClientsResponse {
  node: string;
  fetched_at: string;
  cached: boolean;
  /** False when the poller holds no session for the node: never logs in. */
  available?: boolean;
  note?: string;
  clients: MeshClient[];
}

export interface MeshLoginSample {
  at: string;
  ok: boolean;
  ms: number | null;
}

export interface MeshLatencyResponse {
  hours: number;
  nodes: Record<string, MeshLoginSample[]>;
}

export interface MeshActionStarted {
  action_ids: number[];
  message: string;
}
