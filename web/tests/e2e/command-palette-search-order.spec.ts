import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/** Found entities come before the fixed actions and pages (#652). */
const headings = (page: Page) => page.locator("[cmdk-group-heading]");

test.describe("Command palette order", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    await page.route("**/api/v1/search?*", (route) => route.fulfill({
      json: {
        devices: [{ id: "d1", ip_address: "192.0.2.10", hostname: "core-switch", name: "Core switch", mac_address: "02:00:00:00:00:10", vendor: null, is_online: true }],
        agents: [{ id: "a1", name: "core-agent", hostname: null, is_online: true }],
        alerts: [],
        ssh_targets: [{ id: "s1", name: "core-ssh", host: "192.0.2.20", username: "ops", is_online: true }],
        assets: [{ id: "x1", name: "Core rack", asset_type: "other", location: null, serial_number: null }],
      },
    }));
    await page.goto("/agents/");
    await expect(page.getByRole("heading", { name: "Agents", level: 1 })).toBeVisible({ timeout: 15_000 });
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("dialog", { name: "Command palette" })).toBeVisible();
  });

  test("without a query it offers actions, then pages", async ({ page }) => {
    await expect(headings(page)).toHaveText(["Actions", "Pages"]);
    await expect(page.getByRole("option", { name: "Scan Now" })).toBeVisible();
    await expect(page.getByRole("option", { name: "Dashboard" })).toBeAttached();
    await page.screenshot({ path: "tests/screenshots/command-palette-idle-order.png" });
  });

  test("a query puts what it found first", async ({ page }) => {
    await page.getByRole("combobox").fill("core");
    await expect(headings(page)).toHaveText(["Devices", "Agents", "SSH Hosts", "Assets", "Actions", "Pages"]);
    await expect(page.getByRole("option").first()).toContainText("Core switch");
    await page.screenshot({ path: "tests/screenshots/command-palette-search-order-devices.png" });
  });
});
