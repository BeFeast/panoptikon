/**
 * Types of the Panoptikon Gateway management API.
 *
 * Source of truth: `gateway/api/openapi.yaml` (served by `panoptikon-gw serve`).
 * The browser never talks to the gateway: every call goes to the Controller
 * proxy under `/api/v1/gateway/...`, which forwards to the gateway API over mTLS.
 */

export interface GatewayError {
  error: string;
  message: string;
  details?: string[];
}

export type TxSource = "api" | "cli" | "restore";

export interface PendingTransaction {
  id: string;
  generation: number;
  created: number;
  deadline: number;
  by: string;
  actor?: string | null;
  source: TxSource;
  /** Contract addition (this PR): state diff of the pending change. */
  state_diff?: string | null;
  /** Contract addition (this PR): rendered-file diff of the pending change. */
  rendered_diff?: string | null;
}

export type ApplyStatus = "pending" | "no_change" | "unchanged";

export interface ApplyResult {
  status: ApplyStatus;
  generation: number;
  etag: string;
  transaction?: PendingTransaction | null;
  state_diff: string;
  files_changed: string[];
  rendered_diff?: string;
  warnings: string[];
}

export interface TransactionOutcome {
  transaction_id: string;
  generation: number;
  status: "confirmed" | "rolled_back";
  message?: string;
}

export type GenerationStatus = "pending" | "confirmed" | "no_change" | "rolled_back" | "failed";

export interface Generation {
  generation: number;
  created: number;
  by: string;
  actor?: string | null;
  source: TxSource;
  restored_from?: number | null;
  transaction_id?: string | null;
  deadline?: number | null;
  status: GenerationStatus;
  current: boolean;
  etag?: string;
  summary?: string;
  /** Contract addition (this PR): why a transaction was rolled back or failed. */
  reason?: string | null;
}

export interface TransactionList {
  current_generation: number | null;
  etag?: string | null;
  pending?: PendingTransaction | null;
  generations: Generation[];
}

export interface WanMonitor {
  state?: "up" | "degraded" | "down" | "unknown";
  since?: number;
  checked_at?: number;
  interface?: string;
  monitor_ip?: string;
  secondary_ip?: string;
  loss_percent?: number;
  rtt_avg_ms?: number;
  failed_targets?: string;
  previous_state?: string;
  pending_state?: string;
  pending_count?: number;
  consecutive?: number;
}

export interface GatewayStatus {
  hostname: string;
  version: string;
  time: number;
  uptime_secs: number;
  wan: {
    ifname: string;
    unit_state: string;
    link_up: boolean;
    ipv4?: string | null;
    peer?: string | null;
    mtu?: number | null;
    connected_since?: number | null;
    rx_bytes?: number | null;
    tx_bytes?: number | null;
    monitor?: WanMonitor | null;
  };
  services: { name: string; active_state: string }[];
  system: {
    load?: number[];
    cpu_count?: number;
    cpu_percent?: number | null;
    mem_total_bytes?: number;
    mem_available_bytes?: number;
    disk_total_bytes?: number;
    disk_available_bytes?: number;
  };
  generation: { current?: number | null; etag?: string | null };
  pending?: PendingTransaction | null;
}

// ─── DNS ───────────────────────────────────────────────

export interface HostAlias {
  host: string;
  domain: string;
  description?: string | null;
}

export interface HostOverride {
  host: string;
  domain: string;
  ips: string[];
  description?: string | null;
  aliases?: HostAlias[];
}

export interface DomainOverrideServer {
  ip: string;
  port?: number | null;
}

export interface DomainOverride {
  domain: string;
  servers: DomainOverrideServer[];
  description?: string | null;
}

export type DnsZoneKind = "redirect" | "carve_out" | "single_name";

export interface DnsZone {
  name: string;
  kind: DnsZoneKind;
  ips: string[];
  description?: string | null;
}

export interface LocalZone {
  name: string;
  type: string;
}

export interface DnsZonesResponse {
  zones: DnsZone[];
  custom_options: LocalZone[];
}

export interface DnsSettings {
  dnssec: boolean;
  hide_identity: boolean;
  hide_version: boolean;
  harden_dnssec_stripped: boolean;
  forwarding: boolean;
  forward_tls_upstream: boolean;
  register_dhcp: boolean;
  register_dhcp_static: boolean;
  register_system_host: boolean;
  rebind_protection: boolean;
  system_domain_local_zone_type: string;
  upstream_servers: string[];
}

// ─── DHCP ──────────────────────────────────────────────

export interface DhcpScope {
  range_start: string;
  range_end: string;
  default_lease_secs: number;
  max_lease_secs?: number | null;
  gateway: string;
  dns_servers: string[];
  domain: string;
}

export interface Reservation {
  mac: string;
  ip: string;
  hostname?: string | null;
  description?: string | null;
  default_lease_secs?: number | null;
  max_lease_secs?: number | null;
  from_overlay?: boolean;
}

export interface Lease {
  ip: string;
  mac: string;
  hostname?: string | null;
  client_id?: string | null;
  expires: number;
  online: boolean;
  reserved: boolean;
}

// ─── NAT ───────────────────────────────────────────────

export type ForwardProtocol = "tcp" | "udp" | "tcp/udp";

export interface PortForward {
  protocol: ForwardProtocol;
  external_port: number;
  target: string;
  target_port: number;
  description?: string | null;
}

export interface OutboundMapping {
  source: string;
  protocol: "tcp" | "udp" | "tcp/udp" | null;
  source_port?: number | null;
  static_port: boolean;
  description?: string | null;
}

export interface OutboundNat {
  outbound_mode: "automatic" | "hybrid";
  mappings: OutboundMapping[];
}

// ─── Desired state (only the parts the UI edits are typed) ─────

export interface DesiredState {
  schema_version: number;
  lan: { pfsense_nic: string; address: string; prefix: number };
  dhcp: (DhcpScope & { reservations: Reservation[] }) | null;
  dns: DnsSettings & {
    host_overrides: HostOverride[];
    domain_overrides?: DomainOverride[];
    zones?: DnsZone[];
    custom_options: unknown;
  };
  nat: {
    outbound_mode: "automatic" | "hybrid";
    outbound_mappings: OutboundMapping[];
    port_forwards: PortForward[];
    reflection: boolean;
  };
  [key: string]: unknown;
}

/**
 * Controller-side access info (`GET /api/v1/gateway/access`), not part of
 * the gateway contract: whether the signed-in Controller user may write.
 */
export interface GatewayAccess {
  can_write: boolean;
  role?: string | null;
  actor?: string | null;
}
