import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";
import { searchHosts } from "../../e2e/changes";

test.describe("Ingress hosts page", () => {
  // Host creation goes through the host page (save diff + push): give the
  // tests that create two hosts room.
  test.describe.configure({ timeout: 90_000 });

  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto("/caddy/");
    await expect(page.getByRole("heading", { name: "Hosts", level: 1 })).toBeVisible({ timeout: 15000 });
  });

  test("page loads with heading and key UI elements", async ({ page }) => {
    await expect(page.getByRole("link", { name: "Add host" })).toBeVisible();
    await expect(page.getByRole("button", { name: "More actions" })).toBeVisible();
    await expect(page.getByPlaceholder("Domain, upstream, #id… ( / )")).toBeVisible();
    await expect(page.getByTestId("module-state")).toBeVisible();
    for (const col of ["Domain", "Upstream", "Health", "Lane", "TLS", "Access", "Served by"]) {
      await expect(page.getByRole("columnheader", { name: col, exact: true })).toBeVisible();
    }
    await page.screenshot({ path: "tests/screenshots/caddy-page.png" });
  });

  test("domain list renders after adding a host", async ({ page }) => {
    const domain = `e2e-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.5", "8080");
    await page.goto("/caddy/");
    await expect(page.getByRole("link", { name: domain, exact: true })).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/caddy-domain-list.png", fullPage: true });
  });

  test("domain opens the host page; the external link opens the site (#436/#442)", async ({ page }) => {
    const domain = `link-test-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.99", "443");
    await page.goto("/caddy/");
    const link = page.getByRole("link", { name: domain, exact: true });
    await expect(link).toBeVisible({ timeout: 10000 });
    await expect(link).toHaveAttribute("href", /\/caddy\/host\/\?id=/);
    const external = page.getByRole("link", { name: `Open ${domain}` });
    await expect(external).toHaveAttribute("href", new RegExp(`^https?://${domain.replace(/\./g, "\\.")}$`));
    await expect(external).toHaveAttribute("target", "_blank");
    await expect(external).toHaveAttribute("rel", /noopener/);
  });

  test("admin URL save and reload roundtrip (Caddy settings)", async ({ page }) => {
    await page.goto("/settings/caddy/");
    await expect(page.locator("#admin-url")).toBeVisible({ timeout: 15000 });
    const testUrl = "http://192.168.1.100:2019";
    await page.locator("#admin-url").fill(testUrl);
    const saveBtn = page.getByRole("button", { name: "Save", exact: true });
    await expect(saveBtn).toBeEnabled({ timeout: 3000 });
    await saveBtn.click();
    await expect(page.getByText("Caddy settings saved")).toBeVisible({ timeout: 10000 });
    await page.reload();
    await expect(page.locator("#admin-url")).toHaveValue(testUrl, { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/caddy-admin-url-persisted.png" });
    await page.locator("#admin-url").fill("http://localhost:2019");
    await saveBtn.click();
    await expect(page.getByText("Caddy settings saved").first()).toBeVisible({ timeout: 10000 });
  });

  test("search filters domain list", async ({ page }) => {
    // Creating two hosts runs the upstream probe against unroutable test IPs
    // twice; on a loaded runner that alone can take most of the default 30 s.
    test.setTimeout(90_000);
    const tag = Date.now();
    const d1 = `search-alpha-${tag}.example.com`;
    const d2 = `search-bravo-${tag}.example.com`;
    await createCaddyHost(page, d1, "10.0.0.1", "80");
    await createCaddyHost(page, d2, "10.0.0.2", "80");
    await page.goto("/caddy/");
    await searchHosts(page, `alpha-${tag}`);
    await expect(page.getByRole("link", { name: d1, exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: d2, exact: true })).not.toBeVisible();
    await searchHosts(page, `bravo-${tag}`);
    await expect(page.getByRole("link", { name: d2, exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: d1, exact: true })).not.toBeVisible();
    await page.screenshot({ path: "tests/screenshots/caddy-search-filter.png" });
  });
});
