/**
 * In-memory mock of the Gateway management API behind the Controller proxy
 * (`/api/v1/gateway/*`), for Playwright.
 *
 * Implements the routes the Gateway screens use, following
 * `gateway/api/openapi.yaml`: reads, fine-grained writes, `PUT
 * /desired-state` with If-Match, one pending transaction at a time,
 * confirm / rollback and the automatic rollback at the deadline.
 *
 * All data is synthetic (RFC 5737 addresses, `.example` names, locally
 * administered MACs).
 */

import type { BrowserContext, Page, Route } from "@playwright/test";

/* eslint-disable @typescript-eslint/no-explicit-any */

export interface MockOptions {
  /** Force the confirm window (seconds), whatever the UI asks for. */
  confirmTimeoutOverride?: number;
  /** `GET /access` result; defaults to an administrator. */
  canWrite?: boolean;
}

export interface MockRequest {
  method: string;
  path: string;
  query: string;
  ifMatch: string | null;
  body: any;
}

interface Pending {
  id: string;
  generation: number;
  created: number;
  deadline: number;
  by: string;
  actor: string | null;
  source: "api" | "cli";
  state_diff: string;
  rendered_diff: string;
}

interface Gen {
  generation: number;
  created: number;
  by: string;
  actor: string | null;
  source: "api" | "cli";
  restored_from: null;
  transaction_id: string | null;
  deadline: number | null;
  status: "pending" | "confirmed" | "no_change" | "rolled_back" | "failed";
  current: boolean;
  etag: string;
  summary: string;
  reason: string | null;
}

export function seedState(): any {
  return {
    schema_version: 1,
    // The gateway always returns the alert command redacted; sending `<redacted>` back keeps it.
    host: { interfaces: { wan_nic: "wan0", lan_nic: "lan0" }, wan_monitor: { alert_command: "<redacted>", secondary_ip: null, consecutive: 3 } },
    source: { kind: "pfsense", pfsense_config_version: "23.3", config_sha256: "0".repeat(64), api_cross_checked: [], warnings: [] },
    system: { hostname: "gw", domain: "home.example" },
    wan: {
      pfsense_nic: "wan0",
      ppp_ifname: "ppp0",
      pppoe: { username_ref: "secret://wan/user", password_ref: "secret://wan/pass", service_name: null },
      mtu: 1492,
      mss_clamp: true,
      block_private: true,
      block_bogons: true,
      monitor: { ip: null, disabled: false },
    },
    lan: { pfsense_nic: "lan0", address: "192.0.2.1", prefix: 24 },
    firewall: { lan_to_wan_allowed: true, log_drops: true },
    dhcp: {
      range_start: "192.0.2.100",
      range_end: "192.0.2.199",
      default_lease_secs: 7200,
      max_lease_secs: 86400,
      gateway: "192.0.2.1",
      dns_servers: ["192.0.2.1"],
      domain: "home.example",
      reservations: [
        { mac: "02:00:00:00:00:10", ip: "192.0.2.10", hostname: "nas", description: "Storage", from_overlay: false },
        { mac: "02:00:00:00:00:11", ip: "192.0.2.11", hostname: "printer", description: null, from_overlay: false },
      ],
    },
    dns: {
      dnssec: true,
      hide_identity: true,
      hide_version: true,
      harden_dnssec_stripped: true,
      forwarding: true,
      forward_tls_upstream: true,
      register_dhcp: false,
      register_dhcp_static: true,
      register_system_host: true,
      rebind_protection: true,
      system_domain_local_zone_type: "transparent",
      upstream_servers: ["198.51.100.53", "198.51.100.54"],
      host_overrides: [
        { host: "nas", domain: "home.example", ips: ["192.0.2.10"], description: "Storage", aliases: [] },
        { host: "proxy", domain: "home.example", ips: ["192.0.2.20"], description: null, aliases: [] },
      ],
      domain_overrides: [{ domain: "corp.example", servers: [{ ip: "198.51.100.10", port: null }], description: "Work VPN" }],
      zones: [{ name: "lab.example", kind: "redirect", ips: ["192.0.2.20"], description: "Lab ingress" }],
      custom_options: null,
    },
    nat: {
      outbound_mode: "hybrid",
      outbound_mappings: [{ source: "192.0.2.40/32", protocol: "udp", source_port: null, static_port: true, description: "Game console" }],
      port_forwards: [{ protocol: "tcp", external_port: 443, target: "192.0.2.20", target_port: 443, description: "HTTPS ingress" }],
      reflection: false,
    },
    ddns: [],
  };
}

const LEASES = [
  { ip: "192.0.2.10", mac: "02:00:00:00:00:10", hostname: "nas", client_id: null, online: true },
  { ip: "192.0.2.120", mac: "02:00:00:00:01:20", hostname: "laptop", client_id: null, online: true },
  { ip: "192.0.2.121", mac: "02:00:00:00:01:21", hostname: "phone", client_id: null, online: false },
];

function hash(s: string): string {
  let h = 5381;
  for (let i = 0; i < s.length; i++) h = ((h * 33) ^ s.charCodeAt(i)) >>> 0;
  return `"${h.toString(16).padStart(8, "0")}"`;
}

const now = () => Math.floor(Date.now() / 1000);
const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v));
const normMac = (m: string) => {
  const hex = m.toLowerCase().replace(/[^0-9a-f]/g, "");
  return hex.length === 12 ? hex.match(/.{2}/g)!.join(":") : m.toLowerCase();
};
const fqdn = (h: any) => (h.host ? `${h.host}.${h.domain}` : h.domain);
const fwdId = (f: any) => `${f.protocol === "tcp/udp" ? "tcpudp" : f.protocol}-${f.external_port}`;
const ipNum = (ip: string) => ip.split(".").reduce((a, p) => a * 256 + Number(p), 0);
const isIPv4 = (s: unknown) => typeof s === "string" && /^(\d{1,3})(\.\d{1,3}){3}$/.test(s) && s.split(".").every((p) => Number(p) <= 255);

/** Minimal line diff (LCS) of two texts, `+`/`-`/` ` prefixed. */
export function lineDiff(a: string, b: string): string {
  const x = a.split("\n");
  const y = b.split("\n");
  const n = x.length;
  const m = y.length;
  const dp: number[][] = Array.from({ length: n + 1 }, () => new Array(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) dp[i][j] = x[i] === y[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
  const out: string[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (x[i] === y[j]) {
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) out.push(`- ${x[i++]}`);
    else out.push(`+ ${y[j++]}`);
  }
  while (i < n) out.push(`- ${x[i++]}`);
  while (j < m) out.push(`+ ${y[j++]}`);
  return out.join("\n");
}

type Collection = {
  get: (s: any) => any[];
  set: (s: any, list: any[]) => void;
  key: (item: any) => string;
  sort: (a: any, b: any) => number;
  normKey?: (k: string) => string;
  validate: (item: any, s: any) => string[];
};

const COLLECTIONS: Record<string, Collection> = {
  "/dns/hosts": {
    get: (s) => s.dns.host_overrides,
    set: (s, l) => (s.dns.host_overrides = l),
    key: fqdn,
    sort: (a, b) => fqdn(a).localeCompare(fqdn(b)),
    validate: (h) => {
      const e: string[] = [];
      if (!h.domain) e.push("dns.host_overrides: domain is required");
      if (!Array.isArray(h.ips) || h.ips.length === 0) e.push(`dns.host_overrides[${fqdn(h)}]: at least one IP`);
      else for (const ip of h.ips) if (!isIPv4(ip) && !String(ip).includes(":")) e.push(`dns.host_overrides[${fqdn(h)}]: invalid IP ${ip}`);
      return e;
    },
  },
  "/dns/zones": {
    get: (s) => s.dns.zones,
    set: (s, l) => (s.dns.zones = l),
    key: (z) => z.name,
    sort: (a, b) => a.name.localeCompare(b.name),
    validate: (z) => {
      const e: string[] = [];
      if (!["redirect", "carve_out", "single_name"].includes(z.kind)) e.push(`dns.zones[${z.name}]: invalid kind`);
      if (z.kind !== "carve_out" && (!z.ips || z.ips.length === 0)) e.push(`dns.zones[${z.name}]: ${z.kind} needs at least one IP`);
      return e;
    },
  },
  "/dns/domain-overrides": {
    get: (s) => s.dns.domain_overrides,
    set: (s, l) => (s.dns.domain_overrides = l),
    key: (d) => d.domain,
    sort: (a, b) => a.domain.localeCompare(b.domain),
    validate: (d) => (!d.servers?.length ? [`dns.domain_overrides[${d.domain}]: at least one server`] : []),
  },
  "/dhcp/reservations": {
    get: (s) => s.dhcp.reservations,
    set: (s, l) => (s.dhcp.reservations = l),
    key: (r) => normMac(r.mac),
    normKey: normMac,
    sort: (a, b) => ipNum(a.ip) - ipNum(b.ip),
    validate: (r, s) => {
      const e: string[] = [];
      const size = 2 ** (32 - s.lan.prefix);
      const net = Math.floor(ipNum(s.lan.address) / size) * size;
      if (!isIPv4(r.ip) || ipNum(r.ip) < net || ipNum(r.ip) >= net + size)
        e.push(`dhcp.reservations[${normMac(r.mac)}]: ${r.ip} is outside the LAN ${s.lan.address}/${s.lan.prefix}`);
      const dup = s.dhcp.reservations.filter((x: any) => x.ip === r.ip);
      if (dup.length > 1) e.push(`dhcp.reservations: ${r.ip} is reserved twice`);
      return e;
    },
  },
  "/nat/forwards": {
    get: (s) => s.nat.port_forwards,
    set: (s, l) => (s.nat.port_forwards = l),
    key: fwdId,
    sort: (a, b) => a.external_port - b.external_port || a.protocol.localeCompare(b.protocol),
    validate: (f) => {
      const e: string[] = [];
      if (!isIPv4(f.target)) e.push(`nat.port_forwards[${fwdId(f)}]: invalid target ${f.target}`);
      return e;
    },
  },
};

export class GatewayMock {
  state: any;
  /** State before the pending transaction (restored on rollback). */
  private before: any = null;
  pending: Pending | null = null;
  generations: Gen[] = [];
  requests: MockRequest[] = [];
  private txSeq = 0;
  private failNext: string | null = null;

  /** Make the next accepted write fail with `502 store_write_failed` (state unchanged). */
  failNextWriteWithStoreError() {
    this.failNext = "store_write_failed";
  }

  /** A transaction started with the CLI on the gateway (decided there only). */
  startCliTransaction(): string {
    const created = now();
    const generation = Math.max(...this.generations.map((g) => g.generation)) + 1;
    this.pending = {
      id: `cli-${++this.txSeq}-${created}`,
      generation,
      created,
      deadline: created + 300,
      by: "cli:root",
      actor: null,
      source: "cli",
      state_diff: "~ wan.mtu: 1492 -> 1480",
      rendered_diff: "",
    };
    this.generations.push({
      generation, created, by: "cli:root", actor: null, source: "cli", restored_from: null,
      transaction_id: this.pending.id, deadline: this.pending.deadline, status: "pending",
      current: false, etag: this.etag(this.state), summary: "~ wan.mtu: 1492 -> 1480", reason: null,
    });
    this.before = clone(this.state);
    return this.pending.id;
  }

  /** `/transactions` answer frozen until the next decision (makes a stale id deterministic). */
  private frozenList: any = null;

  /** Another client replaced the pending transaction (the UI still shows the old id). */
  replacePendingId(): string {
    this.frozenList = this.transactionList();
    const p = this.pending!;
    const gen = this.generations.find((g) => g.transaction_id === p.id)!;
    p.id = `tx-${++this.txSeq}-other`;
    p.actor = "other-user";
    gen.transaction_id = p.id;
    return p.id;
  }

  constructor(private opts: MockOptions = {}) {
    this.state = seedState();
    this.generations.push({
      generation: 1,
      created: now() - 3600,
      by: "cli:root",
      actor: null,
      source: "cli",
      restored_from: null,
      transaction_id: null,
      deadline: null,
      status: "confirmed",
      current: true,
      etag: this.etag(this.state),
      summary: "initial import",
      reason: null,
    });
  }

  etag(s: any): string {
    return hash(JSON.stringify(s));
  }

  /** Confirmed state: the pre-transaction state while one is pending. */
  confirmedState(): any {
    return this.pending ? this.before : this.state;
  }

  private tick() {
    if (this.pending && now() >= this.pending.deadline) {
      this.finish("rolled_back", "Confirm deadline expired; previous configuration restored.");
    }
  }

  private finish(status: "confirmed" | "rolled_back", reason: string | null) {
    const p = this.pending!;
    const gen = this.generations.find((g) => g.generation === p.generation)!;
    gen.status = status;
    gen.reason = reason;
    gen.deadline = null;
    if (status === "confirmed") {
      for (const g of this.generations) g.current = g.generation === p.generation;
    } else {
      this.state = this.before;
    }
    this.before = null;
    this.pending = null;
  }

  private apply(next: any, query: URLSearchParams, op: string): { status: number; body: any } {
    if (this.pending) return { status: 409, body: { error: "transaction_pending", message: "Another transaction waits for confirm or rollback." } };
    if (this.failNext) {
      this.failNext = null;
      return { status: 502, body: { error: "store_write_failed", message: "The gateway could not record the new generation." } };
    }
    for (const key of Object.keys(COLLECTIONS)) {
      const c = COLLECTIONS[key];
      c.set(next, [...c.get(next)].sort(c.sort));
      const errs = c.get(next).flatMap((item: any) => c.validate(item, next));
      if (errs.length) return { status: 422, body: { error: "invalid_state", message: "The desired state is invalid.", details: [...new Set(errs)] } };
    }
    const oldText = JSON.stringify(this.state, null, 2);
    const newText = JSON.stringify(next, null, 2);
    const etag = this.etag(next);
    if (oldText === newText) {
      return {
        status: 200,
        body: { status: "unchanged", generation: this.generations[this.generations.length - 1].generation, etag, transaction: null, state_diff: "", files_changed: [], warnings: [] },
      };
    }
    const generation = Math.max(...this.generations.map((g) => g.generation)) + 1;
    const timeout = this.opts.confirmTimeoutOverride ?? Number(query.get("confirm_timeout") ?? 300);
    const created = now();
    const stateDiff = lineDiff(oldText, newText);
    const renderedDiff = `--- a/etc/panoptikon-gw/${op}\n+++ b/etc/panoptikon-gw/${op}\n${stateDiff}`;
    this.pending = {
      id: `tx-${++this.txSeq}-${created}`,
      generation,
      created,
      deadline: created + timeout,
      by: "controller",
      actor: "admin",
      source: "api",
      state_diff: stateDiff,
      rendered_diff: renderedDiff,
    };
    this.generations.push({
      generation,
      created,
      by: "controller",
      actor: "admin",
      source: "api",
      restored_from: null,
      transaction_id: this.pending.id,
      deadline: this.pending.deadline,
      status: "pending",
      current: false,
      etag,
      summary: stateDiff.split("\n").slice(0, 3).join("\n"),
      reason: null,
    });
    this.before = this.state;
    this.state = next;
    return {
      status: 202,
      body: {
        status: "pending",
        generation,
        etag,
        transaction: { ...this.pending },
        state_diff: stateDiff,
        files_changed: [`/etc/panoptikon-gw/${op}`],
        rendered_diff: renderedDiff,
        warnings: [],
      },
    };
  }

  private transactionList() {
    return clone({
      current_generation: this.generations.find((g) => g.current)?.generation ?? null,
      etag: this.etag(this.confirmedState()),
      pending: this.pending,
      generations: [...this.generations].reverse(),
    });
  }

  handle(method: string, path: string, query: URLSearchParams, ifMatch: string | null, body: any): { status: number; body: any; headers?: Record<string, string> } {
    this.tick();
    const nf = { status: 404, body: { error: "not_found", message: `No such item: ${path}` } };

    if (path === "/access") {
      const canWrite = this.opts.canWrite ?? true;
      return { status: 200, body: { can_write: canWrite, role: canWrite ? "admin" : "read-only" } };
    }
    if (method === "GET") {
      switch (path) {
        case "/status":
          return {
            status: 200,
            body: {
              hostname: "gw",
              version: "0.0.0-mock",
              time: now(),
              uptime_secs: 86400,
              wan: {
                ifname: "ppp0",
                unit_state: "active",
                link_up: true,
                ipv4: "203.0.113.7",
                peer: "203.0.113.1",
                mtu: 1492,
                connected_since: now() - 7200,
                monitor: { state: "up", since: now() - 7200, checked_at: now() - 10, interface: "ppp0", monitor_ip: "203.0.113.1", secondary_ip: "", loss_percent: 0, rtt_avg_ms: 4, failed_targets: "", previous_state: "unknown", pending_state: "", pending_count: 0, consecutive: 3 },
              },
              services: ["unbound", "dnsmasq", "nftables", "chrony"].map((name) => ({ name, active_state: "active" })),
              system: { load: [0.1, 0.1, 0.1], cpu_count: 4 },
              generation: { current: this.generations.find((g) => g.current)?.generation ?? null, etag: this.etag(this.confirmedState()) },
              pending: this.pending,
            },
          };
        case "/transactions":
          return { status: 200, body: this.frozenList ?? this.transactionList() };
        case "/desired-state": {
          const s = this.confirmedState();
          return { status: 200, body: s, headers: { ETag: this.etag(s) } };
        }
        case "/dns/zones":
          return { status: 200, body: { zones: this.state.dns.zones, custom_options: [{ name: "legacy.example", type: "static" }] } };
        case "/dns/settings": {
          const { host_overrides, domain_overrides, zones, custom_options, ...settings } = this.state.dns;
          void host_overrides;
          void domain_overrides;
          void zones;
          void custom_options;
          return { status: 200, body: settings };
        }
        case "/dhcp/scope": {
          const { reservations, ...scope } = this.state.dhcp;
          void reservations;
          return { status: 200, body: scope };
        }
        case "/dhcp/leases": {
          const reserved = new Set(this.state.dhcp.reservations.map((r: any) => normMac(r.mac)));
          return {
            status: 200,
            body: { leases: LEASES.map((l) => ({ ...l, expires: now() + 3600, reserved: reserved.has(normMac(l.mac)) })) },
          };
        }
        case "/nat/outbound":
          return {
            status: 200,
            body: { outbound_mode: this.state.nat.outbound_mode, mappings: this.state.nat.outbound_mappings },
            headers: { ETag: this.etag(this.state), "X-Panoptikon-Generation": String(this.generations.find((g) => g.current)?.generation ?? "") },
          };
      }
      if (COLLECTIONS[path]) return { status: 200, body: COLLECTIONS[path].get(this.state) };
      return nf;
    }

    if (method === "POST" && (path === "/confirm" || path === "/rollback")) {
      this.frozenList = null;
      if (!body || typeof body.transaction_id !== "string")
        return { status: 400, body: { error: "bad_request", message: "transaction_id is required" } };
      if (!this.pending) return { status: 409, body: { error: "no_pending_transaction", message: "Nothing pending." } };
      if (this.pending.source === "cli")
        return { status: 409, body: { error: "local_transaction", message: "Started with the CLI on the gateway; decide it there." } };
      if (body.transaction_id !== this.pending.id)
        return { status: 409, body: { error: "transaction_mismatch", message: `Pending transaction is ${this.pending.id}.` } };
    }
    if (method === "POST" && path === "/confirm") {
      const p = this.pending!;
      this.finish("confirmed", null);
      return { status: 200, body: { transaction_id: p.id, generation: p.generation, status: "confirmed" } };
    }
    if (method === "POST" && path === "/rollback") {
      const p = this.pending!;
      this.finish("rolled_back", "Rolled back by admin.");
      return { status: 200, body: { transaction_id: p.id, generation: p.generation, status: "rolled_back", message: "Rolled back by admin." } };
    }
    if (method === "PUT" && path === "/desired-state") {
      if (!ifMatch) return { status: 428, body: { error: "if_match_required", message: "If-Match is required." } };
      if (this.pending) return { status: 409, body: { error: "transaction_pending", message: "Another transaction waits for confirm or rollback." } };
      if (ifMatch !== this.etag(this.state)) return { status: 412, body: { error: "etag_mismatch", message: "The state changed." } };
      const prot: string[] = [];
      if (body?.host?.wan_monitor?.alert_command !== "<redacted>") prot.push("host.wan_monitor.alert_command");
      if (JSON.stringify(body?.lan) !== JSON.stringify(this.state.lan)) prot.push("lan");
      if (prot.length) return { status: 422, body: { error: "protected_field", message: "Protected fields changed.", details: prot } };
      return this.apply(clone(body), query, "desired-state");
    }
    if (path === "/nat/outbound" || path.startsWith("/nat/outbound/")) {
      // Exactly one strong ETag: missing, `*`, weak or a list are refused.
      if (!ifMatch || ifMatch.trim() === "*" || ifMatch.startsWith("W/") || ifMatch.includes(","))
        return { status: 428, body: { error: "if_match_required", message: "Outbound writes need one strong ETag in If-Match." } };
      return { status: 400, body: { error: "bad_request", message: "outbound writes are not mocked" } };
    }

    // Fine-grained collection writes.
    const base = Object.keys(COLLECTIONS).find((p) => path === p || path.startsWith(`${p}/`));
    if (!base) return nf;
    const c = COLLECTIONS[base];
    if (ifMatch && ifMatch !== this.etag(this.state)) return { status: 412, body: { error: "etag_mismatch", message: "The state changed." } };
    const next = clone(this.state);
    const list: any[] = c.get(next);
    const op = base.slice(1).replace(/\//g, "-");
    if (path === base && method === "POST") {
      if (list.some((i) => c.key(i).toLowerCase() === c.key(body).toLowerCase()))
        return { status: 409, body: { error: "already_exists", message: `${c.key(body)} already exists.` } };
      c.set(next, [...list, body]);
      return this.apply(next, query, op);
    }
    const rawKey = decodeURIComponent(path.slice(base.length + 1));
    const key = (c.normKey ? c.normKey(rawKey) : rawKey).toLowerCase();
    const idx = list.findIndex((i) => c.key(i).toLowerCase() === key);
    if (idx < 0) return nf;
    if (method === "DELETE") {
      c.set(next, list.filter((_, i) => i !== idx));
      return this.apply(next, query, op);
    }
    if (method === "PUT") {
      if (c.key(body).toLowerCase() !== key)
        return { status: 422, body: { error: "key_mismatch", message: "Replace never renames: delete and create." } };
      c.set(next, list.map((item, i) => (i === idx ? body : item)));
      return this.apply(next, query, op);
    }
    return { status: 400, body: { error: "bad_request", message: `${method} ${path}` } };
  }

  async route(route: Route) {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname.replace(/^\/api\/v1\/gateway/, "").replace(/\/$/, "") || "/";
    const raw = req.postData();
    let body: any = null;
    try {
      body = raw ? JSON.parse(raw) : null;
    } catch {
      body = null;
    }
    const ifMatch = (await req.headerValue("if-match")) ?? null;
    this.requests.push({ method: req.method(), path, query: url.search, ifMatch, body });
    const res = this.handle(req.method(), path, url.searchParams, ifMatch, body);
    const marked = this.pending && req.method() === "GET" && res.status === 200
      && (path === "/status" || path === "/desired-state" || /^\/(dns|dhcp|nat)\//.test(path))
      ? { "X-Panoptikon-Pending": this.pending.id }
      : undefined;
    await route.fulfill({
      status: res.status,
      contentType: "application/json",
      headers: { Date: new Date().toUTCString(), ...res.headers, ...marked },
      body: JSON.stringify(res.body),
    });
  }

  writes(): MockRequest[] {
    return this.requests.filter((r) => r.method !== "GET");
  }
}

/**
 * Local runs without a Controller: answer every other `/api/v1/*` call so
 * the app shell renders (`PANOPTIKON_E2E_MOCK_AUTH=1`). CI runs against the
 * real server and leaves this off.
 */
export async function installAuthMock(context: BrowserContext) {
  await context.route("**/api/v1/**", (route) => {
    const p = new URL(route.request().url()).pathname;
    if (p.endsWith("/auth/status"))
      return route.fulfill({ json: { authenticated: true, needs_setup: false, sso_enabled: false, sso_login_url: null } });
    if (p.endsWith("/version")) return route.fulfill({ json: { version: "0.0.0", uptime_seconds: 1 } });
    return route.fulfill({ status: 404, json: { error: "not_found" } });
  });
}

/** Route `/api/v1/gateway/*` of the page's browser context to a fresh mock. */
export async function installGatewayMock(page: Page, opts: MockOptions = {}): Promise<GatewayMock> {
  const mock = new GatewayMock(opts);
  if (process.env.PANOPTIKON_E2E_MOCK_AUTH === "1") await installAuthMock(page.context());
  // Registered last = matched first.
  await page.context().route("**/api/v1/gateway/**", (route) => mock.route(route));
  return mock;
}
