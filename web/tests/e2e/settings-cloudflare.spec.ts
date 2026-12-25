import { test, expect, loginViaApi } from "../../e2e/fixtures";

const ACCOUNT_ID = "1a2b3c4d5e6f7890abcdef1234567890";
const TUNNEL_ID = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";

test.describe("Cloudflare Tunnel Settings", () => {
  const clear = { cloudflare_api_token: "", cloudflare_account_id: "", cloudflare_tunnel_id: "" };

  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    expect((await page.request.patch("/api/v1/settings", { data: clear })).ok()).toBeTruthy();
    await page.goto("/settings/cloudflare-tunnel/");
  });

  test.afterEach(async ({ page }) => {
    await page.request.patch("/api/v1/settings", { data: clear });
  });

  test("save and reload persists account ID, tunnel ID and API token", async ({ page }) => {
    const token = page.locator("#cf-api-token");
    const tokenLabel = page.locator('label[for="cf-api-token"]');
    await expect(tokenLabel).toBeVisible({ timeout: 15_000 });
    await expect(tokenLabel).not.toContainText("(saved)");

    await token.fill("e2e-cf-token-secret");
    await page.locator("#cf-account-id").fill(ACCOUNT_ID);
    await page.locator("#cf-tunnel-id").fill(TUNNEL_ID);
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Cloudflare Tunnel settings saved.")).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(page.locator("#cf-account-id")).toHaveValue(ACCOUNT_ID, { timeout: 15_000 });
    await expect(page.locator("#cf-tunnel-id")).toHaveValue(TUNNEL_ID);
    // The server never returns the token; the badge says that one is stored.
    await expect(tokenLabel).toContainText("(saved)");
    await expect(token).toHaveValue("");
    await page.screenshot({ path: "tests/screenshots/settings-cloudflare-tunnel-persisted.png" });
  });

  test("malformed IDs are marked while typing", async ({ page }) => {
    const accountError = page.getByText("Must be a 32-character hex string.");
    const tunnelError = page.getByText("Must be a valid UUID format.");
    await page.locator("#cf-account-id").fill("not-an-account");
    await page.locator("#cf-tunnel-id").fill("not-a-tunnel");
    await expect(accountError).toBeVisible();
    await expect(tunnelError).toBeVisible();

    await page.locator("#cf-account-id").fill(ACCOUNT_ID);
    await page.locator("#cf-tunnel-id").fill(TUNNEL_ID);
    await expect(accountError).toHaveCount(0);
    await expect(tunnelError).toHaveCount(0);
  });
});
