import { test, expect, loginViaApi } from "../../e2e/fixtures";

test.describe("Sidebar", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    await page.goto("/agents/");
  });

  test("a collapsed sidebar still navigates and expands again", async ({ page }) => {
    const sidebar = page.getByRole("complementary").first();
    const nav = page.getByRole("navigation", { name: "Main navigation" });
    const wordmark = sidebar.getByText("Panoptikon", { exact: true });
    await expect(wordmark).toBeVisible({ timeout: 15_000 });
    await expect(nav.getByText("Assets", { exact: true })).toBeVisible();

    await sidebar.getByRole("button", { name: "Collapse sidebar" }).click();
    await expect(wordmark).toHaveCount(0);
    await expect(sidebar.getByPlaceholder("Search")).toHaveCount(0);
    await expect(nav.getByText("Assets", { exact: true })).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/sidebar-collapsed.png" });

    // Only the icons are left; each keeps its name.
    await nav.getByRole("link", { name: "Assets", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Assets", level: 1 })).toBeVisible({ timeout: 15_000 });

    await sidebar.getByRole("button", { name: "Expand sidebar" }).click();
    await expect(wordmark).toBeVisible();
    await expect(sidebar.getByPlaceholder("Search")).toBeVisible();
    await expect(nav.getByText("Assets", { exact: true })).toBeVisible();
  });

  test("the logo leads to the dashboard", async ({ page }) => {
    await page.getByRole("complementary").first().getByRole("link", { name: "Panoptikon" }).click({ timeout: 15_000 });
    await expect(page).toHaveURL(/\/dashboard\/?$/, { timeout: 15_000 });
    await expect(page.getByTestId("dashboard-title")).toBeVisible({ timeout: 15_000 });
  });
});
