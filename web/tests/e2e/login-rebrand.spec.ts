import { test, expect } from "../../e2e/fixtures";

/**
 * E2E tests for the renewed login reference screen.
 */
test.describe("Login page rebrand", () => {
  test("displays network mark and operations login affordances", async ({ page }) => {
    await page.goto("/login/");

    await expect(
      page.getByRole("heading", { name: "Panoptikon", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    await expect(page.locator('[data-lucide="shield"]')).toHaveCount(0);
    await expect(page.locator("main.login-bg svg").first()).toBeVisible();
    await expect(page.locator("#password")).toBeVisible();
    // Sign-in uses only the password.
    await expect(page.getByRole("textbox")).toHaveCount(1);
    // Continue with SSO is only rendered when authStatus.sso_enabled is true (default: false).
    await expect(page.getByRole("button", { name: "Continue with SSO" })).toHaveCount(0);
    await expect(page.getByText("server reachable")).toBeVisible();

    await page.screenshot({
      path: "tests/screenshots/login-rebrand.png",
      fullPage: true,
    });
  });
});
