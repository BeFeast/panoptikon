import { expect, test } from "../../e2e/fixtures";

/**
 * E2E coverage for the relocated user menu (P0 from structural audit).
 *
 * Per shell.jsx (122-144) the user pill belongs in the sidebar footer —
 * avatar initials + session role + StatusDot + "core · {uptime}". The TopBar
 * loses its avatar dropdown and keeps only breadcrumb + live pill +
 * icon-only refresh/bell/settings.
 *
 * The pill is dropdown-wrapped (small deviation from shell.jsx) so Logout
 * stays discoverable after removing the TopBar user menu.
 */
test.describe("Sidebar user pill (P0 relocation)", () => {
  test.beforeEach(async ({ authenticatedPage: page }) => {
    await page.goto("/dashboard/");
  });

  test("sidebar footer shows session role + core · {uptime} (per shell.jsx)", async ({
    authenticatedPage: page,
  }) => {
    const pill = page.getByRole("button", { name: /admin/i });
    await expect(pill).toBeVisible({ timeout: 10000 });

    // session role ("admin" for the E2E admin) + "ad" avatar + status text in mono font with "core · …" uptime.
    await expect(pill).toContainText("admin");
    await expect(pill).toContainText(/core · /);

    await page.screenshot({
      path: "tests/screenshots/sidebar-user-pill.png",
      fullPage: false,
    });
  });

  test("TopBar no longer has a user avatar dropdown", async ({
    authenticatedPage: page,
  }) => {
    // Old contract: TopBar contained an 'A' avatar trigger opening Settings/
    // Change password/Logout. New contract: no such trigger exists; user pill
    // lives in the sidebar footer instead.
    const header = page.locator("header").first();
    await expect(header).toBeVisible();
    // The user pill — and any role label / "core · …" text — must not appear
    // anywhere inside the topbar.
    await expect(header.getByText("admin", { exact: true })).toHaveCount(0);
    await expect(header.getByText(/core · /)).toHaveCount(0);
  });

  test("clicking the sidebar pill opens dropdown with Logout", async ({
    authenticatedPage: page,
  }) => {
    const pill = page.getByRole("button", { name: /admin/i });
    await pill.click();
    const logoutItem = page.getByRole("menuitem", { name: /logout/i });
    await expect(logoutItem).toBeVisible({ timeout: 5000 });
  });
});
