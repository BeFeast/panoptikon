import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

const ROUTE = { hostname: "app.example.com", service: "http://192.0.2.10:8080", path: null };
const REASON = "Unable to read the tunnel from Cloudflare";

/** A connected tunnel. `tunnel.fails` decides whether its routes can be read. */
async function openTunnel(page: Page, fails: boolean) {
  const tunnel = { fails };
  await loginViaApi(page);
  await page.route("**/api/v1/cloudflare-tunnel/status", (route) =>
    route.fulfill({
      json: {
        configured: true,
        connected: true,
        tunnel_id: "tunnel",
        tunnel_name: "e2e tunnel",
        created_at: "2026-01-01T00:00:00Z",
        connections: [],
      },
    }),
  );
  await page.route("**/api/v1/cloudflare-tunnel/routes", (route) =>
    tunnel.fails
      ? route.fulfill({ status: 502, json: { code: "bad_gateway", message: REASON } })
      : route.fulfill({ json: { routes: [ROUTE] } }),
  );
  await page.goto("/cloudflare-tunnel/");
  // The status does not depend on the routes.
  await expect(page.getByText("e2e tunnel")).toBeVisible({ timeout: 15_000 });
  return tunnel;
}

test.describe("Cloudflare Tunnel: routes that cannot be read", () => {
  test("a failed first load shows the error, and Try again recovers", async ({ page }) => {
    const tunnel = await openTunnel(page, true);
    const error = page.getByRole("alert").filter({ hasText: "Could not load the routes" });
    await expect(error).toContainText(REASON);
    await expect(page.getByText("No routes configured")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/cloudflare-tunnel-load-error.png" });

    tunnel.fails = false;
    await error.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByRole("row").filter({ hasText: ROUTE.hostname })).toBeVisible();
    await expect(error).toHaveCount(0);
  });

  test("a failed refresh keeps the routes and says so, until one works", async ({ page }) => {
    const tunnel = await openTunnel(page, false);
    const row = page.getByRole("row").filter({ hasText: ROUTE.hostname });
    const error = page.getByRole("alert").filter({ hasText: "Could not refresh the routes" });
    const refresh = page.getByRole("main").getByRole("button", { name: "Refresh", exact: true });
    await expect(row).toBeVisible();
    await expect(error).toHaveCount(0);

    tunnel.fails = true;
    await refresh.click();
    await expect(error).toContainText(REASON);
    await expect(row).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/cloudflare-tunnel-refresh-error.png" });

    tunnel.fails = false;
    await refresh.click();
    await expect(error).toHaveCount(0);
    await expect(row).toBeVisible();
  });
});
