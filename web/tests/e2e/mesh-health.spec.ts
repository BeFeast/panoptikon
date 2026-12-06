import { test, expect, login } from "../../e2e/fixtures";
import type { Page } from "@playwright/test";

/**
 * E2E tests for the mesh health page (/mesh/health, #941).
 *
 * CI has no Xiaomi router, so the desired-vs-actual view is driven by a
 * mocked /api/v1/mesh/manage/state. The settings roundtrip runs against the
 * real backend. All addresses are from the documentation range 192.0.2.0/24.
 */

const RADIO_TARGET = {
  band5_on: true,
  band5_bandwidth: "160",
  band5_channel: "40",
  band5_txpwr: "max",
  band24_on: true,
};

const HEALTHY_RADIO = {
  band5_on: true,
  band5_bandwidth: "160",
  band5_channel: "40",
  band5_txpwr: "max",
  band24_on: true,
};

const DEFAULT_CONFIG = {
  manage_enabled: false,
  monitor_enabled: true,
  poll_interval_minutes: 15,
  login_budget_per_day: 60,
  quiet_window: "01:55-02:15",
  desired: {
    expected_satellites: 3,
    require_wired_backhaul: true,
    mlo_off_on_primary: true,
    radio: RADIO_TARGET,
    exceptions: {},
  },
};

const AUTH_MAC = "02:00:00:00:01:52";

const ALLOWED = { allowed: true, code: null, reason: null, cooldown_until: null };

/** Every field a Fix of the drifted node writes, as the server plans it. */
const FIX_PLAN = [
  { band: "5g", field: "on", before: "on", after: "on" },
  { band: "5g", field: "channel", before: "40", after: "40" },
  { band: "5g", field: "bandwidth", before: "80", after: "160" },
  { band: "5g", field: "txpwr", before: "max", after: "max" },
];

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
    reboot: ALLOWED,
    last_reboot_at: null,
    ...overrides,
  };
}

function mockState(manageEnabled: boolean) {
  const cooldownUntil = new Date(Date.now() + 6 * 3600 * 1000).toISOString();
  return {
    configured: true,
    config: { ...DEFAULT_CONFIG, manage_enabled: manageEnabled },
    polled_at: new Date().toISOString(),
    topology_ok: true,
    topology_error: null,
    expected_satellites: 3,
    satellites_seen: 3,
    mesh_drift: [],
    nodes: [
      node({
        ip: "192.0.2.51",
        name: "Primary",
        is_primary: true,
        backhaul: null,
        mlo: "0",
        reboot: manageEnabled
          ? ALLOWED
          : { allowed: false, code: "management_disabled", reason: "Mesh management is disabled.", cooldown_until: null },
      }),
      node({
        ip: "192.0.2.52",
        name: "Sat Drifted",
        mac: "02:00:00:00:00:52",
        auth_mac: AUTH_MAC,
        radio: { ...HEALTHY_RADIO, band5_bandwidth: "80" },
        drift: [{ field: "band5_bandwidth", want: "160", got: "80", fixable: true }],
        fix_plan: FIX_PLAN,
        reboot: manageEnabled
          ? ALLOWED
          : { allowed: false, code: "management_disabled", reason: "Mesh management is disabled.", cooldown_until: null },
      }),
      node({
        ip: "192.0.2.53",
        name: "Sat Cooldown",
        uptime_s: 3 * 3600,
        last_reboot_at: new Date(Date.now() - 6 * 3600 * 1000).toISOString(),
        reboot: {
          allowed: false,
          code: "cooldown",
          reason: "Node was rebooted less than 12 h ago.",
          cooldown_until: cooldownUntil,
        },
      }),
      node({
        ip: "192.0.2.54",
        name: "Sat Budget",
        login_budget: { used: 60, limit: 60, remaining: 0, refused: 3 },
        class: "unknown",
        reboot: {
          allowed: false,
          code: "not_observed",
          reason: "No recent observation of this node yet.",
          cooldown_until: null,
        },
      }),
    ],
    fixable_nodes: ["192.0.2.52"],
    untrusted_nodes: [{ ip: "192.0.2.99", reason: "does not identify as a mesh router" }],
    fix: manageEnabled
      ? ALLOWED
      : { allowed: false, code: "management_disabled", reason: "Mesh management is disabled.", cooldown_until: null },
    running_action: null,
    recent_actions: [
      {
        id: 7,
        kind: "reboot",
        node_ip: "192.0.2.53",
        requested_at: new Date(Date.now() - 6 * 3600 * 1000).toISOString(),
        finished_at: new Date(Date.now() - 6 * 3600 * 1000 + 180_000).toISOString(),
        state: "ok",
        reboot_sent: true,
        note: "back after 150 s (login 0.30 s, uptime 140 s)",
      },
    ],
  };
}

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

async function mockManage(page: Page, manageEnabled: boolean) {
  await page.route("**/api/v1/mesh/manage/state", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(mockState(manageEnabled)) }),
  );
  await page.route("**/api/v1/mesh/manage/latency*", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(MOCK_LATENCY) }),
  );
}

test.describe("Mesh health page", () => {
  test("shows desired vs actual and a disabled reboot button while in cooldown", async ({ page }) => {
    await login(page);
    await mockManage(page, true);
    await page.goto("/mesh/health/");

    const table = page.getByTestId("mesh-desired-vs-actual");
    await expect(table).toBeVisible({ timeout: 15000 });

    // Drifted node: actual 80 MHz highlighted, desired 160 MHz shown next to it.
    const band5 = page.getByTestId("band5-192.0.2.52");
    await expect(band5).toContainText("80 MHz · ch 40 · max");
    await expect(band5).toContainText("want 160 MHz · ch 40 · max");
    await expect(band5).toHaveAttribute("data-drift", "1");
    await expect(page.getByTestId("band5-192.0.2.53")).toHaveAttribute("data-drift", "0");
    await expect(page.getByTestId("mlo-192.0.2.51")).toContainText("off");

    // Cooldown: reboot disabled with the reason visible.
    await expect(page.getByTestId("reboot-192.0.2.53")).toBeDisabled();
    await expect(page.getByTestId("reboot-reason-192.0.2.53")).toContainText("Cooldown until");
    // A node without guard objections can be rebooted.
    await expect(page.getByTestId("reboot-192.0.2.52")).toBeEnabled();

    // Login budget is visible per node, including refusals.
    await expect(page.getByTestId("budget-192.0.2.54")).toContainText("60/60");
    await expect(page.getByTestId("budget-192.0.2.54")).toContainText("3 refused");

    // Fix targets drifted nodes only.
    await expect(page.getByTestId("fix-drift")).toBeEnabled();
    await expect(page.getByTestId("fix-reason")).toContainText("1 node(s) to re-apply");

    // Topology entries that failed the identity check are listed, not polled.
    await expect(page.getByTestId("untrusted-nodes")).toContainText("1 unverified entry skipped");

    // Latency history.
    await expect(page.getByTestId("latency-192.0.2.51")).toContainText("3 logins");
    await expect(page.getByTestId("latency-192.0.2.51")).toContainText("max 7.40 s");

    await page.screenshot({ path: "tests/screenshots/mesh-health-cooldown.png", fullPage: true });
  });

  test("reboot asks for confirmation and posts to the guarded endpoint", async ({ page }) => {
    await login(page);
    await mockManage(page, true);
    let posted = "";
    await page.route("**/api/v1/mesh/manage/nodes/*/reboot", (route) => {
      posted = route.request().url();
      expect(route.request().postDataJSON()).toEqual({ confirmed: true, observed_at: expect.any(String), expected_mac: AUTH_MAC });
      return route.fulfill({
        status: 202,
        contentType: "application/json",
        body: JSON.stringify({ action_ids: [8], message: "Reboot of 192.0.2.52 requested; verification takes up to 10 minutes." }),
      });
    });
    await page.goto("/mesh/health/");
    await page.getByTestId("reboot-192.0.2.52").click();
    await expect(page.getByRole("alertdialog")).toContainText("cannot be rebooted again for 12 hours");
    await page.getByTestId("confirm-reboot").click();
    await expect(page.getByTestId("mesh-health-notice")).toContainText("Reboot of 192.0.2.52 requested");
    expect(posted).toContain("/api/v1/mesh/manage/nodes/192.0.2.52/reboot");
    await page.screenshot({ path: "tests/screenshots/mesh-health-reboot-requested.png" });
  });

  test("Fix submits only the selected node after confirmation", async ({ page }) => {
    await login(page);
    await mockManage(page, true);
    const requests: unknown[] = [];
    await page.route("**/api/v1/mesh/manage/fix", (route) => {
      requests.push(route.request().postDataJSON());
      return route.fulfill({
        status: 202,
        json: { action_ids: [9], message: "Fix started for 192.0.2.52." },
      });
    });
    await page.goto("/mesh/health/");
    await page.getByTestId("fix-drift").click();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog.getByRole("combobox", { name: "Node" })).toContainText("Sat Drifted");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    expect(requests).toEqual([]);
    await page.getByTestId("fix-drift").click();
    // Every written field is listed, unchanged ones included.
    await expect(dialog.getByTestId("fix-plan")).toContainText("5 GHz channel");
    await expect(dialog.getByTestId("fix-plan")).toContainText("5 GHz TX power");
    const submit = dialog.getByRole("button", { name: "Reapply settings" });
    const input = dialog.getByTestId("mesh-health-fix-confirm");
    await expect(submit).toBeDisabled();
    await input.fill("192.0.2.53");
    await expect(submit).toBeDisabled();
    expect(requests).toEqual([]);
    await input.fill("192.0.2.52");
    await expect(submit).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/mesh-health-fix-confirmation.png" });
    await submit.click();
    await expect(page.getByTestId("mesh-health-notice")).toContainText("Fix started for 192.0.2.52");
    // The request carries the radio target the page showed for the node.
    expect(requests).toEqual([
      {
        node: "192.0.2.52",
        confirmed: true,
        observed_at: expect.any(String),
        expected_target: RADIO_TARGET,
        expected_writes: FIX_PLAN,
        expected_mac: AUTH_MAC,
      },
    ]);
    await page.screenshot({ path: "tests/screenshots/mesh-health-fix-requested.png" });
  });

  test("write actions stay disabled while management is off", async ({ page }) => {
    await login(page);
    await mockManage(page, false);
    await page.goto("/mesh/health/");
    await expect(page.getByTestId("manage-disabled-banner")).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("manage-status")).toContainText("Management off");
    await expect(page.getByTestId("fix-drift")).toBeDisabled();
    for (const ip of ["192.0.2.51", "192.0.2.52", "192.0.2.53", "192.0.2.54"]) {
      await expect(page.getByTestId(`reboot-${ip}`)).toBeDisabled();
    }
    // Drift is still reported read-only.
    await expect(page.getByTestId("drifted-count")).toHaveText("1");
    await page.screenshot({ path: "tests/screenshots/mesh-health-read-only.png", fullPage: true });
  });

  test("monitoring off says polling is off and promises no first poll", async ({ page }) => {
    await login(page);
    const off = {
      ...mockState(false),
      config: { ...DEFAULT_CONFIG, monitor_enabled: false },
      polled_at: null,
      satellites_seen: null,
      nodes: [],
      fixable_nodes: [],
      untrusted_nodes: [],
      recent_actions: [],
    };
    await page.route("**/api/v1/mesh/manage/state", (route) =>
      route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(off) }),
    );
    await page.route("**/api/v1/mesh/manage/latency*", (route) =>
      route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ hours: 24, nodes: {} }) }),
    );
    await page.goto("/mesh/health/");
    await expect(page.getByTestId("monitor-off")).toContainText("Mesh polling is off", { timeout: 15000 });
    const table = page.getByTestId("mesh-desired-vs-actual");
    await expect(table).toContainText("mesh polling is off");
    await expect(page.getByText("The first poll runs shortly after startup")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/mesh-health-monitor-off.png", fullPage: true });
  });

  test("topology toolbar links to the health page", async ({ page }) => {
    await login(page);
    await mockManage(page, false);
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

test.describe("Mesh management settings", () => {
  // Both tests write the same settings rows.
  test.describe.configure({ mode: "serial" });

  test.afterEach(async ({ page }) => {
    // Restore defaults so other runs start from a known state.
    await page.request.put("/api/v1/mesh/manage/config", { data: DEFAULT_CONFIG });
  });

  test("desired state and guards persist after save and reload", async ({ page }) => {
    await login(page);
    await page.goto("/mesh/health/");
    await expect(page.getByTestId("mesh-manage-settings")).toBeVisible({ timeout: 15000 });

    await page.locator("#mesh-band5-channel").fill("36");
    await page.locator("#mesh-login-budget").fill("48");
    await page.locator("#mesh-quiet-window").fill("02:00-02:30");
    await page.locator("#mesh-expected-satellites").fill("2");
    await page.locator("#mesh-band24-on").click();

    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Mesh management settings saved.")).toBeVisible({ timeout: 10000 });

    await page.reload();
    await expect(page.getByTestId("mesh-manage-settings")).toBeVisible({ timeout: 15000 });
    await expect(page.locator("#mesh-band5-channel")).toHaveValue("36");
    await expect(page.locator("#mesh-login-budget")).toHaveValue("48");
    await expect(page.locator("#mesh-quiet-window")).toHaveValue("02:00-02:30");
    await expect(page.locator("#mesh-expected-satellites")).toHaveValue("2");
    await expect(page.locator("#mesh-band24-on")).toHaveAttribute("aria-checked", "false");
    // Write actions stay off unless switched on explicitly.
    await expect(page.locator("#mesh-manage-enabled")).toHaveAttribute("aria-checked", "false");

    await page.screenshot({ path: "tests/screenshots/mesh-health-settings-roundtrip.png", fullPage: true });
  });

  test("invalid quiet window is rejected", async ({ page }) => {
    await login(page);
    await page.goto("/mesh/health/");
    await expect(page.getByTestId("mesh-manage-settings")).toBeVisible({ timeout: 15000 });
    await page.locator("#mesh-quiet-window").fill("2am");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("must look like HH:MM-HH:MM")).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/mesh-health-invalid-window.png" });
  });
});
