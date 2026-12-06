import { test, expect, login } from "../../e2e/fixtures";
import type { Page, TestInfo } from "@playwright/test";

/**
 * Wi-Fi pages (Xiaomi mesh): overview, node page with tabs, topology, and
 * the guarded Fix / Reboot with the 5-minute confirm window of the shared
 * change workflow.
 *
 * CI has no Xiaomi router: a stateful mock of the mesh API stands in for the
 * controller's view of the four nodes, and of the change workflow for the
 * Fix window (the restore timer itself is covered by the Rust tests in
 * server/src/mesh_manage/actions.rs). Place labels go to the real backend
 * (save → reload). Addresses are from the documentation range 192.0.2.0/24.
 */

const TARGET = { band5_on: true, band5_bandwidth: "160", band5_channel: "40", band5_txpwr: "max", band24_on: true };
const ALLOWED = { allowed: true, code: null, reason: null, cooldown_until: null };
/** Every field a Fix of the drifted node writes (5 GHz: all four). */
const FIX_PLAN = [
  { band: "5g", field: "on", before: "on", after: "on" },
  { band: "5g", field: "channel", before: "40", after: "40" },
  { band: "5g", field: "bandwidth", before: "80", after: "160" },
  { band: "5g", field: "txpwr", before: "max", after: "max" },
];
const PRIMARY = "192.0.2.51";
const DRIFTED = "192.0.2.53";
const LABELLED = "192.0.2.54";

type Json = Record<string, unknown>;

function node(overrides: Json): Json {
  return {
    mac: null,
    auth_mac: "02:00:00:00:01:51",
    name: null,
    is_primary: false,
    class: "ok",
    prev_class: "ok",
    api_ok: true,
    tcp80: null,
    status_ms: 120,
    uptime_s: 3 * 86400,
    backhaul: "wired",
    radio: { ...TARGET },
    target: TARGET,
    mlo: null,
    drift: [],
    ignored: false,
    last_login_s: 0.31,
    last_login_at: new Date().toISOString(),
    error: null,
    login_budget: { used: 12, limit: 60, remaining: 48, refused: 0, hourly_used: 0, hourly_limit: 2 },
    reboot: ALLOWED,
    last_reboot_at: null,
    ...overrides,
  };
}

/** The controller's view of the mesh plus the change workflow, as one mock. */
class MeshMock {
  drifted = true;
  budgetLeft = 48;
  windowMs = 6_000;
  change: Json | null = null;
  deadline = 0;
  confirmed = false;
  fixPosts = 0;
  rebootPosts = 0;
  /** Body of the last Fix request. */
  fixBody: Json | null = null;
  /** The automatic restore fails (node unreachable): the change stays pending. */
  restoreFails = false;
  /** The desired settings changed since the dialog opened: Fix answers 409. */
  fixConflict = false;
  /** The server build's PANOPTIKON_MESH_WRITES_EXPERIMENTAL. */
  writesEnabled = true;
  /** MAC of the drifted node in the current poll. */
  driftedAuthMac = "02:00:00:00:01:53";
  rebootBody: Json | null = null;

  private pending(): boolean {
    if (this.change === null || this.confirmed || this.change.status !== "pending") return false;
    return Date.now() < this.deadline || this.change.restore_state === "restore_failed";
  }

  /** After the deadline the restore puts the previous radio back. */
  private settle() {
    if (
      this.restoreFails &&
      this.change &&
      !this.confirmed &&
      Date.now() >= this.deadline &&
      this.change.status === "pending" &&
      this.change.restore_state !== "restore_failed"
    ) {
      const error = "reading radio state: connection refused";
      this.change = {
        ...this.change,
        restore_state: "restore_failed",
        restore_error: error,
        restore_attempts: 1,
        next_restore_at: new Date(Date.now() + 60_000).toISOString(),
        result: `restore failed (attempt 1): ${error}.`,
        // The apply step is left "active", as after an apply cut off by a
        // restart: Confirm must still be available in restore_failed.
        steps: [
          ...(this.change.steps as Json[]).map((s) =>
            s.key === "confirm"
              ? { ...s, state: "skipped", label: "Not confirmed in time" }
              : s.key === "apply"
                ? { ...s, state: "active" }
                : s,
          ),
          { key: "rollback", label: "Roll back failed, retrying", state: "failed", detail: error },
        ],
      };
      return;
    }
    if (!this.restoreFails && this.change && !this.confirmed && Date.now() >= this.deadline && this.change.status === "pending") {
      this.change = {
        ...this.change,
        status: "rolled_back",
        resolved_by: "timer",
        result: "rolled back automatically: not confirmed within 5 min",
        remaining_ms: null,
        resolved_at: new Date().toISOString(),
        steps: [
          ...(this.change.steps as Json[]).map((s) =>
            s.key === "confirm" ? { ...s, state: "skipped", label: "Not confirmed in time" } : s,
          ),
          { key: "rollback", label: "Roll back", state: "ok", detail: "previous radio settings restored (5 GHz 80 MHz ch 40 txpwr max)" },
        ],
      };
      this.drifted = true;
    }
  }

  state(): Json {
    this.settle();
    const pending: Json | null = this.pending() ? { ...(this.change as Json), remaining_ms: Math.max(0, this.deadline - Date.now()) } : null;
    const budget = { used: 60 - this.budgetLeft, limit: 60, remaining: this.budgetLeft, refused: 0, hourly_used: 1, hourly_limit: 2 };
    const refusal = !this.writesEnabled
      ? { allowed: false, code: "mesh_writes_disabled", reason: "AP writes are disabled in this build.", cooldown_until: null }
      : pending
        ? { allowed: false, code: "change_pending", reason: `A change is waiting for Confirm (${pending.title}).`, cooldown_until: null }
        : ALLOWED;
    return {
      writes_enabled: this.writesEnabled,
      configured: true,
      config: {
        manage_enabled: true,
        monitor_enabled: true,
        poll_interval_minutes: 15,
        login_budget_per_day: 60,
        quiet_window: "01:55-02:15",
        desired: { expected_satellites: 3, require_wired_backhaul: true, mlo_off_on_primary: true, radio: TARGET, exceptions: {} },
      },
      polled_at: new Date().toISOString(),
      topology_ok: true,
      topology_error: null,
      expected_satellites: 3,
      satellites_seen: 3,
      mesh_drift: [],
      nodes: [
        node({ ip: PRIMARY, name: "Main", is_primary: true, backhaul: null, mlo: "0", reboot: refusal }),
        node({ ip: "192.0.2.52", name: "Basement", reboot: refusal }),
        node({
          ip: DRIFTED,
          mac: "02:00:00:00:00:53",
          auth_mac: this.driftedAuthMac,
          name: "Floor 2",
          radio: { ...TARGET, band5_bandwidth: this.drifted ? "80" : "160" },
          drift: this.drifted ? [{ field: "band5_bandwidth", want: "160", got: "80", fixable: true }] : [],
          fix_plan: this.drifted ? FIX_PLAN : [],
          login_budget: budget,
          reboot: refusal,
        }),
        node({ ip: LABELLED, name: "Enclosure", backhaul: "wireless", reboot: refusal }),
      ],
      fixable_nodes: this.drifted ? [DRIFTED] : [],
      untrusted_nodes: [],
      fix: refusal,
      running_action: null,
      recent_actions: [],
      fix_logins_needed: 2,
      reboot_logins_needed: 6,
      fix_confirm_secs: 300,
      pending_change: pending,
    };
  }

  openWindow() {
    const now = new Date();
    this.deadline = Date.now() + this.windowMs;
    this.confirmed = false;
    this.drifted = false;
    this.change = {
      id: "mesh-change-1",
      module: "mesh",
      target: DRIFTED,
      op: "fix",
      title: `Fix radio drift on ${DRIFTED}`,
      summary: "5 GHz 160 MHz ch 40 txpwr max. Unless confirmed within 5 min, the previous radio settings are written back.",
      status: "pending",
      resolved_by: null,
      result: "",
      host_ids: [DRIFTED],
      steps: [
        { key: "budget", label: "Check login budget", state: "ok" },
        { key: "snapshot", label: "Snapshot radio settings", state: "ok", detail: "5 GHz 80 MHz ch 40 txpwr max" },
        { key: "apply", label: "Set 5 GHz 160 MHz ch 40 txpwr max", state: "ok" },
        { key: "verify", label: "Verify read-back", state: "ok" },
        { key: "confirm", label: "Awaiting confirm", state: "active" },
      ],
      fields: [{ host: DRIFTED, field: "5 GHz width", before: "80 MHz", after: "160 MHz" }],
      diff: "-5 GHz width: 80 MHz\n+5 GHz width: 160 MHz\n",
      confirm_timeout_secs: 300,
      created_at: now.toISOString(),
      deadline: new Date(this.deadline).toISOString(),
      resolved_at: null,
      remaining_ms: this.windowMs,
      server_time: now.toISOString(),
    };
  }

  async install(page: Page) {
    const json = (body: unknown, status = 200) => ({ status, contentType: "application/json", body: JSON.stringify(body) });
    await page.route("**/api/v1/mesh/manage/state", (r) => r.fulfill(json(this.state())));
    await page.route("**/api/v1/mesh/manage/latency*", (r) => r.fulfill(json({ hours: 24, nodes: {} })));
    await page.route("**/api/v1/mesh/manage/fix", (r) => {
      this.fixPosts += 1;
      this.fixBody = r.request().postDataJSON() as Json;
      if (this.fixBody?.expected_mac !== this.driftedAuthMac) {
        return r.fulfill(
          json({ code: "node_changed", message: "The node changed since this dialog was opened. Reopen it and confirm again." }, 409),
        );
      }
      if (this.fixConflict) {
        return r.fulfill(
          json(
            {
              code: "desired_changed",
              message: "The desired radio settings changed since this dialog was opened. Reopen it to see what would be written.",
            },
            409,
          ),
        );
      }
      this.openWindow();
      return r.fulfill(json({ action_ids: [7], message: `Fix started for ${DRIFTED}.` }, 202));
    });
    await page.route("**/api/v1/mesh/manage/nodes/*/reboot", (r) => {
      this.rebootPosts += 1;
      this.rebootBody = r.request().postDataJSON() as Json;
      return r.fulfill(json({ action_ids: [8], message: "Reboot requested." }, 202));
    });
    await page.route("**/api/v1/mesh/manage/nodes/*/clients", (r) =>
      r.fulfill(
        json({
          node: DRIFTED,
          fetched_at: new Date().toISOString(),
          cached: false,
          clients: [
            { mac: "02:00:00:00:10:01", ip: "192.0.2.101", name: "laptop", signal: -48, band: "5G" },
            { mac: "02:00:00:00:10:02", ip: "192.0.2.102", name: "tablet", signal: -71, band: "2.4G" },
          ],
        }),
      ),
    );
    await page.route("**/api/v1/changes**", (r) => {
      this.settle();
      const url = new URL(r.request().url());
      const path = url.pathname;
      const now = new Date().toISOString();
      if (path.endsWith("/changes/pending")) {
        const pending = this.pending()
          ? { ...(this.change as Json), remaining_ms: Math.max(0, this.deadline - Date.now()), server_time: now }
          : null;
        return r.fulfill(json({ change: pending, server_time: now }));
      }
      if (path.endsWith("/confirm") && this.change) {
        this.confirmed = true;
        const afterFailedRestore = this.change.restore_state === "restore_failed";
        this.change = {
          ...this.change,
          status: "confirmed",
          resolved_by: "operator",
          restore_state: null,
          result: afterFailedRestore
            ? "confirmed by operator after the automatic restore failed: the node keeps its current settings"
            : "confirmed by operator",
          remaining_ms: null,
          steps: (this.change.steps as Json[]).map((s) => (s.key === "confirm" ? { ...s, state: "ok", label: "Confirmed" } : s)),
        };
        return r.fulfill(json(this.change));
      }
      if (/\/changes\/[^/]+$/.test(path) && this.change) return r.fulfill(json(this.change));
      return r.fulfill(json(this.change ? [this.change] : []));
    });
  }
}

async function shot(page: Page, info: TestInfo, name: string) {
  await page.screenshot({ path: `tests/screenshots/${name}.png`, fullPage: true });
  await page.screenshot({ path: info.outputPath(`${name}.png`), fullPage: true });
}

async function openFixDialog(page: Page) {
  await page.getByTestId("node-fix").first().click();
  const dialog = page.getByTestId("mesh-fix-dialog");
  await expect(dialog).toBeVisible();
  return dialog;
}

test.describe("Wi-Fi mesh pages", () => {
  test("overview shows four nodes with roles, budget and the drifted node", async ({ page }, info) => {
    const mock = new MeshMock();
    await mock.install(page);
    await login(page);
    await page.goto("/wifi/");
    const cards = page.getByTestId("wifi-node-card");
    await expect(cards).toHaveCount(4);
    await expect(cards.filter({ has: page.getByText("primary", { exact: true }) })).toHaveCount(1);
    await expect(page.getByTestId("kpi-drift")).toContainText("1");
    await expect(page.getByTestId("wifi-drift-callout")).toContainText("5 GHz width 80 MHz (desired 160 MHz)");
    await expect(page.getByTestId(`budget-${DRIFTED}-used`)).toHaveText("12 / 60 today");
    await shot(page, info, "wifi-mesh-overview-dark");

    await page.goto("/wifi/topology/");
    await expect(page.getByTestId("topo-node")).toHaveCount(4);
    await expect(page.locator(`[data-testid="topo-node"][data-ip="${DRIFTED}"]`)).toHaveAttribute("data-health", "drift");
    await expect(page.locator('[data-testid="topo-link"][data-backhaul="wireless"]')).toHaveCount(1);
    await shot(page, info, "wifi-mesh-topology-dark");
    await page.locator(`[data-testid="topo-node"][data-ip="${DRIFTED}"]`).click();
    await expect(page).toHaveURL(/\/wifi\/node\/?\?ip=192\.0\.2\.53/);
    await expect(page.getByTestId("wifi-node-title")).toContainText("Floor 2");
  });

  test("Fix opens the confirm banner and the previous radio comes back without Confirm", async ({ page }, info) => {
    test.setTimeout(60_000);
    const mock = new MeshMock();
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    await expect(page.locator('[data-testid="radio-table"] tr[data-field="band5_bandwidth"]')).toContainText("80 MHz");

    const dialog = await openFixDialog(page);
    // Every field the Fix sends is listed, not only the drifted one.
    const plan = dialog.getByTestId("fix-plan");
    await expect(plan).toContainText("5 GHz width");
    await expect(plan).toContainText("5 GHz channel");
    await expect(plan).toContainText("5 GHz TX power");
    await expect(plan).toContainText("5 GHz radio");
    await expect(dialog.getByTestId("dialog-budget-need")).toContainText("up to 2 logins; 46 left after it");
    const submit = dialog.getByTestId("mesh-action-submit");
    await expect(submit).toBeDisabled();
    await dialog.getByTestId("mesh-confirm-input").fill(DRIFTED);
    await shot(page, info, "wifi-mesh-fix-dialog-dark");
    await submit.click();
    await expect(dialog).toBeHidden();
    expect(mock.fixPosts).toBe(1);
    // The dialog sends the target and every field it showed.
    expect(mock.fixBody?.expected_target).toEqual(TARGET);
    expect(mock.fixBody?.expected_writes).toEqual(FIX_PLAN);
    expect(mock.fixBody?.expected_mac).toBe(mock.driftedAuthMac);

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 15_000 });
    await expect(banner).toContainText("Wi-Fi mesh");
    await expect(banner.getByTestId("change-note")).toContainText("previous radio settings are written back");
    await expect(page.locator('[data-testid="radio-table"] tr[data-field="band5_bandwidth"]')).toContainText("ok", { timeout: 20_000 });
    await shot(page, info, "wifi-mesh-fix-pending-dark");

    // No Confirm: the server restores at the deadline.
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 20_000 });
    await expect(banner.getByTestId("change-result")).toContainText("not confirmed within 5 min");
    await expect(page.locator('[data-testid="radio-table"] tr[data-field="band5_bandwidth"]')).toContainText("80 MHz", { timeout: 20_000 });
    await shot(page, info, "wifi-mesh-fix-restored-dark");
  });

  test("Fix and Confirm keep the new radio", async ({ page }, info) => {
    test.setTimeout(60_000);
    const mock = new MeshMock();
    mock.windowMs = 120_000;
    await mock.install(page);
    await page.addInitScript(() => localStorage.setItem("panoptikon-theme", "light"));
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    const dialog = await openFixDialog(page);
    await dialog.getByTestId("mesh-confirm-input").fill(DRIFTED);
    await dialog.getByTestId("mesh-action-submit").click();
    await expect(dialog).toBeHidden();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 15_000 });
    await expect(page.locator("html")).toHaveClass(/\blight\b/);
    await shot(page, info, "wifi-mesh-fix-pending-light");
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 15_000 });
    await expect(page.locator('[data-testid="radio-table"] tr[data-field="band5_bandwidth"]')).toContainText("160 MHz");

    await page.goto("/wifi/");
    await expect(page.getByTestId("kpi-drift")).toContainText("0");
    await shot(page, info, "wifi-mesh-overview-light");
    await page.goto("/wifi/topology/");
    await expect(page.getByTestId("topo-node")).toHaveCount(4);
    await shot(page, info, "wifi-mesh-topology-light");
  });

  test("a failed restore stays pending as restore failed until Confirm keeps the radio", async ({ page }, info) => {
    test.setTimeout(60_000);
    const mock = new MeshMock();
    mock.restoreFails = true;
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    const dialog = await openFixDialog(page);
    await dialog.getByTestId("mesh-confirm-input").fill(DRIFTED);
    await dialog.getByTestId("mesh-action-submit").click();
    await expect(dialog).toBeHidden();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 15_000 });
    // The deadline passes, the restore fails: still pending, visibly failed.
    await expect(banner).toHaveAttribute("data-restore", "failed", { timeout: 20_000 });
    await expect(banner).toHaveAttribute("data-state", "pending");
    await expect(banner.getByTestId("change-status")).toHaveText("restore failed, retrying");
    await expect(banner.getByTestId("change-restore-failed")).toContainText("Automatic restore failed: reading radio state: connection refused");
    await expect(banner.locator('[data-step="rollback"]')).toHaveAttribute("data-state", "failed");
    await shot(page, info, "wifi-mesh-restore-failed-dark");

    const confirm = banner.getByRole("button", { name: "Confirm" });
    await expect(confirm).toBeEnabled();
    await confirm.click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 15_000 });
    await expect(banner.getByTestId("change-result")).toContainText("after the automatic restore failed");
    await expect(page.locator('[data-testid="radio-table"] tr[data-field="band5_bandwidth"]')).toContainText("160 MHz");
  });

  test("a new device on the node's address resets the typed confirmation", async ({ page }, info) => {
    test.setTimeout(60_000);
    const mock = new MeshMock();
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    const dialog = await openFixDialog(page);
    const input = dialog.getByTestId("mesh-confirm-input");
    await input.fill(DRIFTED);
    await expect(dialog.getByTestId("mesh-action-submit")).toBeEnabled();
    // The next poll (the page refreshes every 15 s) sees another device.
    mock.driftedAuthMac = "02:00:00:00:01:99";
    await expect(dialog.getByTestId("mesh-node-changed")).toBeVisible({ timeout: 25_000 });
    await expect(input).toHaveValue("");
    await expect(dialog.getByTestId("mesh-action-submit")).toBeDisabled();
    expect(mock.fixPosts).toBe(0);
    await shot(page, info, "wifi-mesh-node-changed-dark");
    // Confirmed again for the device now shown: the request names its MAC.
    await input.fill(DRIFTED);
    await dialog.getByTestId("mesh-action-submit").click();
    await expect(dialog).toBeHidden();
    expect(mock.fixPosts).toBe(1);
    expect(mock.fixBody?.expected_mac).toBe("02:00:00:00:01:99");
  });

  test("Reboot submits the authenticated MAC from the dialog", async ({ page }, info) => {
    const mock = new MeshMock();
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    await page.getByTestId("node-reboot").click();
    const dialog = page.getByTestId("mesh-reboot-dialog");
    const submit = dialog.getByTestId("mesh-action-submit");
    await expect(submit).toBeDisabled();
    await dialog.getByTestId("mesh-confirm-input").fill(DRIFTED);
    await expect(submit).toBeEnabled();
    await shot(page, info, "wifi-mesh-reboot-auth-mac");
    await submit.click();
    await expect(dialog).toBeHidden();
    expect(mock.rebootBody?.expected_mac).toBe(mock.driftedAuthMac);
  });

  test("Fix is refused with a conflict when the desired settings changed", async ({ page }, info) => {
    const mock = new MeshMock();
    mock.fixConflict = true;
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=radio`);
    const dialog = await openFixDialog(page);
    await dialog.getByTestId("mesh-confirm-input").fill(DRIFTED);
    await dialog.getByTestId("mesh-action-submit").click();
    await expect(dialog.getByTestId("mesh-action-error")).toContainText("desired radio settings changed since this dialog was opened");
    await expect(dialog).toBeVisible();
    await expect(page.getByTestId("change-banner")).toHaveCount(0);
    expect(mock.fixPosts).toBe(1);
    expect(mock.fixBody?.expected_target).toEqual(TARGET);
    await shot(page, info, "wifi-mesh-fix-conflict-dark");
  });

  test("an exhausted login budget blocks Fix and Reboot", async ({ page }, info) => {
    const mock = new MeshMock();
    mock.budgetLeft = 1;
    await mock.install(page);
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=budget`);
    await expect(page.getByTestId("node-budget-used")).toHaveText("59 / 60 today");

    const dialog = await openFixDialog(page);
    await expect(dialog.getByTestId("mesh-action-blocked")).toContainText("Login budget too low: needs 2, 1 left today");
    await expect(dialog.getByTestId("dialog-budget")).toHaveAttribute("data-enough", "no");
    await expect(dialog.getByTestId("mesh-confirm-input")).toBeDisabled();
    await expect(dialog.getByTestId("mesh-action-submit")).toBeDisabled();
    await shot(page, info, "wifi-mesh-budget-blocked-dark");
    await dialog.getByRole("button", { name: "Cancel" }).click();

    await page.getByTestId("node-reboot").click();
    const reboot = page.getByTestId("mesh-reboot-dialog");
    await expect(reboot.getByTestId("mesh-action-blocked")).toContainText("needs 6, 1 left today");
    await expect(reboot.getByTestId("mesh-action-submit")).toBeDisabled();
    expect(mock.fixPosts).toBe(0);
    expect(mock.rebootPosts).toBe(0);
  });

  test("AP writes disabled in this build: Fix and Reboot off, read pages work", async ({ page }, info) => {
    const mock = new MeshMock();
    mock.writesEnabled = false;
    await mock.install(page);
    await login(page);
    await page.goto("/wifi/");
    await expect(page.getByTestId("wifi-writes-disabled")).toContainText("AP writes are disabled in this build.");
    // The overview still renders every node and the drifted one.
    await expect(page.getByTestId("kpi-drift")).toContainText("1");
    await expect(page.getByTestId("wifi-drift-callout").getByRole("button", { name: "Fix drift…" })).toBeDisabled();
    await expect(page.getByTestId("node-fix")).toBeDisabled();
    await shot(page, info, "wifi-mesh-writes-disabled-dark");

    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=budget`);
    await expect(page.getByTestId("wifi-writes-disabled")).toBeVisible();
    await expect(page.getByTestId("node-budget-used")).toHaveText("12 / 60 today");
    await expect(page.getByTestId("node-fix")).toBeDisabled();
    await expect(page.getByTestId("node-reboot")).toBeDisabled();
    await expect(page.getByTestId("node-fix")).toHaveAttribute("title", "AP writes are disabled in this build.");
    await page.getByRole("tab", { name: "History" }).click();
    await page.getByRole("tab", { name: "Radio" }).click();
    await expect(page.getByTestId("radio-table")).toBeVisible();
    await shot(page, info, "wifi-mesh-node-writes-disabled-dark");
    expect(mock.fixPosts).toBe(0);
    expect(mock.rebootPosts).toBe(0);
  });

  test("clients without a poller session say they load after the next poll", async ({ page }, info) => {
    const mock = new MeshMock();
    await mock.install(page);
    let clientCalls = 0;
    // Registered last, so it wins over the mock's clients route.
    await page.route("**/api/v1/mesh/manage/nodes/*/clients", (r) => {
      clientCalls += 1;
      return r.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          node: DRIFTED,
          fetched_at: new Date().toISOString(),
          cached: false,
          available: false,
          note: "Clients are available after the next poll: the node has no active session, and loading clients never logs in.",
          clients: [],
        }),
      });
    });
    await login(page);
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=clients`);
    await expect(page.getByTestId("clients-card")).toContainText("never logs in");
    await page.getByTestId("clients-load").click();
    await expect(page.getByTestId("clients-after-poll")).toContainText("available after the next poll");
    await expect(page.getByTestId("clients-table")).toHaveCount(0);
    expect(clientCalls).toBe(1);
    await shot(page, info, "wifi-mesh-node-clients-after-poll-dark");
  });

  test("place label: save, reload, shown as the node title", async ({ page }, info) => {
    const mock = new MeshMock();
    await mock.install(page);
    await login(page);
    const place = `Salon ${Date.now() % 100000}`;
    await page.goto(`/wifi/node/?ip=${LABELLED}`);
    const input = page.getByTestId("place-input");
    await expect(input).toBeVisible();
    await input.fill(place);
    await page.getByTestId("place-save").click();
    await expect(page.getByText("Place label saved")).toBeVisible();

    await page.reload();
    await expect(page.getByTestId("place-input")).toHaveValue(place, { timeout: 15_000 });
    await expect(page.getByTestId("wifi-node-title")).toContainText(place);
    await shot(page, info, "wifi-mesh-node-overview-dark");

    await page.goto("/wifi/");
    await expect(page.locator(`[data-testid="wifi-node-card"][data-ip="${LABELLED}"] [data-testid="node-title"]`)).toContainText(place);

    // The clients tab loads on request.
    await page.goto(`/wifi/node/?ip=${DRIFTED}&tab=clients`);
    await page.getByTestId("clients-load").click();
    await expect(page.getByTestId("clients-table")).toContainText("laptop");
    await shot(page, info, "wifi-mesh-node-clients-dark");

    // Clean up: an empty label removes it.
    const res = await page.request.put(`/api/v1/mesh/manage/nodes/${LABELLED}/label`, { data: { place: "" } });
    expect(res.ok()).toBeTruthy();
  });
});
