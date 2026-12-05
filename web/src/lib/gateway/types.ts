/**
 * Types of the Panoptikon Gateway management API.
 *
 * Source of truth: `gateway/api/openapi.yaml` (served by `panoptikon-gw serve`).
 * The browser never talks to the gateway: every call goes to the Controller
 * proxy under `/api/v1/gateway/...`, which forwards to the gateway API over mTLS.
 */

import type { ApiErrorBody } from "@/lib/api";

// ─── Changes ───────────────────────────────────────────

export type GatewayChangeStatus = "validating" | "applying" | "pending" | "confirmed" | "rolled_back" | "failed";

export interface GatewayChangeStep {
  name: string;
  status: "queued" | "running" | "succeeded" | "failed" | "skipped";
  duration_ms?: number | null;
}

export interface GatewayChange {
  id: string;
  operation?: string;
  status: GatewayChangeStatus;
  source?: "api" | "local_recovery";
  actor?: string | null;
  decision_scope: "remote" | "local" | "none";
  generation: number | null;
  base_generation?: number | null;
  /** Gateway epoch seconds of the confirm deadline. */
  deadline: number | null;
  server_time: number;
  created_at?: number;
  steps: GatewayChangeStep[];
  state_diff?: string;
  rendered_diff?: string;
  failure: ApiErrorBody | null;
}

export interface GatewayChangeList {
  changes: GatewayChange[];
}

export interface GatewayDryRun {
  valid: boolean;
  errors: string[];
  warnings: string[];
  protected_fields: string[];
  state_diff: string;
  files_changed: string[];
  rendered_diff?: string;
}

export interface Generation {
  generation: number;
  status: "pending" | "confirmed" | "rolled_back" | "failed" | "unknown";
  change_id: string | null;
  created_at?: number | null;
  restored_from?: number | null;
  etag: string | null;
  has_desired_state: boolean;
  summary?: string;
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

export type DnsZoneKind = "redirect" | "carve_out" | "single_name";

export interface DnsZone {
  name: string;
  kind: DnsZoneKind;
  ips: string[];
  description?: string | null;
}

export interface DomainOverride {
  domain: string;
  servers: { ip: string; port?: number | null }[];
  description?: string | null;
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
  filter: "pass" | "associated_rule";
  description?: string | null;
}

export interface OutboundMapping {
  source: string;
  protocol: ForwardProtocol | null;
  source_port?: number | null;
  static_port: boolean;
  description?: string | null;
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
