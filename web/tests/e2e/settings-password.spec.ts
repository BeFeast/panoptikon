import { test, expect, loginViaApi, PASSWORD } from "../../e2e/fixtures";
import type { APIRequestContext } from "@playwright/test";

/**
 * A password change ends every session on the server. This file therefore runs
 * in its own project after all others (playwright.config.ts). To run it alone:
 * `bunx playwright test settings-password --no-deps`.
 */
const NEW_PASSWORD = "e2e-changed-Pass1";

const signIn = (request: APIRequestContext, password: string) =>
  request.post("/api/v1/auth/login", { data: { password } });

test("a changed password ends the session and replaces the old one", async ({ page, playwright, baseURL }) => {
  await loginViaApi(page);
  await page.goto("/settings/password/");
  const change = page.getByRole("button", { name: "Change Password" });
  const fill = async (current: string) => {
    await page.locator("#current").fill(current);
    await page.locator("#new").fill(NEW_PASSWORD);
    await page.locator("#confirm").fill(NEW_PASSWORD);
    await change.click();
  };

  try {
    await fill("not-the-password");
    await expect(page.getByText("Current password is incorrect.")).toBeVisible({ timeout: 15_000 });

    await fill(PASSWORD);
    await expect(page.getByText("Password changed! Redirecting to login…")).toBeVisible({ timeout: 15_000 });
    await expect(page).toHaveURL(/\/login\/?$/, { timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/settings-password-changed.png" });

    await page.locator("#password").fill(PASSWORD);
    await page.getByRole("button", { name: "Sign In" }).click();
    await expect(page.getByText("Invalid password")).toBeVisible({ timeout: 15_000 });

    await page.locator("#password").fill(NEW_PASSWORD);
    await page.getByRole("button", { name: "Sign In" }).click();
    await expect(page).toHaveURL(/\/dashboard\/?$/, { timeout: 15_000 });
  } finally {
    // A retry and the next run need the old password.
    const request = await playwright.request.newContext({ baseURL });
    if ((await signIn(request, NEW_PASSWORD)).ok()) {
      const restored = await request.post("/api/v1/auth/change-password", {
        data: { current_password: NEW_PASSWORD, new_password: PASSWORD },
      });
      expect(restored.status()).toBe(204);
    }
    expect((await signIn(request, PASSWORD)).ok()).toBeTruthy();
    await request.dispose();
  }
});
