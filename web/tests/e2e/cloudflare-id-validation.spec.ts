import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

const ACCOUNT_ID = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";
const TUNNEL_ID = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const ACCOUNT_ERROR = "Must be a 32-character hex string.";
const TUNNEL_ERROR = "Must be a valid UUID format.";

const account = (page: Page) => page.locator("#cf-account-id");
const tunnel = (page: Page) => page.locator("#cf-tunnel-id");
const save = (page: Page) => page.getByTestId("save-button");
const saved = (page: Page) => page.getByText("Cloudflare Tunnel settings saved.");

/**
 * Keeps the IDs of this page in the test: the server is shared with the specs
 * that save real ones, and it no longer accepts the malformed value that an
 * older version could store. The answers are otherwise those of the server.
 */
async function openWithStored(page: Page, stored: Record<string, string | null>) {
  const sent: Record<string, string>[] = [];
  await page.route("**/api/v1/settings", async (route) => {
    const current = await (await page.request.get("/api/v1/settings")).json();
    if (route.request().method() === "PATCH") {
      const body = route.request().postDataJSON() as Record<string, string>;
      sent.push(body);
      for (const [key, value] of Object.entries(body)) stored[key] = value || null;
    }
    await route.fulfill({ json: { ...current, ...stored } });
  });
  await page.goto("/settings/cloudflare-tunnel/");
  await expect(account(page)).toHaveValue(stored.cloudflare_account_id ?? "", { timeout: 15_000 });
  return sent;
}

test.describe("Cloudflare account ID and tunnel ID (#1071)", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("a malformed ID cannot be saved, a correct one survives a reload and can be cleared", async ({ page }) => {
    const sent = await openWithStored(page, { cloudflare_account_id: null, cloudflare_tunnel_id: null });

    await account(page).fill("not-an-id");
    await expect(page.getByText(ACCOUNT_ERROR)).toBeVisible();
    await expect(save(page)).toBeDisabled();
    await page.screenshot({ path: "tests/screenshots/cloudflare-id-malformed.png" });

    await account(page).fill(ACCOUNT_ID);
    await expect(save(page)).toBeEnabled();
    await tunnel(page).fill("not-a-uuid");
    await expect(page.getByText(TUNNEL_ERROR)).toBeVisible();
    await expect(save(page)).toBeDisabled();

    await tunnel(page).fill(TUNNEL_ID);
    await save(page).click();
    await expect(saved(page)).toBeVisible();
    await page.reload();
    await expect(account(page)).toHaveValue(ACCOUNT_ID, { timeout: 15_000 });
    await expect(tunnel(page)).toHaveValue(TUNNEL_ID);

    await account(page).fill("");
    await save(page).click();
    await expect(saved(page)).toBeVisible();
    await page.reload();
    await expect(tunnel(page)).toHaveValue(TUNNEL_ID, { timeout: 15_000 });
    await expect(account(page)).toHaveValue("");
    expect(sent).toEqual([
      { cloudflare_account_id: ACCOUNT_ID, cloudflare_tunnel_id: TUNNEL_ID },
      { cloudflare_account_id: "" },
    ]);
  });

  test("a malformed ID stored earlier does not block the other fields", async ({ page }) => {
    const sent = await openWithStored(page, { cloudflare_account_id: "not-an-id", cloudflare_tunnel_id: null });
    await expect(page.getByText(ACCOUNT_ERROR)).toBeVisible();

    await tunnel(page).fill(TUNNEL_ID);
    await save(page).click();
    await expect(saved(page)).toBeVisible();
    expect(sent).toEqual([{ cloudflare_tunnel_id: TUNNEL_ID }]);
  });

  test("the server refuses a malformed ID and the form shows its reason", async ({ page }) => {
    for (const [key, message] of [
      ["cloudflare_account_id", "Cloudflare account ID must be a 32-character hex string"],
      ["cloudflare_tunnel_id", "Cloudflare tunnel ID must be a UUID"],
    ]) {
      const refused = await page.request.patch("/api/v1/settings", { data: { [key]: "not-an-id" } });
      expect(refused.status()).toBe(400);
      expect(await refused.json()).toEqual({ code: "validation_error", message });
    }

    // The form checks first, so only a changed request reaches the refusal.
    await page.route("**/api/v1/settings", (route) =>
      route.request().method() === "PATCH"
        ? route.continue({ postData: JSON.stringify({ cloudflare_account_id: "not-an-id" }) })
        : route.continue(),
    );
    await page.goto("/settings/cloudflare-tunnel/");
    await page.locator("#cf-api-token").fill("e2e-token", { timeout: 15_000 });
    await save(page).click();
    await expect(page.getByText("Cloudflare account ID must be a 32-character hex string")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/cloudflare-id-refused.png" });
  });
});
