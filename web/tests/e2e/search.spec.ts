import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/** Search field of the sidebar. Opening a found device is in devices.spec.ts. */
const FOUND = {
  devices: [{ id: "d1", ip_address: "192.0.2.10", hostname: "core-switch", name: null, mac_address: "02:00:00:00:00:10", vendor: null, is_online: true }],
  agents: [{ id: "a1", name: "build", hostname: "build-host", is_online: true }],
  alerts: [],
  ssh_targets: [{ id: "s1", name: "backup", host: "192.0.2.20", username: "ops", is_online: true }],
  assets: [{ id: "x1", name: "Core rack", asset_type: "other", location: null, serial_number: null }],
};

const field = (page: Page) => page.getByRole("complementary").first().getByPlaceholder("Search");
const noResults = (page: Page) => page.getByText(/^No results for/);

test.describe("Sidebar search", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("the server answers with every kind of result; no match is said", async ({ page }) => {
    await page.goto("/agents/");
    const query = `none-${Date.now()}`;
    const answer = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/search");
    await field(page).fill(query);
    const response = await answer;
    expect(response.status()).toBe(200);
    expect(await response.json()).toEqual({ devices: [], agents: [], alerts: [], ssh_targets: [], assets: [] });
    await expect(noResults(page)).toContainText(query);
    await page.screenshot({ path: "tests/screenshots/search-no-results.png" });

    await page.keyboard.press("Escape");
    await expect(noResults(page)).toHaveCount(0);
  });

  test("one character does not search", async ({ page }) => {
    const queries: (string | null)[] = [];
    await page.route("**/api/v1/search?*", (route) => {
      queries.push(new URL(route.request().url()).searchParams.get("q"));
      return route.fulfill({ json: { devices: [], agents: [], alerts: [], ssh_targets: [], assets: [] } });
    });
    await page.goto("/agents/");
    await expect(field(page)).toBeVisible({ timeout: 15_000 });

    // The search waits for a pause in typing; the clock makes that pause.
    await page.clock.install();
    await field(page).fill("a");
    await page.clock.runFor(2_000);
    expect(queries).toEqual([]);
    await expect(noResults(page)).toHaveCount(0);

    await field(page).fill("ab");
    await page.clock.runFor(2_000);
    await expect(noResults(page)).toBeVisible();
    expect(queries).toEqual(["ab"]);
  });

  test("results are grouped, and the keyboard opens one", async ({ page }) => {
    await page.route("**/api/v1/search?*", (route) => route.fulfill({ json: FOUND }));
    await page.goto("/settings/");
    const sidebar = page.getByRole("complementary").first();
    await field(page).fill("core");
    for (const name of ["192.0.2.10", "build-host", "ops@192.0.2.20", "Core rack"]) {
      await expect(sidebar.getByRole("button", { name, exact: true })).toBeVisible({ timeout: 15_000 });
    }
    await page.screenshot({ path: "tests/screenshots/search-results.png" });

    // Device, then agent.
    await page.keyboard.press("ArrowDown");
    await page.keyboard.press("ArrowDown");
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\/agents\/?$/, { timeout: 15_000 });
  });
});
