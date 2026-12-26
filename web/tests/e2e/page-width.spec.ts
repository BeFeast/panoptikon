import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * No page is wider than its window. The shell hides what sticks out instead of
 * scrolling, so the document never gets wider: measure the main area.
 */
const seen = new Date().toISOString();
const DEVICE = {
  id: "e2e-wide", mac: "02:00:00:00:00:10", name: null, vendor: "Example Networks International", icon: "device",
  hostname: "a-very-long-host-name-of-a-device-in-the-basement.example.com", notes: null, is_known: true,
  is_favorite: false, first_seen_at: seen, last_seen_at: seen, is_online: true, ips: ["192.0.2.10"],
};

const pages: { path: string; ready: (page: Page) => ReturnType<Page["getByText"]> }[] = [
  { path: "/dashboard/", ready: (page) => page.getByText("Needs a decision") },
  { path: "/devices/", ready: (page) => page.getByTestId("device-row") },
  { path: "/agents/", ready: (page) => page.getByText("No agents connected") },
  { path: "/settings/", ready: (page) => page.getByTestId("settings-footer") },
];

for (const width of [1280, 375]) {
  test(`pages fit into a ${width} px window`, async ({ page }) => {
    await loginViaApi(page);
    await page.route("**/api/v1/devices", (route) => route.fulfill({ json: [DEVICE] }));
    await page.route("**/api/v1/agents", (route) => route.fulfill({ json: [] }));
    await page.setViewportSize({ width, height: 800 });
    for (const { path, ready } of pages) {
      await page.goto(path);
      await expect(ready(page).first()).toBeVisible({ timeout: 15_000 });
      const excess = await page.getByRole("main").evaluate((main) => main.scrollWidth - main.clientWidth);
      await page.screenshot({ path: `tests/screenshots/page-width-${width}${path.replaceAll("/", "-")}.png` });
      expect.soft(excess, `${path} sticks out by ${excess} px`).toBeLessThanOrEqual(1);
    }
  });
}
