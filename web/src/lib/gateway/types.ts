/**
 * Types of the Panoptikon Gateway management API.
 *
 * Source of truth: `gateway/api/openapi.yaml` (served by `panoptikon-gw serve`).
 * The browser never talks to the gateway: every call goes to the Controller
 * proxy under `/api/v1/gateway/...`, which forwards to the gateway API over mTLS.
 */

import type { ApiErrorBody } from "@/lib/api";

export interface GatewayChange {
  id: string;
  status: "validating" | "applying" | "pending" | "confirmed" | "rolled_back" | "failed";
  decision_scope: "remote" | "local" | "none";
  generation: number | null;
  deadline: number | null;
  server_time: number;
  steps: {
    name: string;
    status: "queued" | "running" | "succeeded" | "failed" | "skipped";
  }[];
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

export interface LocalZone {
  name: string;
  type: string;
}

export interface DnsZonesResponse {
  zones: DnsZone[];
  custom_options: LocalZone[];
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

// ─── Desired state (only the parts the UI edits are typed) ─────

export interface DesiredState {
  schema_version: number;
  lan: { pfsense_nic: string; address: string; prefix: number };
  dhcp: (DhcpScope & { reservations: Reservation[] }) | null;
  dns: {
    host_overrides: HostOverride[];
    zones?: DnsZone[];
    custom_options: unknown;
  };
  nat: {
    outbound_mode: "automatic" | "hybrid";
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
