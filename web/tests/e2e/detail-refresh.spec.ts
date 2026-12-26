import type { Page, Route } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * The detail pages load again every 15 s. One failed load must not take the
 * page away, and the page must say that its data is older (#1080).
 */

const REFRESH_MS = 15_000;
const seen = new Date().toISOString();
/** The time the page starts with. Playwright's clock keeps the refreshes in the same minute. */
const START = new Date(2026, 5, 15, 14, 5, 0);
const note = (page: Page) => page.getByText(/^Could not refresh/);
const startTime = (page: Page) =>
  page.evaluate((t) => new Date(t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }), START.getTime());

/** Opens a page with the clock at START. Only the test moves the clock on. */
async function openAtStart(page: Page, url: string) {
  await page.clock.install({ time: START });
  await page.clock.pauseAt(START.getTime() + 1_000);
  await page.goto(url);
}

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
  await openAtStart(page, url);
  await expect(page.getByText(before)).toBeVisible({ timeout: 15_000 });
  await expect(note(page)).toHaveCount(0);

  // A failed refresh keeps the data. The page has to handle the answer before it is checked.
  data.failing = true;
  const answered = page.waitForResponse((r) => r.status() === 503);
  await page.clock.runFor(REFRESH_MS);
  await (await answered).finished();
  await expect.poll(() => data.failed).toBeGreaterThan(0);
  await page.clock.runFor(1_000);
  await expect(page.getByText(before)).toBeVisible();
  await expect(note(page)).toHaveText(`Could not refresh. Showing data from ${await startTime(page)}.`);
  await expect(error).toHaveCount(0);

  // The next good refresh shows the new data and takes the note away.
  data.failing = false;
  change();
  await page.clock.runFor(REFRESH_MS);
  await expect(page.getByText(after)).toBeVisible();
  await expect(page.getByText(before)).toHaveCount(0);
  await expect(note(page)).toHaveCount(0);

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

  test("asset, when only the port scan cannot be refreshed", async ({ page }) => {
    const scan = source(() => ({ device_id: "e2e-refresh-asset", scanned_at: seen, ports: [{ port: 8443, protocol: "tcp", state: "open", service: "https-alt" }] }));
    await page.route("**/api/v1/devices/e2e-refresh-asset", (route) => route.fulfill({ json: device("In the left rack") }));
    await page.route("**/api/v1/devices/e2e-refresh-asset/sysinfo", (route) => route.fulfill({ json: null }));
    await page.route("**/api/v1/devices/e2e-refresh-asset/scan", scan.answer);
    // This part never loaded, so there is no older data to warn about.
    await page.route("**/api/v1/ssh-targets", (route) => route.fulfill({ status: 403, json: { message: "not allowed" } }));
    await openAtStart(page, "/assets/detail?id=e2e-refresh-asset");
    await expect(page.getByText("8443")).toBeVisible({ timeout: 15_000 });
    await expect(note(page)).toHaveCount(0);

    scan.failing = true;
    await page.clock.runFor(REFRESH_MS);
    await expect(note(page)).toHaveText(`Could not refresh everything. Some data is from ${await startTime(page)}.`);
    await expect(page.getByText("8443")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/asset-detail-refresh-note.png" });
    scan.failing = false;
    await page.clock.runFor(REFRESH_MS);
    await expect(note(page)).toHaveCount(0);
  });
});
