import { test, expect, login } from "../../e2e/fixtures";
import { applyFromDialog, changeBanner, confirmFromBanner, waitForNoPendingChange, searchHosts } from "../../e2e/changes";
import type { Page } from "@playwright/test";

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
    await waitForNoPendingChange(page);
    // Shorten the 2-minute window for the test (the API accepts 5..600 s).
    await page.route("**/api/v1/ingress/changes", async (route) => {
      const body = route.request().postDataJSON();
      if (body && body.dry_run === false) body.confirm_timeout_secs = 8;
      await route.continue({ postData: JSON.stringify(body) });
    });
    await openFiltered(page, tag);
    await selectAndDisable(page, [host.domain]);
    await applyFromDialog(page);
    await expect(changeBanner(page).getByTestId("change-countdown")).toHaveText(/^0:0\d$/);
    expect(await hostEnabled(page, host.id)).toBe(false);

    // Close the page: nobody can confirm, the server timer must roll back.
    const pendingId = await changeBanner(page).getAttribute("data-change-id");
    await page.close();
    const probe = await context.newPage();
    await expect
      .poll(async () => (await (await probe.request.get(`/api/v1/changes/${pendingId}`)).json()).status, {
        timeout: 30_000,
        intervals: [1000],
      })
      .toBe("rolled_back");
    const change = await (await probe.request.get(`/api/v1/changes/${pendingId}`)).json();
    expect(change.resolved_by).toBe("timer");
    expect(change.result).toContain("not confirmed within 8 s");
    expect(await hostEnabled(probe, host.id)).toBe(true);

    // A tab that stays open sees the rollback in the banner.
    await waitForNoPendingChange(probe);
    await probe.route("**/api/v1/ingress/changes", async (route) => {
      const body = route.request().postDataJSON();
      if (body && body.dry_run === false) body.confirm_timeout_secs = 6;
      await route.continue({ postData: JSON.stringify(body) });
    });
    await openFiltered(probe, tag);
    await selectAndDisable(probe, [host.domain]);
    await applyFromDialog(probe);
    await expect(changeBanner(probe)).toHaveAttribute("data-state", "rolled_back", { timeout: 30_000 });
    await expect(changeBanner(probe).getByTestId("change-status")).toHaveText("rolled back automatically");
    await expect(changeBanner(probe).getByTestId("change-result")).toContainText("not confirmed within 6 s");
    await expect(changeBanner(probe).locator('[data-step="rollback"]')).toHaveAttribute("data-state", "ok");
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
