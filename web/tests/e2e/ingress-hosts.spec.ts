import { test, expect, login } from "../../e2e/fixtures";
import { searchHosts } from "../../e2e/changes";

/**
 * Ingress → Hosts list (mockup 01/20): module state, chips, filters,
 * columns; dark and light theme; the theme choice survives a reload.
 */
test.describe("Ingress hosts list", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("module state, chips, filters and both themes", async ({ page }) => {
    test.setTimeout(120_000);
    await page.setViewportSize({ width: 1440, height: 900 });
    const tag = `list${Date.now()}`;
    // The E2E server itself is a reachable upstream (port from the base URL).
    await page.goto("/caddy/");
    const selfPort = Number(new URL(page.url()).port || 80);
    const defs = [
      { domain: `app-${tag}.example.com`, forward_host: "127.0.0.1", forward_port: selfPort, tls_enabled: true },
      { domain: `nas-${tag}.example.org`, forward_host: "127.0.0.1", forward_port: 9, tls_enabled: false },
      { domain: `old-${tag}.example.com`, forward_host: "192.0.2.77", forward_port: 80, tls_enabled: false },
    ];
    const ids: string[] = [];
    for (const d of defs) {
      const r = await page.request.post("/api/v1/caddy/proxy-hosts", { data: { ...d, forward_scheme: "http", tags: [tag] } });
      expect(r.ok(), await r.text()).toBeTruthy();
      ids.push((await r.json()).id);
    }
    // One disabled through the direct API (setup only).
    await page.request.post(`/api/v1/caddy/proxy-hosts/${ids[2]}/toggle`, { data: { enabled: false } });
    // Fill the health columns.
    await page.request.post(`/api/v1/caddy/proxy-hosts/${ids[0]}/check`);
    await page.request.post(`/api/v1/caddy/proxy-hosts/${ids[1]}/check`);

    await page.goto("/caddy/");
    await expect(page.getByRole("heading", { name: "Hosts", level: 1 })).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("module-state")).toBeVisible();
    await expect(page.getByTestId("state-desired")).toContainText("enabled hosts");
    await expect(page.getByTestId("module-status")).toBeVisible({ timeout: 20000 });

    await searchHosts(page, tag);
    await expect(page.getByTestId("host-row")).toHaveCount(3, { timeout: 15000 });

    const app = page.getByTestId("host-row").filter({ hasText: defs[0].domain });
    const nas = page.getByTestId("host-row").filter({ hasText: defs[1].domain });
    const old = page.getByTestId("host-row").filter({ hasText: defs[2].domain });
    await expect(app.getByTestId("health-cell")).toHaveAttribute("data-state", "up");
    await expect(nas.getByTestId("health-cell")).toHaveAttribute("data-state", "down");
    await expect(nas.getByTestId("lane-cell")).toHaveAttribute("data-verdict", "broken");
    await expect(old.getByTestId("health-cell")).toHaveAttribute("data-state", "disabled");
    await expect(app.getByTestId("tls-cell")).toContainText("*.example.com");
    await expect(nas.getByTestId("tls-cell")).toContainText("HTTP");
    await expect(app.getByTestId("access-cell")).toHaveText("public");
    await expect(page.getByTestId("dead-hosts-callout")).toBeVisible();

    // Chips.
    await page.getByTestId("chip-disabled").click();
    await expect(page.getByTestId("host-row")).toHaveCount(1);
    await page.getByTestId("chip-broken").click();
    await expect(page.getByTestId("host-row")).toHaveCount(1);
    await expect(page.getByTestId("host-row")).toContainText(defs[1].domain);
    await page.getByTestId("chip-all").click();
    // Zone and TLS filters.
    await page.locator("#filter-zone").selectOption("example.org");
    await expect(page.getByTestId("host-row")).toHaveCount(1);
    await page.locator("#filter-zone").selectOption("any");
    await page.locator("#filter-tls").selectOption("tls");
    await expect(page.getByTestId("host-row")).toHaveCount(1);
    await page.locator("#filter-tls").selectOption("any");
    await expect(page.getByTestId("host-row")).toHaveCount(3);

    await page.screenshot({ path: "tests/screenshots/ingress-hosts-dark.png" });

    // Light theme, then reload: the choice persists.
    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveClass(/light/);
    await page.reload();
    await expect(page.locator("html")).toHaveClass(/light/);
    await searchHosts(page, tag);
    await expect(page.getByTestId("host-row")).toHaveCount(3, { timeout: 15000 });
    const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    expect(bg).toBe("rgb(246, 248, 252)");
    await page.screenshot({ path: "tests/screenshots/ingress-hosts-light.png" });

    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveClass(/dark/);
  });

  test("changes feed lists ingress changes", async ({ page }) => {
    await page.goto("/changes/");
    await expect(page.getByRole("heading", { name: "Changes", level: 1 })).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("changes-chip-all")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/changes-feed.png" });
  });
});
