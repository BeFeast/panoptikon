import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";

test.describe("Caddy Reverse Proxy page", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto("/caddy/");
    await expect(
      page.getByRole("heading", { name: "Caddy Reverse Proxy", level: 1 }),
    ).toBeVisible({ timeout: 15000 });
  });

  test("page loads with heading and key UI elements", async ({ page }) => {
    await expect(page.getByRole("button", { name: "Test Connection" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Sync to Caddy" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Add Host" })).toBeVisible();
    await expect(page.getByPlaceholder("Filter by domain or upstream...")).toBeVisible();
    for (const col of ["Domain", "Upstream", "Health", "TLS", "Served by", "Status", "Actions"]) {
      await expect(page.getByRole("columnheader", { name: col })).toBeVisible();
    }
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#admin-url")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/caddy-page.png" });
  });

  test("domain list renders after adding a host", async ({ page }) => {
    const domain = `e2e-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.5", "8080");
    await page.goto("/caddy/");
    await expect(page.getByRole("link", { name: domain })).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/caddy-domain-list.png", fullPage: true });
  });

  test("add domain form validates required fields", async ({ page }) => {
    await page.goto("/caddy/host/");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText("Domain is required")).toBeVisible({ timeout: 5000 });
    await page.locator("#domain").fill("test.example.com");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText("Forward host is required")).toBeVisible({ timeout: 5000 });
    await page.screenshot({ path: "tests/screenshots/caddy-validation-host.png" });
  });

  test("domain link is clickable with correct href (#436/#442)", async ({ page }) => {
    const domain = `link-test-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "10.0.0.99", "443");
    await page.goto("/caddy/");
    const link = page.getByRole("link", { name: domain });
    await expect(link).toBeVisible({ timeout: 10000 });
    await expect(link).toHaveAttribute("href", `https://${domain}`);
    await expect(link).toHaveAttribute("target", "_blank");
    await expect(link).toHaveAttribute("rel", /noopener/);
  });

  test("admin URL save and reload roundtrip", async ({ page }) => {
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#admin-url")).toBeVisible({ timeout: 15000 });
    const testUrl = "http://192.168.1.100:2019";
    await page.locator("#admin-url").fill(testUrl);
    const saveBtn = page.getByRole("button", { name: "Save", exact: true });
    await expect(saveBtn).toBeEnabled({ timeout: 3000 });
    await saveBtn.click();
    await expect(page.getByText("Caddy settings saved")).toBeVisible({ timeout: 10000 });
    await page.reload();
    await page.getByRole("tab", { name: "Settings" }).click();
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
    const search = page.getByPlaceholder("Filter by domain or upstream...");
    await search.fill(`alpha-${tag}`);
    await expect(page.getByRole("link", { name: d1 })).toBeVisible();
    await expect(page.getByRole("link", { name: d2 })).not.toBeVisible();
    await search.fill(`bravo-${tag}`);
    await expect(page.getByRole("link", { name: d2 })).toBeVisible();
    await expect(page.getByRole("link", { name: d1 })).not.toBeVisible();
    await page.screenshot({ path: "tests/screenshots/caddy-search-filter.png" });
  });
});
