/**
 * Client-side validation for gateway edit forms. The gateway validates
 * again (422 `invalid_state`); these checks give messages next to fields.
 */

import type {
  DhcpScope,
  DnsZone,
  ForwardProtocol,
  HostOverride,
  Lease,
  OutboundMapping,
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

export function dnsZoneIdError(addresses: string[]): string | undefined {
  const scoped = addresses.filter((address) => {
    const zone = address.indexOf("%");
    return zone !== -1 && isIPv6(address.slice(0, zone).replace(/^\[/, ""));
  });
  if (scoped.length) return `IPv6 zone IDs are not supported (${scoped.join(", ")}). Enter an address without a zone ID.`;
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
    if (bad.length) e.ips = dnsZoneIdError(bad) ?? `Not an IP address: ${bad.join(", ")}`;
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
  if (bad.length) e.ips = dnsZoneIdError(bad) ?? `Not an IPv4 address: ${bad.join(", ")}`;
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

// ─── Split horizon ─────────────────────────────────────

const lower = (s: string) => s.trim().toLowerCase().replace(/\.$/, "");

/** Is `name` the zone itself or a name below it? */
export function inZone(name: string, zone: string): boolean {
  const n = lower(name);
  const z = lower(zone);
  return n === z || n.endsWith(`.${z}`);
}

/**
 * The innermost redirect zone that answers for `name`, unless a carve-out
 * between them gives the name its own answer. `strict` skips a zone named
 * exactly `name` (the parent of a carve-out or of a zone being edited).
 */
export function redirectParent(name: string, zones: DnsZone[], strict = false): DnsZone | null {
  const n = lower(name);
  const parents = zones
    .filter((z) => z.kind === "redirect" && inZone(n, z.name) && !(strict && lower(z.name) === n))
    .sort((a, b) => b.name.length - a.name.length);
  return parents[0] ?? null;
}

/** The carve-out that covers `name` below its redirect parent, if any. */
export function coveringCarveOut(name: string, zones: DnsZone[]): DnsZone | null {
  return (
    zones
      .filter((z) => z.kind === "carve_out" && inZone(name, z.name))
      .sort((a, b) => b.name.length - a.name.length)[0] ?? null
  );
}

export interface ResolverAnswer {
  answer: string[] | null;
  by: string;
  tone: "ok" | "warn" | "mute";
}

/**
 * What the Gateway's Unbound answers in the LAN for an A query, from the
 * desired host overrides and zones (no live query).
 */
export function resolveName(name: string, hosts: HostOverride[], zones: DnsZone[]): ResolverAnswer {
  const n = lower(name);
  const own = hosts.find((h) => lower(hostFqdn(h)) === n || (h.aliases ?? []).some((a) => lower(hostFqdn(a)) === n));
  const single = zones.find((z) => z.kind === "single_name" && lower(z.name) === n);
  const redirect = redirectParent(n, zones);
  const carve = coveringCarveOut(n, zones);
  const carveWins = carve && redirect && carve.name.length > redirect.name.length;
  if (redirect && !carveWins) {
    return { answer: redirect.ips, by: `redirect zone ${redirect.name}${own ? ` (host override ${hostFqdn(own)} is shadowed)` : ""}`, tone: own ? "warn" : "ok" };
  }
  if (carveWins && lower(carve.name) === n && carve.ips.length) return { answer: carve.ips, by: `carve-out ${carve.name}`, tone: "ok" };
  if (own) return { answer: own.ips, by: `host override ${hostFqdn(own)}`, tone: "ok" };
  if (single) return { answer: single.ips, by: `single name ${single.name}`, tone: "ok" };
  if (carveWins) return { answer: null, by: `carve-out ${carve.name}: the public record answers`, tone: "mute" };
  return { answer: null, by: "no local data: forwarded upstream", tone: "mute" };
}

export function validateDomainOverride(
  domain: string,
  servers: string[],
  existing: { domain: string }[],
  originalKey: string | null,
): FieldErrors {
  const e: FieldErrors = {};
  if (!domain) e.domain = "Domain is required.";
  else if (!isDomainName(domain)) e.domain = "Not a valid domain name.";
  else if (existing.some((d) => lower(d.domain) === lower(domain) && lower(d.domain) !== lower(originalKey ?? "")))
    e.domain = `An override for ${domain} already exists.`;
  if (!servers.length) e.servers = "At least one DNS server is required.";
  else {
    const bad = servers.filter((s) => {
      const [ip, port] = s.split(":");
      return !isIPv4(ip) || (port !== undefined && !(Number(port) >= 1 && Number(port) <= 65535));
    });
    if (bad.length) e.servers = dnsZoneIdError(bad) ?? `Use ip or ip:port: ${bad.join(", ")}`;
  }
  return e;
}

type Net = [network: number, prefix: number];

function netOf(source: string): Net | null {
  const [ip, p] = source.split("/");
  const prefix = Number(p);
  if (!isIPv4(ip ?? "") || !Number.isInteger(prefix) || prefix < 0 || prefix > 32) return null;
  const size = 2 ** (32 - prefix);
  return [Math.floor(ipToInt(ip) / size) * size, prefix];
}

const netContains = (a: Net, b: Net) => a[1] <= b[1] && Math.floor(b[0] / 2 ** (32 - a[1])) * 2 ** (32 - a[1]) === a[0];

function netsCover(nets: Net[], target: Net): boolean {
  if (nets.some((n) => netContains(n, target))) return true;
  if (target[1] >= 32 || !nets.some((n) => netContains(target, n))) return false;
  const p = target[1] + 1;
  return netsCover(nets, [target[0], p]) && netsCover(nets, [target[0] + 2 ** (32 - p), p]);
}

const PROTOS = ["tcp", "udp", "other"] as const;
const protoMatches = (p: ForwardProtocol | null, bit: (typeof PROTOS)[number]) => !p || p === bit || (p === "tcp/udp" && bit !== "other");

/**
 * The earlier mappings that are the first match for some of the traffic of
 * mapping `idx` (source CIDR, protocol, source port; list order, first match
 * wins), or null when some of its traffic reaches it. Same rule as the
 * Gateway (`check::outbound_shadowers`); shared test vectors in
 * gateway/tests/fixtures/outbound-shadowing.json.
 */
export function outboundShadowers(list: OutboundMapping[], idx: number): number[] | null {
  const b = list[idx];
  const target = netOf(b.source);
  if (!target) return null;
  const first = new Set<number>();
  for (const bit of PROTOS) {
    if (!protoMatches(b.protocol, bit)) continue;
    const earlier: { index: number; port: number | null; part: Net }[] = [];
    // null represents all ports absent from the earlier rules.
    const ports = new Set([b.source_port ?? null]);
    for (let i = 0; i < idx; i++) {
      const a = list[i];
      if (!protoMatches(a.protocol, bit)) continue;
      const n = netOf(a.source);
      if (!n) continue;
      const part = netContains(n, target) ? target : netContains(target, n) ? n : null;
      if (!part) continue;
      const port = a.source_port ?? null;
      earlier.push({ index: i, port, part });
      if (b.source_port == null) ports.add(port);
    }
    for (const port of ports) {
      const seen: Net[] = [];
      for (const rule of earlier) {
        if (rule.port !== null && rule.port !== port) continue;
        if (!netsCover(seen, rule.part)) first.add(rule.index);
        seen.push(rule.part);
      }
      if (!netsCover(seen, target)) return null;
    }
  }
  return [...first].sort((x, y) => x - y);
}

/** Static-port mappings whose non-static first matches take the static port: [index, those matches]. */
export function shadowedStatic(list: OutboundMapping[]): [number, number[]][] {
  const out: [number, number[]][] = [];
  list.forEach((m, i) => {
    if (!m.static_port) return;
    const random = outboundShadowers(list, i)?.filter((k) => !list[k].static_port) ?? [];
    if (random.length) out.push([i, random]);
  });
  return out;
}

const matchKey = (m: OutboundMapping) => JSON.stringify([m.source, m.protocol ?? null, m.source_port ?? null]);

/**
 * Mappings of `after` that newly lose their static port compared with
 * `before`, by content (source, protocol, source port), so deleting or
 * reordering an unrelated mapping never reports one. Mirrors
 * `check::new_shadowed_static`.
 */
export function outboundShadowWarnings(before: OutboundMapping[], after: OutboundMapping[]): [number, number[]][] {
  const known = new Set(shadowedStatic(before).map(([i]) => matchKey(before[i])));
  return shadowedStatic(after).filter(([i]) => !known.has(matchKey(after[i])));
}

/** A lease that has not ended (`expires` 0 = never), at `now` in seconds. */
export function leaseActive(l: Pick<Lease, "expires">, now = Date.now() / 1000): boolean {
  return l.expires === 0 || l.expires > now;
}
