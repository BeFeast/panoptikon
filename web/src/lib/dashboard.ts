/**
 * Overview (Dashboard) data: Gateway reads through the Controller proxy and
 * pure derivations for the module strip and "Needs a decision".
 *
 * Every module reports desired / applied / observed from its own state
 * endpoint. A module without a backend yields an empty state, never numbers
 * made up on the client.
 */
import type { CaddyCertificate, CaddyOverviewHost, CaddyProxyHost, DashboardStats, Agent, MeshManageState } from "./types";
import type { Change, IngressState } from "./changes";
import { laneVerdict, type Verdict } from "@/components/ingress/hostState";
import { modules, navGroups, moduleAvailability, type ModuleConfiguration } from "@/modules/registry";

// ─── Gateway contract (gateway/api/openapi.yaml, subset) ──────────────

export interface WanMonitor {
  state?: "up" | "degraded" | "down" | "unknown";
  since?: number;
  checked_at?: number;
  loss_percent?: number;
  rtt_avg_ms?: number;
  monitor_ip?: string;
  failed_targets?: string;
}

export interface GatewayStatus {
  hostname: string;
  version: string;
  server_time: number;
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
  desired: { generation: number | null; etag: string | null };
  applied: { generation: number | null; ready: boolean };
  observed: {
    generation: number | null;
    checked_at: number | null;
    matches_applied: boolean | null;
    checks?: string[];
    drift: { component: string; code: string; message: string }[];
  };
  pending_change_id: string | null;
  stale_since: number | null;
}

export interface GatewayDnsSettings {
  dnssec: boolean;
  forward_tls_upstream: boolean;
  forwarding: boolean;
  upstream_servers: string[];
}

export interface GatewayDhcpScope {
  range_start: string;
  range_end: string;
  default_lease_secs: number;
  gateway: string;
  dns_servers: string[];
  domain: string;
}

export interface GatewayLease {
  ip: string;
  mac: string;
  hostname?: string | null;
  expires: number;
  online: boolean;
  reserved: boolean;
}

export interface GatewayReservation {
  mac: string;
  ip: string;
  hostname?: string | null;
}

/**
 * Result of a Gateway read: `absent` when the Controller has no Gateway API
 * connection (an empty state, not an error); `down` when it is configured
 * but did not answer.
 */
export type GatewayProbe<T> =
  | { state: "ok"; data: T }
  | { state: "absent"; code: string; message: string }
  | { state: "down"; code: string; message: string };

const ABSENT_CODES = new Set(["gateway_not_configured", "gateway_misconfigured"]);

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** Response shape guards: a malformed answer is an error state, never a crash. */
export const shapes = {
  gatewayStatus: (v: unknown): v is GatewayStatus =>
    isObj(v) && isObj(v.wan) && isObj(v.desired) && isObj(v.applied) && isObj(v.observed) && Array.isArray((v.observed as Record<string, unknown>).drift) && Array.isArray(v.services),
  dnsSettings: (v: unknown): v is GatewayDnsSettings => isObj(v) && Array.isArray(v.upstream_servers),
  dhcpScope: (v: unknown): v is GatewayDhcpScope => isObj(v) && typeof v.range_start === "string" && typeof v.range_end === "string",
  leases: (v: unknown): v is { leases: GatewayLease[] } => isObj(v) && Array.isArray(v.leases),
  list: (v: unknown): v is unknown[] => Array.isArray(v),
  ingressState: (v: unknown): v is IngressState =>
    isObj(v) && typeof v.status === "string" && isObj(v.desired) && isObj(v.applied) && isObj(v.observed) &&
    Array.isArray((v.observed as Record<string, unknown>).added_hosts),
  meshState: (v: unknown): v is MeshManageState => isObj(v) && typeof v.configured === "boolean" && Array.isArray(v.nodes) && isObj(v.config),
  certificates: (v: unknown): v is { certificates: CaddyCertificate[]; threshold_days: number } =>
    isObj(v) && Array.isArray(v.certificates) && typeof v.threshold_days === "number",
  overview: (v: unknown): v is { hosts: CaddyOverviewHost[] } => isObj(v) && Array.isArray(v.hosts),
  stats: (v: unknown): v is DashboardStats => isObj(v) && typeof v.devices_total === "number",
};

/** Resolve to the value when it matches `guard`, else reject (SWR error state). */
export async function checked<T>(p: Promise<unknown>, guard: (v: unknown) => v is T, what: string): Promise<T> {
  const v = await p;
  if (!guard(v)) throw new Error(`Unexpected ${what} response`);
  return v;
}

export async function probeGateway<T>(
  path: string,
  guard: (v: unknown) => v is T,
  timeoutMs = 10_000,
): Promise<GatewayProbe<T>> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(`${process.env.NEXT_PUBLIC_API_URL || ""}/api/v1/gateway/${path}`, {
      credentials: "include",
      signal: controller.signal,
      headers: { Accept: "application/json" },
    });
    if (res.ok) {
      const data: unknown = await res.json().catch(() => null);
      return guard(data)
        ? { state: "ok", data }
        : { state: "down", code: "invalid_response", message: "The gateway answered with an unexpected document." };
    }
    let code = `http_${res.status}`;
    let message = res.statusText;
    try {
      const body = await res.json();
      code = String(body?.code ?? body?.error ?? code);
      message = String(body?.message ?? message);
    } catch {
      // not JSON
    }
    // 404: a Controller without the Gateway proxy route (older build).
    return ABSENT_CODES.has(code) || res.status === 404
      ? { state: "absent", code: ABSENT_CODES.has(code) ? code : "gateway_not_configured", message }
      : { state: "down", code, message };
  } catch (e) {
    const aborted = e instanceof DOMException && e.name === "AbortError";
    return {
      state: "down",
      code: aborted ? "gateway_timeout" : "network",
      message: aborted ? "The gateway did not answer in time." : String(e),
    };
  } finally {
    clearTimeout(timer);
  }
}

// ─── Helpers ──────────────────────────────────────────────────────────

export function ipToInt(ip: string): number | null {
  const p = ip.split(".");
  if (p.length !== 4) return null;
  let n = 0;
  for (const s of p) {
    const v = Number(s);
    if (!Number.isInteger(v) || v < 0 || v > 255) return null;
    n = n * 256 + v;
  }
  return n;
}

export interface PoolUsage {
  size: number;
  used: number;
  online: number;
  percent: number;
}

/** Leases inside the dynamic pool (reservations outside it do not count). */
export function poolUsage(scope: GatewayDhcpScope, leases: GatewayLease[]): PoolUsage | null {
  const a = ipToInt(scope.range_start);
  const b = ipToInt(scope.range_end);
  if (a === null || b === null || b < a) return null;
  const inPool = leases.filter((l) => {
    const n = ipToInt(l.ip);
    return n !== null && n >= a && n <= b;
  });
  const size = b - a + 1;
  return {
    size,
    used: inPool.length,
    online: leases.filter((l) => l.online).length,
    percent: size > 0 ? (inPool.length / size) * 100 : 0,
  };
}

export type IngressCounts = Record<Verdict, number> & { total: number };

export function ingressCounts(hosts: CaddyProxyHost[], overview: CaddyOverviewHost[]): IngressCounts {
  const byId = new Map(overview.map((o) => [o.id, o]));
  const c: IngressCounts = { pass: 0, fail: 0, broken: 0, disabled: 0, unchecked: 0, total: hosts.length };
  for (const h of hosts) c[laneVerdict(h, byId.get(h.id))] += 1;
  return c;
}

export interface CertSummary {
  /** Names with a certificate expiring within the alert threshold. */
  expiring: { domain: string; days: number }[];
  /** Names whose TLS handshake failed. */
  errors: string[];
  /** Soonest expiry among names that answered. */
  soonest: { domain: string; days: number; notAfter: string | null } | null;
  thresholdDays: number;
  names: number;
}

export function certSummary(rows: CaddyCertificate[], thresholdDays: number): CertSummary {
  const byName = new Map<string, CaddyCertificate>();
  // One row per name: prefer the Caddy probe, then the earliest expiry.
  for (const r of rows) {
    const prev = byName.get(r.domain);
    if (!prev) byName.set(r.domain, r);
    else if (r.via === "caddy" && prev.via !== "caddy") byName.set(r.domain, r);
  }
  const named = [...byName.values()];
  const withDays = named
    .filter((r) => r.status !== "error" && r.days_remaining !== null)
    .sort((x, y) => (x.days_remaining ?? 0) - (y.days_remaining ?? 0));
  return {
    expiring: withDays
      .filter((r) => (r.days_remaining ?? 0) <= thresholdDays)
      .map((r) => ({ domain: r.domain, days: r.days_remaining ?? 0 })),
    errors: named.filter((r) => r.status === "error").map((r) => r.domain).sort(),
    soonest: withDays[0]
      ? { domain: withDays[0].domain, days: withDays[0].days_remaining ?? 0, notAfter: withDays[0].not_after }
      : null,
    thresholdDays,
    names: named.length,
  };
}

export function meshNodeUp(n: { class: string }): boolean {
  return n.class === "ok" || n.class === "slow";
}

/** Reachability failed (`unknown` = not polled, e.g. login budget spent). */
export function meshNodeDown(n: { class: string }): boolean {
  return n.class === "dead" || n.class === "alive";
}

const MESH_FIELD_LABELS: Record<string, string> = {
  band5_on: "5 GHz radio",
  band5_bandwidth: "5 GHz bandwidth",
  band5_channel: "5 GHz channel",
  band5_txpwr: "5 GHz power",
  band24_on: "2.4 GHz radio",
  backhaul: "backhaul",
  mlo: "MLO",
};

export function meshFieldLabel(field: string): string {
  return MESH_FIELD_LABELS[field] ?? field.replace(/_/g, " ");
}

// ─── Module strip ─────────────────────────────────────────────────────

export type Tone = "ok" | "warn" | "bad" | "off";

/** `undefined` = still loading; `null` = the source failed. */
export type Loaded<T> = T | null | undefined;

export interface DashboardInputs {
  configuration: ModuleConfiguration | null;
  gateway: Loaded<GatewayProbe<GatewayStatus>>;
  reservations: Loaded<GatewayProbe<GatewayReservation[]>>;
  ingress: Loaded<IngressState>;
  ingressCounts: Loaded<IngressCounts>;
  certs: Loaded<CertSummary>;
  mesh: Loaded<MeshManageState>;
  stats: Loaded<DashboardStats>;
  agents: Loaded<Agent[]>;
  pending: Change | null;
}

export interface StripTile {
  group: string;
  title: string;
  moduleId: string;
  /** Link target; null when the module is not available. */
  route: string | null;
  loading: boolean;
  tone: Tone;
  status: string;
  desired?: string;
  applied?: string;
  observed?: string;
  /** Honest empty state when the module has no backend / is not set up. */
  empty?: string;
}

type Provider = (inputs: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">) => StripTile;

const loading = (base: Omit<StripTile, "loading" | "tone" | "status">): StripTile => ({
  ...base,
  loading: true,
  tone: "off",
  status: "loading",
});

function gatewayTile(i: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">): StripTile {
  const g = i.gateway;
  if (g === undefined) return loading(base);
  if (g === null || g.state === "down") {
    const pinMismatch = g?.code === "gateway_server_pin_mismatch";
    return {
      ...base,
      loading: false,
      tone: "bad",
      status: pinMismatch ? "pin mismatch" : "unreachable",
      empty: g?.message ?? "Gateway status unavailable.",
    };
  }
  if (g.state === "absent") {
    const misconfigured = g.code === "gateway_misconfigured";
    return {
      ...base,
      route: null,
      loading: false,
      tone: misconfigured ? "warn" : "off",
      status: misconfigured ? "misconfigured" : "not configured",
      empty: misconfigured
        ? "Gateway API misconfigured: check the Controller settings."
        : "Gateway not configured: the Controller has no Gateway API connection.",
    };
  }
  const s = g.data;
  const pending = s.pending_change_id !== null || (s.applied.generation !== null && s.applied.generation !== s.desired.generation);
  const drift = s.observed.drift.length;
  const [tone, status]: [Tone, string] = !s.wan.link_up
    ? ["bad", "WAN down"]
    : drift > 0
      ? ["warn", `${drift} drift`]
      : pending
        ? ["warn", "awaiting confirm"]
        : s.stale_since !== null
          ? ["warn", "stale"]
          : s.observed.matches_applied === false
            ? ["warn", "mismatch"]
            : ["ok", "in sync"];
  const checks = s.observed.checks?.length ?? 0;
  return {
    ...base,
    loading: false,
    tone,
    status,
    desired: s.desired.generation !== null ? `generation ${s.desired.generation} confirmed` : "no confirmed generation",
    applied:
      s.applied.generation === null
        ? "nothing applied"
        : `generation ${s.applied.generation} ${pending ? "pending" : s.applied.ready ? "active" : "applying"}`,
    observed:
      s.observed.matches_applied === true
        ? `${checks} check${checks === 1 ? "" : "s"} match`
        : s.observed.matches_applied === false
          ? `${drift} drift: ${s.observed.drift.map((d) => d.component).join(", ")}`
          : "not verified yet",
  };
}

const INGRESS_STATUS: Record<IngressState["status"], [Tone, string]> = {
  in_sync: ["ok", "in sync"],
  awaiting_confirm: ["warn", "awaiting confirm"],
  drift: ["bad", "drift"],
  unmanaged: ["off", "not managed"],
  unreachable: ["bad", "Caddy unreachable"],
};

function ingressTile(i: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">): StripTile {
  const s = i.ingress;
  if (s === undefined) return loading(base);
  if (s === null) return { ...base, loading: false, tone: "bad", status: "state unavailable", empty: "GET /ingress/state failed." };
  const [tone, status] = INGRESS_STATUS[s.status];
  const drift = s.observed.added_hosts.length + s.observed.removed_hosts.length + s.observed.changed_hosts.length;
  return {
    ...base,
    loading: false,
    tone,
    status,
    desired: `${s.desired.enabled_hosts} enabled hosts`,
    applied: !s.applied.managed
      ? "Caddy not managed by Panoptikon"
      : s.applied.last_sync_ok === false
        ? "last push failed"
        : s.applied.route_count !== null
          ? `${s.applied.route_count} routes in Caddy`
          : "no push since start",
    observed: !s.applied.managed
      ? "not read back"
      : !s.observed.reachable
        ? "Caddy unreachable"
        : `drift ${drift}`,
  };
}

function wifiTile(i: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">): StripTile {
  const m = i.mesh;
  if (m === undefined) return loading(base);
  if (m === null) return { ...base, loading: false, tone: "bad", status: "state unavailable", empty: "Mesh health state could not be read." };
  if (!m.configured) {
    return { ...base, loading: false, tone: "off", status: "not configured", empty: "Xiaomi mesh is not configured." };
  }
  if (!m.polled_at) {
    return { ...base, loading: false, tone: "off", status: "not polled yet", empty: "Mesh configured; the first poll has not run yet." };
  }
  const expected = 1 + m.expected_satellites;
  const nodes = m.nodes.filter((n) => !n.ignored);
  const up = nodes.filter(meshNodeUp).length;
  const down = nodes.filter(meshNodeDown).length;
  const missing = Math.max(0, expected - nodes.length);
  const sats = nodes.filter((n) => !n.is_primary);
  const wired = sats.filter((n) => n.backhaul === "wired").length;
  const drift = nodes.reduce((a, n) => a + n.drift.length, 0) + m.mesh_drift.length;
  const radio = m.config.desired.radio;
  const [tone, status]: [Tone, string] =
    down + missing > 0 ? ["bad", `${down + missing} down`] : drift > 0 ? ["warn", `${drift} drift`] : ["ok", "healthy"];
  return {
    ...base,
    loading: false,
    tone,
    status,
    desired: `${expected} nodes · 5 GHz ${radio.band5_bandwidth} MHz ch ${radio.band5_channel}`,
    applied: "read-only: no writes to the routers",
    observed: `${up}/${expected} up · ${wired}/${sats.length} satellites wired${drift ? ` · ${drift} drift` : ""}`,
  };
}

function networkTile(i: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">): StripTile {
  const s = i.stats;
  if (s === undefined) return loading(base);
  if (s === null) return { ...base, loading: false, tone: "bad", status: "stats unavailable", empty: "Device statistics could not be read." };
  const r = i.reservations;
  return {
    ...base,
    loading: false,
    tone: s.devices_total === 0 ? "off" : "ok",
    status: s.devices_total === 0 ? "no devices yet" : "tracking",
    desired: `${s.devices_total} known devices`,
    applied: r?.state === "ok" ? `${r.data.length} DHCP reservations` : "DHCP reservations need the Gateway",
    observed: `${s.devices_online} online`,
  };
}

function fleetTile(i: DashboardInputs, base: Omit<StripTile, "loading" | "tone" | "status">): StripTile {
  const a = i.agents;
  if (a === undefined) return loading(base);
  if (a === null) return { ...base, loading: false, tone: "bad", status: "unavailable", empty: "Agents could not be read." };
  if (a.length === 0) return { ...base, loading: false, tone: "off", status: "no agents", empty: "No agents registered." };
  const online = a.filter((x) => x.is_online).length;
  const versions = [...new Set(a.map((x) => x.version).filter(Boolean))];
  return {
    ...base,
    loading: false,
    tone: online < a.length ? "warn" : "ok",
    status: online < a.length ? `${a.length - online} offline` : "all online",
    desired: `${a.length} agent${a.length === 1 ? "" : "s"} registered`,
    applied: versions.length ? `panoptikon-agent ${versions.join(", ")}` : "version not reported",
    observed: `${online} online`,
  };
}

/** State provider per registry nav group. A group without one shows an empty state. */
export const STATE_PROVIDERS: Record<string, Provider> = {
  gateway: gatewayTile,
  ingress: ingressTile,
  wifi: wifiTile,
  network: networkTile,
  fleet: fleetTile,
};

const STRIP_SKIP = new Set(["overview", "lab", "settings"]);

/** One tile per module group of the registry, in menu order. */
export function moduleStrip(i: DashboardInputs): StripTile[] {
  return navGroups
    .filter((g) => !STRIP_SKIP.has(g.key))
    .flatMap((g) => {
      const entry = modules.find((m) => m.group === g.key && m.menu !== false);
      if (!entry) return [];
      const base = {
        group: g.key,
        title: g.label,
        moduleId: entry.id,
        route: moduleAvailability(entry, i.configuration) === "available" ? entry.route : null,
      };
      const provider = STATE_PROVIDERS[g.key];
      if (!provider) {
        // Shown only once one of its pages is available (e.g. Gateway services
        // appear when the Gateway advertises them).
        const available = modules.find(
          (m) => m.group === g.key && m.menu !== false && moduleAvailability(m, i.configuration) === "available",
        );
        if (!available) return [];
        return [{ ...base, moduleId: available.id, route: available.route, loading: false, tone: "off" as Tone, status: "no state yet", empty: "This module does not report desired / applied / observed yet." }];
      }
      return [provider(i, base)];
    });
}

// ─── Needs a decision ─────────────────────────────────────────────────

export interface Decision {
  key: string;
  tone: "bad" | "warn" | "info";
  text: string;
  href: string;
}

export function decisions(i: DashboardInputs): Decision[] {
  const out: Decision[] = [];
  if (i.pending?.status === "pending") {
    out.push({
      key: "pending",
      tone: "warn",
      text: `Confirm or roll back: ${i.pending.title}`,
      href: "/changes/",
    });
  }
  const g = i.gateway;
  if (g?.state === "down") out.push({ key: "gw-down", tone: "bad", text: `Gateway unreachable: ${g.message}`, href: "/gateway" });
  if (g?.state === "ok") {
    const s = g.data;
    if (!s.wan.link_up) {
      out.push({ key: "wan-down", tone: "bad", text: `WAN ${s.wan.ifname} is down: check the PPPoE session or the ISP`, href: "/gateway" });
    } else if (s.wan.monitor?.state === "degraded") {
      out.push({ key: "wan-degraded", tone: "warn", text: `WAN degraded: loss ${s.wan.monitor.loss_percent ?? "?"} %`, href: "/gateway" });
    }
    for (const d of s.observed.drift) {
      out.push({ key: `gw-drift-${d.component}-${d.code}`, tone: "warn", text: `Gateway drift in ${d.component}: ${d.message}`, href: "/gateway" });
    }
  }
  const ing = i.ingress;
  if (ing?.status === "drift") {
    const n = ing.observed.added_hosts.length + ing.observed.removed_hosts.length + ing.observed.changed_hosts.length;
    out.push({ key: "ingress-drift", tone: "bad", text: `Caddy differs from the desired config on ${n} name${n === 1 ? "" : "s"}`, href: "/caddy" });
  } else if (ing?.status === "unreachable") {
    out.push({ key: "ingress-unreachable", tone: "bad", text: "Caddy admin API unreachable", href: "/settings/caddy" });
  }
  const c = i.ingressCounts;
  if (c && c.broken > 0) {
    out.push({ key: "ingress-broken", tone: "bad", text: `${c.broken} host${c.broken === 1 ? "" : "s"} with a dead upstream: delete, disable or keep`, href: "/caddy" });
  }
  if (c && c.fail > 0) {
    out.push({ key: "ingress-fail", tone: "warn", text: `${c.fail} host${c.fail === 1 ? " fails" : "s fail"} the Caddy check`, href: "/ingress/cutover" });
  }
  const certs = i.certs;
  if (certs && certs.expiring.length > 0) {
    const first = certs.expiring[0];
    out.push({
      key: "certs-expiring",
      tone: "warn",
      text: `${certs.expiring.length} certificate${certs.expiring.length === 1 ? " expires" : "s expire"} within ${certs.thresholdDays} d (first: ${first.domain}, ${first.days} d)`,
      href: "/certificates",
    });
  }
  if (certs && certs.errors.length > 0) {
    out.push({
      key: "certs-errors",
      tone: "warn",
      text: `TLS handshake fails on ${certs.errors.length} name${certs.errors.length === 1 ? "" : "s"}: ${certs.errors.slice(0, 3).join(", ")}`,
      href: "/certificates",
    });
  }
  const m = i.mesh;
  if (m?.configured && m.polled_at) {
    for (const n of m.nodes) {
      if (n.ignored) continue;
      const label = n.name || n.ip;
      if (meshNodeDown(n)) out.push({ key: `mesh-down-${n.ip}`, tone: "bad", text: `Mesh node ${label} is ${n.class === "dead" ? "unreachable" : "not answering its API"}`, href: "/mesh/health" });
      else if (n.drift.length > 0) {
        const d = n.drift[0];
        out.push({ key: `mesh-drift-${n.ip}`, tone: "warn", text: `Mesh node ${label}: ${meshFieldLabel(d.field)} is ${d.got}, desired ${d.want}`, href: "/mesh/health" });
      }
    }
    if (m.satellites_seen !== null && m.satellites_seen < m.expected_satellites) {
      const miss = m.expected_satellites - m.satellites_seen;
      out.push({ key: "mesh-missing", tone: "bad", text: `${miss} mesh satellite${miss === 1 ? "" : "s"} missing from the topology`, href: "/mesh/health" });
    }
  }
  const a = i.agents;
  if (a && a.length > 0) {
    const off = a.filter((x) => !x.is_online).length;
    if (off > 0) out.push({ key: "agents-offline", tone: "warn", text: `${off} of ${a.length} Fleet agent${a.length === 1 ? "" : "s"} offline`, href: "/agents" });
  }
  const rank = { bad: 0, warn: 1, info: 2 } as const;
  return out.sort((x, y) => rank[x.tone] - rank[y.tone]);
}
