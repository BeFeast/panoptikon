import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";
import { applyFromDialog, changeBanner, confirmFromBanner, waitForNoPendingChange } from "../../e2e/changes";

/**
 * Reverse Proxy UI: list filters + keyboard, create → save → reload on the
 * host page and test before save. Undo from History: caddy-host-page.spec.ts.
 */
// The E2E server itself is a reachable upstream.
const PORT = new URL(process.env.PANOPTIKON_URL || "http://localhost:8080").port;

test.describe("Reverse Proxy UI", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("list filters, chips and keyboard shortcuts", async ({ page }) => {
    test.setTimeout(120_000);
    const ts = Date.now();
    const a = `rp-a-${ts}.example.com`;
    const b = `rp-b-${ts}.example.com`;
    await createCaddyHost(page, a, "192.0.2.11", "80", async (p) => {
      await p.locator("#tags").fill(`media-${ts}`);
    });
    await createCaddyHost(page, b, "192.0.2.12", "80");

    await page.goto("/caddy/");
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible({ timeout: 15000 });
    const search = page.getByPlaceholder("Domain, upstream, #id… ( / )");

    // "/" focuses the search box.
    await page.getByRole("heading", { name: "Hosts", level: 1 }).click();
    await page.keyboard.press("/");
    await expect(search).toBeFocused();
    // Search by upstream.
    await page.keyboard.type("192.0.2.12");
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toHaveCount(0);
    // Search by tag.
    await search.fill(`media-${ts}`);
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toHaveCount(0);
    await search.fill(`rp-`);

    // Chips: neither host is disabled; TLS filter "HTTP only" keeps both
    // (created without TLS by the helper's defaults or not) consistent with the TLS cell.
    await page.getByTestId("chip-disabled").click();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toHaveCount(0);
    await page.getByTestId("chip-all").click();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible();
    await expect(page.getByTestId("shown-count")).toContainText("shown");
    await page.screenshot({ path: "tests/screenshots/caddy-rp-filters.png", fullPage: true });

    // Selecting rows shows the bulk bar.
    await page.getByRole("checkbox", { name: `Select ${b}` }).check();
    await expect(page.getByTestId("bulk-bar")).toContainText("1 selected");
    await page.getByTestId("bulk-bar").getByRole("button", { name: "Clear" }).click();
    await expect(page.getByTestId("bulk-bar")).toHaveCount(0);

    // "n" opens the Add host page.
    await page.getByRole("heading", { name: "Hosts", level: 1 }).click();
    await page.keyboard.press("n");
    await expect(page).toHaveURL(/\/caddy\/new\/?$/);
    await expect(page.getByTestId("add-host-title")).toHaveText("Add host");
  });

  test("host page: test before save, create, reload", async ({ page }) => {
    test.setTimeout(90_000);
    const domain = `rp-new-${Date.now()}.example.com`;
    await page.goto("/caddy/host/");
    await page.locator("#domain").fill(domain);
    // Smart defaults for a public name: HTTPS + HSTS.
    await expect(page.locator("#tls-enabled")).toBeChecked();
    await expect(page.locator("#hsts")).toBeChecked();
    await page.locator("#forward-host").fill("127.0.0.1");
    await page.locator("#forward-port").fill(PORT);
    await page.getByRole("button", { name: "Test", exact: true }).click();
    await expect(page.getByTestId("test-valid")).toContainText("valid", { timeout: 30000 });
    await expect(page.getByTestId("test-upstream")).toContainText("reachable");
    await page.getByTestId("test-panel").locator("summary", { hasText: "Caddy route" }).click();
    await expect(page.getByTestId("test-route-diff")).toContainText(`127.0.0.1:${PORT}`);
    await page.screenshot({ path: "tests/screenshots/caddy-rp-test-before-save.png", fullPage: true });

    await waitForNoPendingChange(page);
    await page.getByRole("button", { name: "Create" }).click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 30000 });
    await expect(dialog.getByTestId("change-json-diff")).toContainText(domain);
    await expect(dialog).toContainText("2 min");
    await applyFromDialog(page);
    await expect(changeBanner(page).getByTestId("change-countdown")).toBeVisible();
    await confirmFromBanner(page);
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 30000 });
    await page.reload();
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15000 });
    await page.getByRole("tab", { name: "Edit" }).click();
    await expect(page.locator("#forward-host")).toHaveValue("127.0.0.1");
    await expect(page.locator("#forward-port")).toHaveValue(PORT);
    await expect(page.locator("#hsts")).toBeChecked();
  });

  test("test before save reports an unreachable upstream", async ({ page }) => {
    await page.goto("/caddy/host/");
    await page.locator("#domain").fill(`rp-down-${Date.now()}.example.com`);
    await page.locator("#forward-host").fill("127.0.0.1");
    await page.locator("#forward-port").fill("9");
    await page.getByRole("button", { name: "Test", exact: true }).click();
    await expect(page.getByTestId("test-upstream")).toContainText("unreachable", { timeout: 30000 });
  });

  test("access log panel explains how to enable logs", async ({ page }) => {
    const domain = `rp-logs-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "192.0.2.31", "80");
    await page.getByRole("tab", { name: "Access log" }).click();
    await expect(page.getByTestId("logs-off")).toBeVisible({ timeout: 15000 });
  });
});
