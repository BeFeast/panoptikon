import { test, expect, login } from "../../e2e/fixtures";

/**
 * Caddy ownership settings (#914): save → reload roundtrip, sync badge
 * states, the DNS provider select, and "review the diff before push".
 * The E2E job runs no Caddy, so managed states are mocked with page.route.
 */

const STATUS_BASE = {
  configured: true,
  reachable: false,
  managed: true,
  auth_enabled: true,
  gate_change_pending: false,
  last_sync_ok: false,
  last_sync_at: "2026-09-06T00:00:00Z",
  last_sync_error: "boom",
  last_sync_route_count: 0,
  last_sync_locked_out: false,
};

async function openCaddy(page: import("@playwright/test").Page) {
  await page.goto("/caddy/");
  await expect(
    page.getByRole("heading", { name: "Caddy Reverse Proxy", level: 1 }),
  ).toBeVisible({ timeout: 15000 });
  await page.getByRole("tab", { name: "Settings" }).click();
  await expect(page.locator("#caddy-lan-ip")).toBeVisible({ timeout: 15000 });
}

test.describe("Caddy admin settings", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("caddy admin settings save and reload roundtrip", async ({ page }) => {
    await openCaddy(page);
    const save = page.getByRole("button", { name: "Save", exact: true });

    await page.locator("#caddy-admin-user").fill("panoptikon-e2e");
    await page.locator("#caddy-admin-password").fill("e2e-secret-pw");
    await page.locator("#caddy-lan-ip").fill("10.10.0.32");
    await page.locator("#caddy-admin-gate-port").fill("2029");
    await page.locator("#caddy-admin-gate-host").fill("caddy-admin.example.test");
    await page.locator("#caddy-admin-allowed-ranges").fill("10.10.0.22/32");
    await page.locator("#caddy-acme-email").fill("ops@example.test");
    await page.locator("#caddy-dns-token-placeholder").fill("{file./etc/caddy/cf_token}");
    await page.locator("#caddy-lane-zone").fill("c.example.test");
    await expect(page.locator("#caddy-managed")).not.toBeChecked();
    await save.click();
    await expect(page.getByText("Caddy settings saved")).toBeVisible({ timeout: 10000 });

    await page.reload();
    await page.waitForLoadState("networkidle");
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#caddy-admin-user")).toHaveValue("panoptikon-e2e", { timeout: 15000 });
    await expect(page.locator("#caddy-lan-ip")).toHaveValue("10.10.0.32");
    await expect(page.locator("#caddy-admin-gate-port")).toHaveValue("2029");
    await expect(page.locator("#caddy-admin-gate-host")).toHaveValue("caddy-admin.example.test");
    await expect(page.locator("#caddy-admin-allowed-ranges")).toHaveValue("10.10.0.22/32");
    await expect(page.locator("#caddy-acme-email")).toHaveValue("ops@example.test");
    await expect(page.locator("#caddy-dns-token-placeholder")).toHaveValue(
      "{file./etc/caddy/cf_token}",
    );
    await expect(page.locator("#caddy-lane-zone")).toHaveValue("c.example.test");
    // The password is write-only.
    await expect(page.locator("#caddy-admin-password")).toHaveValue("");
    await expect(page.locator("#caddy-admin-password")).toHaveAttribute(
      "placeholder",
      /\(set\)/,
    );
    await page.screenshot({ path: "tests/screenshots/caddy-admin-settings-persisted.png" });

    // Restore so other specs see the defaults.
    await page.locator("#caddy-admin-user").fill("");
    await page.locator("#caddy-lan-ip").fill("");
    await page.locator("#caddy-admin-gate-port").fill("2019");
    await page.locator("#caddy-admin-gate-host").fill("");
    await page.locator("#caddy-admin-allowed-ranges").fill("");
    await page.locator("#caddy-acme-email").fill("");
    await page.locator("#caddy-dns-token-placeholder").fill("{env.CLOUDFLARE_API_TOKEN}");
    await page.locator("#caddy-lane-zone").fill("");
    await save.click();
    await expect(page.getByText("Caddy settings saved").first()).toBeVisible({ timeout: 10000 });
  });

  test("invalid token placeholder is rejected with the server message", async ({ page }) => {
    await openCaddy(page);
    await page.locator("#caddy-dns-token-placeholder").fill("raw-token-value");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText(/must be a Caddy placeholder/)).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/caddy-admin-settings-invalid-token.png" });
  });

  test("sync status badge reflects unmanaged state", async ({ page }) => {
    await openCaddy(page);
    await expect(page.getByTestId("caddy-sync-status")).toHaveText("Unmanaged", { timeout: 15000 });
    await page.getByRole("button", { name: "Sync to Caddy" }).click();
    await expect(page.getByText("Sync skipped: Caddy is unmanaged")).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: "tests/screenshots/caddy-sync-badge-unmanaged.png" });
  });

  test("sync badge renders failed and locked-out states", async ({ page }) => {
    await page.route("**/api/v1/caddy/status", (r) => r.fulfill({ json: STATUS_BASE }));
    await openCaddy(page);
    await expect(page.getByTestId("caddy-sync-status")).toHaveText("Sync failed", { timeout: 15000 });
    await expect(page.getByTestId("caddy-sync-status")).toHaveAttribute("title", /boom/);
    await page.screenshot({ path: "tests/screenshots/caddy-sync-badge-failed.png" });

    await page.unroute("**/api/v1/caddy/status");
    await page.route("**/api/v1/caddy/status", (r) =>
      r.fulfill({ json: { ...STATUS_BASE, last_sync_locked_out: true } }),
    );
    await page.reload();
    await expect(page.getByTestId("caddy-sync-status")).toHaveText("Locked out", { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/caddy-sync-badge-locked-out.png" });
  });

  test("dns provider select only offers cloudflare", async ({ page }) => {
    await openCaddy(page);
    await page.locator("#caddy-dns-provider").click();
    await expect(page.getByRole("option")).toHaveCount(1);
    await expect(page.getByRole("option", { name: "cloudflare" })).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/caddy-dns-provider-select.png" });
    await page.keyboard.press("Escape");
  });

  test("managed sync shows the diff and pushes only after confirm", async ({ page }) => {
    const syncBodies: unknown[] = [];
    await page.route("**/api/v1/caddy/status", (r) =>
      r.fulfill({ json: { ...STATUS_BASE, last_sync_ok: true, last_sync_error: null, reachable: true } }),
    );
    await page.route("**/api/v1/caddy/plan", (r) =>
      r.fulfill({
        json: {
          managed: true,
          config_error: null,
          live_error: null,
          generated: {},
          live: {},
          changes: {
            admin_changed: false,
            gate_changed: false,
            tls_changed: true,
            added_hosts: ["new.example.test"],
            removed_hosts: ["old.example.test"],
            changed_hosts: [],
            unchanged: false,
          },
          diff: "--- live\n+++ generated\n-  \"old.example.test\"\n+  \"new.example.test\"\n",
          host_diffs: [
            { host: "new.example.test", change: "added", diff: "+  \"dial\": \"10.0.0.5:80\"" },
          ],
        },
      }),
    );
    await page.route("**/api/v1/caddy/sync", async (r) => {
      syncBodies.push(r.request().postDataJSON());
      await r.fulfill({
        json: {
          ok: true,
          skipped: false,
          route_count: 3,
          error: null,
          gate_change_pending: false,
          removes_live_routes: [],
          locked_out: false,
          http_status: null,
        },
      });
    });
    await openCaddy(page);
    await expect(page.getByTestId("caddy-sync-status")).toHaveText("Synced", { timeout: 15000 });

    await page.getByRole("button", { name: "Sync to Caddy" }).click();
    const dialog = page.getByTestId("caddy-plan-dialog");
    await expect(dialog).toBeVisible();
    await expect(dialog.getByTestId("caddy-plan-summary")).toContainText("+1 hosts");
    await expect(dialog.getByTestId("caddy-plan-summary")).toContainText("−1 removed");
    await expect(dialog.getByText(/Caddy stops serving: old.example.test/)).toBeVisible();
    expect(syncBodies).toHaveLength(0);
    await dialog.getByText("Show full diff").click();
    await expect(dialog.getByTestId("caddy-plan-diff")).toContainText("new.example.test");
    await page.screenshot({ path: "tests/screenshots/caddy-plan-dialog.png" });

    await dialog.getByRole("button", { name: "Push anyway" }).click();
    await expect(page.getByText("Caddy config synced (3 routes)")).toBeVisible({ timeout: 10000 });
    expect(syncBodies).toEqual([{ confirm: true }]);
  });
});
