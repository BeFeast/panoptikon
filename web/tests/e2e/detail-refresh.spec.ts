import type { Page, Route } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/** The detail pages load again every 15 s; one failed load must not take the page away (#1080). */

const REFRESH_MS = 15_000;
const seen = new Date().toISOString();

const agent = (hostname: string) => ({
  id: "e2e-refresh-agent", name: "refresh-agent", hostname, os_name: "Debian", os_version: "13", platform: "linux",
  version: "1.0.0", is_online: true, last_report_at: seen, created_at: seen,
});
const device = (notes: string) => ({
  id: "e2e-refresh-asset", mac: "02:00:00:00:02:01", hostname: "refresh-asset", name: null, vendor: "E2E Works",
  icon: "device", notes, is_favorite: false, is_known: true, is_online: true, first_seen_at: seen, last_seen_at: seen,
  ips: ["192.0.2.21"],
});

/** Answers with `body()` until `failing` is set; counts the failed answers. */
function source(body: () => object) {
  const state = {
    failing: false,
    failed: 0,
    answer: async (route: Route) => {
      if (!state.failing) return route.fulfill({ json: body() });
      await route.fulfill({ status: 503, json: { code: "service_unavailable", message: "Controller is restarting" } });
      state.failed += 1;
    },
  };
  return state;
}

async function failedRefreshThenGoodOne(
  page: Page,
  url: string,
  data: ReturnType<typeof source>,
  change: () => void,
  before: string,
  after: string,
  screenshot: string,
) {
  const error = page.getByText("Something went wrong");
  await page.clock.install();
  await page.goto(url);
  await expect(page.getByText(before)).toBeVisible({ timeout: 15_000 });

  // A failed refresh keeps the data. The page has to handle the answer before it is checked.
  data.failing = true;
  const answered = page.waitForResponse((r) => r.status() === 503);
  await page.clock.runFor(REFRESH_MS);
  await (await answered).finished();
  await expect.poll(() => data.failed).toBeGreaterThan(0);
  await page.clock.runFor(1_000);
  await expect(page.getByText(before)).toBeVisible();
  await expect(error).toHaveCount(0);

  // The next good refresh shows the new data.
  data.failing = false;
  change();
  await page.clock.runFor(REFRESH_MS);
  await expect(page.getByText(after)).toBeVisible();
  await expect(page.getByText(before)).toHaveCount(0);

  // A failed first load offers "Try again".
  data.failing = true;
  await page.reload();
  await expect(error).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Controller is restarting")).toBeVisible();
  await page.screenshot({ path: screenshot });
  data.failing = false;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByText(after)).toBeVisible();
  await expect(error).toHaveCount(0);
}

test.describe("Detail pages after a failed refresh", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("agent", async ({ page }) => {
    let hostname = "before.example.com";
    const data = source(() => agent(hostname));
    await page.route("**/api/v1/agents/e2e-refresh-agent", data.answer);
    await page.route("**/api/v1/agents/e2e-refresh-agent/reports*", (route) => route.fulfill({ json: [] }));
    await failedRefreshThenGoodOne(
      page, "/agents/detail?id=e2e-refresh-agent", data, () => { hostname = "after.example.com"; },
      "before.example.com", "after.example.com", "tests/screenshots/agent-detail-load-error.png",
    );
  });

  test("asset", async ({ page }) => {
    let notes = "In the left rack";
    const data = source(() => device(notes));
    await page.route("**/api/v1/devices/e2e-refresh-asset", data.answer);
    await page.route("**/api/v1/devices/e2e-refresh-asset/*", (route) => route.fulfill({ json: null }));
    await page.route("**/api/v1/ssh-targets", (route) => route.fulfill({ json: [] }));
    await failedRefreshThenGoodOne(
      page, "/assets/detail?id=e2e-refresh-asset", data, () => { notes = "In the right rack"; },
      "In the left rack", "In the right rack", "tests/screenshots/asset-detail-load-error.png",
    );
  });
});
