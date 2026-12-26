import { test, expect, login } from "../../e2e/fixtures";
import { mockDashboard, PENDING_CHANGE_TITLE } from "../../e2e/dashboard-fixture";
import type { Page } from "@playwright/test";

/**
 * Overview (/dashboard) on the module shell: module strip with desired /
 * applied / observed per module, WAN, DNS, DHCP, Ingress, mesh, the pending
 * change, "Needs a decision", alerts and recent changes. Every source is
 * mocked (CI has no Gateway, Caddy hosts or mesh).
 */

async function openDashboard(page: Page) {
  await page.goto("/dashboard/");
  await expect(page.getByTestId("dashboard-title")).toHaveText("Home network", { timeout: 15000 });
}

function tile(page: Page, group: string) {
  return page.locator(`[data-testid="module-tile"][data-module="${group}"]`);
}

test.describe("Dashboard overview", () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 1000 });
    await login(page);
  });

  test("tiles and cards render from module state endpoints", async ({ page }) => {
    test.setTimeout(60_000);
    await mockDashboard(page, "full");
    await openDashboard(page);

    // Module strip, in registry order.
    const tiles = page.getByTestId("module-tile");
    await expect(tiles).toHaveCount(5);
    await expect(tiles.getByTestId("module-tile-title")).toHaveText(["Gateway", "Ingress", "Wi-Fi", "Network", "Fleet"]);

    const gw = tile(page, "gateway");
    await expect(gw.getByTestId("module-tile-status")).toHaveText("in sync", { timeout: 15000 });
    await expect(gw.getByTestId("tile-desired")).toHaveText("generation 14 confirmed");
    await expect(gw.getByTestId("tile-applied")).toHaveText("generation 14 active");
    await expect(gw.getByTestId("tile-observed")).toHaveText("3 checks match");
    await expect(gw).toHaveAttribute("href", /\/gateway\/?$/);

    const ingress = tile(page, "ingress");
    await expect(ingress.getByTestId("module-tile-status")).toHaveText("in sync");
    await expect(ingress.getByTestId("tile-desired")).toHaveText("4 enabled hosts");
    await expect(ingress.getByTestId("tile-applied")).toHaveText("6 routes in Caddy");
    await expect(ingress.getByTestId("tile-observed")).toHaveText("drift 0");

    const wifi = tile(page, "wifi");
    await expect(wifi.getByTestId("module-tile-status")).toHaveText("1 drift");
    await expect(wifi.getByTestId("tile-desired")).toHaveText("4 nodes · 5 GHz 160 MHz ch 40");
    await expect(wifi.getByTestId("tile-observed")).toHaveText("4/4 up · 3/3 satellites wired · 1 drift");

    await expect(tile(page, "network").getByTestId("tile-applied")).toHaveText("2 DHCP reservations");
    await expect(tile(page, "network").getByTestId("tile-observed")).toHaveText("69 online");
    await expect(tile(page, "fleet").getByTestId("module-tile-status")).toHaveText("1 offline");

    // KPI row.
    await expect(page.locator('[data-kpi="gateway"]')).toContainText("gen 14");
    await expect(page.locator('[data-kpi="devices"]')).toContainText("69");
    await expect(page.locator('[data-kpi="devices"]')).toContainText("/ 236");
    await expect(page.locator('[data-kpi="alerts"]')).toContainText("12");

    // WAN: status, IP, monitor latency/loss and throughput from counter deltas.
    await expect(page.getByTestId("wan-ip")).toHaveText("198.51.100.24");
    await expect(page.getByTestId("wan-link")).toHaveText("up");
    await expect(page.getByTestId("wan-monitor")).toContainText("loss 0 %");
    await expect(page.getByTestId("wan-monitor")).toContainText("RTT 3 ms");
    await expect(page.getByTestId("wan-rx")).not.toHaveText("—");

    // DNS / DHCP summary.
    await expect(page.getByTestId("dns-dot")).toHaveText("on");
    await expect(page.getByTestId("dns-overrides")).toHaveText("3");
    await expect(page.getByTestId("dhcp-pool")).toHaveText("192.0.2.100–149");
    await expect(page.getByTestId("dhcp-used")).toHaveText("10");
    await expect(page.getByTestId("dhcp-reservations")).toHaveText("2");

    // Ingress: hosts by health and certificate expiry.
    await expect(page.getByTestId("ingress-total")).toHaveText("5");
    await expect(page.getByTestId("ingress-health")).toContainText("pass 1");
    await expect(page.getByTestId("ingress-health")).toContainText("fail 1");
    await expect(page.getByTestId("ingress-health")).toContainText("dead upstream 1");
    await expect(page.getByTestId("cert-soonest")).toHaveText("nas.lan · 6 d");

    // Mesh: four nodes, drift on one.
    await expect(page.getByTestId("mesh-node")).toHaveCount(4);
    await expect(page.getByTestId("mesh-node").nth(2)).toContainText("5 GHz bandwidth 80, desired 160");
    await expect(page.getByTestId("mesh-node").nth(2)).toHaveAttribute("data-tone", "warn");

    // Needs a decision: worst first.
    const decisions = page.getByTestId("decision");
    await expect(decisions.first()).toHaveAttribute("data-key", "ingress-broken");
    await expect(page.getByTestId("decisions-card")).toContainText(`Confirm or roll back: ${PENDING_CHANGE_TITLE}`);
    await expect(page.getByTestId("decisions-card")).toContainText("1 certificate expires within 14 d (first: nas.lan, 6 d)");
    await expect(page.getByTestId("decisions-card")).toContainText("Mesh node Floor 2: 5 GHz bandwidth is 80, desired 160");
    await expect(page.getByTestId("decisions-card")).toContainText("1 of 2 Fleet agents offline");

    // Alerts and recent changes.
    await expect(page.getByTestId("alerts-unread")).toHaveText("12 unread");
    await expect(page.getByTestId("alert-row")).toHaveCount(2);
    await expect(page.getByTestId("change-row")).toHaveCount(3);
    await expect(page.getByTestId("change-row").nth(1)).toContainText("rolled back");

    // Throughput needs two Gateway samples (10 s apart).
    await expect(page.getByTestId("wan-collecting")).toBeHidden({ timeout: 25000 });
    await expect(page.getByTestId("wan-rate")).toContainText("Mbps");
    await page.screenshot({ path: "tests/screenshots/dashboard-overview-dark.png", fullPage: true });
    // The app scrolls inside <main>: capture the lower cards too.
    await page.getByTestId("mesh-card").scrollIntoViewIfNeeded();
    await page.screenshot({ path: "tests/screenshots/dashboard-overview-dark-lower.png" });
  });

  test("pending change shows on the dashboard and confirms from there", async ({ page }) => {
    const mocks = await mockDashboard(page, "full");
    await openDashboard(page);

    const card = page.getByTestId("pending-card");
    await expect(card.getByTestId("pending-title")).toHaveText(PENDING_CHANGE_TITLE, { timeout: 15000 });
    await expect(card.getByTestId("pending-countdown")).toHaveText(/^\d:\d\d$/);
    // Same change in the global banner.
    await expect(page.getByTestId("change-banner")).toHaveAttribute("data-state", "pending");

    await card.getByRole("button", { name: "Diff" }).click();
    await expect(page.getByRole("dialog")).toContainText("enabled");
    await page.keyboard.press("Escape");

    await card.getByRole("button", { name: "Confirm" }).click();
    await expect(page.getByTestId("change-banner")).toHaveAttribute("data-state", "confirmed", { timeout: 15000 });
    await expect(card.getByTestId("pending-none")).toBeVisible();
    expect(mocks.confirms).toEqual(["chg-pending"]);
    await page.screenshot({ path: "tests/screenshots/dashboard-pending-confirmed.png", fullPage: true });
  });

  test("absent modules show empty states, never fake data", async ({ page }) => {
    await mockDashboard(page, "absent");
    await openDashboard(page);

    const gw = tile(page, "gateway");
    await expect(gw.getByTestId("module-tile-status")).toHaveText("not configured", { timeout: 15000 });
    await expect(gw.getByTestId("module-tile-empty")).toContainText("Gateway not configured");
    expect(await gw.getAttribute("href")).toBeNull();
    await expect(tile(page, "wifi").getByTestId("module-tile-status")).toHaveText("not configured");
    await expect(tile(page, "fleet").getByTestId("module-tile-status")).toHaveText("no agents");

    await expect(page.getByTestId("wan-empty")).toBeVisible();
    await expect(page.getByTestId("dns-empty")).toBeVisible();
    await expect(page.getByTestId("dhcp-empty")).toBeVisible();
    await expect(page.getByTestId("ingress-empty")).toBeVisible();
    await expect(page.getByTestId("mesh-empty")).toContainText("Mesh not configured");
    await expect(page.getByTestId("pending-none")).toBeVisible();
    await expect(page.getByTestId("decisions-none")).toBeVisible();
    await expect(page.getByTestId("alerts-none")).toBeVisible();
    await expect(page.getByTestId("changes-none")).toBeVisible();
    await expect(page.locator('[data-kpi="gateway"]')).toContainText("not configured");

    // No numbers that only a Gateway could provide.
    await expect(page.getByTestId("wan-ip")).toHaveCount(0);
    await expect(page.getByTestId("dhcp-pool")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/dashboard-empty-states.png", fullPage: true });
  });

  test("a solved alert keeps no colour of a problem, on the dashboard and in the bell", async ({ page }) => {
    await mockDashboard(page, "full");
    const alert = {
      id: "s1", type: "device_offline", device_id: null, agent_id: null, message: "E2E problem that is over", details: null, is_read: false,
      severity: "CRITICAL", acknowledged_at: null, acknowledged_by: null, created_at: new Date().toISOString(), resolved_at: new Date().toISOString(),
    };
    await page.route("**/api/v1/alerts?limit=*", (r) =>
      r.fulfill({ json: [alert, { ...alert, id: "s2", message: "E2E open problem", resolved_at: null }] }));
    await openDashboard(page);
    const rows = page.getByTestId("alert-row");
    await expect(rows.filter({ hasText: "problem that is over" })).toContainText("solved");
    await expect(rows.filter({ hasText: "problem that is over" })).toHaveAttribute("data-severity", "solved");
    await expect(rows.filter({ hasText: "open problem" })).toHaveAttribute("data-severity", "critical");
    await expect(rows.filter({ hasText: "open problem" })).not.toContainText("solved");
    await page.getByRole("button", { name: "Notifications" }).click();
    await expect(page.getByTestId("bell-alert-severity")).toHaveText(["SOLVED", "CRITICAL"]);
    await page.screenshot({ path: "tests/screenshots/dashboard-solved-alert.png" });
  });

  test("tiles and decisions link to their modules", async ({ page }) => {
    await mockDashboard(page, "full", { pending: false });
    await openDashboard(page);

    await expect(tile(page, "wifi")).toHaveAttribute("href", /\/wifi\/?$/);
    await expect(tile(page, "fleet")).toHaveAttribute("href", /\/agents\/?$/);

    await tile(page, "ingress").click();
    await expect(page).toHaveURL(/\/caddy\/?$/);

    await openDashboard(page);
    await page.getByTestId("decisions-card").getByRole("link", { name: /certificate expires/ }).click();
    await expect(page).toHaveURL(/\/certificates\/?$/);

    await openDashboard(page);
    await page.getByTestId("changes-card").getByRole("link", { name: "All" }).click();
    await expect(page).toHaveURL(/\/changes\/?$/);
  });

  test("light theme", async ({ page }) => {
    await mockDashboard(page, "full");
    await openDashboard(page);
    await expect(tile(page, "gateway").getByTestId("module-tile-status")).toHaveText("in sync", { timeout: 15000 });
    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveClass(/\blight\b/);
    await expect(page.getByTestId("wan-card")).toHaveCSS("background-color", "rgb(255, 255, 255)");
    await expect(page.getByTestId("dashboard-title")).toHaveCSS("color", "rgb(10, 22, 48)");
    await page.screenshot({ path: "tests/screenshots/dashboard-overview-light.png", fullPage: true });
  });
});
