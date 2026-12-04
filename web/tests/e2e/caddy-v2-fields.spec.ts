import { test, expect, login } from "../../e2e/fixtures";

/** Proxy host v2 fields (#915): create → reload → edit shows every value. */
test.describe("Caddy proxy host v2 fields", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto("/caddy/");
    await expect(
      page.getByRole("heading", { name: "Caddy Reverse Proxy", level: 1 }),
    ).toBeVisible({ timeout: 15000 });
  });

  test("aliases, HSTS and notes survive save and reload", async ({ page }) => {
    test.setTimeout(60_000);
    const ts = Date.now();
    const domain = `e2e-v2-${ts}.example.com`;
    const alias = `e2e-alias-${ts}.example.com`;

    await page.getByRole("button", { name: "Add Host" }).click();
    await expect(page.locator('[role="dialog"]')).toBeVisible();
    await page.locator("#domain").fill(domain);
    await page.locator("#forward-host").fill("10.0.0.5");
    await page.locator("#forward-port").fill("8080");
    await page.locator("#aliases").fill(alias);
    await page.locator("#hsts").click();
    await page.locator("#notes").fill("owned by e2e");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.locator('[role="dialog"]')).not.toBeVisible({ timeout: 20000 });

    const row = page.getByRole("row").filter({ hasText: domain });
    await expect(row.getByTestId("badge-aliases")).toHaveText("+1 alias");
    await expect(row.getByTestId("badge-hsts")).toBeVisible();

    await page.reload();
    const reloaded = page.getByRole("row").filter({ hasText: domain });
    await expect(reloaded).toBeVisible({ timeout: 15000 });
    await reloaded.getByRole("button").first().click();
    await expect(page.locator("#aliases")).toHaveValue(alias);
    await expect(page.locator("#hsts")).toBeChecked();
    await expect(page.locator("#notes")).toHaveValue("owned by e2e");
    await page.screenshot({ path: "tests/screenshots/caddy-v2-roundtrip.png" });
  });

  test("alias equal to the domain is rejected", async ({ page }) => {
    const domain = `e2e-dup-${Date.now()}.example.com`;
    await page.getByRole("button", { name: "Add Host" }).click();
    await page.locator("#domain").fill(domain);
    await page.locator("#forward-host").fill("10.0.0.5");
    await page.locator("#forward-port").fill("80");
    await page.locator("#aliases").fill(domain);
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText(/same as the domain/)).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/caddy-v2-validation.png" });
  });
});
