import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** The E2E server has no Unbound: records and lists are only stored, nothing is downloaded. */
test.describe("DNS settings save and reload", () => {
  test.beforeEach(({ page }) => loginViaApi(page));

  test("Unbound socket path", async ({ page }) => {
    const path = page.locator("#control-path");
    const open = () => page.getByRole("button", { name: "Configure" }).click({ timeout: 15_000 });
    try {
      await page.goto("/settings/dns/");
      await open();
      await path.fill("/run/e2e-unbound.ctl");
      await page.getByRole("button", { name: "Save", exact: true }).click();
      await expect(page.getByText("Unbound settings saved")).toBeVisible({ timeout: 15_000 });

      await page.reload();
      await open();
      await expect(path).toHaveValue("/run/e2e-unbound.ctl", { timeout: 15_000 });
      await page.screenshot({ path: "tests/screenshots/settings-dns-socket-path.png" });
    } finally {
      await page.request.patch("/api/v1/settings", { data: { unbound_control_path: "" } });
    }
  });

  test("DNS record: add, edit, disable, delete", async ({ page }) => {
    const host = `e2e-${Date.now()}.example.test`;
    const row = page.getByRole("row", { name: new RegExp(host) });
    await page.goto("/settings/dns/");

    await page.getByRole("button", { name: "Add Record" }).click({ timeout: 15_000 });
    await page.locator("#hostname").fill(host);
    await page.locator("#ip-address").fill("not-an-address");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText("Invalid IPv4 address format")).toBeVisible();
    await page.locator("#ip-address").fill("192.0.2.10");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(row).toContainText("192.0.2.10", { timeout: 15_000 });

    // Icon buttons without a name: edit, then delete.
    await row.getByRole("button").first().click();
    await expect(page.locator("#hostname")).toHaveValue(host);
    await page.locator("#ip-address").fill("192.0.2.11");
    await page.getByRole("button", { name: "Update" }).click();
    await expect(row).toContainText("192.0.2.11", { timeout: 15_000 });
    await row.getByRole("switch").click();
    await expect(page.getByText(`${host} disabled`)).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(row).toContainText("192.0.2.11", { timeout: 15_000 });
    await expect(row.getByRole("switch")).not.toBeChecked();
    await page.screenshot({ path: "tests/screenshots/settings-dns-record.png" });

    await row.getByRole("button").last().click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText(`Deleted ${host}`)).toBeVisible({ timeout: 15_000 });
    await page.reload();
    await expect(page.getByRole("button", { name: "Add Record" })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("No DNS records configured yet")).toBeVisible({ timeout: 15_000 });
    await expect(row).toHaveCount(0);
  });

  test("blocklist: add, disable, delete", async ({ page }) => {
    const name = `e2e list ${Date.now()}`;
    const row = page.getByRole("row", { name: new RegExp(name) });
    await page.goto("/settings/dns-blocklists/");

    await page.getByRole("button", { name: "Add Blocklist" }).click({ timeout: 15_000 });
    await page.locator("#bl-name").fill(name);
    await page.locator("#bl-url").fill("https://lists.example.test/hosts");
    await page.locator("#bl-refresh").fill("48");
    await page.getByRole("button", { name: "Create" }).click();
    await expect(row.getByRole("switch")).toBeChecked({ timeout: 15_000 });
    await row.getByRole("switch").click();
    await expect(page.getByText(`${name} disabled`)).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(row).toContainText("https://lists.example.test/hosts", { timeout: 15_000 });
    await expect(row).toContainText("48h");
    await expect(row.getByRole("switch")).not.toBeChecked();
    await page.screenshot({ path: "tests/screenshots/settings-dns-blocklist.png" });

    await row.getByRole("button").last().click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText(`Deleted ${name}`)).toBeVisible({ timeout: 15_000 });
    await page.reload();
    await expect(page.getByText("No blocklists configured yet")).toBeVisible({ timeout: 15_000 });
  });

  test("domain override: add and remove", async ({ page }) => {
    const domain = `e2e-${Date.now()}.example.test`;
    const row = page.getByRole("row", { name: new RegExp(domain) });
    const openOverrides = () => page.getByRole("tab", { name: "Overrides" }).click({ timeout: 15_000 });
    await page.goto("/settings/dns-blocklists/");
    await openOverrides();

    await page.getByRole("button", { name: "Add Override" }).click();
    await page.locator("#ovr-domain").fill(domain);
    await page.locator("#ovr-action").selectOption("blacklist");
    await page.getByRole("dialog").getByRole("button", { name: "Add Override" }).click();
    await expect(row).toContainText("blacklist", { timeout: 15_000 });

    await page.reload();
    await openOverrides();
    await expect(row).toContainText("blacklist", { timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/settings-dns-override.png" });

    await row.getByRole("button").click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Remove" }).click();
    await expect(page.getByText(`Removed override for ${domain}`)).toBeVisible({ timeout: 15_000 });
    await page.reload();
    await openOverrides();
    await expect(page.getByText("No domain overrides configured")).toBeVisible({ timeout: 15_000 });
  });
});
