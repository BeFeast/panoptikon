import { test, expect, login } from "../../e2e/fixtures";

test.describe("Settings landing", () => {
  test.beforeEach(async ({ page }) => {
    await page.route("**/api/v1/modules", (route) => route.fulfill({
      json: { ui_lab_enabled: false, capabilities: ["controller"] },
    }));
    await login(page);
  });

  test("shows current settings while Lab is off", async ({ page }) => {
    await page.goto("/settings");

    // Eyebrow + display title (settings.jsx L121-123).
    await expect(page.getByText("Configuration", { exact: true })).toBeVisible();
    await expect(
      page.getByRole("heading", { name: "Settings", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    const summary = page.getByTestId("settings-summary");
    await expect(summary).toContainText("13 items");
    await expect(summary).toContainText("6 groups");
    await expect(summary).toContainText("need attention");
    await expect(page.getByRole("heading", { name: "Wi-Fi", level: 3 })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Ingress", level: 3 })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Lab", level: 3 })).toHaveCount(0);
    await expect(page.getByRole("link", { name: /MikroTik settings/ })).toHaveCount(0);

    await page.screenshot({
      path: "tests/screenshots/settings-landing-literal-port.png",
      fullPage: true,
    });
  });

  test("search card + quick filters + footer tip render", async ({ page }) => {
    await page.goto("/settings");

    // Search input (settings.jsx L138-141).
    const search = page.locator('[data-testid="settings-search"]');
    await expect(search).toBeVisible();
    await expect(search).toHaveAttribute("placeholder", /search settings/i);

    // Shortcut hint inside the settings search card (scoped — TopBar also
    // renders one affordance). The hydrated label is platform-aware: ⌘K on
    // macOS and Ctrl+K in Linux CI.
    await expect(
      page.locator("kbd", { hasText: /(?:⌘K|Ctrl\+K)/ }).first(),
    ).toBeVisible();

    await expect(page.getByText("Quick filters")).toBeVisible();
    await expect(page.getByText("Needs attention")).toBeVisible();
    await expect(page.getByText("Connected services")).toBeVisible();

    // Footer (settings.jsx L184-196).
    const footer = page.locator('[data-testid="settings-footer"]');
    await expect(footer).toBeVisible();
    await expect(footer).toContainText(/Tip · (?:⌘K|Ctrl\+K)/);

    await page.screenshot({
      path: "tests/screenshots/settings-landing-search-footer.png",
    });
  });

  test("Lab settings opens the Advanced page", async ({ page }) => {
    await page.goto("/settings");
    const labSettings = page.getByRole("link", { name: /Lab settings/ });
    await expect(labSettings).toHaveAttribute("href", /\/settings\/advanced\/?$/);
    await labSettings.click();
    await expect(page.getByRole("switch", { name: "Enable Lab" })).toBeVisible();
  });
});
