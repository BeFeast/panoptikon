import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

test.describe("Router Settings — MikroTik", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    const [settings] = await Promise.all([
      page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/settings" && r.request().method() === "GET"),
      page.goto("/settings/router/", { waitUntil: "domcontentloaded" }),
    ]);
    expect(settings.ok()).toBeTruthy();
    const values = await settings.json();
    // MikroTik tab is active by default
    await expect(page.locator("#mt-url")).toHaveValue(values.mikrotik_url ?? "");
    await expect(page.locator("#mt-enabled")).toHaveAttribute(
      "aria-checked",
      String(values.mikrotik_enabled),
    );
  });

  test("the empty URL field shows an example", async ({ page }) => {
    await expect(page.locator("#mt-url")).toHaveAttribute("placeholder", /^http:\/\/[\d.]+$/);
  });

  test("save and reload persists URL, user and password", async ({ page }) => {
    const testUrl = "http://192.0.2.10";
    const testUser = "e2e-admin";

    await page.locator("#mt-url").fill(testUrl);
    await page.locator("#mt-user").fill(testUser);
    await page.locator("#mt-password").fill("e2e-pass-123");

    await page.getByRole("button", { name: "Save" }).click();
    await expect(
      page.getByText("MikroTik settings saved."),
    ).toBeVisible({ timeout: 10000 });

    await page.reload();
    await expect(page.locator("#mt-url")).toBeVisible({ timeout: 15000 });

    await expect(page.locator("#mt-url")).toHaveValue(testUrl);
    await expect(page.locator("#mt-user")).toHaveValue(testUser);
    // Password is never returned; the "(saved)" badge confirms it was stored
    await expect(
      page.locator('label[for="mt-password"]'),
    ).toContainText("(saved)");

    await page.screenshot({
      path: "tests/screenshots/settings-mikrotik-persisted.png",
    });
  });

  test("toggle enabled persists after reload", async ({ page }) => {
    const toggle = page.locator("#mt-enabled");
    const before = await toggle.getAttribute("aria-checked");
    const expected = before === "true" ? "false" : "true";

    await toggle.click();

    await page.getByRole("button", { name: "Save" }).click();
    await expect(
      page.getByText("MikroTik settings saved."),
    ).toBeVisible({ timeout: 10000 });

    await page.reload();
    await expect(toggle).toBeVisible({ timeout: 15000 });
    await expect(toggle).toHaveAttribute("aria-checked", expected);
  });
});
