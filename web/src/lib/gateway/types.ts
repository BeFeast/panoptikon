/**
 * Types of the Panoptikon Gateway management API.
 *
 * Source of truth: `gateway/api/openapi.yaml` (served by `panoptikon-gw serve`).
 * Resource types of DNS, DHCP and NAT; change, generation and transport
 * types live in `@/lib/gateway-ops`.
 */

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
