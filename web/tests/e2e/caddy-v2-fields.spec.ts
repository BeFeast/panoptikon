import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";

/** Proxy host v2 fields (#915): create → reload → every value is still there. */
test.describe("Caddy proxy host v2 fields", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("aliases, HSTS, path route and notes survive save and reload", async ({ page }) => {
    test.setTimeout(90_000);
    const ts = Date.now();
    const domain = `e2e-v2-${ts}.example.com`;
    const alias = `e2e-alias-${ts}.example.com`;
    await createCaddyHost(page, domain, "192.0.2.5", "8080", async (p) => {
      await p.locator("#aliases").fill(alias);
      await p.locator("#hsts-subdomains").click();
      await p.locator("summary", { hasText: "Advanced" }).click();
      await p.getByRole("button", { name: "Add path route" }).click();
      await p.locator("#path-route-upstream-0").fill("192.0.2.5:8081");
      await p.locator("#notes").fill("owned by e2e");
    });
    await page.reload();
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15000 });
    await page.getByRole("tab", { name: "Edit" }).click();
    await expect(page.locator("#aliases")).toHaveValue(alias);
    await expect(page.locator("#hsts")).toBeChecked();
    await expect(page.locator("#hsts-subdomains")).toBeChecked();
    await expect(page.locator("#path-route-path-0")).toHaveValue("/api/*");
    await expect(page.locator("#path-route-upstream-0")).toHaveValue("192.0.2.5:8081");
    await expect(page.locator("#notes")).toHaveValue("owned by e2e");
    await page.screenshot({ path: "tests/screenshots/caddy-v2-roundtrip.png", fullPage: true });

    await page.goto("/caddy/");
    const row = page.getByTestId("host-row").filter({ hasText: domain });
    await expect(row.getByTestId("badge-aliases")).toHaveText("+1 alias");
    await expect(row.getByTestId("badge-paths")).toHaveText("1 path");
    await expect(row.getByTestId("badge-hsts")).toBeVisible();
  });

  test("alias equal to the domain is rejected", async ({ page }) => {
    const domain = `e2e-dup-${Date.now()}.example.com`;
    await page.goto("/caddy/host/");
    await page.locator("#domain").fill(domain);
    await page.locator("#forward-host").fill("192.0.2.5");
    await page.locator("#forward-port").fill("80");
    await page.locator("#aliases").fill(domain);
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByTestId("form-error")).toContainText("same as the domain", { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/caddy-v2-validation.png" });
  });
});
