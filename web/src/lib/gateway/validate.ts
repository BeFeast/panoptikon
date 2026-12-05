/**
 * Client-side validation for gateway edit forms. The gateway validates
 * again (422 `invalid_state`); these checks give messages next to fields.
 */

import type {
  DhcpScope,
  DnsZone,
  ForwardProtocol,
  HostOverride,
  PortForward,
  Reservation,
} from "./types";

export type FieldErrors = Record<string, string>;

export function isIPv4(s: string): boolean {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(s.trim());
  if (!m) return false;
  return m.slice(1).every((p) => {
    if (p.length > 1 && p.startsWith("0")) return false;
    return Number(p) <= 255;
  });
}

export function isIPv6(s: string): boolean {
  const v = s.trim();
  if (!v.includes(":") || !/^[0-9a-fA-F:.]+$/.test(v)) return false;
  try {
    return new URL(`http://[${v}]/`).hostname.startsWith("[");
  } catch {
    return false;
  }
}

export function ipToInt(ip: string): number {
  return ip
    .trim()
    .split(".")
    .reduce((acc, p) => acc * 256 + Number(p), 0);
}

export function inSubnet(ip: string, address: string, prefix: number): boolean {
  if (!isIPv4(ip) || !isIPv4(address)) return false;
  if (prefix === 0) return true;
  const size = 2 ** (32 - prefix);
  const net = Math.floor(ipToInt(address) / size) * size;
  const v = ipToInt(ip);
  return v >= net && v < net + size;
}

export function subnetEdges(address: string, prefix: number): { network: number; broadcast: number } {
  const size = 2 ** (32 - prefix);
  const network = Math.floor(ipToInt(address) / size) * size;
  return { network, broadcast: network + size - 1 };
}

export function inRange(ip: string, start: string, end: string): boolean {
  if (!isIPv4(ip) || !isIPv4(start) || !isIPv4(end)) return false;
  const v = ipToInt(ip);
  return v >= ipToInt(start) && v <= ipToInt(end);
}

const LABEL = /^(?!-)[A-Za-z0-9_-]{1,63}(?<!-)$/;

export function isHostLabel(s: string): boolean {
  return LABEL.test(s);
}

export function isDomainName(s: string): boolean {
  const v = s.trim().replace(/\.$/, "");
  if (!v || v.length > 253) return false;
  return v.split(".").every((l) => LABEL.test(l));
}

export function normalizeMac(s: string): string {
  if (!isMac(s)) return s.trim().toLowerCase();
  const hex = s.trim().toLowerCase().replace(/[:-]/g, "");
  return hex.match(/.{2}/g)!.join(":");
}

export function isMac(s: string): boolean {
  return /^([0-9a-fA-F]{2}[:-]){5}[0-9a-fA-F]{2}$/.test(s.trim()) || /^[0-9a-fA-F]{12}$/.test(s.trim());
}

export function splitList(s: string): string[] {
  return s
    .split(/[\s,;]+/)
    .map((x) => x.trim())
    .filter(Boolean);
}

// ─── Keys (identity of an item in the contract paths) ─────

export function hostFqdn(h: Pick<HostOverride, "host" | "domain">): string {
  return h.host ? `${h.host}.${h.domain}` : h.domain;
}

export function forwardId(f: Pick<PortForward, "protocol" | "external_port">): string {
  return `${f.protocol === "tcp/udp" ? "tcpudp" : f.protocol}-${f.external_port}`;
}

function protocolsOverlap(a: ForwardProtocol, b: ForwardProtocol): boolean {
  return a === b || a === "tcp/udp" || b === "tcp/udp";
}

// ─── Forms ─────────────────────────────────────────────

export function validateHostOverride(
  v: HostOverride,
  existing: HostOverride[],
  originalKey: string | null,
): FieldErrors {
  const e: FieldErrors = {};
  if (v.host && !isHostLabel(v.host)) e.host = "Use letters, digits, '-' or '_' (one label, no dots).";
  if (!v.domain) e.domain = "Domain is required.";
  else if (!isDomainName(v.domain)) e.domain = "Not a valid domain name.";
  if (v.ips.length === 0) e.ips = "At least one IP address is required.";
  else {
    const bad = v.ips.filter((ip) => !isIPv4(ip) && !isIPv6(ip));
    if (bad.length) e.ips = `Not an IP address: ${bad.join(", ")}`;
  }
  if (!e.host && !e.domain) {
    const key = hostFqdn(v).toLowerCase();
    if (existing.some((h) => hostFqdn(h).toLowerCase() === key && hostFqdn(h).toLowerCase() !== originalKey?.toLowerCase())) {
      e.host = `An override for ${hostFqdn(v)} already exists.`;
    }
  }
  return e;
}

export function validateZone(v: DnsZone, existing: DnsZone[], originalKey: string | null): FieldErrors {
  const e: FieldErrors = {};
  if (!v.name) e.name = "Zone name is required.";
  else if (!isDomainName(v.name)) e.name = "Not a valid domain name.";
  else if (existing.some((z) => z.name.toLowerCase() === v.name.toLowerCase() && z.name.toLowerCase() !== originalKey?.toLowerCase()))
    e.name = `Zone ${v.name} already exists.`;
  const bad = v.ips.filter((ip) => !isIPv4(ip));
  if (bad.length) e.ips = `Not an IPv4 address: ${bad.join(", ")}`;
  else if (v.kind !== "carve_out" && v.ips.length === 0) e.ips = "At least one IPv4 address is required for this zone type.";
  return e;
}

export interface LanInfo {
  address: string;
  prefix: number;
}

export function validateReservation(
  v: Reservation,
  existing: Reservation[],
  originalKey: string | null,
  lan: LanInfo | null,
  scope: DhcpScope | null,
): { errors: FieldErrors; warnings: FieldErrors } {
  const e: FieldErrors = {};
  const w: FieldErrors = {};
  const orig = originalKey ? normalizeMac(originalKey) : null;
  if (!v.mac) e.mac = "MAC address is required.";
  else if (!isMac(v.mac)) e.mac = "Use six hex pairs, e.g. 02:00:00:aa:bb:cc.";
  else {
    const mac = normalizeMac(v.mac);
    if (existing.some((r) => normalizeMac(r.mac) === mac && normalizeMac(r.mac) !== orig))
      e.mac = "This MAC already has a reservation.";
  }
  if (!v.ip) e.ip = "IP address is required.";
  else if (!isIPv4(v.ip)) e.ip = "Not an IPv4 address.";
  else {
    if (lan) {
      if (!inSubnet(v.ip, lan.address, lan.prefix)) e.ip = `Outside the LAN subnet ${lan.address}/${lan.prefix}.`;
      else {
        const { network, broadcast } = subnetEdges(lan.address, lan.prefix);
        const n = ipToInt(v.ip);
        if (n === network || n === broadcast) e.ip = "Network or broadcast address.";
        else if (v.ip === lan.address) e.ip = "This is the gateway's own LAN address.";
      }
    }
    if (!e.ip) {
      const clash = existing.find((r) => r.ip === v.ip && normalizeMac(r.mac) !== orig);
      if (clash) e.ip = `Already reserved for ${clash.hostname || clash.mac}.`;
    }
    if (!e.ip && scope && inRange(v.ip, scope.range_start, scope.range_end)) {
      w.ip = `Inside the dynamic pool (${scope.range_start} to ${scope.range_end}). Check for an existing lease before applying.`;
    }
  }
  if (v.hostname && !isHostLabel(v.hostname)) e.hostname = "One label: letters, digits, '-' or '_'.";
  return { errors: e, warnings: w };
}

export function validatePortForward(
  v: { protocol: ForwardProtocol; external_port: string; target: string; target_port: string },
  existing: PortForward[],
  originalKey: string | null,
  lan: LanInfo | null,
): { errors: FieldErrors; warnings: FieldErrors } {
  const e: FieldErrors = {};
  const w: FieldErrors = {};
  const ext = Number(v.external_port);
  const tp = Number(v.target_port);
  if (!v.external_port || !Number.isInteger(ext) || ext < 1 || ext > 65535) e.external_port = "Port 1–65535.";
  if (!v.target_port || !Number.isInteger(tp) || tp < 1 || tp > 65535) e.target_port = "Port 1–65535.";
  if (!v.target) e.target = "Target IP is required.";
  else if (!isIPv4(v.target)) e.target = "Not an IPv4 address.";
  else if (lan && !inSubnet(v.target, lan.address, lan.prefix)) w.target = `Outside the LAN ${lan.address}/${lan.prefix}.`;
  if (!e.external_port) {
    const clash = existing.find(
      (f) => f.external_port === ext && protocolsOverlap(f.protocol, v.protocol) && forwardId(f) !== originalKey,
    );
    if (clash) e.external_port = `${clash.protocol.toUpperCase()} ${clash.external_port} is already forwarded to ${clash.target}.`;
  }
  return { errors: e, warnings: w };
}
