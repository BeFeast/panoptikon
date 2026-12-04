import { test, expect, login } from "../../e2e/fixtures";
import type { Page } from "@playwright/test";

/**
 * E2E tests for the mesh health page (/mesh/health, #941).
 *
 * CI has no Xiaomi router, so the desired-vs-actual view is driven by a
 * mocked /api/v1/mesh/manage/state. The page is read-only: it has no write
 * controls and no settings form. All addresses are from the documentation
 * range 192.0.2.0/24.
 */

const RADIO_TARGET = {
  band5_on: true,
  band5_bandwidth: "160",
  band5_channel: "40",
  band5_txpwr: "max",
  band24_on: true,
};

const HEALTHY_RADIO = { ...RADIO_TARGET };

const CONFIG = {
  monitor_enabled: true,
  poll_interval_minutes: 15,
  login_budget_per_day: 60,
  desired: {
    expected_satellites: 3,
    require_wired_backhaul: true,
    mlo_off_on_primary: true,
    radio: RADIO_TARGET,
    exceptions: {},
  },
};

function node(overrides: Record<string, unknown>) {
  return {
    mac: null,
    is_primary: false,
    class: "ok",
    prev_class: "ok",
    api_ok: true,
    tcp80: null,
    status_ms: 120,
    uptime_s: 3 * 86400,
    backhaul: "wired",
    radio: HEALTHY_RADIO,
    target: RADIO_TARGET,
    mlo: null,
    drift: [],
    ignored: false,
    last_login_s: 0.31,
    last_login_at: "2026-03-01T11:40:00Z",
    error: null,
    login_budget: { used: 12, limit: 60, remaining: 48, refused: 0 },
    ...overrides,
  };
}

const MOCK_STATE = {
  configured: true,
  config: CONFIG,
  polled_at: new Date().toISOString(),
  topology_ok: true,
  topology_error: null,
  expected_satellites: 3,
  satellites_seen: 3,
  mesh_drift: [],
  nodes: [
    node({ ip: "192.0.2.51", name: "Primary", is_primary: true, backhaul: null, mlo: "0" }),
    node({
      ip: "192.0.2.52",
      name: "Sat Drifted",
      radio: { ...HEALTHY_RADIO, band5_bandwidth: "80" },
      drift: [{ field: "band5_bandwidth", want: "160", got: "80" }],
    }),
    node({
      ip: "192.0.2.53",
      name: "Sat Slow",
      class: "slow",
      last_login_s: 7.4,
      backhaul: "wireless",
      drift: [{ field: "backhaul", want: "wired", got: "wireless" }],
    }),
    node({
      ip: "192.0.2.54",
      name: "Sat Budget",
      class: "unknown",
      error: "daily MiWiFi login budget exhausted for 192.0.2.54 (60/60 today, resets 00:00 UTC)",
      login_budget: { used: 60, limit: 60, remaining: 0, refused: 3 },
    }),
  ],
  untrusted_nodes: [{ ip: "192.0.2.99", reason: "answers with MAC 02:00:00:00:00:99, topology says 02:00:00:00:00:04" }],
};

const MOCK_LATENCY = {
  hours: 24,
  nodes: {
    "192.0.2.51": [
      { at: "2026-03-01T10:00:00Z", ok: true, ms: 310 },
      { at: "2026-03-01T10:30:00Z", ok: true, ms: 7400 },
      { at: "2026-03-01T11:00:00Z", ok: true, ms: 290 },
    ],
  },
};

async function mockHealth(page: Page) {
  await page.route("**/api/v1/mesh/manage/state", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(MOCK_STATE) }),
  );
  await page.route("**/api/v1/mesh/manage/latency*", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(MOCK_LATENCY) }),
  );
}

test.describe("Mesh health page", () => {
  test("shows desired vs actual, health, login budget and latency", async ({ page }) => {
    await login(page);
    await mockHealth(page);
    await page.goto("/mesh/health/");

    await expect(page.getByTestId("mesh-desired-vs-actual")).toBeVisible({ timeout: 15000 });

    // Drifted node: actual 80 MHz highlighted, desired 160 MHz shown next to it.
    const band5 = page.getByTestId("band5-192.0.2.52");
    await expect(band5).toContainText("80 MHz · ch 40 · max");
    await expect(band5).toContainText("want 160 MHz · ch 40 · max");
    await expect(band5).toHaveAttribute("data-drift", "1");
    await expect(page.getByTestId("band5-192.0.2.51")).toHaveAttribute("data-drift", "0");
    await expect(page.getByTestId("backhaul-192.0.2.53")).toHaveAttribute("data-drift", "1");
    await expect(page.getByTestId("mlo-192.0.2.51")).toContainText("off");
    await expect(page.getByTestId("drifted-count")).toHaveText("2");

    // Health classes.
    await expect(page.getByTestId("class-192.0.2.53")).toContainText("Slow login");
    await expect(page.getByTestId("class-192.0.2.54")).toContainText("Not polled");

    // Login budget per node, including refusals.
    await expect(page.getByTestId("budget-192.0.2.52")).toContainText("12/60");
    await expect(page.getByTestId("budget-192.0.2.54")).toContainText("60/60");
    await expect(page.getByTestId("budget-192.0.2.54")).toContainText("3 refused");

    // Unverified topology entries are listed, not polled.
    await expect(page.getByTestId("untrusted-nodes")).toContainText("1 unverified entry skipped");

    // Latency history.
    await expect(page.getByTestId("latency-192.0.2.51")).toContainText("3 logins");
    await expect(page.getByTestId("latency-192.0.2.51")).toContainText("max 7.40 s");

    // Monitoring configuration, read-only.
    await expect(page.getByTestId("monitor-config")).toContainText("every 15 min · 60 logins/node/day max");

    await page.screenshot({ path: "tests/screenshots/mesh-health.png", fullPage: true });
  });

  test("has no write controls", async ({ page }) => {
    await login(page);
    await mockHealth(page);
    await page.goto("/mesh/health/");
    await expect(page.getByTestId("mesh-desired-vs-actual")).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("read-only-badge")).toBeVisible();
    // Scoped to the page: the app shell has its own search box.
    const content = page.getByTestId("mesh-health-page");
    await expect(content.getByRole("button", { name: /reboot|fix|save/i })).toHaveCount(0);
    await expect(content.locator("input, select, textarea, [role='switch']")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/mesh-health-read-only.png" });
  });

  test("the write endpoints do not exist", async ({ page }) => {
    await login(page);
    for (const [method, path] of [
      ["PUT", "/api/v1/mesh/manage/config"],
      ["POST", "/api/v1/mesh/manage/fix"],
      ["POST", "/api/v1/mesh/manage/nodes/192.0.2.52/reboot"],
    ] as const) {
      const res = await page.request.fetch(path, { method, data: {} });
      // No API handler: 404/405, or the SPA fallback page (HTML), never JSON.
      const json = (res.headers()["content-type"] ?? "").includes("application/json");
      expect([404, 405].includes(res.status()) || !json, `${method} ${path}`).toBe(true);
    }
  });

  test("topology toolbar links to the health page", async ({ page }) => {
    await login(page);
    await mockHealth(page);
    await page.route("**/api/v1/mesh/topology", (route) =>
      route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          nodes: [
            {
              ip: "192.0.2.51",
              mac: "02:00:00:00:00:51",
              name: "Primary",
              model: "",
              hardware: "RD15",
              is_main: true,
              online_devices: 3,
              backhaul_type: "main",
              parent_mac: "",
              signal: 0,
              is_online: true,
            },
          ],
          main_ip: "192.0.2.51",
          total_devices: 3,
        }),
      }),
    );
    await page.goto("/mesh/");
    await page.getByTestId("mesh-health-link").click();
    await expect(page).toHaveURL(/\/mesh\/health\/?$/);
    await expect(page.getByTestId("mesh-desired-vs-actual")).toBeVisible({ timeout: 15000 });
  });
});
