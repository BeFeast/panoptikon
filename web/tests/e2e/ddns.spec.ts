import type { Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** Lab page for the DDNS client of the Controller. Entries are only stored, no provider is contacted. */
test.describe("DDNS entries", () => {
  let host: string;

  test.beforeEach(async ({ page }) => {
    host = `e2e-${Date.now()}.example.com`;
    await loginViaApi(page);
  });

  test.afterEach(async ({ page }) => {
    const entries: { id: string; hostname: string }[] = await (await page.request.get("/api/v1/ddns")).json();
    for (const entry of entries.filter((e) => e.hostname === host)) await page.request.delete(`/api/v1/ddns/${entry.id}`);
  });

  const row = (page: Page) => page.getByRole("row").filter({ hasText: host });

  test("a new entry survives a reload", async ({ page }) => {
    const add = page.getByRole("dialog", { name: "Add DDNS Entry" });
    await page.goto("/ddns/");
    await page.getByRole("button", { name: "Add Entry" }).click({ timeout: 15_000 });
    // MikroTik is the only router left, so there is nothing to choose.
    await expect(add.getByText("Provider", { exact: true })).toBeVisible();
    await expect(add.getByText("Router Type")).toHaveCount(0);
    await add.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText("Hostname is required")).toBeVisible();
    await add.getByPlaceholder("home.example.com").fill(host);
    await add.getByPlaceholder("example.com (for Cloudflare)").fill("example.com");
    await add.getByPlaceholder("API token (Cloudflare, etc.)").fill("e2e-ddns-token");
    await page.screenshot({ path: "tests/screenshots/ddns-add-entry.png" });
    await add.getByRole("button", { name: "Create" }).click();
    await expect(add).toHaveCount(0, { timeout: 15_000 });

    await page.reload();
    await expect(row(page)).toContainText("cloudflare", { timeout: 15_000 });
    await expect(row(page)).toContainText("(example.com)");
    await expect(row(page)).toContainText("MikroTik");
    await expect(row(page).getByRole("switch")).toBeChecked();
    // Icon buttons without a name: edit, then delete. The token is never sent back.
    await row(page).getByRole("button").first().click();
    const edit = page.getByRole("dialog", { name: "Edit DDNS Entry" });
    await expect(edit.getByPlaceholder("home.example.com")).toHaveValue(host);
    await expect(edit.getByPlaceholder("Leave blank to keep")).toHaveValue("");
  });

  test("an entry can be edited, disabled and deleted", async ({ page }) => {
    const created = await page.request.post("/api/v1/ddns", {
      data: { provider: "cloudflare", hostname: host, zone: "example.com", ip_source: "wan", protocol: "ipv4", enabled: true, router_type: "mikrotik" },
    });
    expect(created.status(), await created.text()).toBe(201);
    await page.goto("/ddns/");
    await row(page).getByRole("button").first().click({ timeout: 15_000 });
    const edit = page.getByRole("dialog", { name: "Edit DDNS Entry" });
    await edit.getByPlaceholder("example.com (for Cloudflare)").fill("zone.example.com");
    await edit.getByRole("button", { name: "Update" }).click();
    await expect(row(page)).toContainText("(zone.example.com)", { timeout: 15_000 });
    await row(page).getByRole("switch").click();
    await expect(page.getByText("DDNS entry disabled")).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(row(page)).toContainText("(zone.example.com)", { timeout: 15_000 });
    await expect(row(page)).toContainText("Disabled");
    await expect(row(page).getByRole("switch")).not.toBeChecked();
    await page.screenshot({ path: "tests/screenshots/ddns-entry.png", fullPage: true });

    await row(page).getByRole("button").last().click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("DDNS entry deleted")).toBeVisible({ timeout: 15_000 });
    await expect(row(page)).toHaveCount(0);
    const left: { hostname: string }[] = await (await page.request.get("/api/v1/ddns")).json();
    expect(left.map((e) => e.hostname)).not.toContain(host);
  });
});
