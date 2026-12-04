import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";

/**
 * Reverse Proxy UI: list filters + keyboard, create → save → reload on the
 * host page, test before save, and undo from the per-host history.
 */
test.describe("Reverse Proxy UI", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("list filters, quick filters, bulk disable and keyboard shortcuts", async ({ page }) => {
    test.setTimeout(120_000);
    const ts = Date.now();
    const a = `rp-a-${ts}.example.com`;
    const b = `rp-b-${ts}.example.com`;
    await createCaddyHost(page, a, "10.0.0.11", "80", async (p) => {
      await p.locator("#tags").fill(`media-${ts}`);
    });
    await createCaddyHost(page, b, "10.0.0.12", "80");

    await page.goto("/caddy/");
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible({ timeout: 15000 });

    // "/" focuses the search box.
    await page.locator("body").click();
    await page.keyboard.press("/");
    await expect(page.getByPlaceholder("Filter by domain or upstream...")).toBeFocused();
    // Search by upstream.
    await page.keyboard.type("10.0.0.12");
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toHaveCount(0);
    // Search by tag.
    await page.getByPlaceholder("Filter by domain or upstream...").fill(`media-${ts}`);
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toHaveCount(0);
    await page.getByPlaceholder("Filter by domain or upstream...").fill(`rp-`);

    // Bulk disable b, then the Disabled quick filter shows it and Enabled does not.
    await page.getByRole("checkbox", { name: `Select ${b}` }).check();
    await expect(page.getByTestId("bulk-bar")).toBeVisible();
    await page.getByTestId("bulk-bar").getByRole("button", { name: "Disable" }).click();
    await expect(page.getByText("Disabled 1 hosts")).toBeVisible({ timeout: 15000 });
    await page.getByTestId("quick-disabled").click();
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toHaveCount(0);
    await page.getByTestId("quick-enabled").click();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toBeVisible();
    await expect(page.getByTestId("host-row").filter({ hasText: b })).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/caddy-rp-filters.png", fullPage: true });

    // Source filter: both are manual.
    await page.getByTestId("quick-all").click();
    await page.locator("#filter-source").click();
    await page.getByRole("option", { name: "Source: NPM import" }).click();
    await expect(page.getByTestId("host-row").filter({ hasText: a })).toHaveCount(0);

    // "n" opens a new host.
    await page.locator("body").click();
    await page.keyboard.press("n");
    await expect(page).toHaveURL(/\/caddy\/host\/?$/);
    await expect(page.getByTestId("host-title")).toHaveText("New host");
  });

  test("host page: test before save, create, reload", async ({ page }) => {
    test.setTimeout(90_000);
    const domain = `rp-new-${Date.now()}.example.com`;
    await page.goto("/caddy/host/");
    await page.locator("#domain").fill(domain);
    // Smart defaults for a public name: HTTPS + HSTS.
    await expect(page.locator("#tls-enabled")).toBeChecked();
    await expect(page.locator("#hsts")).toBeChecked();
    // The E2E server itself is a reachable upstream.
    await page.locator("#forward-host").fill("127.0.0.1");
    await page.locator("#forward-port").fill("8080");
    await page.getByRole("button", { name: "Test", exact: true }).click();
    await expect(page.getByTestId("test-valid")).toContainText("valid", { timeout: 30000 });
    await expect(page.getByTestId("test-upstream")).toContainText("reachable");
    await page.getByTestId("test-panel").locator("summary", { hasText: "Caddy route" }).click();
    await expect(page.getByTestId("test-route-diff")).toContainText("127.0.0.1:8080");
    await page.screenshot({ path: "tests/screenshots/caddy-rp-test-before-save.png", fullPage: true });

    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByTestId("save-diff")).toContainText(domain, { timeout: 30000 });
    await page.getByRole("button", { name: "Save & push" }).click();
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 30000 });
    await page.reload();
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15000 });
    await expect(page.locator("#forward-host")).toHaveValue("127.0.0.1");
    await expect(page.locator("#forward-port")).toHaveValue("8080");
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

  test("undo restores the previous definition", async ({ page }) => {
    test.setTimeout(90_000);
    const domain = `rp-undo-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.21", "8080");
    await page.locator("#forward-port").fill("9090");
    await page.getByRole("button", { name: "Update" }).click();
    await page.getByRole("button", { name: "Save & push" }).click();
    await expect(page.getByText(`Updated ${domain}`)).toBeVisible({ timeout: 30000 });
    await expect(page.locator("#forward-port")).toHaveValue("9090");

    const update = page.getByTestId("revision").filter({ hasText: "update" }).first();
    await expect(update).toBeVisible({ timeout: 15000 });
    await update.locator("summary").click();
    await expect(update).toContainText("9090");
    await page.screenshot({ path: "tests/screenshots/caddy-rp-history.png", fullPage: true });
    await update.getByRole("button", { name: /Undo/ }).click();
    await expect(page.locator("#forward-port")).toHaveValue("8080", { timeout: 15000 });
    await page.reload();
    await expect(page.locator("#forward-port")).toHaveValue("8080", { timeout: 15000 });
    await expect(page.getByTestId("revision").filter({ hasText: "restore" }).first()).toBeVisible();
  });

  test("access log panel explains how to enable logs", async ({ page }) => {
    const domain = `rp-logs-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.31", "80");
    await expect(page.getByTestId("logs-off")).toBeVisible({ timeout: 15000 });
  });
});
