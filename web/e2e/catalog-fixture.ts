import type { Page, Route } from "@playwright/test";

/**
 * Mock Gateway for the device catalog specs. Documentation addresses only
 * (RFC 5737 192.0.2.0/24, RFC 7042 MAC range 00:00:5e:00:53:xx, random
 * locally administered MACs for the devices a spec creates).
 *
 * - `device`: the Controller device the spec created (MAC + IP); the
 *   Gateway has a lease and a DNS name for it, and a port forward to it.
 * - a printer known only to the Gateway, whose reservation name and client
 *   name disagree.
 */
export interface CatalogDeviceRef {
  mac: string;
  ip: string;
}

export const PRINTER = { mac: "00:00:5e:00:53:01", ip: "192.0.2.20", reserved: "printer-office", client: "BRW-LASER" };
export const DOMAIN = "home.test";

/** A random locally administered MAC (no vendor), unique enough for parallel specs. */
export function randomDocMac(): string {
  const b = () => Math.floor(Math.random() * 256).toString(16).padStart(2, "0");
  return `02:00:5e:${b()}:${b()}:${b()}`;
}

export function gatewayData(device: CatalogDeviceRef) {
  return {
    leases: [
      { ip: device.ip, mac: device.mac, hostname: "catalog-e2e", client_id: null, expires: 0, online: true, reserved: false },
      { ip: PRINTER.ip, mac: PRINTER.mac, hostname: PRINTER.client, client_id: null, expires: 0, online: true, reserved: true },
    ],
    reservations: [{ mac: PRINTER.mac, ip: PRINTER.ip, hostname: PRINTER.reserved, description: "imported", default_lease_secs: 7200, max_lease_secs: 86400 }],
    hosts: [{ host: "catalog-nas", domain: DOMAIN, ips: [device.ip], description: null, aliases: [] }],
    forwards: [{ protocol: "tcp", external_port: 8443, target: device.ip, target_port: 443, description: "Catalog web" }],
  };
}

export function ingressHosts(device: CatalogDeviceRef) {
  const base = {
    forward_scheme: "http",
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
    block_exploits: true,
    access_list_id: null,
    redirect_to: null,
    redirect_code: 301,
    enabled: true,
  };
  return [
    { ...base, id: "cat-ing-1", domain: "photos.example.com", forward_host: device.ip, forward_port: 8080 },
    { ...base, id: "cat-ing-2", domain: "media.home.test", forward_host: device.ip, forward_port: 8096 },
  ];
}

export function desiredState(reservations: { mac: string; ip: string; hostname?: string | null }[], hosts: unknown[]) {
  return {
    schema_version: 1,
    source: { kind: "fixture", pfsense_config_version: "0", config_sha256: "0", api_cross_checked: [], warnings: [] },
    system: { hostname: "gw", domain: DOMAIN },
    wan: {},
    lan: { pfsense_nic: "lan", address: "192.0.2.1", prefix: 24 },
    firewall: { lan_to_wan_allowed: true },
    dhcp: { enabled: true, range_start: "192.0.2.100", range_end: "192.0.2.200", reservations },
    dns: { host_overrides: hosts, custom_options: null },
    nat: { outbound_mode: "automatic", outbound_mappings: [], port_forwards: [], reflection: false },
    ddns: [],
  };
}

export interface GatewayMock {
  /** Requests the spec can assert on. */
  submits: { headers: Record<string, string>; body: { operation: string; state: ReturnType<typeof desiredState>; confirm_timeout_seconds: number } }[];
  decisions: { id: string; decision: string; key: string }[];
}

/**
 * Route the Controller's Gateway proxy to an in-test Gateway: reads, the
 * desired state (ETag), dry-run, and the change protocol with a 300 s window.
 */
export async function mockGateway(page: Page, device: CatalogDeviceRef): Promise<GatewayMock> {
  const data = gatewayData(device);
  const mock: GatewayMock = { submits: [], decisions: [] };
  let change: Record<string, unknown> | null = null;
  const now = () => Math.floor(Date.now() / 1000);
  const steps = (confirmed: boolean) => [
    { name: "validate", status: "succeeded", duration_ms: 4 },
    { name: "render", status: "succeeded", duration_ms: 6 },
    { name: "arm_rollback", status: "succeeded", duration_ms: 2 },
    { name: "activate", status: "succeeded", duration_ms: 40 },
    { name: "verify", status: "succeeded", duration_ms: 20 },
    { name: "confirm", status: confirmed ? "succeeded" : "running", duration_ms: confirmed ? 1 : null },
  ];

  // The Controller advertises Gateway writes (as when discovery succeeds).
  await page.route("**/api/v1/modules", (r: Route) =>
    r.fulfill({ json: { ui_lab_enabled: false, capabilities: ["controller", "gateway:changes", "gateway:write"] } }),
  );
  await page.route("**/api/v1/gateway/**", async (route: Route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname.replace(/^\/api\/v1\/gateway/, "");
    const method = req.method();
    if (method === "GET" && path === "/capabilities")
      return route.fulfill({ json: { contract_version: "1.2.0", modules: [{ id: "gateway", operations: ["apply_desired_state"] }] } });
    if (method === "GET" && path === "/dhcp/leases") return route.fulfill({ json: { leases: data.leases } });
    if (method === "GET" && path === "/dhcp/reservations") return route.fulfill({ json: data.reservations });
    if (method === "GET" && path === "/dns/hosts") return route.fulfill({ json: data.hosts });
    if (method === "GET" && path === "/nat/forwards") return route.fulfill({ json: data.forwards });
    if (method === "GET" && path === "/desired-state")
      return route.fulfill({ json: desiredState(data.reservations, data.hosts), headers: { ETag: '"gen-7"', "X-Panoptikon-Generation": "7" } });
    if (method === "POST" && path === "/dry-run") {
      const state = req.postDataJSON() as ReturnType<typeof desiredState>;
      const added = state.dhcp.reservations.length - data.reservations.length;
      return route.fulfill({
        json: {
          plan_digest: "a".repeat(64),
          valid: true,
          errors: [],
          warnings: [],
          protected_fields: [],
          state_diff: added > 0 ? `+ dhcp.reservations: ${JSON.stringify(state.dhcp.reservations.at(-1))}` : "",
          files_changed: ["etc/dnsmasq.d/panoptikon.conf"],
          rendered_diff: added > 0 ? `+dhcp-host=${device.mac},${state.dhcp.reservations.at(-1)?.ip}` : "",
        },
      });
    }
    if (method === "POST" && path === "/changes") {
      const body = req.postDataJSON();
      mock.submits.push({ headers: req.headers(), body });
      const t = now();
      change = {
        id: "gwc-e2e-1",
        operation: "apply_desired_state",
        status: "pending",
        source: "api",
        actor: "admin",
        generation: 8,
        base_generation: 7,
        decision_scope: "remote",
        server_time: t,
        created_at: t,
        deadline: t + 300,
        steps: steps(false),
        state_diff: "+ dhcp.reservations",
        rendered_diff: "",
        failure: null,
      };
      return route.fulfill({ status: 202, json: change, headers: { Location: "/api/v1/gateway/changes/gwc-e2e-1", "X-Panoptikon-Pending": "gwc-e2e-1" } });
    }
    if (method === "GET" && path === "/changes") {
      const live = change && change.status === "pending" ? change : null;
      return route.fulfill({ json: { changes: change ? [{ ...change, server_time: now() }] : [], pending_change_id: live ? live.id : null } });
    }
    const m = path.match(/^\/changes\/([^/]+)(?:\/(confirm|rollback))?$/);
    if (m && change) {
      if (method === "POST" && m[2]) {
        mock.decisions.push({ id: m[1], decision: m[2], key: req.headers()["idempotency-key"] ?? "" });
        if (m[2] === "confirm") {
          change = { ...change, status: "confirmed", deadline: null, steps: steps(true) };
          const st = mock.submits.at(-1)!.body.state;
          data.reservations = st.dhcp.reservations as typeof data.reservations;
        } else {
          change = { ...change, status: "rolled_back", deadline: null };
        }
      }
      return route.fulfill({ status: method === "POST" && m[2] === "rollback" ? 202 : 200, json: { ...change, server_time: now() } });
    }
    return route.fulfill({ status: 404, json: { code: "not_found", message: "not mocked", details: [], source: "gateway", retryable: false, request_id: "e2e" } });
  });
  return mock;
}
