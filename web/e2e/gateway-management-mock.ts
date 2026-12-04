import type { Page, Route } from "@playwright/test";
import { installAuthMock } from "./gateway-mock";

/**
 * In-memory Panoptikon Gateway behind the Controller proxy
 * (`/api/v1/gateway/*`), for Playwright. Implements the routes of
 * `gateway/api/openapi.yaml` the Gateway pages use, with enough state to
 * exercise apply → pending → confirm/rollback, DDNS force update and
 * service restarts. Addresses are documentation/lab ranges only.
 */

export const WAN_IP = "203.0.113.7";
export const WAN_PEER = "198.51.100.1";

const rule = (chain: string, family: string, table: string, handle: number, expr: unknown[], comment?: string) => ({
  rule: { family, table, chain, handle, ...(comment ? { comment } : {}), expr },
});
const iif = (name: string) => ({ match: { op: "==", left: { meta: { key: "iifname" } }, right: name } });
const oif = (name: string) => ({ match: { op: "==", left: { meta: { key: "oifname" } }, right: name } });
const dport = (proto: string, port: unknown) => ({
  match: { op: "==", left: { payload: { protocol: proto, field: "dport" } }, right: port },
});
const ctState = { match: { op: "in", left: { ct: { key: "state" } }, right: ["established", "related"] } };
const counter = (packets: number, bytes: number) => ({ counter: { packets, bytes } });

/** `nft -j list ruleset` of the rendered golden ruleset (shortened). */
export const RULESET = {
  nftables: [
    { metainfo: { version: "1.1.1", release_name: "Commodore Bullmoose #2", json_schema_version: 1 } },
    { table: { family: "inet", name: "filter", handle: 1 } },
    { chain: { family: "inet", table: "filter", name: "input", handle: 1, type: "filter", hook: "input", prio: 0, policy: "drop" } },
    { chain: { family: "inet", table: "filter", name: "forward", handle: 2, type: "filter", hook: "forward", prio: 0, policy: "drop" } },
    rule("input", "inet", "filter", 3, [ctState, { accept: null }]),
    rule("input", "inet", "filter", 4, [iif("ens19"), dport("udp", { set: [53, 67, 123] }), { accept: null }], "LAN: DNS, DHCP, NTP"),
    rule("input", "inet", "filter", 5, [iif("ens19"), dport("tcp", { set: [22, 53] }), { accept: null }], "LAN: SSH, DNS"),
    rule("input", "inet", "filter", 6, [iif("ppp0"), { log: { prefix: "pgw-drop " } }, counter(1834, 99120), { drop: null }], "WAN: nothing is served"),
    rule("forward", "inet", "filter", 7, [ctState, { accept: null }]),
    rule(
      "forward",
      "inet",
      "filter",
      8,
      [iif("ppp0"), { match: { op: "==", left: { payload: { protocol: "ip", field: "saddr" } }, right: { set: [{ prefix: { addr: "10.0.0.0", len: 8 } }, { prefix: { addr: "192.168.0.0", len: 16 } }] } } }, { drop: null }],
      "WAN: block private and loopback sources",
    ),
    rule("forward", "inet", "filter", 9, [iif("ens19"), oif("ppp0"), { accept: null }], "LAN to any"),
    rule(
      "forward",
      "inet",
      "filter",
      10,
      [iif("ppp0"), oif("ens19"), { match: { op: "in", left: { ct: { key: "status" } }, right: "dnat" } }, { accept: null }],
      "port forwards only",
    ),
    { table: { family: "ip", name: "nat", handle: 2 } },
    { chain: { family: "ip", table: "nat", name: "prerouting", handle: 1, type: "nat", hook: "prerouting", prio: -100, policy: "accept" } },
    { chain: { family: "ip", table: "nat", name: "postrouting", handle: 2, type: "nat", hook: "postrouting", prio: 100, policy: "accept" } },
    rule("prerouting", "ip", "nat", 3, [iif("ppp0"), dport("tcp", 443), counter(52011, 3120660), { dnat: { addr: "10.99.0.30", port: 443 } }], "HTTPS to ingress"),
    rule("prerouting", "ip", "nat", 4, [iif("ppp0"), dport("tcp", 2222), { dnat: { addr: "10.99.0.10", port: 22 } }], "SSH to NAS"),
    rule(
      "prerouting",
      "ip",
      "nat",
      5,
      [iif("ppp0"), { match: { op: "==", left: { meta: { key: "l4proto" } }, right: { set: ["tcp", "udp"] } } }, dport("th", 3478), { dnat: { addr: "10.99.0.40", port: 3478 } }],
      "STUN/TURN",
    ),
    rule("prerouting", "ip", "nat", 6, [iif("ppp0"), dport("udp", 51820), { dnat: { addr: "10.99.0.10", port: 51820 } }], "WireGuard to NAS"),
    rule("postrouting", "ip", "nat", 7, [oif("ppp0"), { masquerade: { flags: "random" } }], "LAN outbound NAT"),
  ],
};

export const PORT_FORWARDS = [
  { protocol: "tcp", external_port: 443, target: "10.99.0.30", target_port: 443, description: "HTTPS to ingress" },
  { protocol: "tcp", external_port: 2222, target: "10.99.0.10", target_port: 22, description: "SSH to NAS" },
  { protocol: "tcp/udp", external_port: 3478, target: "10.99.0.40", target_port: 3478, description: "STUN/TURN" },
  { protocol: "udp", external_port: 51820, target: "10.99.0.10", target_port: 51820, description: "WireGuard to NAS" },
];

function desiredState(forwards: typeof PORT_FORWARDS, hostname = "gw-lab") {
  return {
    schema_version: 1,
    // The gateway always returns the alert command redacted.
    host: { interfaces: { wan_nic: "ens18", lan_nic: "ens19" }, wan_monitor: { alert_command: "<redacted>", secondary_ip: "192.0.2.53", consecutive: 3 } },
    source: { kind: "pfsense", pfsense_config_version: "23.3", config_sha256: "0".repeat(64), api_cross_checked: [], warnings: [] },
    system: { hostname, domain: "home.example.test" },
    wan: { pfsense_nic: "igc0", ppp_ifname: "ppp0", mtu: 1492, mss_clamp: true, block_private: true, block_bogons: true, monitor: { ip: null, disabled: false }, pppoe: { username_ref: "secret:wan-user", password_ref: "secret:wan-pass", service_name: null } },
    lan: { pfsense_nic: "igc1", address: "10.99.0.1", prefix: 24 },
    firewall: { lan_to_wan_allowed: true, log_drops: true },
    dhcp: null,
    dns: { dnssec: true, host_overrides: [], custom_options: null },
    nat: { outbound_mode: "automatic", outbound_mappings: [], port_forwards: forwards, reflection: false },
    ddns: [],
  };
}

export type WanScenario = "healthy" | "degraded" | "down";

export interface GatewayMockOptions {
  wan?: WanScenario;
  /** Start with a transaction started by the CLI on the gateway (decided there only). */
  cliPending?: boolean;
  /** Make generation restores fail after the apply (`502 store_write_failed`, already rolled back). */
  restoreFails?: boolean;
}

interface Gen {
  generation: number;
  created: number;
  by: string;
  actor: string | null;
  source: "api" | "cli" | "restore";
  restored_from: number | null;
  transaction_id: string | null;
  deadline: number | null;
  status: "pending" | "confirmed" | "no_change" | "rolled_back" | "failed";
  current: boolean;
  etag: string;
  summary: string;
  state: Record<string, unknown>;
}

export interface GatewayMock {
  calls: { method: string; path: string; body: unknown; headers: Record<string, string> }[];
  restarts: string[];
  ddnsUpdates: number;
  confirms: number;
  rollbacks: number;
  decisions: { op: "confirm" | "rollback"; body: unknown; result: string }[];
}

export async function installGatewayMock(page: Page, opts: GatewayMockOptions = {}): Promise<GatewayMock> {
  const t0 = Math.floor(Date.now() / 1000);
  let tick = 0;
  let rx = 9_000_000_000;
  let tx = 1_200_000_000;
  const scenario = opts.wan ?? "healthy";

  const gens: Gen[] = [
    { generation: 3, created: t0 - 3600, by: "panoptikon-controller", actor: "operator", source: "api", restored_from: null, transaction_id: "tx-3", deadline: null, status: "confirmed", current: true, etag: '"etag-3"', summary: "nat.port_forwards: + udp/51820 -> 10.99.0.10:51820", state: desiredState(PORT_FORWARDS) },
    { generation: 2, created: t0 - 86400, by: "panoptikon-controller", actor: "operator", source: "api", restored_from: null, transaction_id: "tx-2", deadline: null, status: "confirmed", current: false, etag: '"etag-2"', summary: "nat.port_forwards: + tcp/2222 -> 10.99.0.10:22", state: desiredState(PORT_FORWARDS.slice(0, 3)) },
    { generation: 1, created: t0 - 172800, by: "cli:root", actor: null, source: "cli", restored_from: null, transaction_id: "tx-1", deadline: null, status: "confirmed", current: false, etag: '"etag-1"', summary: "initial import from pfSense", state: desiredState(PORT_FORWARDS.slice(0, 1)) },
  ];
  let pending: { id: string; generation: number; created: number; deadline: number; by: string; actor: string | null; source: "api" | "cli" | "restore" } | null = null;

  const ddns = {
    wan_ipv4: WAN_IP,
    records: [{ name: "home.example.test", provider: "cloudflare", proxied: false, ttl: 120, resolved: "203.0.113.99", in_sync: false }],
    runs: [
      { unit: "panoptikon-gw-ddns.service", active_state: "inactive", result: "exit-code", exit_status: 1, last_start: "Fri 2026-12-04 09:00:01 UTC", last_exit: "Fri 2026-12-04 09:00:03 UTC" },
      { unit: "panoptikon-gw-ddns-force.service", active_state: "inactive", result: null, exit_status: null, last_start: null, last_exit: null },
    ],
  };

  const services: Record<string, string> = {
    "ppp@wan": scenario === "down" ? "activating" : "active",
    unbound: "active",
    dnsmasq: "active",
    chrony: "active",
    "systemd-resolved": "active",
    nftables: "active",
    "panoptikon-gw-api": "active",
    "panoptikon-gw-wan-monitor.timer": "active",
    "panoptikon-gw-ddns.timer": "failed",
  };

  const mock: GatewayMock = { calls: [], restarts: [], ddnsUpdates: 0, confirms: 0, rollbacks: 0, decisions: [] };
  if (opts.cliPending) {
    const n = 4;
    pending = { id: "tx-cli-4", generation: n, created: t0 - 30, deadline: t0 + 270, by: "cli:root", actor: null, source: "cli" };
    gens.push({ generation: n, created: t0 - 30, by: "cli:root", actor: null, source: "cli", restored_from: null, transaction_id: pending.id, deadline: pending.deadline, status: "pending", current: false, etag: '"etag-4"', summary: "host.wan_monitor.alert_command: <redacted>\nwan.mtu: 1492 -> 1480", state: desiredState(PORT_FORWARDS) });
  }
  const current = () => gens.find((g) => g.current)!;

  const monitor = () => {
    const now = t0 + tick * 5;
    if (scenario === "healthy") {
      return { state: "up", since: t0 - 7200, checked_at: now, interface: "ppp0", monitor_ip: WAN_PEER, secondary_ip: "192.0.2.53", loss_percent: 0, rtt_avg_ms: 8 + (tick % 3), failed_targets: "", previous_state: "unknown", pending_state: "", pending_count: 0, consecutive: 3 };
    }
    return {
      state: scenario === "degraded" ? "degraded" : "down",
      since: t0 - 300,
      checked_at: now,
      interface: "ppp0",
      monitor_ip: WAN_PEER,
      secondary_ip: "192.0.2.53",
      loss_percent: scenario === "degraded" ? 15 : 100,
      rtt_avg_ms: scenario === "degraded" ? 240 + tick : 0,
      failed_targets: "secondary=192.0.2.53",
      previous_state: "up",
      pending_state: "",
      pending_count: 0,
      consecutive: 3,
    };
  };

  const status = () => {
    tick += 1;
    rx += 2_500_000 * 5;
    tx += 250_000 * 5;
    return {
      hostname: "gw-lab",
      version: "0.1.0",
      time: t0 + tick * 5,
      uptime_secs: 3 * 86400 + 4 * 3600 + tick * 5,
      wan: {
        ifname: "ppp0",
        unit_state: services["ppp@wan"],
        link_up: scenario !== "down",
        ipv4: scenario === "down" ? null : WAN_IP,
        peer: scenario === "down" ? null : WAN_PEER,
        mtu: 1492,
        connected_since: t0 - 2 * 86400 - 3600,
        rx_bytes: rx,
        tx_bytes: tx,
        monitor: monitor(),
      },
      services: Object.entries(services).map(([name, active_state]) => ({ name, active_state })),
      system: {
        load: [0.12, 0.08, 0.05],
        cpu_count: 4,
        cpu_percent: 6.5,
        mem_total_bytes: 4 * 1024 ** 3,
        mem_available_bytes: 3 * 1024 ** 3,
        disk_total_bytes: 32 * 1024 ** 3,
        disk_available_bytes: 24 * 1024 ** 3,
      },
      generation: { current: current().generation, etag: current().etag },
      pending,
    };
  };

  const json = (route: Route, status: number, body: unknown, headers: Record<string, string> = {}) =>
    route.fulfill({
      status, contentType: "application/json",
      headers: { Date: new Date().toUTCString(), ...headers },
      body: JSON.stringify(body),
    });
  const err = (route: Route, status: number, error: string, message: string) => json(route, status, { error, message });

  const cmd = (command: string[], output: string, exit_code = 0) => ({ command, exit_code, timed_out: false, output });

  if (process.env.PANOPTIKON_E2E_MOCK_AUTH === "1") await installAuthMock(page.context());
  await page.route("**/api/v1/gateway/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname.replace(/^.*\/api\/v1\/gateway/, "").replace(/\/$/, "");
    const method = req.method();
    let body: unknown = null;
    try {
      body = req.postDataJSON();
    } catch {
      body = null;
    }
    mock.calls.push({ method, path: `${path}${url.search}`, body, headers: req.headers() });

    if (method === "GET" && path === "/access") {
      return json(route, 200, { can_write: true, role: "operator", actor: "operator" });
    }
    if (method === "GET" && path === "/status") {
      const headers: Record<string, string> = pending ? { "X-Panoptikon-Pending": pending.id } : {};
      return json(route, 200, status(), headers);
    }

    if (method === "GET" && path === "/transactions") {
      return json(route, 200, {
        current_generation: current().generation,
        etag: current().etag,
        pending,
        generations: [...gens]
          .sort((a, b) => b.generation - a.generation)
          .map((g) => Object.fromEntries(Object.entries(g).filter(([k]) => k !== "state"))),
      });
    }

    const genMatch = path.match(/^\/generations\/(\d+)(\/restore)?$/);
    if (genMatch) {
      const g = gens.find((x) => x.generation === Number(genMatch[1]));
      if (!g) return err(route, 404, "not_found", "no such generation");
      if (method === "GET" && !genMatch[2]) {
        const rec = Object.fromEntries(Object.entries(g).filter(([k]) => k !== "state"));
        return json(route, 200, { generation: rec, state: g.state });
      }
      if (method === "POST" && genMatch[2]) {
        if (pending) return err(route, 409, "transaction_pending", "a transaction is pending");
        const ifMatch = req.headers()["if-match"];
        if (!ifMatch) return err(route, 428, "if_match_required", "If-Match is required");
        if (ifMatch !== current().etag) return err(route, 412, "etag_mismatch", "state changed");
        if (opts.restoreFails) {
          return err(route, 502, "store_write_failed", "generation store write failed; the apply was rolled back");
        }
        const n = Math.max(...gens.map((x) => x.generation)) + 1;
        const timeout = Number(url.searchParams.get("confirm_timeout") ?? 300);
        const now = Math.floor(Date.now() / 1000);
        pending = { id: `tx-${n}`, generation: n, created: now, deadline: now + timeout, by: "panoptikon-controller", actor: "operator", source: "restore" };
        gens.push({ generation: n, created: now, by: "panoptikon-controller", actor: "operator", source: "restore", restored_from: g.generation, transaction_id: pending.id, deadline: pending.deadline, status: "pending", current: false, etag: `"etag-${n}"`, summary: `restore of generation ${g.generation}`, state: g.state });
        return json(route, 202, { status: "pending", generation: n, etag: `"etag-${n}"`, transaction: pending, state_diff: `restore of generation ${g.generation}`, files_changed: ["/etc/nftables.conf"], warnings: [] });
      }
    }

    const decision = method === "POST" && (path === "/confirm" || path === "/rollback") ? path.slice(1) : null;
    if (decision) {
      const op = decision as "confirm" | "rollback";
      const record = (result: string) => mock.decisions.push({ op, body, result });
      const id = (body as { transaction_id?: unknown } | null)?.transaction_id;
      if (typeof id !== "string") {
        record("bad_request");
        return err(route, 400, "bad_request", "body must be {\"transaction_id\": ...}");
      }
      if (!pending) {
        record("no_pending_transaction");
        return err(route, 409, "no_pending_transaction", "nothing to decide");
      }
      if (pending.source === "cli") {
        record("local_transaction");
        return err(route, 409, "local_transaction", "started with the CLI; decide it on the gateway");
      }
      if (id !== pending.id) {
        record("transaction_mismatch");
        return err(route, 409, "transaction_mismatch", `pending is ${pending.id}, not ${id}`);
      }
      record("ok");
      const p = pending;
      pending = null;
      const g = gens.find((x) => x.generation === p.generation)!;
      g.deadline = null;
      if (op === "confirm") {
        mock.confirms += 1;
        for (const x of gens) x.current = false;
        g.current = true;
        g.status = "confirmed";
        return json(route, 200, { transaction_id: p.id, generation: p.generation, status: "confirmed" });
      }
      mock.rollbacks += 1;
      g.status = "rolled_back";
      return json(route, 200, { transaction_id: p.id, generation: p.generation, status: "rolled_back" });
    }

    if (method === "GET" && path === "/desired-state") {
      return json(route, 200, current().state, { ETag: current().etag, "X-Panoptikon-Generation": String(current().generation) });
    }

    if (method === "GET" && path === "/ddns") return json(route, 200, ddns);
    if (method === "POST" && path === "/ddns/update") {
      mock.ddnsUpdates += 1;
      ddns.records = ddns.records.map((r) => ({ ...r, resolved: WAN_IP, in_sync: true }));
      ddns.runs[1] = { ...ddns.runs[1], result: "success", exit_status: 0, last_start: "Fri 2026-12-04 10:00:00 UTC", last_exit: "Fri 2026-12-04 10:00:02 UTC" };
      return json(route, 200, cmd(["systemctl", "start", "panoptikon-gw-ddns-force.service"], `home.example.test: A ${WAN_IP} updated (was 203.0.113.99)\n`));
    }

    if (method === "GET" && path === "/firewall/ruleset") return json(route, 200, { ruleset: RULESET });
    if (method === "GET" && path === "/nat/forwards") return json(route, 200, PORT_FORWARDS);

    if (method === "GET" && path === "/logs") {
      const unit = url.searchParams.get("unit") ?? "";
      const base = Date.now() * 1000;
      const lines =
        unit === "firewall"
          ? [
              { time_us: base - 60_000_000, unit: null, priority: 4, message: "pgw-drop IN=ppp0 OUT= SRC=192.0.2.200 DST=203.0.113.7 PROTO=TCP SPT=51515 DPT=23" },
              { time_us: base - 30_000_000, unit: null, priority: 4, message: "pgw-drop IN=ppp0 OUT= SRC=198.51.100.77 DST=203.0.113.7 PROTO=UDP SPT=5353 DPT=1900" },
            ]
          : [
              { time_us: base - 120_000_000, unit, priority: 6, message: "Plugin rp-pppoe.so loaded." },
              { time_us: base - 90_000_000, unit, priority: 6, message: `local  IP address ${WAN_IP}` },
              { time_us: base - 60_000_000, unit, priority: 6, message: `remote IP address ${WAN_PEER}` },
              { time_us: base - 10_000_000, unit, priority: 3, message: "LCP: timeout sending Config-Requests" },
            ];
      return json(route, 200, { unit, lines });
    }

    if (method === "GET" && path === "/arp") {
      return json(route, 200, {
        entries: [
          { ip: "10.99.0.10", mac: "02:00:00:00:00:10", device: "ens19", complete: true },
          { ip: "10.99.0.30", mac: "02:00:00:00:00:30", device: "ens19", complete: true },
          { ip: "10.99.0.77", mac: "00:00:00:00:00:00", device: "ens19", complete: false },
        ],
      });
    }
    if (method === "GET" && path === "/conntrack") {
      return json(route, 200, {
        count: 1234,
        max: 262144,
        by_protocol: { tcp: 900, udp: 320, icmp: 14 },
        by_state: { ESTABLISHED: 850, TIME_WAIT: 40 },
        top_sources: [{ ip: "10.99.0.10", connections: 410 }],
        top_destinations: [{ ip: "192.0.2.53", connections: 120 }],
      });
    }

    if (method === "POST" && path === "/diag/ping") {
      const host = (body as { host?: string })?.host ?? "";
      const count = (body as { count?: number })?.count ?? 4;
      const out = [`PING ${host} (${host}) 56(84) bytes of data.`];
      for (let i = 1; i <= count; i++) out.push(`64 bytes from ${host}: icmp_seq=${i} ttl=57 time=9.${i} ms`);
      out.push("", `--- ${host} ping statistics ---`, `${count} packets transmitted, ${count} received, 0% packet loss`);
      return json(route, 200, cmd(["ping", "-n", "-c", String(count), "-W", "2", host], out.join("\n")));
    }
    if (method === "POST" && path === "/diag/traceroute") {
      const host = (body as { host?: string })?.host ?? "";
      return json(route, 200, cmd(["traceroute", "-n", "-q", "1", "-w", "2", "-m", "20", host], ` 1  ${WAN_PEER}  3.1 ms\n 2  ${host}  9.8 ms\n`));
    }
    if (method === "POST" && path === "/diag/dns") {
      const b = body as { name: string; type?: string; server?: string };
      return json(route, 200, { server: b.server === "local" ? "127.0.0.1" : b.server, name: b.name, type: b.type ?? "A", rcode: "NOERROR", authoritative: false, truncated: false, answers: [{ name: b.name, type: b.type ?? "A", ttl: 300, data: "192.0.2.80" }], elapsed_ms: 12 });
    }

    const restart = path.match(/^\/services\/([^/]+)\/restart$/);
    if (method === "POST" && restart) {
      const name = decodeURIComponent(restart[1]);
      if (!["unbound", "dnsmasq", "chrony", "ppp@wan", "systemd-resolved"].includes(name)) {
        return err(route, 400, "bad_request", "service not restartable");
      }
      mock.restarts.push(name);
      services[name] = "active";
      return json(route, 200, cmd(["systemctl", "restart", name], ""));
    }

    return err(route, 404, "not_found", `mock: no route for ${method} ${path}`);
  });

  return mock;
}
