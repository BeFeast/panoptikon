/**
 * Stateful mock of the Gateway API v1.1 behind the Controller proxy
 * (`/api/v1/gateway/*`) for the Gateway operator page specs. It follows
 * `gateway/api/openapi.yaml`: ETag / If-Match on configuration changes, a
 * 5-minute decision window, confirm / rollback, generations with stored
 * desired states, and the live and diagnostic reads.
 *
 * Addresses are documentation ranges (RFC 5737) and a private test LAN.
 */
import type { Page, Route } from "@playwright/test";

export const GATEWAY_CAPABILITIES = [
  "controller",
  "gateway",
  "gateway:firewall",
  "gateway:ddns",
  "gateway:logs",
  "gateway:history",
  "gateway:changes",
  "gateway:write",
  "gateway:diagnostics",
];

const OPERATIONS = [
  "getCapabilities", "getStatus", "getDesiredState", "dryRun", "submitChange", "getChange",
  "listChanges", "confirmChange", "rollbackChange", "listGenerations", "getGeneration",
  "listConfirmedExports", "getAudit", "listPortForwards", "getOutboundNat", "getRuleset",
  "getConntrack", "getArp", "getDdns", "getLogs", "diagPing", "diagTraceroute", "diagDns",
  "apply_desired_state", "restore_generation", "restart_service", "update_ddns",
];

export const WAN_IP = "203.0.113.45";

type Json = Record<string, unknown>;

function baseState(): Json {
  return {
    schema_version: 1,
    source: { kind: "test" },
    system: { hostname: "gw-test", domain: "home.test" },
    wan: { pfsense_nic: "redacted", ppp_ifname: "ppp0", mtu: 1492, mss_clamp: true, pppoe: "<redacted:protected>" },
    lan: { pfsense_nic: "redacted", address: "192.0.2.1", prefix: 24 },
    firewall: { lan_to_wan_allowed: true, log_drops: false },
    dhcp: { range_start: "192.0.2.100", range_end: "192.0.2.199", reservations: [{ mac: "02:00:00:00:00:10", ip: "192.0.2.10", hostname: "nas" }] },
    dns: { host_overrides: [{ host: "nas", domain: "home.test", ips: ["192.0.2.10"] }], zones: [], custom_options: "<redacted:protected>" },
    nat: {
      outbound_mode: "automatic",
      outbound_mappings: [],
      port_forwards: [
        { protocol: "tcp", external_port: 443, target: "192.0.2.20", target_port: 443, description: "reverse proxy" },
        { protocol: "udp", external_port: 51820, target: "192.0.2.30", target_port: 51820, description: "VPN" },
      ],
      reflection: false,
    },
    ddns: [{ provider: "cloudflare", host: "home", domain: "example.net", ttl: 60, proxied: false, token_ref: "<redacted:protected>" }],
  };
}

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v));

/** The ruleset `nft -j list ruleset` would print for the state above. */
export function rulesetFor(state: Json) {
  const nat = state.nat as { port_forwards: { protocol: string; external_port: number; target: string; target_port: number; description?: string }[] };
  const logDrops = (state.firewall as { log_drops?: boolean }).log_drops;
  const m = (left: unknown, right: unknown, op = "==") => ({ match: { op, left, right } });
  const iif = (name: string) => m({ meta: { key: "iifname" } }, name);
  const ct = m({ ct: { key: "state" } }, ["established", "related"], "in");
  let h = 10;
  const rule = (table: string, family: string, chain: string, expr: unknown[], comment?: string) => ({
    rule: { family, table, chain, handle: h++, expr: [...expr], ...(comment ? { comment } : {}) },
  });
  const counter = (p: number) => ({ counter: { packets: p, bytes: p * 400 } });
  return {
    ruleset: {
      nftables: [
        { metainfo: { version: "1.0.9", json_schema_version: 1 } },
        { table: { family: "inet", name: "filter", handle: 1 } },
        { chain: { family: "inet", table: "filter", name: "input", handle: 1, type: "filter", hook: "input", prio: 0, policy: "drop" } },
        rule("filter", "inet", "input", [ct, counter(81234), { accept: null }], "replies"),
        rule("filter", "inet", "input", [m({ ct: { key: "state" } }, "invalid"), counter(12), { drop: null }]),
        rule("filter", "inet", "input", [iif("lo"), { accept: null }]),
        rule("filter", "inet", "input", [iif("ens19"), m({ payload: { protocol: "udp", field: "dport" } }, { set: [53, 67, 123] }), counter(9921), { accept: null }], "LAN: DNS, DHCP, NTP"),
        rule("filter", "inet", "input", [iif("ens19"), m({ payload: { protocol: "tcp", field: "dport" } }, { set: [22, 53] }), counter(311), { accept: null }], "LAN: SSH, DNS over TCP"),
        ...(logDrops ? [rule("filter", "inet", "input", [iif("ppp0"), { limit: { rate: 10, per: "second", burst: 20 } }, { log: { prefix: "pgw-drop " } }])] : []),
        rule("filter", "inet", "input", [iif("ppp0"), counter(5512), { drop: null }], "WAN: the Gateway serves nothing"),
        { chain: { family: "inet", table: "filter", name: "forward", handle: 2, type: "filter", hook: "forward", prio: 0, policy: "drop" } },
        rule("filter", "inet", "forward", [{ mangle: { key: { "tcp option": { name: "maxseg", field: "size" } }, value: { rt: { key: "mtu" } } } }], "MSS clamp"),
        rule("filter", "inet", "forward", [ct, counter(912334), { accept: null }]),
        rule("filter", "inet", "forward", [iif("ens19"), m({ meta: { key: "oifname" } }, "ppp0"), counter(44121), { accept: null }], "LAN may reach the internet"),
        rule("filter", "inet", "forward", [iif("ppp0"), m({ ct: { key: "status" } }, "dnat"), counter(2210), { accept: null }], "only port forwards come in"),
        { table: { family: "ip", name: "nat", handle: 2 } },
        { chain: { family: "ip", table: "nat", name: "prerouting", handle: 1, type: "nat", hook: "prerouting", prio: -100, policy: "accept" } },
        ...nat.port_forwards.map((f) =>
          rule("nat", "ip", "prerouting", [iif("ppp0"), m({ payload: { protocol: f.protocol, field: "dport" } }, f.external_port), counter(100 + f.external_port % 97), { dnat: { addr: f.target, port: f.target_port } }], f.description),
        ),
        { chain: { family: "ip", table: "nat", name: "postrouting", handle: 2, type: "nat", hook: "postrouting", prio: 100, policy: "accept" } },
        rule("nat", "ip", "postrouting", [m({ meta: { key: "oifname" } }, "ppp0"), m({ payload: { protocol: "ip", field: "saddr" } }, { prefix: { addr: "192.0.2.0", len: 24 } }), { masquerade: { flags: ["random"] } }], "LAN outbound NAT"),
      ],
    },
  };
}

interface Gen {
  generation: number;
  status: "pending" | "confirmed" | "rolled_back" | "failed";
  change_id: string | null;
  created_at: number;
  restored_from: number | null;
  etag: string;
  has_desired_state: boolean;
  summary: string;
  state: Json | null;
}

export interface GatewayMock {
  /** Every request the page sent, for assertions. */
  requests: { method: string; path: string; headers: Record<string, string>; body: unknown }[];
  /** Current confirmed generation. */
  confirmed(): number;
  /** Force the pending change past its deadline (the Gateway rolls back). */
  expirePending(): void;
  /** Merge fields into the pending change (the optional ones of ADR #836 §9.5). */
  patchPending(fields: Record<string, unknown>): void;
  /**
   * Report `remaining_ms` of the pending change from now on, counted down on
   * the monotonic clock of the test. Returns what is left.
   */
  countRemaining(ms: number): () => number;
  /** While true, every Gateway call answers 502 like a Controller without contact. */
  setUnreachable(down: boolean): void;
}

export async function mockGateway(page: Page, opts: { canWrite?: boolean; legacyPlan?: boolean } = {}): Promise<GatewayMock> {
  const now = () => Math.floor(Date.now() / 1000);
  const t0 = now() - 6 * 3600;
  const gens: Gen[] = [];
  const add = (summary: string, mut: (s: Json) => void, status: Gen["status"] = "confirmed", restored_from: number | null = null) => {
    const prev = gens.at(-1)?.state ?? baseState();
    const state = clone(prev);
    mut(state);
    const n = gens.length + 1;
    gens.push({ generation: n, status, change_id: `chg-${n}`, created_at: t0 + n * 600, restored_from, etag: `"g${n}"`, has_desired_state: true, summary, state });
  };
  add("Import from config.xml", () => undefined);
  add("Host override added: printer.home.test", (s) => (s.dns as { host_overrides: unknown[] }).host_overrides.push({ host: "printer", domain: "home.test", ips: ["192.0.2.40"] }));
  add("Port forward added: tcp 8443", (s) => (s.nat as { port_forwards: unknown[] }).port_forwards.push({ protocol: "tcp", external_port: 8443, target: "192.0.2.20", target_port: 8443, description: "test" }));
  add("Host override with no confirm", (s) => (s.dns as { host_overrides: unknown[] }).host_overrides.push({ host: "tmp", domain: "home.test", ips: ["192.0.2.41"] }), "rolled_back");
  add("Port forward removed: tcp 8443", (s) => {
    const n = s.nat as { port_forwards: { external_port: number }[] };
    n.port_forwards = n.port_forwards.filter((f) => f.external_port !== 8443);
    (s.dns as { host_overrides: { host: string }[] }).host_overrides = (s.dns as { host_overrides: { host: string }[] }).host_overrides.filter((h) => h.host !== "tmp");
  });
  let confirmed = 5;
  const changes = new Map<string, Json>();
  let pendingId: string | null = null;
  let unreachable = false;
  let rx = 412_000_000_000;
  let tx = 61_000_000_000;
  const ddnsRuns = [
    { unit: "panoptikon-gw-ddns.service", active_state: "inactive", result: "success", exit_status: 0, last_start: "Fri 2026-12-04 18:45:02 UTC", last_exit: "Fri 2026-12-04 18:45:03 UTC" },
    { unit: "panoptikon-gw-ddns-force.service", active_state: "inactive", result: null, exit_status: null, last_start: null, last_exit: null },
  ];
  const applyLog: string[] = [];
  const requests: GatewayMock["requests"] = [];
  const genOf = (n: number) => gens.find((g) => g.generation === n);
  const active = () => (pendingId ? (changes.get(pendingId)!.generation as number) : confirmed);

  const steps = (names: string[], last: "succeeded" | "queued" = "succeeded") =>
    names.map((name, i) => ({ name, status: i === names.length - 1 && last === "queued" ? "queued" : "succeeded", started_at: now(), duration_ms: i === names.length - 1 && last === "queued" ? null : 40 + i * 13 }));

  const settle = (id: string, status: "confirmed" | "rolled_back") => {
    const c = changes.get(id)!;
    c.status = status;
    c.deadline = null;
    c.server_time = now();
    (c.steps as { name: string; status: string }[]).forEach((s) => {
      if (s.status === "queued") s.status = status === "confirmed" ? "succeeded" : "skipped";
    });
    if (status === "rolled_back") (c.steps as unknown[]).push({ name: "restore", status: "succeeded", started_at: now(), duration_ms: 812 });
    const g = genOf(c.generation as number)!;
    g.status = status;
    if (status === "confirmed") confirmed = g.generation;
    applyLog.push(`generation ${g.generation}: ${status === "confirmed" ? "confirmed by admin" : "rolled back; restored generation " + confirmed}`);
    pendingId = null;
  };

  const errorBody = (status: number, code: string, message: string) => ({ status, json: { code, error: code, message, details: [], source: "gateway", retryable: false, request_id: "mock" } });

  const handle = (method: string, path: string, query: URLSearchParams, headers: Record<string, string>, body: Json | null): { status: number; json: unknown; headers?: Record<string, string> } => {
    // A pending change past its deadline is rolled back by the Gateway.
    if (pendingId) {
      const c = changes.get(pendingId)!;
      if ((c.deadline as number) <= now()) settle(pendingId, "rolled_back");
    }
    const pendingHeader: Record<string, string> = pendingId ? { "x-panoptikon-pending": pendingId } : {};
    if (path === "/access") return { status: 200, json: opts.canWrite === false ? { can_write: false, role: "read-only", actor: "viewer" } : { can_write: true, role: "admin", actor: "admin" } };
    if (path === "/capabilities")
      return {
        status: 200,
        json: { contract_version: opts.legacyPlan ? "1.1.0" : "1.2.0", modules: [{ id: "gateway", operations: OPERATIONS, limits: { idempotency_retention_seconds: 86400, confirm_timeout_min_seconds: 10, confirm_timeout_max_seconds: 1800, confirm_timeout_default_seconds: 300, max_concurrent_changes: 1 } }] },
      };
    if (path === "/status") {
      rx += 37_500_000 + Math.floor(Math.random() * 9_000_000);
      tx += 5_000_000 + Math.floor(Math.random() * 2_000_000);
      const t = now();
      return {
        status: 200,
        headers: pendingHeader,
        json: {
          hostname: "gw-test",
          version: "panoptikon-gw 0.2.0 (test)",
          server_time: t,
          uptime_secs: 34920,
          wan: {
            ifname: "ppp0", unit_state: "active", link_up: true, ipv4: WAN_IP, peer: "198.51.100.1", mtu: 1492, connected_since: t - 34200, rx_bytes: rx, tx_bytes: tx,
            monitor: { state: "up", since: t - 34100, checked_at: t - 3, interface: "ppp0", monitor_ip: "198.51.100.1", secondary_ip: "192.0.2.53", loss_percent: 0, rtt_avg_ms: 3 + (t % 3), failed_targets: "", previous_state: "down", pending_state: "", pending_count: 0, consecutive: 3 },
          },
          services: [
            { name: "ppp@wan", active_state: "active" }, { name: "unbound", active_state: "active" }, { name: "dnsmasq", active_state: "active" },
            { name: "nftables", active_state: "active" }, { name: "chrony", active_state: "active" }, { name: "panoptikon-gw-api", active_state: "active" },
            { name: "panoptikon-gw-wan-monitor.timer", active_state: "active" },
          ],
          system: { load: [0.31, 0.28, 0.22], cpu_count: 2, cpu_percent: 7.4, mem_total_bytes: 2048 * 2 ** 20, mem_available_bytes: 1371 * 2 ** 20, disk_total_bytes: 16 * 2 ** 30, disk_available_bytes: 11.2 * 2 ** 30 },
          desired: { generation: confirmed, etag: `"g${confirmed}"` },
          applied: { generation: active(), ready: true },
          observed: { generation: active(), checked_at: t - 40, matches_applied: true, checks: ["files", "services", "ruleset"], drift: [] },
          pending_change_id: pendingId,
          stale_since: null,
        },
      };
    }
    if (path === "/desired-state" && method === "GET") {
      return { status: 200, json: genOf(confirmed)!.state, headers: { etag: `"g${confirmed}"`, "x-panoptikon-generation": String(confirmed), ...pendingHeader } };
    }
    if (path === "/dry-run") {
      const before = rulesetFor(genOf(confirmed)!.state!);
      const after = rulesetFor(body ?? {});
      const changed = JSON.stringify(before) !== JSON.stringify(after);
      return {
        status: 200,
        json: {
          ...(opts.legacyPlan ? {} : { plan_digest: "a".repeat(64), base_etag: `"g${confirmed}"` }),
          valid: true, errors: [], warnings: [], protected_fields: [],
          state_diff: "",
          files_changed: changed ? ["etc/nftables.conf"] : [],
          rendered_diff: changed ? `--- a/etc/nftables.conf\n+++ b/etc/nftables.conf\n@@ -20,4 +20,5 @@\n \t\tiifname "ens19" tcp dport { 22, 53 } accept\n+\t\tiifname "ppp0" limit rate 10/second burst 20 packets log prefix "pgw-drop "\n \t\tiifname "ppp0" drop` : "",
        },
      };
    }
    if (path === "/changes" && method === "GET") {
      const list = [...changes.values()].reverse().slice(0, Number(query.get("limit") ?? 20));
      return { status: 200, json: { changes: list, pending_change_id: pendingId }, headers: pendingHeader };
    }
    if (path === "/changes" && method === "POST") {
      if (opts.legacyPlan && body && "plan_digest" in body) {
        return errorBody(400, "bad_request", "unknown field plan_digest");
      }
      const op = body?.operation as string;
      if (!headers["idempotency-key"]) return errorBody(400, "idempotency_key_required", "Idempotency-Key is required");
      if (pendingId) return errorBody(409, "change_in_progress", "Another change is pending");
      const id = `chg-ui-${changes.size + 1}`;
      const t = now();
      if (op === "apply_desired_state" || op === "restore_generation") {
        if (!headers["if-match"]) return errorBody(428, "precondition_required", "If-Match is required");
        if (headers["if-match"] !== `"g${confirmed}"`) return errorBody(412, "precondition_failed", "The desired state changed; reload and review again");
        const n = gens.length + 1;
        let state: Json;
        let summary: string;
        let restored: number | null = null;
        if (op === "restore_generation") {
          const src = genOf(Number(body!.generation));
          if (!src || !src.state || src.status !== "confirmed") return errorBody(422, "not_restorable", "That generation cannot be restored");
          state = clone(src.state);
          summary = `Restore generation ${src.generation}`;
          restored = src.generation;
        } else {
          state = clone(body!.state as Json);
          summary = "Configuration change from the Controller";
        }
        gens.push({ generation: n, status: "pending", change_id: id, created_at: t, restored_from: restored, etag: `"g${n}"`, has_desired_state: true, summary, state });
        const c = {
          id, operation: op, status: "pending", source: "api", actor: "admin", generation: n, base_generation: confirmed, decision_scope: "remote",
          server_time: t, created_at: t, deadline: t + Number(body!.confirm_timeout_seconds ?? 300),
          steps: steps(["validate", "render", "arm_rollback", "activate", "reload", "verify", "confirm"], "queued"),
          state_diff: "", rendered_diff: `--- a/etc/nftables.conf\n+++ b/etc/nftables.conf\n@@ generation ${confirmed} → ${n} @@\n-# generation ${confirmed}\n+# generation ${n}`, result: null, failure: null,
        };
        changes.set(id, c);
        pendingId = id;
        applyLog.push(`generation ${n}: validate ok · render · arm rollback · activate · reload · verify ok`);
        return { status: 202, json: c, headers: { location: `/api/v1/gateway/changes/${id}`, "x-panoptikon-pending": id } };
      }
      if (op === "restart_service" || op === "update_ddns") {
        if (op === "update_ddns") ddnsRuns[1] = { ...ddnsRuns[1], result: "success", exit_status: 0, last_start: new Date().toUTCString(), last_exit: new Date().toUTCString() };
        const c = {
          id, operation: op, status: "confirmed", source: "api", actor: "admin", generation: null, base_generation: confirmed, decision_scope: "none",
          server_time: t, created_at: t, deadline: null, steps: steps(["validate", "run"]),
          result: { command: op === "update_ddns" ? ["systemctl", "start", "panoptikon-gw-ddns-force.service"] : ["systemctl", "restart", String(body!.service)], exit_code: 0, timed_out: false, output: op === "update_ddns" ? `home.example.net A ${WAN_IP} unchanged` : `${body!.service} active` },
          failure: null,
        };
        changes.set(id, c);
        return { status: 202, json: c };
      }
      return errorBody(400, "bad_request", "unknown operation");
    }
    const cm = path.match(/^\/changes\/([^/]+)(\/confirm|\/rollback)?$/);
    if (cm) {
      const c = changes.get(decodeURIComponent(cm[1]));
      if (!c) return errorBody(404, "not_found", "No such change");
      if (cm[2] && c.decision_scope === "local") return errorBody(409, "local_transaction", "Decide this change locally on the gateway.");
      if (cm[2] === "/confirm") {
        if (c.status !== "pending") return errorBody(409, "change_decided", "The change was already decided");
        settle(c.id as string, "confirmed");
      } else if (cm[2] === "/rollback") {
        if (c.status !== "pending") return errorBody(409, "change_decided", "The change was already decided");
        settle(c.id as string, "rolled_back");
        return { status: 202, json: { ...c, server_time: now() } };
      }
      return { status: 200, json: { ...c, server_time: now() } };
    }
    if (path === "/generations") {
      const list = [...gens].reverse().map(({ state, ...g }) => ({ ...g, has_desired_state: !!state }));
      return { status: 200, json: { generations: list.slice(0, Number(query.get("limit") ?? 50)) }, headers: pendingHeader };
    }
    const gm = path.match(/^\/generations\/(\d+)$/);
    if (gm) {
      const g = genOf(Number(gm[1]));
      if (!g) return errorBody(404, "not_found", "No such generation");
      const { state, ...rec } = g;
      return { status: 200, json: { generation: rec, state }, headers: { "x-panoptikon-generation": String(g.generation), ...pendingHeader } };
    }
    if (path === "/firewall/ruleset") return { status: 200, json: rulesetFor(genOf(active())!.state!) };
    if (path === "/nat/forwards") return { status: 200, json: (genOf(active())!.state!.nat as { port_forwards: unknown[] }).port_forwards, headers: { "x-panoptikon-generation": String(active()) } };
    if (path === "/ddns")
      return { status: 200, json: { wan_ipv4: WAN_IP, records: [{ name: "home.example.net", provider: "cloudflare", proxied: false, ttl: 60, resolved: WAN_IP, in_sync: true }], runs: ddnsRuns } };
    if (path === "/arp")
      return {
        status: 200,
        json: {
          entries: [
            { ip: "198.51.100.1", mac: "00:00:00:00:00:00", device: "ppp0", complete: true },
            { ip: "192.0.2.10", mac: "02:00:00:00:00:10", device: "ens19", complete: true },
            { ip: "192.0.2.20", mac: "02:00:00:00:00:20", device: "ens19", complete: true },
            { ip: "192.0.2.77", mac: "00:00:00:00:00:00", device: "ens19", complete: false },
          ],
        },
      };
    if (path === "/conntrack")
      return {
        status: 200,
        json: {
          count: 1843, max: 65536,
          by_protocol: { tcp: 1124, udp: 682, icmp: 37 },
          by_state: { ESTABLISHED: 1013, TIME_WAIT: 405, UNREPLIED: 258, SYN_SENT: 18, other: 149 },
          top_sources: [{ ip: "192.0.2.10", connections: 412 }, { ip: "192.0.2.20", connections: 231 }],
          top_destinations: [{ ip: "192.0.2.53", connections: 38 }, { ip: "198.51.100.80", connections: 112 }],
        },
      };
    if (path === "/logs") {
      const unit = query.get("unit") ?? "";
      const base = Date.now() * 1000 - 3600e6;
      let msgs: [string, number][] = [];
      if (unit === "firewall") msgs = Array.from({ length: 30 }, (_, i) => [`pgw-drop IN=ppp0 OUT= SRC=192.0.2.${10 + i} DST=${WAN_IP} PROTO=TCP SPT=${40000 + i} DPT=${[23, 445, 3389, 22][i % 4]} SYN`, 5]);
      else if (unit === "panoptikon-gw-apply") msgs = [...gens.map((g): [string, number] => [`generation ${g.generation}: ${g.summary} · ${g.status.replace("_", " ")}`, g.status === "rolled_back" ? 4 : 6]), ...applyLog.map((l): [string, number] => [l, 6])];
      else if (unit === "ppp@wan") msgs = [["pppd 2.5.1 started by root, uid 0", 6], ["Using interface ppp0", 6], [`local  IP address ${WAN_IP}`, 6], ["remote IP address 198.51.100.1", 6]];
      else if (unit === "dnsmasq") msgs = [["dnsmasq-dhcp: DHCPREQUEST(ens19) 192.0.2.10 02:00:00:00:00:10", 6], ["dnsmasq-dhcp: DHCPACK(ens19) 192.0.2.10 02:00:00:00:00:10 nas", 6]];
      else if (unit === "unbound") msgs = [["[598:0] info: start of service (unbound 1.17.1).", 6], ["[598:0] info: validation failure <dnssec-failed.org. A IN>", 4]];
      else msgs = [[`${unit}: started`, 6]];
      return { status: 200, json: { unit, lines: msgs.map(([message, priority], i) => ({ time_us: base + i * 60e6, unit, priority, message })) } };
    }
    if (path === "/diag/ping") {
      const host = String(body?.host);
      const count = Number(body?.count ?? 4);
      return {
        status: 200,
        json: {
          command: ["ping", "-n", "-c", String(count), "-W", "2", host], exit_code: 0, timed_out: false,
          output: `PING ${host} 56(84) bytes of data.\n${Array.from({ length: count }, (_, i) => `64 bytes from ${host}: icmp_seq=${i + 1} ttl=58 time=3.${i} ms`).join("\n")}\n\n--- ${host} ping statistics ---\n${count} packets transmitted, ${count} received, 0% packet loss`,
        },
      };
    }
    if (path === "/diag/traceroute") {
      const host = String(body?.host);
      return { status: 200, json: { command: ["traceroute", "-n", "-q", "1", "-w", "2", "-m", String(body?.max_hops ?? 20), host], exit_code: 0, timed_out: false, output: `traceroute to ${host}, 20 hops max\n 1  198.51.100.1  2.1 ms\n 2  198.51.100.9  3.4 ms\n 3  ${host}  4.0 ms` } };
    }
    if (path === "/diag/dns") {
      const name = String(body?.name);
      const nx = name.endsWith(".invalid");
      return {
        status: 200,
        json: { server: body?.server === "local" || !body?.server ? "127.0.0.1" : body.server, name, type: body?.type ?? "A", rcode: nx ? "NXDOMAIN" : "NOERROR", authoritative: false, truncated: false, answers: nx ? [] : [{ name, type: "A", ttl: 300, data: "192.0.2.80" }], elapsed_ms: 4 },
      };
    }
    return errorBody(404, "not_found", `mock: no route ${method} ${path}`);
  };

  await page.route("**/api/v1/modules", (route) => route.fulfill({ json: { ui_lab_enabled: false, capabilities: GATEWAY_CAPABILITIES } }));
  await page.route(
    (url) => url.pathname.startsWith("/api/v1/gateway/"),
    async (route: Route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname.replace(/^\/api\/v1\/gateway/, "").replace(/\/$/, "");
      const headers = req.headers();
      let body: Json | null = null;
      try {
        body = req.postData() ? (JSON.parse(req.postData()!) as Json) : null;
      } catch {
        body = null;
      }
      requests.push({ method: req.method(), path, headers, body });
      if (unreachable) {
        await route.fulfill({ status: 502, json: { code: "gateway_unreachable", error: "gateway_unreachable", message: "no contact" } });
        return;
      }
      if (req.method() === "POST" && opts.canWrite === false) {
        await route.fulfill({ status: 403, json: { code: "forbidden", error: "forbidden", message: "role read-only may only read gateway data" } });
        return;
      }
      const r = handle(req.method(), path, url.searchParams, headers, body);
      await route.fulfill({ status: r.status, json: r.json, headers: { "cache-control": "no-store", ...(r.headers ?? {}) } });
    },
  );
  return {
    requests,
    confirmed: () => confirmed,
    expirePending: () => {
      if (pendingId) (changes.get(pendingId)!.deadline as number) = now() - 1;
    },
    patchPending: (fields) => {
      if (!pendingId) throw new Error("mock: no pending change");
      Object.assign(changes.get(pendingId)!, fields);
    },
    countRemaining: (ms) => {
      if (!pendingId) throw new Error("mock: no pending change");
      const end = performance.now() + ms;
      const left = () => Math.max(0, Math.round(end - performance.now()));
      Object.defineProperty(changes.get(pendingId)!, "remaining_ms", { get: left, enumerable: true, configurable: true });
      return left;
    },
    setUnreachable: (down) => {
      unreachable = down;
    },
  };
}

/** Screenshot the page in the dark theme, then in the light theme (and back). */
export async function screenshotThemes(page: Page, name: string) {
  const toggle = page.getByTestId("theme-toggle");
  const theme = async () => page.evaluate(() => (document.documentElement.classList.contains("light") ? "light" : "dark"));
  if ((await theme()) !== "dark") await toggle.click();
  await page.waitForTimeout(250);
  await page.screenshot({ path: `tests/screenshots/${name}-dark.png`, fullPage: true });
  await toggle.click();
  await page.waitForFunction(() => document.documentElement.classList.contains("light"));
  await page.waitForTimeout(250);
  await page.screenshot({ path: `tests/screenshots/${name}-light.png`, fullPage: true });
  await toggle.click();
  await page.waitForFunction(() => document.documentElement.classList.contains("dark"));
}
