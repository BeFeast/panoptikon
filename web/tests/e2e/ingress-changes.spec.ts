import { test, expect, login } from "../../e2e/fixtures";
import { applyFromDialog, changeBanner, confirmFromBanner, waitForNoPendingChange, searchHosts } from "../../e2e/changes";
import type { APIRequestContext, Page } from "@playwright/test";
import type { Change, PendingResponse } from "../../src/lib/changes";

/**
 * Ingress change workflow on the Hosts list: plan → Apply dialog → global
 * banner with countdown → Confirm / Roll back / server-side auto-rollback.
 * One change can be pending at a time, so this file runs serially.
 */
test.describe.configure({ mode: "serial" });

async function createHosts(page: Page, tag: string, n: number): Promise<{ id: string; domain: string }[]> {
  const out = [];
  for (let i = 0; i < n; i++) {
    const domain = `chg-${tag}-${i}.example.com`;
    const r = await page.request.post("/api/v1/caddy/proxy-hosts", {
      data: { domain, forward_host: "10.0.0.40", forward_port: 8080 + i, forward_scheme: "http", tls_enabled: false, tags: [tag] },
    });
    expect(r.ok(), await r.text()).toBeTruthy();
    out.push({ id: (await r.json()).id as string, domain });
  }
  return out;
}

async function hostEnabled(page: Page, id: string): Promise<boolean> {
  const r = await page.request.get(`/api/v1/caddy/proxy-hosts/${id}`);
  return (await r.json()).enabled as boolean;
}

async function openFiltered(page: Page, tag: string) {
  await page.goto("/caddy/");
  await expect(page.getByRole("heading", { name: "Hosts", level: 1 })).toBeVisible({ timeout: 15000 });
  await searchHosts(page, tag);
}

async function selectAndDisable(page: Page, domains: string[]) {
  for (const d of domains) await page.getByRole("checkbox", { name: `Select ${d}` }).check();
  await page.getByTestId("bulk-bar").getByRole("button", { name: "Disable" }).click();
}

async function applyWithDeadline(page: Page, seconds: number): Promise<Change> {
  const endpoint = "**/api/v1/ingress/changes";
  const dialog = page.getByTestId("apply-change-dialog");
  await expect(dialog).toBeVisible();
  await page.route(endpoint, async (route) => {
    const body = route.request().postDataJSON();
    body.confirm_timeout_secs = seconds;
    await route.continue({ postData: JSON.stringify(body) });
  }, { times: 1 });
  const [response] = await Promise.all([
    page.waitForResponse((r) => r.url().endsWith("/api/v1/ingress/changes")
      && r.request().method() === "POST" && r.request().postDataJSON()?.dry_run === false),
    dialog.getByRole("button", { name: "Apply", exact: true }).click(),
  ]);
  expect(response.ok(), await response.text()).toBeTruthy();
  const { change } = await response.json() as { change: Change };
  expect(change).toMatchObject({ status: "pending", confirm_timeout_secs: seconds });
  return change;
}

async function expectTimerRollback(request: APIRequestContext, change: Change) {
  await expect.poll(async () => {
    const response = await request.get(`/api/v1/changes/${change.id}`);
    return response.ok() ? await response.json() : { httpStatus: response.status() };
  }, { timeout: change.confirm_timeout_secs * 1_000 + 30_000 }).toMatchObject({
    status: "rolled_back",
    resolved_by: "timer",
    result: expect.stringContaining(`not confirmed within ${change.confirm_timeout_secs} s`),
  });
}

test.describe("Ingress change workflow", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("bulk disable: diff, apply, banner countdown, confirm, reload", async ({ page }) => {
    test.setTimeout(240_000);
    const tag = `bulk${Date.now()}`;
    const hosts = await createHosts(page, tag, 2);
    await waitForNoPendingChange(page);
    await openFiltered(page, tag);
    await expect(page.getByTestId("host-row")).toHaveCount(2, { timeout: 15000 });

    await selectAndDisable(page, hosts.map((h) => h.domain));
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 15000 });
    await expect(dialog.getByRole("heading", { name: "Disable 2 hosts" })).toBeVisible();
    await expect(dialog.getByTestId("change-fields")).toContainText(hosts[0].domain);
    await expect(dialog.getByTestId("change-fields")).toContainText("Enabled");
    await expect(dialog).toContainText("within 2 min");
    await page.screenshot({ path: "tests/screenshots/ingress-bulk-apply-dialog.png" });

    await applyFromDialog(page);
    const banner = changeBanner(page);
    await expect(banner.getByTestId("change-title")).toHaveText("Disable 2 hosts");
    await expect(banner.getByTestId("change-status")).toHaveText("applied, awaiting confirm");
    await expect(banner.getByTestId("change-countdown")).toHaveText(/^[12]:\d\d$/);
    await expect(banner.locator('[data-step="validate"]')).toHaveAttribute("data-state", "ok");
    await expect(banner.locator('[data-step="confirm"]')).toHaveAttribute("data-state", "active");
    await expect(page.getByTestId("pending-change-pill")).toBeVisible();
    await expect(page.getByTestId("row-pending")).toHaveCount(2);
    await expect(page.getByTestId("module-status")).toHaveAttribute("data-status", "awaiting_confirm");
    await page.screenshot({ path: "tests/screenshots/ingress-bulk-pending.png" });

    // Diff from the banner shows the same fields.
    await banner.getByRole("button", { name: "Diff" }).click();
    await expect(page.getByRole("dialog").getByTestId("change-fields")).toContainText(hosts[1].domain);
    await page.keyboard.press("Escape");

    await confirmFromBanner(page);
    await expect(page.getByTestId("pending-change-pill")).toHaveCount(0);
    expect(await hostEnabled(page, hosts[0].id)).toBe(false);
    await page.screenshot({ path: "tests/screenshots/ingress-bulk-confirmed.png" });

    // Save → reload: still disabled, listed under the Disabled chip.
    await page.reload();
    await searchHosts(page, tag);
    await page.getByTestId("chip-disabled").click();
    await expect(page.getByTestId("host-row")).toHaveCount(2, { timeout: 15000 });
    for (const row of await page.getByTestId("host-row").all()) {
      await expect(row.getByTestId("health-cell")).toHaveAttribute("data-state", "disabled");
    }
    // The change is in the feed.
    const feed = await (await page.request.get("/api/v1/changes?module=ingress&limit=5")).json();
    expect(feed.some((c: { title: string; status: string }) => c.title === "Disable 2 hosts" && c.status === "confirmed")).toBe(true);
  });

  test("auto-rollback after the deadline runs on the server, even with the page closed", async ({ page, context }) => {
    test.setTimeout(240_000);
    const tag = `auto${Date.now()}`;
    const [host] = await createHosts(page, tag, 1);
    await openFiltered(page, tag);
    await waitForNoPendingChange(page);
    await selectAndDisable(page, [host.domain]);
    const firstChange = await applyWithDeadline(page, 15);
    expect(await hostEnabled(page, host.id)).toBe(false);

    // Close the page: nobody can confirm, the server timer must roll back.
    await page.close();
    await expectTimerRollback(context.request, firstChange);
    const probe = await context.newPage();
    expect(await hostEnabled(probe, host.id)).toBe(true);

    // Keep the global banner on this host while other Playwright workers
    // start and resolve their own changes. This host's state stays server-backed.
    await probe.route("**/api/v1/changes/pending", async (route) => {
      const response = await route.fetch();
      if (response.ok()) {
        const pending = await response.json() as PendingResponse;
        if (pending.change && !pending.change.host_ids.includes(host.id)) {
          await route.fulfill({ response, json: { ...pending, change: null } });
          return;
        }
      }
      await route.fulfill({ response });
    });
    await openFiltered(probe, tag);
    await waitForNoPendingChange(probe);
    await selectAndDisable(probe, [host.domain]);
    const secondChange = await applyWithDeadline(probe, 8);
    const ownBanner = changeBanner(probe).and(probe.locator(`[data-change-id="${secondChange.id}"]`));
    await expectTimerRollback(probe.request, secondChange);
    await expect(ownBanner.getByTestId("change-status")).toHaveText("rolled back automatically", { timeout: 15_000 });
    await expect(ownBanner.getByTestId("change-result")).toContainText(`not confirmed within ${secondChange.confirm_timeout_secs} s`);
    await expect(ownBanner.locator('[data-step="rollback"]')).toHaveAttribute("data-state", "ok");
    await probe.screenshot({ path: "tests/screenshots/ingress-auto-rolled-back.png" });
    await probe.reload();
    await searchHosts(probe, tag);
    await expect(probe.getByTestId("host-row").getByTestId("health-cell")).not.toHaveAttribute("data-state", "disabled");
  });

  test("one change at a time; manual roll back restores the hosts", async ({ page }) => {
    test.setTimeout(240_000);
    const tag = `manual${Date.now()}`;
    const hosts = await createHosts(page, tag, 2);
    await waitForNoPendingChange(page);
    await openFiltered(page, tag);
    await selectAndDisable(page, [hosts[0].domain]);
    await applyFromDialog(page);

    // While it is pending, bulk actions are blocked and the API refuses a second change.
    await page.getByRole("checkbox", { name: `Select ${hosts[1].domain}` }).check();
    await expect(page.getByTestId("bulk-bar").getByRole("button", { name: "Disable" })).toBeDisabled();
    const second = await page.request.post("/api/v1/ingress/changes", {
      data: { op: "toggle", ids: [hosts[1].id], enabled: false },
    });
    expect(second.status()).toBe(409);
    expect((await second.json()).message).toContain("another change is pending");

    await changeBanner(page).getByRole("button", { name: "Roll back" }).click();
    await expect(changeBanner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 15000 });
    await expect(changeBanner(page).getByTestId("change-status")).toHaveText("rolled back manually");
    expect(await hostEnabled(page, hosts[0].id)).toBe(true);
    expect(await hostEnabled(page, hosts[1].id)).toBe(true);
    await page.screenshot({ path: "tests/screenshots/ingress-manual-rollback.png" });
    await changeBanner(page).getByRole("button", { name: "Dismiss" }).click();
    await expect(changeBanner(page)).toHaveCount(0);
  });
});
