import type { Page, Route } from "@playwright/test";
import { certificatesFixture } from "./certificates-fixture";

/**
 * Overview (Dashboard) fixtures. Addresses are documentation ranges
 * (192.0.2.0/24, 198.51.100.0/24) and names are example.com.
 *
 * `mockDashboard(page, "full")`: every module has a backend (Gateway
 * connected, Caddy managed, mesh configured, agents) and one change is
 * pending. `"absent"`: no Gateway API, mesh not configured, no hosts,
 * agents, alerts or changes.
 */

const now = () => Math.floor(Date.now() / 1000);
const iso = (minutesAgo: number) => new Date(Date.now() - minutesAgo * 60_000).toISOString();

export function gatewayStatus(over: { rx: number; tx: number; linkUp?: boolean }) {
  const t = now();
  return {
    hostname: "gw-test",
    version: "0.6.134",
    server_time: t,
    uptime_secs: 9 * 3600 + 42 * 60,
    wan: {
      ifname: "ppp0",
      unit_state: over.linkUp === false ? "activating" : "active",
      link_up: over.linkUp !== false,
      ipv4: "198.51.100.24",
      peer: "198.51.100.1",
      mtu: 1492,
      connected_since: t - 9 * 3600,
      rx_bytes: over.rx,
      tx_bytes: over.tx,
      monitor: { state: "up", since: t - 9 * 3600, checked_at: t - 5, loss_percent: 0, rtt_avg_ms: 3, monitor_ip: "198.51.100.1" },
    },
    services: [
      { name: "unbound", active_state: "active" },
      { name: "dnsmasq", active_state: "active" },
    ],
    system: {},
    desired: { generation: 14, etag: "\"g14\"" },
    applied: { generation: 14, ready: true },
    observed: { generation: 14, checked_at: t - 30, matches_applied: true, checks: ["files", "units", "nft"], drift: [] },
    pending_change_id: null,
    stale_since: null,
  };
}

const DNS_SETTINGS = {
  dnssec: true,
  hide_identity: true,
  hide_version: true,
  harden_dnssec_stripped: true,
  forwarding: true,
  forward_tls_upstream: true,
  register_dhcp: true,
  register_dhcp_static: true,
  register_system_host: true,
  rebind_protection: true,
  system_domain_local_zone_type: "transparent",
  upstream_servers: ["192.0.2.53", "198.51.100.53"],
};

const DNS_HOSTS = [
  { host: "nas", domain: "home.example", ip: "192.0.2.10" },
  { host: "printer", domain: "home.example", ip: "192.0.2.11" },
  { host: "tv", domain: "home.example", ip: "192.0.2.12" },
];

const DHCP_SCOPE = {
  range_start: "192.0.2.100",
  range_end: "192.0.2.149",
  default_lease_secs: 7200,
  max_lease_secs: null,
  gateway: "192.0.2.1",
  dns_servers: ["192.0.2.1"],
  domain: "home.example",
};

const LEASES = {
  leases: [
    ...Array.from({ length: 10 }, (_, i) => ({
      ip: `192.0.2.${100 + i}`,
      mac: `02:00:00:00:01:${String(i).padStart(2, "0")}`,
      hostname: `client-${i}`,
      expires: now() + 3600,
      online: i < 7,
      reserved: false,
    })),
    { ip: "192.0.2.20", mac: "02:00:00:00:02:01", hostname: "nas", expires: 0, online: true, reserved: true },
  ],
};

const RESERVATIONS = [
  { mac: "02:00:00:00:02:01", ip: "192.0.2.20", hostname: "nas" },
  { mac: "02:00:00:00:02:02", ip: "192.0.2.21", hostname: "printer" },
];

function host(id: string, domain: string, over: Record<string, unknown> = {}) {
  return {
    id,
    domain,
    forward_host: "192.0.2.10",
    forward_port: 8080,
    forward_scheme: "http",
    enabled: true,
    tls_enabled: true,
    kind: "proxy",
    aliases: [],
    path_routes: [],
    force_https: true,
    hsts: false,
    hsts_subdomains: false,
    upstream_tls_insecure: false,
    upstream_sni: null,
    upstream_host_header: null,
    fallback_upstream: null,
    fallback_host_header: null,
    request_headers: {},
    request_headers_delete: [],
    extra_headers: {},
    response_headers_delete: [],
    max_body_bytes: null,
    flush_immediately: false,
    block_exploits: false,
    access_list_id: null,
    redirect_to: null,
    redirect_code: 301,
    redirect_preserve_path: true,
    custom_routes: [],
    tags: [],
    notes: null,
    source: "manual",
    npm_id: null,
    npm_kind: null,
    npm_advanced_config: null,
    needs_review: false,
    review_reasons: [],
    created_at: iso(600),
    updated_at: iso(60),
    ...over,
  };
}

const HOSTS = [
  host("h1", "app.example.com"),
  host("h2", "grafana.example.com"),
  host("h3", "nas.lan"),
  host("h4", "broken.example.org"),
  host("h5", "legacy.example.net", { enabled: false }),
];

function health(reachable: boolean) {
  return { reachable, latency_ms: reachable ? 2 : null, error: reachable ? null : "connection refused", checked_at: iso(3) };
}

function check(id: string, domain: string, ready: boolean) {
  return {
    host_id: id,
    domain,
    checked_at: iso(3),
    upstream: health(true),
    upstream_http: null,
    via_caddy: null,
    via_caddy_cert: null,
    lane: null,
    served_by: "caddy",
    caddy_ready: ready,
  };
}

const OVERVIEW = {
  caddy_ip: "192.0.2.5",
  npm_ip: null,
  lane_zone: "lane.example.com",
  hosts: [
    { id: "h1", health: health(true), served_by: "caddy", lane_name: null, last_check: check("h1", "app.example.com", true), cert: null },
    { id: "h2", health: health(true), served_by: "caddy", lane_name: null, last_check: check("h2", "grafana.example.com", false), cert: null },
    { id: "h3", health: health(true), served_by: "caddy", lane_name: null, last_check: null, cert: null },
    { id: "h4", health: health(false), served_by: null, lane_name: null, last_check: null, cert: null },
  ],
};

const INGRESS_STATE = {
  status: "in_sync",
  desired: { hosts: 5, enabled_hosts: 4, routes: 6, needs_review: 0, source: "Panoptikon database" },
  applied: { managed: true, last_sync_ok: true, last_sync_at: iso(20), last_sync_error: null, route_count: 6 },
  observed: { reachable: true, unchanged: true, added_hosts: [], removed_hosts: [], changed_hosts: [], error: null },
  pending: null,
};

const RADIO = { band5_on: true, band5_bandwidth: "160", band5_channel: "40", band5_txpwr: "max", band24_on: true };

function meshNode(ip: string, name: string, over: Record<string, unknown> = {}) {
  return {
    ip,
    mac: null,
    name,
    is_primary: false,
    class: "ok",
    prev_class: "ok",
    api_ok: true,
    tcp80: null,
    status_ms: 120,
    uptime_s: 3 * 86400,
    backhaul: "wired",
    radio: RADIO,
    target: RADIO,
    mlo: null,
    drift: [],
    ignored: false,
    last_login_s: 0.3,
    last_login_at: iso(10),
    error: null,
    login_budget: { used: 12, limit: 60, remaining: 48, refused: 0 },
    ...over,
  };
}

export const MESH_STATE = {
  configured: true,
  config: {
    monitor_enabled: true,
    poll_interval_minutes: 15,
    login_budget_per_day: 60,
    desired: { expected_satellites: 3, require_wired_backhaul: true, mlo_off_on_primary: true, radio: RADIO, exceptions: {} },
  },
  polled_at: iso(4),
  topology_ok: true,
  topology_error: null,
  expected_satellites: 3,
  satellites_seen: 3,
  mesh_drift: [],
  nodes: [
    meshNode("192.0.2.51", "Floor 3", { is_primary: true, backhaul: null }),
    meshNode("192.0.2.52", "Basement"),
    meshNode("192.0.2.53", "Floor 2", {
      radio: { ...RADIO, band5_bandwidth: "80" },
      drift: [{ field: "band5_bandwidth", want: "160", got: "80" }],
    }),
    meshNode("192.0.2.54", "Floor 1"),
  ],
  untrusted_nodes: [],
};

const MESH_UNCONFIGURED = { ...MESH_STATE, configured: false, polled_at: null, nodes: [], satellites_seen: null, topology_ok: null };

const STATS = {
  router_status: "unknown",
  router_type: null,
  devices_online: 69,
  devices_total: 236,
  alerts_unread: 12,
  wan_rx_bps: 0,
  wan_tx_bps: 0,
  critical_online: 0,
  critical_total: 0,
};

function agent(id: string, name: string, online: boolean) {
  return { id, name, hostname: name, os_name: "Linux", os_version: null, platform: "linux", version: "0.1.0", is_online: online, last_report_at: iso(online ? 1 : 60 * 24 * 90), created_at: iso(60 * 24 * 200) };
}

const ALERTS = [
  { id: "a1", type: "device_offline", device_id: "d1", agent_id: null, message: "Device offline: hermod (192.0.2.44)", details: null, is_read: false, severity: "WARNING", acknowledged_at: null, acknowledged_by: null, created_at: iso(12) },
  { id: "a2", type: "new_device", device_id: "d2", agent_id: null, message: "New device: android-7f3a joined via DHCP", details: null, is_read: false, severity: "INFO", acknowledged_at: null, acknowledged_by: null, created_at: iso(38) },
];

function change(id: string, over: Record<string, unknown>) {
  return {
    id,
    module: "ingress",
    target: "Caddy",
    op: "toggle",
    title: "Disable app.example.com",
    summary: "1 host",
    status: "confirmed",
    resolved_by: "operator",
    result: "Confirmed",
    host_ids: ["h1"],
    steps: [],
    fields: [{ host: "app.example.com", field: "enabled", before: true, after: false }],
    diff: "--- a\n+++ b\n-  \"enabled\": true\n+  \"enabled\": false\n",
    confirm_timeout_secs: 120,
    created_at: iso(30),
    deadline: null,
    resolved_at: iso(29),
    remaining_ms: null,
    server_time: new Date().toISOString(),
    ...over,
  };
}

export const PENDING_CHANGE_TITLE = "Disable grafana.example.com";

export function pendingChange() {
  return change("chg-pending", {
    title: PENDING_CHANGE_TITLE,
    host_ids: ["h2"],
    status: "pending",
    resolved_by: null,
    result: "",
    created_at: new Date().toISOString(),
    deadline: new Date(Date.now() + 110_000).toISOString(),
    resolved_at: null,
    remaining_ms: 110_000,
  });
}

const CHANGES = [
  change("chg-3", { title: "Sync to Caddy: 4 enabled hosts", created_at: iso(30) }),
  change("chg-2", { title: "Disable legacy.example.net", created_at: iso(90), status: "rolled_back", resolved_by: "timer" }),
  change("chg-1", { title: "Import from NPM: 5 hosts", created_at: iso(240) }),
];

const json = (body: unknown, status = 200) => (r: Route) => r.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });

const NOT_CONFIGURED = {
  code: "gateway_not_configured",
  error: "gateway_not_configured",
  message: "The gateway API is not configured (Settings: gateway API URL and certificate paths).",
  details: [],
  source: "controller",
  retryable: false,
  request_id: "00000000-0000-0000-0000-000000000000",
};

export type DashboardScenario = "full" | "absent";

export interface DashboardMocks {
  /** Calls of POST /changes/{id}/confirm. */
  confirms: string[];
}

export async function mockDashboard(page: Page, scenario: DashboardScenario, opts: { pending?: boolean } = {}): Promise<DashboardMocks> {
  const full = scenario === "full";
  const mocks: DashboardMocks = { confirms: [] };
  let pending = full && opts.pending !== false ? pendingChange() : null;
  let rx = 40_000_000_000;
  let tx = 5_000_000_000;

  await page.route("**/api/v1/modules", json({
    ui_lab_enabled: false,
    capabilities: full ? ["controller", "gateway", "gateway:dns", "gateway:dhcp", "gateway:port-forwards"] : ["controller"],
  }));

  await page.route("**/api/v1/gateway/**", (r) => {
    const path = new URL(r.request().url()).pathname.replace(/^\/api\/v1\/gateway\//, "");
    if (!full) return json(NOT_CONFIGURED, 503)(r);
    switch (path) {
      case "status":
        // ~200 Mbit/s down, ~20 Mbit/s up between 10 s polls.
        rx += 250_000_000;
        tx += 25_000_000;
        return json(gatewayStatus({ rx, tx }))(r);
      case "dns/settings":
        return json(DNS_SETTINGS)(r);
      case "dns/hosts":
        return json(DNS_HOSTS)(r);
      case "dhcp/scope":
        return json(DHCP_SCOPE)(r);
      case "dhcp/leases":
        return json(LEASES)(r);
      case "dhcp/reservations":
        return json(RESERVATIONS)(r);
      default:
        return json({ code: "not_found", message: "Unknown gateway route" }, 404)(r);
    }
  });

  await page.route("**/api/v1/ingress/state", json(full ? INGRESS_STATE : { ...INGRESS_STATE, desired: { ...INGRESS_STATE.desired, hosts: 0, enabled_hosts: 0, routes: 0 }, applied: { ...INGRESS_STATE.applied, route_count: 0 } }));
  await page.route("**/api/v1/caddy/proxy-hosts", json(full ? HOSTS : []));
  await page.route("**/api/v1/caddy/overview", json(full ? OVERVIEW : { ...OVERVIEW, hosts: [] }));
  await page.route("**/api/v1/caddy/certificates", json(full ? certificatesFixture() : certificatesFixture({ certificates: [], last_probe_at: null })));
  await page.route("**/api/v1/mesh/manage/state", json(full ? MESH_STATE : MESH_UNCONFIGURED));
  await page.route("**/api/v1/dashboard/stats*", json(full ? STATS : { ...STATS, devices_online: 0, devices_total: 0, alerts_unread: 0 }));
  await page.route("**/api/v1/agents", json(full ? [agent("ag1", "hermod", true), agent("ag2", "loki", false)] : []));
  await page.route("**/api/v1/alerts?limit=*", json(full ? ALERTS : []));

  await page.route("**/api/v1/changes/pending", (r) =>
    json({ change: pending ? { ...pending, server_time: new Date().toISOString() } : null, server_time: new Date().toISOString() })(r),
  );
  await page.route("**/api/v1/changes?*", json(full ? CHANGES : []));
  await page.route("**/api/v1/changes/*/confirm", (r) => {
    const id = new URL(r.request().url()).pathname.split("/").at(-2) ?? "";
    mocks.confirms.push(id);
    const done = { ...pendingChange(), status: "confirmed", resolved_by: "operator", result: "Confirmed by the operator", resolved_at: new Date().toISOString(), deadline: null, remaining_ms: null };
    pending = null;
    return json(done)(r);
  });
  await page.route("**/api/v1/changes/chg-pending", json(pendingChange()));
  return mocks;
}
