import { test, expect, login } from "../../e2e/fixtures";

test.describe.skip("DDNS page — MikroTik default selection", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto("/ddns");
  });

  test("page loads with Dynamic DNS heading", async ({ page }) => {
    await expect(
      page.getByRole("heading", { name: "Dynamic DNS", level: 1 }),
    ).toBeVisible({ timeout: 15000 });
  });

  test("Add Entry dialog does not show Router Type selector", async ({
    page,
  }) => {
    await expect(
      page.getByRole("heading", { name: "Dynamic DNS", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    await page.getByRole("button", { name: "Add Entry" }).click();
    await expect(page.locator('[role="dialog"]')).toBeVisible({
      timeout: 5000,
    });

    await expect(
      page.locator('[role="dialog"]').getByText("Router Type", { exact: true }),
    ).toHaveCount(0);

    await page.screenshot({
      path: "tests/screenshots/ddns-router-type-options.png",
    });
  });
});
