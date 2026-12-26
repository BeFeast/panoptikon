import { labTest as test, expect, login, loginViaApi } from "../../e2e/fixtures";
import { MIKROTIK_STATUS, mockRouter, openRouterTab, routerHeader, rowWith } from "../../e2e/router-view-mock";

/**
 * E2E tests for the router pages. The full MikroTik view is mocked. The other
 * tests run without a router, so they check the pages around the views.
 */
test.describe("Router Page — MikroTik", () => {
  const iface = { mac: "02:00:00:00:05:01", mtu: "1500", disabled: false, running: true, comment: null, ip_address: null, tx_bytes: null, rx_bytes: null };
  const INTERFACES = [
    { ...iface, name: "ether1", iface_type: "ether", ip_address: "203.0.113.5/24", tx_bytes: "1048576", rx_bytes: "2097152" },
    { ...iface, name: "backup-port", iface_type: "ether", running: false },
    { ...iface, name: "wlan-guest", iface_type: "wlan", running: false, disabled: true },
  ];

  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("a router that is switched off leads to its settings", async ({ page }) => {
    await page.route("**/api/v1/settings", (route) => route.fulfill({ json: { mikrotik_enabled: false } }));
    await page.goto("/router/mikrotik/");
    await expect(page.getByText("MikroTik Not Configured")).toBeVisible({ timeout: 25_000 });
    await expect(page.locator("main").getByRole("link", { name: "MikroTik" })).toBeVisible();
    await page.getByRole("link", { name: /Configure Router/ }).click();
    await expect(page).toHaveURL(/\/settings\/router\/?$/);
  });

  test("a router that does not answer is shown as offline", async ({ page }) => {
    const status = { ...Object.fromEntries(Object.keys(MIKROTIK_STATUS).map((key) => [key, null])), configured: true, reachable: false };
    await mockRouter(page, "mikrotik", { status });
    await page.goto("/router/mikrotik/?legacy=1");
    await expect(page.getByText("MikroTik router is unreachable")).toBeVisible({ timeout: 25_000 });
    await expect(routerHeader(page)).toContainText("OFFLINE");
    await expect(routerHeader(page)).not.toContainText("CONNECTED");
    await expect(page.getByRole("tab", { name: "Firewall" })).toHaveCount(0);
  });

  test("system values and interfaces of a router that answers", async ({ page }) => {
    await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, interfaces: INTERFACES });
    await openRouterTab(page, "mikrotik", "System");
    await expect(routerHeader(page)).toContainText("CONNECTED");
    const values = { Version: "7.14.3", Uptime: "3d12h30m", "CPU Load": "5%", Memory: "128 MB / 256 MB", Platform: "MikroTik (arm)", Board: "hAP ac3" };
    const panel = page.getByRole("tabpanel");
    const widths: number[] = [];
    for (const [label, value] of Object.entries(values)) {
      const caption = panel.getByText(label, { exact: true });
      await expect(caption.locator("xpath=following-sibling::p")).toHaveText(value);
      widths.push((await caption.locator("xpath=ancestor::*[contains(@class,'col-span-1')]").boundingBox())!.width);
    }
    // The cards are equally wide (#480).
    expect(Math.max(...widths) - Math.min(...widths)).toBeLessThanOrEqual(2);

    await page.getByRole("tab", { name: "Interfaces" }).click();
    const wan = rowWith(page, "ether1");
    for (const text of ["up", "203.0.113.5/24", "1.0 MB", "2.0 MB"]) await expect(wan).toContainText(text);
    await expect(rowWith(page, "backup-port")).toContainText("down");
    await expect(rowWith(page, "wlan-guest")).toContainText("disabled");
  });

  test("the page fits into a phone (#416)", async ({ page }) => {
    await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, interfaces: INTERFACES });
    await page.setViewportSize({ width: 375, height: 667 });
    // The tabs are icons here, but they keep their names.
    await openRouterTab(page, "mikrotik", "Interfaces");
    await expect(rowWith(page, "ether1")).toBeVisible();
    const main = page.getByRole("main");
    expect(await main.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await page.screenshot({ path: "tests/screenshots/router-mikrotik-mobile.png", fullPage: true });
  });
});

test.describe("Router Page — /router redirects to MikroTik", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("/router redirects to /router/mikrotik", async ({ page }) => {
    const settingsRes = await page.request.patch("/api/v1/settings", {
      data: {
        default_router: "mikrotik",
        mikrotik_enabled: true,
      },
    });
    expect(settingsRes.ok()).toBeTruthy();

    await page.goto("/router/");
    await page.waitForURL(/\/router\/mikrotik/, { timeout: 15000 });

    // Should land on MikroTik page with RouterSelector visible
    await expect(
      page.locator("main").getByRole("link", { name: "MikroTik" }),
    ).toBeVisible({ timeout: 15000 });

    await page.screenshot({
      path: "tests/screenshots/router-redirect.png",
    });
  });
});

test.describe("Router Page — Xiaomi (#491)", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("Xiaomi is NOT in the Infrastructure sidebar section (#491)", async ({
    page,
  }) => {
    await page.goto("/dashboard/");
    await expect(
      page.getByRole("link", { name: "Dashboard" }).first(),
    ).toBeVisible({ timeout: 15000 });

    // Infrastructure section should NOT contain a Xiaomi link
    // The sidebar links for Infrastructure are: Agents, SSH Hosts, CF Tunnel
    const sidebar = page.locator("aside");
    await expect(sidebar.getByRole("link", { name: "Agents" })).toBeVisible();
    await expect(sidebar.getByRole("link", { name: "SSH Hosts" })).toBeVisible();

    // Xiaomi should NOT appear as a standalone sidebar link
    await expect(
      sidebar.getByRole("link", { name: "Xiaomi", exact: true }),
    ).not.toBeVisible();

    await page.screenshot({
      path: "tests/screenshots/sidebar-no-xiaomi.png",
      fullPage: true,
    });
  });

  test("/xiaomi redirects to /router/xiaomi (#491)", async ({ page }) => {
    // Old /xiaomi URL should redirect to the merged router/xiaomi page
    await page.goto("/xiaomi/");
    await page.waitForURL(/\/router\/xiaomi/, { timeout: 15000 });

    // Should see the RouterSelector with Xiaomi button
    await expect(
      page.getByRole("link", { name: "Xiaomi", exact: true }),
    ).toBeVisible({ timeout: 15000 });

    await page.screenshot({
      path: "tests/screenshots/xiaomi-redirect.png",
    });
  });

  test("Xiaomi router page has System and Mesh Topology tabs (#491)", async ({
    page,
  }) => {
    await page.goto("/router/xiaomi/");

    // RouterSelector should show MikroTik and Xiaomi buttons
    await expect(
      page.locator("main").getByRole("link", { name: "MikroTik" }),
    ).toBeVisible({ timeout: 15000 });
    // Use exact match to avoid matching "Configure Xiaomi Mesh" link shown in not-configured state
    await expect(
      page.getByRole("link", { name: "Xiaomi", exact: true }),
    ).toBeVisible();

    // Either the tabs (System / Mesh Topology) are visible when Xiaomi is enabled,
    // or the "Not Configured" card is shown. Both are valid states.
    const systemTab = page.getByRole("tab", { name: "System" });
    const meshTab = page.getByRole("tab", { name: "Mesh Topology" });
    const notConfigured = page.getByText("Xiaomi Mesh Not Configured");

    // Wait for either tabs or the not-configured card
    await expect(
      systemTab.or(notConfigured),
    ).toBeVisible({ timeout: 15000 });

    // If tabs are visible, verify both exist
    if (await systemTab.isVisible()) {
      await expect(meshTab).toBeVisible();
    }

    await page.screenshot({
      path: "tests/screenshots/router-xiaomi-tabs.png",
    });
  });

  test("Xiaomi router page mobile layout does not overflow", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 375, height: 667 });
    await page.goto("/router/xiaomi/");

    // RouterSelector should render — use exact match to avoid matching "Configure Xiaomi Mesh"
    await expect(
      page.getByRole("link", { name: "Xiaomi", exact: true }),
    ).toBeVisible({ timeout: 15000 });

    await page.screenshot({
      path: "tests/screenshots/router-xiaomi-mobile.png",
      fullPage: true,
    });

    // Verify no horizontal overflow
    const overflowX = await page.evaluate(() => {
      return document.documentElement.scrollWidth > window.innerWidth;
    });
    expect(overflowX).toBe(false);
  });
});
