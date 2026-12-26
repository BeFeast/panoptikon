import type { Locator, Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** Pages without measured data show an empty state and draw no curve (#1076). */

/** Every curve of these pages is filled with a gradient; the icons are not. */
const curves = (area: Locator) => area.locator("svg linearGradient");

test.describe("Router pages", () => {
  const nothing = {
    configured: true, reachable: false, version: null, uptime: null, cpu_load: null, total_memory: null,
    free_memory: null, board_name: null, architecture: null, platform: null, hostname: null, domain: null,
    cpu_usage: null, memory_total: null, memory_used: null, cpu_cores: null, cpu_freq: null, mem_usage: null,
    mem_total: null, mem_type: null, temperature: null, wan_download: null, wan_upload: null,
    devices_online: null, devices_total: null,
  };

  async function openRouter(page: Page, vendor: string, answers: Record<string, unknown>) {
    const settings = await (await page.request.get("/api/v1/settings")).json();
    await page.route("**/api/v1/settings", (route) => route.fulfill({
      json: { ...settings, mikrotik_enabled: true, pfsense_enabled: true, xiaomi_mesh_enabled: true },
    }));
    await page.route(`**/api/v1/${vendor}/**`, (route) => {
      const path = new URL(route.request().url()).pathname.split(`/api/v1/${vendor}/`)[1];
      return path in answers
        ? route.fulfill({ json: answers[path] })
        : route.fulfill({ status: 503, json: { code: "service_unavailable", message: "router not reachable" } });
    });
    await page.goto(`/router/${vendor}/`);
    const router = page.getByTestId("router-page");
    await expect(router).toBeVisible({ timeout: 15_000 });
    return router;
  }

  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  for (const vendor of ["mikrotik", "pfsense", "xiaomi"]) {
    test(`${vendor} without an answer shows no values and no curve`, async ({ page }) => {
      const router = await openRouter(page, vendor, { status: nothing });
      await expect(router.getByText("OFFLINE", { exact: true })).toBeVisible();
      const cpu = router.locator(".card").filter({ has: page.getByText("CPU", { exact: true }) });
      await expect(cpu).toHaveText("CPU—%");
      await expect(curves(router)).toHaveCount(0);
      await expect(router).not.toContainText(/Live \w+ state/);
      if (vendor !== "pfsense") {
        await expect(router.getByTestId("router-panel-interfaces")).toContainText("No interface data.");
      }
      await page.screenshot({ path: `tests/screenshots/router-no-data-${vendor}.png`, fullPage: true });
    });
  }

  test("mikrotik shows what the router reports, without a history", async ({ page }) => {
    const iface = { ip_address: null, mtu: "1500", disabled: false, comment: null };
    const router = await openRouter(page, "mikrotik", {
      status: { ...nothing, reachable: true, cpu_load: "7", total_memory: "1000000000", free_memory: "400000000" },
      interfaces: [
        { ...iface, name: "ether1", iface_type: "ether", mac: "02:00:00:00:03:01", running: true, rx_bytes: "2500000000", tx_bytes: "1500000000" },
        { ...iface, name: "pppoe-out1", iface_type: "pppoe-out", mac: null, running: false, rx_bytes: null, tx_bytes: null },
      ],
    });
    const panel = router.getByTestId("router-panel-interfaces");
    await expect(panel).toContainText("2 total · 1 running · 1 down");
    await expect(panel).toContainText("2.5");
    await expect(panel.getByText("pppoe-out", { exact: true })).toBeVisible();
    await expect(panel).not.toContainText("24h");
    await expect(router.getByText("RX · all interfaces")).toBeVisible();
    await expect(router).toContainText("Live RouterOS state");
    await expect(curves(router)).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/router-data-mikrotik.png", fullPage: true });
  });

  test("xiaomi does not call an interface up when the router does not say so", async ({ page }) => {
    const router = await openRouter(page, "xiaomi", {
      status: { ...nothing, reachable: true, wan_download: "2048" },
      "wan-info": { ip: "198.51.100.7", gateway: null, dns: null, wan_type: "dhcp", mask: null, ipv6_status: null },
    });
    const panel = router.getByTestId("router-panel-interfaces");
    await expect(panel).toContainText("198.51.100.7");
    await expect(panel).toContainText("1 total · 0 up · 0 down");
    await expect(panel.getByText("UP", { exact: true })).toHaveCount(0);
    await expect(panel).not.toContainText("RX GB");
    await expect(router).toContainText("2.0 KB/s");
  });
});

test.describe("Topology", () => {
  const now = new Date().toISOString();
  const device = {
    id: "e2e-topology", mac: "02:00:00:00:04:01", name: "rack-nas", hostname: null, vendor: "E2E Works",
    is_online: true, ips: ["192.0.2.51"], custom_name: null, custom_type: null, custom_vendor: null,
    device_type: "nas", device_model: null, device_brand: null, mdns_services: null, icon: "nas",
    first_seen_at: now, last_seen_at: now, os_family: null, os_version: null, location: null, owner: null,
    tags: null, rx_bps: 0, tx_bps: 0,
  };

  async function openTopology(page: Page, devices: object[], traffic: object[]) {
    await loginViaApi(page);
    await page.route("**/api/v1/topology/graph", (route) => route.fulfill({
      json: {
        router: { router_type: "mikrotik", is_online: true, wan_ip: null, hostname: "e2e-router", version: null },
        devices, positions: [],
      },
    }));
    await page.route("**/api/v1/devices/*/traffic?*", (route) => route.fulfill({ json: traffic }));
    await page.goto("/topology/");
    return page.getByTestId("topology-side-panel");
  }

  test("a device without traffic has no curve and no guessed ports", async ({ page }) => {
    const panel = await openTopology(page, [device], []);
    await expect(panel.getByRole("heading", { name: "rack-nas" })).toBeVisible({ timeout: 15_000 });
    await expect(curves(panel)).toHaveCount(0);
    await expect(panel).toContainText("No traffic data in the last hour.");
    await expect(panel).not.toContainText(/Mbps|hops|port/);
    // The colours belong to subnets, not to roles nobody assigned.
    await expect(page.getByTestId("topology-legend")).toHaveText("192.0.2.0/24");
    await expect(page.getByTestId("topology-canvas")).not.toContainText(/ticks|\/16/);
    await page.screenshot({ path: "tests/screenshots/topology-no-traffic.png", fullPage: true });
  });

  test("a device with traffic shows the measured curve", async ({ page }) => {
    const point = (minute: string, rx_bps: number) => ({
      time: `2026-01-15T10:${minute}:00`, rx_bps, tx_bps: 1_000_000, max_rx_bps: null, max_tx_bps: null,
    });
    const panel = await openTopology(page, [device], [point("01", 2_000_000), point("02", 4_000_000), point("03", 3_000_000)]);
    await expect(panel).toContainText("latest 4.0 Mbps", { timeout: 15_000 });
    await expect(curves(panel)).toHaveCount(1);
    await page.screenshot({ path: "tests/screenshots/topology-traffic.png", fullPage: true });
  });

  test("an empty network shows the empty state", async ({ page }) => {
    await openTopology(page, [], []);
    const root = page.getByTestId("topology-root");
    await expect(root.getByTestId("topology-empty")).toBeVisible({ timeout: 15_000 });
    await expect(curves(root)).toHaveCount(0);
    await expect(root).not.toContainText("10.0.0.0");
  });
});

test.describe("Alerts", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("no alerts: the empty state and no curve", async ({ page }) => {
    await page.route("**/api/v1/alerts?*", (route) => route.fulfill({ json: [] }));
    await page.goto("/alerts/");
    await expect(page.getByText("All clear!")).toBeVisible({ timeout: 15_000 });
    await expect(curves(page.getByTestId("alerts-root"))).toHaveCount(0);
  });

  test("an alert without details gets no curve, and acknowledged is not called resolved", async ({ page }) => {
    const alert = {
      id: "0a000001-0000-4000-8000-000000000000", type: "device_offline", device_id: null, agent_id: null,
      message: "E2E device went offline", details: null, is_read: false, severity: "CRITICAL",
      acknowledged_at: null, acknowledged_by: null, created_at: new Date().toISOString(),
    };
    await page.route("**/api/v1/alerts?*", (route) => route.fulfill({
      json: [alert, { ...alert, id: "0a000002-0000-4000-8000-000000000000", acknowledged_at: alert.created_at }],
    }));
    await page.goto("/alerts/");
    const root = page.getByTestId("alerts-root");
    await expect(root.getByText("ALERT-0A000001")).toBeVisible({ timeout: 15_000 });
    await expect(curves(root)).toHaveCount(0);
    await expect(root.getByText("no additional context attached.")).toBeVisible();
    await expect(root).not.toContainText(/resolved|recovered|signal/i);
    await expect(root.getByRole("tab", { name: "Ack" })).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/alerts-no-curve.png", fullPage: true });
  });
});

test.describe("Login and status pill", () => {
  test("the login page shows the uptime the server reports", async ({ page }) => {
    await page.route("**/api/v1/version", (route) => route.fulfill({ json: { version: "9.8.7", uptime_seconds: 90_061 } }));
    await page.goto("/login/");
    await expect(page.getByText("1d 1h up")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("server reachable")).toBeVisible();
    await expect(page.getByText("v9.8.7")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/login-server-uptime.png" });
  });

  test("the login page claims nothing when the server does not answer", async ({ page }) => {
    const failed = page.waitForResponse("**/api/v1/version");
    await page.route("**/api/v1/version", (route) => route.fulfill({ status: 503, json: { message: "unavailable" } }));
    await page.goto("/login/");
    await failed;
    await expect(page.getByRole("heading", { name: "Panoptikon", level: 1 })).toBeVisible();
    await expect(page.locator("main")).not.toContainText(/healthy|reachable|\bup\b|core\.lan|v\d/);
  });

  test("the pill does not say live without a connection", async ({ page }) => {
    await loginViaApi(page);
    await page.routeWebSocket("**/api/v1/ws", (ws) => ws.close());
    await page.goto("/alerts/");
    await expect(page.getByTestId("live-status-pill")).toContainText("offline · ws", { timeout: 15_000 });
  });
});
