import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** Lab page for the DDNS client of the Controller. Entries are only stored, no provider is contacted. */
test("a DDNS entry can be added, edited, disabled and deleted", async ({ page }) => {
  const host = `e2e-${Date.now()}.example.com`;
  const row = page.getByRole("row").filter({ hasText: host });
  const add = page.getByRole("dialog", { name: "Add DDNS Entry" });
  const edit = page.getByRole("dialog", { name: "Edit DDNS Entry" });
  await loginViaApi(page);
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
  await expect(row).toContainText("cloudflare", { timeout: 15_000 });
  await expect(row).toContainText("MikroTik");
  await expect(row.getByRole("switch")).toBeChecked();

  // Icon buttons without a name: edit, then delete.
  await row.getByRole("button").first().click();
  await expect(edit.getByPlaceholder("home.example.com")).toHaveValue(host);
  // The token is never sent back.
  await expect(edit.getByPlaceholder("Leave blank to keep")).toHaveValue("");
  await edit.getByPlaceholder("example.com (for Cloudflare)").fill("zone.example.com");
  await edit.getByRole("button", { name: "Update" }).click();
  await expect(row).toContainText("(zone.example.com)", { timeout: 15_000 });
  await row.getByRole("switch").click();
  await expect(page.getByText("DDNS entry disabled")).toBeVisible({ timeout: 15_000 });

  await page.reload();
  await expect(row).toContainText("(zone.example.com)", { timeout: 15_000 });
  await expect(row).toContainText("Disabled");
  await expect(row.getByRole("switch")).not.toBeChecked();
  await page.screenshot({ path: "tests/screenshots/ddns-entry.png", fullPage: true });

  await row.getByRole("button").last().click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText("DDNS entry deleted")).toBeVisible({ timeout: 15_000 });
  await page.reload();
  await expect(page.getByText("No DDNS entries configured")).toBeVisible({ timeout: 15_000 });
});
