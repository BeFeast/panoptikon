/**
 * Device & service catalog: one row per device, merged from every source
 * the Controller has.
 *
 * - Controller scanner (`/api/v1/devices`): names, vendor, first/last seen,
 *   and the catalog fields owned by the Controller (owner, tags, notes, known).
 * - Gateway (`/api/v1/gateway/*`, when configured): DHCP leases and
 *   reservations, DNS host overrides, port forwards. These are network
 *   fields: they change only through the Gateway change workflow.
 * - Mesh Wi-Fi clients and Ingress hosts (by upstream address).
 *
 * Merge key: MAC; entries without a MAC (DNS names, Ingress upstreams) join
 * by IP. Pure functions only, so the merge is easy to reason about.
 */
import type { CaddyProxyHost, Device, XiaomiWifiDevice } from "./types";
import { fqdnOf, type GwHostOverride, type GwLease, type GwPortForward, type GwReservation } from "./gateway-client";

export type CatalogSource = "scan" | "lease" | "res" | "dns" | "mesh";

export const SOURCE_LABELS: Record<CatalogSource, string> = {
  scan: "scan",
  lease: "lease",
  res: "DHCP res",
  dns: "DNS",
  mesh: "mesh",
};

export interface CatalogDevice {
  /** Route key: the Controller device id, `mac:<mac>` or `ip:<ip>`. */
  key: string;
  /** Controller device id; null until the Controller has a record. */
  deviceId: string | null;
  mac: string | null;
  ips: string[];
  ip: string | null;
  name: string;
  names: {
    custom: string | null;
    scan: string | null;
    lease: string | null;
    reservation: string | null;
    mesh: string | null;
  };
  vendor: string | null;
  randomizedMac: boolean;
  owner: string | null;
  tags: string[];
  notes: string | null;
  known: boolean;
  online: boolean;
  firstSeen: string | null;
  lastSeen: string | null;
  sources: CatalogSource[];
  reservation: GwReservation | null;
  lease: GwLease | null;
  dns: string[];
  mesh: XiaomiWifiDevice | null;
  forwards: GwPortForward[];
  ingress: CaddyProxyHost[];
  mdns: string[];
  device: Device | null;
}

export interface CatalogInput {
  devices: Device[];
  leases?: GwLease[];
  reservations?: GwReservation[];
  hosts?: GwHostOverride[];
  forwards?: GwPortForward[];
  mesh?: XiaomiWifiDevice[];
  ingress?: CaddyProxyHost[];
}

export function normMac(mac: string | null | undefined): string | null {
  if (!mac) return null;
  const hex = mac.toLowerCase().replace(/[^0-9a-f]/g, "");
  if (hex.length !== 12) return mac.toLowerCase();
  return hex.match(/../g)!.join(":");
}

/** Locally administered (randomized) MAC: bit 1 of the first octet. */
export function isRandomizedMac(mac: string | null): boolean {
  if (!mac) return false;
  const first = parseInt(mac.slice(0, 2), 16);
  return Number.isFinite(first) && (first & 2) === 2;
}

export function splitTags(tags: string | null | undefined): string[] {
  return [...new Set((tags ?? "").split(",").map((t) => t.trim().toLowerCase()).filter(Boolean))];
}

export function ipSortKey(ip: string | null): number {
  if (!ip) return Number.MAX_SAFE_INTEGER;
  const p = ip.split(".").map(Number);
  if (p.length !== 4 || p.some((n) => !Number.isFinite(n))) return Number.MAX_SAFE_INTEGER - 1;
  return ((p[0] * 256 + p[1]) * 256 + p[2]) * 256 + p[3];
}

function blank(key: string): CatalogDevice {
  return {
    key,
    deviceId: null,
    mac: null,
    ips: [],
    ip: null,
    name: "",
    names: { custom: null, scan: null, lease: null, reservation: null, mesh: null },
    vendor: null,
    randomizedMac: false,
    owner: null,
    tags: [],
    notes: null,
    known: false,
    online: false,
    firstSeen: null,
    lastSeen: null,
    sources: [],
    reservation: null,
    lease: null,
    dns: [],
    mesh: null,
    forwards: [],
    ingress: [],
    mdns: [],
    device: null,
  };
}

function addSource(d: CatalogDevice, s: CatalogSource) {
  if (!d.sources.includes(s)) d.sources.push(s);
}

function addIp(d: CatalogDevice, ip: string | null | undefined) {
  if (ip && !d.ips.includes(ip)) d.ips.push(ip);
}

const SOURCE_ORDER: CatalogSource[] = ["res", "lease", "dns", "scan", "mesh"];

export function buildCatalog(input: CatalogInput): CatalogDevice[] {
  const all: CatalogDevice[] = [];
  const byMac = new Map<string, CatalogDevice>();
  const byIp = new Map<string, CatalogDevice>();
  const index = (d: CatalogDevice) => {
    if (d.mac) byMac.set(d.mac, d);
    for (const ip of d.ips) if (!byIp.has(ip)) byIp.set(ip, d);
  };
  const forMac = (mac: string | null, ip: string | null): CatalogDevice => {
    const found = (mac && byMac.get(mac)) || (!mac && ip ? byIp.get(ip) : undefined);
    if (found) return found;
    const d = blank(mac ? `mac:${mac}` : `ip:${ip}`);
    d.mac = mac;
    all.push(d);
    return d;
  };

  for (const dev of input.devices) {
    const d = blank(dev.id);
    d.deviceId = dev.id;
    d.device = dev;
    d.mac = normMac(dev.mac);
    dev.ips.forEach((ip) => addIp(d, ip));
    d.names.custom = dev.custom_name || dev.name || null;
    d.names.scan = dev.hostname || null;
    d.vendor = dev.custom_vendor || dev.vendor || dev.device_brand || null;
    d.randomizedMac = !!dev.is_randomized_mac;
    d.owner = dev.owner || null;
    d.tags = splitTags(dev.tags);
    d.notes = dev.notes || null;
    d.known = dev.is_known;
    d.online = dev.is_online;
    d.firstSeen = dev.first_seen_at;
    d.lastSeen = dev.last_seen_at;
    d.mdns = (dev.mdns_services ?? "").split(",").map((s) => s.trim()).filter(Boolean);
    if (!dev.is_manual) addSource(d, "scan");
    all.push(d);
    index(d);
  }

  for (const r of input.reservations ?? []) {
    const mac = normMac(r.mac);
    const d = forMac(mac, r.ip);
    d.reservation = r;
    d.names.reservation = r.hostname || null;
    addIp(d, r.ip);
    addSource(d, "res");
    index(d);
  }

  for (const l of input.leases ?? []) {
    const mac = normMac(l.mac);
    const d = forMac(mac, l.ip);
    d.lease = l;
    d.names.lease = l.hostname || null;
    addIp(d, l.ip);
    if (l.online) d.online = true;
    addSource(d, "lease");
    index(d);
  }

  for (const m of input.mesh ?? []) {
    const mac = normMac(m.mac);
    if (!mac && !m.ip) continue;
    const d = forMac(mac, m.ip);
    d.mesh = m;
    d.names.mesh = m.name || null;
    addIp(d, m.ip);
    d.online = true; // a mesh client list holds associated clients only
    addSource(d, "mesh");
    index(d);
  }

  for (const h of input.hosts ?? []) {
    for (const ip of h.ips) {
      const d = byIp.get(ip) ?? forMac(null, ip);
      addIp(d, ip);
      const fqdn = fqdnOf(h);
      if (!d.dns.includes(fqdn)) d.dns.push(fqdn);
      addSource(d, "dns");
      index(d);
    }
  }

  for (const d of all) {
    d.mac = d.mac ?? null;
    d.randomizedMac = d.randomizedMac || isRandomizedMac(d.mac);
    d.ip = d.reservation?.ip ?? d.lease?.ip ?? d.ips[0] ?? null;
    d.name =
      d.names.custom ||
      d.names.reservation ||
      d.names.lease ||
      d.names.scan ||
      (d.dns[0] ? d.dns[0] : null) ||
      d.names.mesh ||
      (d.ip ? `unnamed ${d.ip}` : "unnamed");
    d.sources.sort((a, b) => SOURCE_ORDER.indexOf(a) - SOURCE_ORDER.indexOf(b));
    const names = new Set([d.ip, ...d.ips, ...d.dns, d.names.scan, d.names.reservation].filter(Boolean).map((x) => x!.toLowerCase()));
    d.forwards = (input.forwards ?? []).filter((f) => d.ips.includes(f.target));
    d.ingress = (input.ingress ?? []).filter((h) => h.kind !== "redirect" && names.has((h.forward_host ?? "").toLowerCase()));
  }

  return all.sort((a, b) => ipSortKey(a.ip) - ipSortKey(b.ip) || a.name.localeCompare(b.name));
}

const base = (x: string | null) => (x ?? "").toLowerCase().split(".")[0];

/** Where the sources disagree about a device (shown on its Overview tab). */
export function catalogConflicts(d: CatalogDevice): string[] {
  const out: string[] = [];
  const { reservation, lease, scan } = d.names;
  if (reservation && lease && base(reservation) !== base(lease))
    out.push(`The DHCP reservation says ${reservation}, the client sends ${lease}.`);
  if (reservation && scan && base(reservation) !== base(scan))
    out.push(`The DHCP reservation says ${reservation}, the scanner sees ${scan}.`);
  if (d.reservation && d.lease && d.reservation.ip !== d.lease.ip)
    out.push(`Reserved ${d.reservation.ip}, but the current lease is ${d.lease.ip}.`);
  return out;
}

export const STALE_DAYS = 7;

export function daysSince(iso: string | null, now = Date.now()): number | null {
  if (!iso) return null;
  const t = Date.parse(iso);
  return Number.isNaN(t) ? null : Math.floor((now - t) / 86_400_000);
}

export type CatalogFilter = "all" | "online" | "new" | "noowner" | "stale" | "conflict";

export const FILTER_LABELS: Record<CatalogFilter, string> = {
  all: "All",
  online: "Online",
  new: "New / unknown",
  noowner: "No owner",
  stale: `Offline > ${STALE_DAYS} d`,
  conflict: "Names disagree",
};

export function matchesFilter(d: CatalogDevice, f: CatalogFilter, now = Date.now()): boolean {
  switch (f) {
    case "online":
      return d.online;
    case "new":
      return !d.known;
    case "noowner":
      return !d.owner;
    case "stale": {
      const days = daysSince(d.lastSeen, now);
      return !d.online && days !== null && days > STALE_DAYS;
    }
    case "conflict":
      return catalogConflicts(d).length > 0;
    default:
      return true;
  }
}

export interface CatalogQuery {
  q?: string;
  filter?: CatalogFilter;
  owner?: string;
  tag?: string;
  source?: CatalogSource | "";
}

export function filterCatalog(list: CatalogDevice[], query: CatalogQuery, now = Date.now()): CatalogDevice[] {
  const q = (query.q ?? "").trim().toLowerCase();
  return list.filter((d) => {
    if (q) {
      const hay = [d.name, d.mac, d.owner, d.notes, d.vendor, ...d.ips, ...d.tags, ...d.dns, ...Object.values(d.names)]
        .filter(Boolean)
        .join(" ")
        .toLowerCase();
      if (!hay.includes(q)) return false;
    }
    if (query.filter && !matchesFilter(d, query.filter, now)) return false;
    if (query.owner && (query.owner === "-" ? d.owner : d.owner !== query.owner)) return false;
    if (query.tag && !d.tags.includes(query.tag)) return false;
    if (query.source && !d.sources.includes(query.source)) return false;
    return true;
  });
}

export function catalogOwners(list: CatalogDevice[]): string[] {
  return [...new Set(list.map((d) => d.owner).filter((o): o is string => !!o))].sort((a, b) => a.localeCompare(b));
}

export function catalogTags(list: CatalogDevice[]): string[] {
  return [...new Set(list.flatMap((d) => d.tags))].sort();
}

// ─── Services ───────────────────────────────────────────

export type Exposure = "public-forward" | "public-ingress" | "lan";

export const EXPOSURE_LABELS: Record<Exposure, string> = {
  "public-forward": "Internet · port forward",
  "public-ingress": "Internet · Ingress",
  lan: "LAN only",
};

export interface CatalogService {
  key: string;
  name: string;
  exposure: Exposure;
  via: string;
  endpoint: string;
  deviceKey: string | null;
  deviceName: string | null;
  /** Ingress host id (links to the Ingress host page). */
  ingressId: string | null;
  enabled: boolean;
  restricted: boolean;
}

/** TLDs that only resolve inside the LAN (kept in step with the Ingress host form). */
export const PRIVATE_TLDS = ["ok", "main", "mox", "lan", "local", "home", "internal", "arpa", "localhost", "test", "invalid"];

export function isPrivateName(domain: string): boolean {
  const tld = domain.trim().toLowerCase().split(".").pop() ?? "";
  return PRIVATE_TLDS.includes(tld);
}

const MDNS_NAMES: Record<string, string> = {
  _http: "Web (HTTP)",
  _https: "Web (HTTPS)",
  _ssh: "SSH",
  _sftp: "SFTP",
  _smb: "File sharing (SMB)",
  _afpovertcp: "File sharing (AFP)",
  _ipp: "Printer (IPP)",
  _ipps: "Printer (IPPS)",
  _printer: "Printer (LPD)",
  _pdl: "Printer (raw)",
  _airplay: "AirPlay",
  _raop: "AirPlay audio",
  _googlecast: "Google Cast",
  _spotify: "Spotify Connect",
  _hap: "HomeKit",
  _homekit: "HomeKit",
  _matter: "Matter",
  _companion: "Apple companion",
  _scanner: "Scanner",
  _uscan: "Scanner (eSCL)",
  _device: "Device info",
  _workstation: "Workstation",
  _rfb: "Screen sharing (VNC)",
  _adisk: "Time Machine",
  _daap: "Media library (DAAP)",
};

export function mdnsServiceName(type: string): string {
  const head = type.split(".")[0];
  return MDNS_NAMES[head] ?? head.replace(/^_/, "");
}

export function buildServices(catalog: CatalogDevice[], forwards: GwPortForward[], ingress: CaddyProxyHost[]): CatalogService[] {
  const byIp = new Map<string, CatalogDevice>();
  for (const d of catalog) for (const ip of d.ips) if (!byIp.has(ip)) byIp.set(ip, d);
  const byIngress = new Map<string, CatalogDevice>();
  for (const d of catalog) for (const h of d.ingress) byIngress.set(h.id, d);
  const out: CatalogService[] = [];

  for (const f of forwards) {
    const d = byIp.get(f.target) ?? null;
    out.push({
      key: `fwd:${f.protocol}:${f.external_port}`,
      name: f.description || `${f.protocol.toUpperCase()} ${f.external_port}`,
      exposure: "public-forward",
      via: `port forward ${f.protocol} ${f.external_port}`,
      endpoint: `${f.target}:${f.target_port}/${f.protocol}`,
      deviceKey: d?.key ?? null,
      deviceName: d?.name ?? null,
      ingressId: null,
      enabled: true,
      restricted: false,
    });
  }

  for (const h of ingress) {
    if (h.kind === "redirect") continue;
    const d = byIngress.get(h.id) ?? byIp.get(h.forward_host) ?? null;
    const priv = isPrivateName(h.domain);
    out.push({
      key: `ingress:${h.id}`,
      name: h.domain,
      exposure: priv ? "lan" : "public-ingress",
      via: `Ingress ${h.tls_enabled ? "https" : "http"}${h.aliases.length ? ` · +${h.aliases.length} alias${h.aliases.length > 1 ? "es" : ""}` : ""}`,
      endpoint: `${h.forward_host}:${h.forward_port}`,
      deviceKey: d?.key ?? null,
      deviceName: d?.name ?? null,
      ingressId: h.id,
      enabled: h.enabled,
      restricted: !!h.access_list_id,
    });
  }

  for (const d of catalog) {
    for (const type of d.mdns) {
      out.push({
        key: `mdns:${d.key}:${type}`,
        name: mdnsServiceName(type),
        exposure: "lan",
        via: `mDNS ${type}`,
        endpoint: d.ip ?? "—",
        deviceKey: d.key,
        deviceName: d.name,
        ingressId: null,
        enabled: true,
        restricted: false,
      });
    }
  }

  const rank: Record<Exposure, number> = { "public-forward": 0, "public-ingress": 1, lan: 2 };
  return out.sort((a, b) => rank[a.exposure] - rank[b.exposure] || a.name.localeCompare(b.name));
}

// ─── Gateway edits (pure, applied to a copy of the desired state) ───────

const LABEL_RE = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;

export function isDnsLabel(s: string): boolean {
  return LABEL_RE.test(s);
}

/** A DHCP/DNS-safe hostname from any display name. */
export function hostLabel(name: string | null | undefined): string {
  return (name ?? "")
    .toLowerCase()
    .split(".")[0]
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 63);
}

export function isIpv4(s: string): boolean {
  const p = s.trim().split(".");
  return p.length === 4 && p.every((x) => /^\d{1,3}$/.test(x) && Number(x) <= 255);
}

export function isMac(s: string): boolean {
  return /^([0-9a-f]{2}:){5}[0-9a-f]{2}$/.test(normMac(s) ?? "");
}
