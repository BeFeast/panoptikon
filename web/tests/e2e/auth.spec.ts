import { test, expect, setupIfNeeded, PASSWORD } from "../../e2e/fixtures";

/**
 * Sign-in against the real server. The look of the login page is covered by
 * login-visual, login-rebrand and login-sso-visibility, the 429 message by
 * login-rate-limit. The server blocks an address after 5 failures in 60 s and
 * every successful login clears the count, so this file makes only one.
 */
test.describe("Authentication", () => {
  test.beforeEach(async ({ page }) => {
    // Only the cookie of this browser context goes, other sessions stay.
    await setupIfNeeded(page);
    await page.context().clearCookies();
  });

  test("a wrong password is refused and opens no session", async ({ page }) => {
    await page.goto("/login/");
    await page.locator("#password").fill("wrongpassword");
    await page.getByRole("button", { name: "Sign In" }).click();

    await expect(page.getByText("Invalid password")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("Too many login attempts")).toHaveCount(0);
    await expect(page).toHaveURL(/\/login\/?$/);
    await page.screenshot({ path: "tests/screenshots/login-error.png", fullPage: true });

    await page.goto("/devices/");
    await expect(page).toHaveURL(/\/login\/?$/, { timeout: 15_000 });
  });

  test("the right password opens the dashboard until logout", async ({ page }) => {
    const dashboard = page.getByRole("heading", { name: "Dashboard", level: 1 });
    await page.goto("/login/");
    await page.locator("#password").fill(PASSWORD);
    await page.getByRole("button", { name: "Sign In" }).click();
    await expect(page).toHaveURL(/\/dashboard\/?$/, { timeout: 15_000 });
    await expect(dashboard).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(dashboard).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/dashboard-after-login.png", fullPage: true });

    await page.getByRole("button", { name: /admin/ }).click();
    await page.getByRole("menuitem", { name: "Logout" }).click();
    await expect(page).toHaveURL(/\/login\/?$/, { timeout: 15_000 });
    await expect(page.getByRole("button", { name: "Sign In" })).toBeVisible({ timeout: 15_000 });

    await page.goto("/dashboard/");
    await expect(page).toHaveURL(/\/login\/?$/, { timeout: 15_000 });
    await expect(dashboard).toHaveCount(0);
  });

  test("a protected page without a session leads to the login page", async ({ page }) => {
    await page.goto("/settings/scanner/");
    await expect(page).toHaveURL(/\/login\/?$/, { timeout: 15_000 });
    await expect(page.locator("#password")).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/unauth-redirect.png", fullPage: true });
  });
});
