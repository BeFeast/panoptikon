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
  deviceIds: string[];
  mac: string | null;
  ips: string[];
  scannedIps: Record<string, string>;
  ipConflicts: string[];
  /** Scanner IPs not observed recently that another device holds now (lease, reservation or a fresh scan). */
  staleIps: string[];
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
  leases: GwLease[];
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
  /** The Controller's scan interval (`scan_interval_seconds`); sets how long a scanner IP counts as current. */
  scanIntervalSeconds?: number | null;
}

export function normMac(mac: string | null | undefined): string | null {
  if (!mac) return null;
  const hex = mac.trim().toLowerCase().replace(/[:-]/g, "");
  if (!/^[0-9a-f]{12}$/.test(hex)) return null;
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
    deviceIds: [],
    mac: null,
    ips: [],
    scannedIps: {},
    ipConflicts: [],
    staleIps: [],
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
    leases: [],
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

export function isCurrentLease(lease: GwLease, now = Date.now()): boolean {
  return lease.expires === 0 || lease.expires * 1000 > now;
}

export function leaseConflictWarnings(leases: GwLease[], addresses: string[], mac: string | null): string[] {
  const now = Date.now();
  return [...new Set(leases
    .filter((lease) => addresses.includes(lease.ip) && isCurrentLease(lease, now) &&
      (!mac || normMac(lease.mac) !== mac))
    .map((lease) => `${lease.ip} is currently leased to MAC ${normMac(lease.mac) ?? lease.mac}.`))].sort();
}

// A device may have a fresh observation on one IP and stale observations on others.
const SCANNER_IP_MIN_AGE_MS = 15 * 60_000;

/**
 * How long a scanner observation counts as current: three scan cycles, at
 * least 15 minutes, so a slow scan interval does not make every IP stale.
 */
export function scannerFreshMs(scanIntervalSeconds?: number | null): number {
  const interval = scanIntervalSeconds && scanIntervalSeconds > 0 ? scanIntervalSeconds * 1000 : 0;
  return Math.max(SCANNER_IP_MIN_AGE_MS, 3 * interval);
}

function isFreshScan(seen: string | undefined, now: number, maxAgeMs: number): boolean {
  const t = seen ? Date.parse(seen) : NaN;
  return Number.isFinite(t) && t >= now - maxAgeMs;
}

export function networkAddressChoices(d: CatalogDevice, now = Date.now(), maxAgeMs = scannerFreshMs()): string[] {
  const scanned = Object.keys(d.scannedIps).filter((ip) => isFreshScan(d.scannedIps[ip], now, maxAgeMs));
  return [...new Set([
    ...(d.reservation ? [d.reservation.ip] : []),
    ...d.leases.filter((lease) => isCurrentLease(lease, now)).map((lease) => lease.ip),
    ...scanned,
    ...(d.mesh?.ip ? [d.mesh.ip] : []),
  ])].filter(isIpv4).sort((a, b) => ipSortKey(a) - ipSortKey(b));
}

export function buildCatalog(input: CatalogInput, now = Date.now()): CatalogDevice[] {
  const all: CatalogDevice[] = [];
  const byMac = new Map<string, CatalogDevice>();
  // Current holders of an IP (leases, reservations, mesh, DNS, fresh scans) and
  // devices the scanner saw on it earlier. A stale scan counts only while no
  // current holder exists: DHCP may have given the address to another device.
  const byIp = new Map<string, Set<CatalogDevice>>();
  const staleByIp = new Map<string, Set<CatalogDevice>>();
  const maxAgeMs = scannerFreshMs(input.scanIntervalSeconds);
  const put = (map: Map<string, Set<CatalogDevice>>, d: CatalogDevice, ip: string) => {
    const matches = map.get(ip) ?? new Set<CatalogDevice>();
    matches.add(d);
    map.set(ip, matches);
  };
  const index = (d: CatalogDevice, ip: string | null | undefined, stale = false) => {
    if (!ip) return;
    addIp(d, ip);
    put(stale ? staleByIp : byIp, d, ip);
  };
  const holders = (ip: string): Set<CatalogDevice> => {
    const current = byIp.get(ip);
    return current?.size ? current : staleByIp.get(ip) ?? new Set();
  };
  const uniqueIp = (ip: string) => {
    const matches = holders(ip);
    return matches.size === 1 ? [...matches][0] : undefined;
  };
  const forMac = (mac: string | null, ip: string | null): CatalogDevice => {
    const found = mac ? byMac.get(mac) : ip ? uniqueIp(ip) : undefined;
    if (found) return found;
    const d = blank(mac ? `mac:${mac}` : `ip:${ip}`);
    d.mac = mac;
    all.push(d);
    if (mac) byMac.set(mac, d);
    return d;
  };

  // The canonical database row is the edit target when legacy aliases coexist.
  const devices = [...input.devices].sort((a, b) =>
    Number(b.mac === normMac(b.mac)) - Number(a.mac === normMac(a.mac)) || a.id.localeCompare(b.id),
  );
  for (const dev of devices) {
    const mac = normMac(dev.mac);
    const d = (mac && byMac.get(mac)) || blank(dev.id);
    d.deviceIds.push(dev.id);
    for (const ip of dev.ips) {
      const seen = dev.ip_seen_at?.[ip] ?? dev.last_seen_at;
      index(d, ip, !isFreshScan(seen, now, maxAgeMs));
      if (!d.scannedIps[ip] || Date.parse(seen) > Date.parse(d.scannedIps[ip])) d.scannedIps[ip] = seen;
    }
    d.online ||= dev.is_online;
    if (!dev.is_manual) addSource(d, "scan");
    if (d.device) continue;

    d.deviceId = dev.id;
    d.device = dev;
    d.mac = mac;
    d.names.custom = dev.custom_name || dev.name || null;
    d.names.scan = dev.hostname || null;
    d.vendor = dev.custom_vendor || dev.vendor || dev.device_brand || null;
    d.randomizedMac = !!dev.is_randomized_mac;
    d.owner = dev.owner || null;
    d.tags = splitTags(dev.tags);
    d.notes = dev.notes || null;
    d.known = dev.is_known;
    d.firstSeen = dev.first_seen_at;
    d.lastSeen = dev.last_seen_at;
    d.mdns = (dev.mdns_services ?? "").split(",").map((s) => s.trim()).filter(Boolean);
    all.push(d);
    if (mac) byMac.set(mac, d);
  }

  for (const r of input.reservations ?? []) {
    const mac = normMac(r.mac);
    const d = forMac(mac, r.ip);
    d.reservation = r;
    d.names.reservation = r.hostname || null;
    index(d, r.ip);
    addSource(d, "res");
  }

  for (const l of input.leases ?? []) {
    if (!isCurrentLease(l, now)) continue;
    const mac = normMac(l.mac);
    const d = forMac(mac, l.ip);
    d.leases.push(l);
    if (!d.lease || (l.online && !d.lease.online)) {
      d.lease = l;
      d.names.lease = l.hostname || null;
    }
    index(d, l.ip);
    if (l.online) d.online = true;
    addSource(d, "lease");
  }

  for (const m of input.mesh ?? []) {
    const mac = normMac(m.mac);
    if (!mac && !m.ip) continue;
    if (!mac && m.ip && holders(m.ip).size > 1) continue;
    const d = forMac(mac, m.ip);
    d.mesh = m;
    d.names.mesh = m.name || null;
    index(d, m.ip);
    d.online = true; // a mesh client list holds associated clients only
    addSource(d, "mesh");
  }

  for (const h of input.hosts ?? []) {
    for (const ip of h.ips) {
      if (holders(ip).size > 1) continue;
      const d = uniqueIp(ip) ?? forMac(null, ip);
      index(d, ip);
      const fqdn = fqdnOf(h);
      if (!d.dns.includes(fqdn)) d.dns.push(fqdn);
      addSource(d, "dns");
    }
  }

  for (const d of all) {
    d.staleIps = d.ips.filter((ip) => !holders(ip).has(d));
    d.ipConflicts = d.ips.filter((ip) => holders(ip).size > 1 && holders(ip).has(d));
    d.randomizedMac = d.randomizedMac || isRandomizedMac(d.mac);
    d.ip = d.reservation?.ip ?? d.lease?.ip ?? d.ips.find((ip) => !d.staleIps.includes(ip)) ?? d.ips[0] ?? null;
    d.name =
      d.names.custom ||
      d.names.reservation ||
      d.names.lease ||
      d.names.scan ||
      (d.dns[0] ? d.dns[0] : null) ||
      d.names.mesh ||
      (d.ip ? `unnamed ${d.ip}` : "unnamed");
    d.sources.sort((a, b) => SOURCE_ORDER.indexOf(a) - SOURCE_ORDER.indexOf(b));
    const uniqueIps = d.ips.filter((ip) => !d.ipConflicts.includes(ip) && !d.staleIps.includes(ip));
    const names = new Set([...uniqueIps, ...d.dns, d.names.scan, d.names.reservation].filter(Boolean).map((x) => x!.toLowerCase()));
    d.forwards = (input.forwards ?? []).filter((f) => uniqueIps.includes(f.target));
    d.ingress = (input.ingress ?? []).filter((h) => h.kind !== "redirect" && names.has((h.forward_host ?? "").toLowerCase()));
  }

  return all.sort((a, b) => ipSortKey(a.ip) - ipSortKey(b.ip) || a.name.localeCompare(b.name));
}

const base = (x: string | null) => (x ?? "").toLowerCase().split(".")[0];

/** Where the sources disagree about a device (shown on its Overview tab). */
export function catalogConflicts(d: CatalogDevice): string[] {
  const out = d.ipConflicts.map((ip) => `IP address ${ip} is reported for multiple devices.`);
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
  conflict: "Conflicts",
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

export interface TagDiff {
  add: string[];
  remove: string[];
  /** The full edited list when anything changed (a reorder included), so the order is kept. */
  order: string[];
}

/** The tags added, removed and reordered relative to what the form started from. */
export function tagDiff(before: string[], after: string[]): TagDiff {
  const changed = before.join(",") !== after.join(",");
  return {
    add: after.filter((t) => !before.includes(t)),
    remove: before.filter((t) => !after.includes(t)),
    order: changed ? after : [],
  };
}

export interface CatalogForm {
  name?: string;
  owner?: string;
  notes?: string;
  known?: boolean;
  /** Comma-separated, as typed. */
  tags?: string;
}

export interface CatalogEdits {
  name?: string;
  owner?: string;
  notes?: string;
  known?: boolean;
  tagDiff?: TagDiff;
}

/**
 * Only what the operator changed against the form's initial values (text
 * compared trimmed), with tags as a diff. Saving one field then never
 * overwrites another client's concurrent change of the others.
 */
export function catalogEdits(initial: CatalogForm, form: CatalogForm): CatalogEdits {
  const out: CatalogEdits = {};
  for (const key of ["name", "owner", "notes"] as const) {
    const after = form[key];
    if (after !== undefined && after.trim() !== (initial[key] ?? "").trim()) out[key] = after;
  }
  if (form.known !== undefined && form.known !== initial.known) out.known = form.known;
  if (form.tags !== undefined) {
    const diff = tagDiff(splitTags(initial.tags), splitTags(form.tags));
    if (diff.order.length) out.tagDiff = diff;
  }
  return out;
}

export function catalogEditsEmpty(e: CatalogEdits): boolean {
  return Object.keys(e).length === 0;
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
  for (const d of catalog)
    for (const ip of d.ips) if (!d.ipConflicts.includes(ip) && !d.staleIps.includes(ip)) byIp.set(ip, d);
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

function ipv4Int(s: string): number {
  return s.trim().split(".").reduce((n, x) => n * 256 + Number(x), 0);
}

/**
 * Why `ip` cannot be a device (host) address, or null when it can. Without
 * `lan` only the address classes are checked; with the Gateway LAN
 * (address + prefix) its network and broadcast addresses are refused too.
 */
export function hostIpv4Problem(ip: string, lan?: { address: string; prefix: number } | null): string | null {
  if (!isIpv4(ip)) return "Enter an IPv4 address.";
  const n = ipv4Int(ip);
  const first = n >>> 24;
  if (first === 0) return `${ip} is not a host address (0.0.0.0/8).`;
  if (first === 127) return `${ip} is a loopback address.`;
  if (first >= 224 && first <= 239) return `${ip} is a multicast address.`;
  if (n === 0xffffffff) return `${ip} is the broadcast address.`;
  if (first >= 240) return `${ip} is a reserved address (240.0.0.0/4).`;
  if (n >>> 16 === 0xa9fe) return `${ip} is a link-local address.`;
  if (lan && isIpv4(lan.address) && lan.prefix >= 0 && lan.prefix <= 30) {
    const mask = lan.prefix === 0 ? 0 : (0xffffffff << (32 - lan.prefix)) >>> 0;
    const net = (ipv4Int(lan.address) & mask) >>> 0;
    if (((n & mask) >>> 0) === net) {
      if (n === net) return `${ip} is the LAN network address.`;
      if (n === (net | (~mask >>> 0)) >>> 0) return `${ip} is the LAN broadcast address.`;
    }
  }
  return null;
}

export function isMac(s: string): boolean {
  return /^([0-9a-f]{2}:){5}[0-9a-f]{2}$/.test(normMac(s) ?? "");
}
