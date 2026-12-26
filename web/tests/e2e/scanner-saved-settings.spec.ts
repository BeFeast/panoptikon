import { test, expect, loginViaApi } from "../../e2e/fixtures";

// The server under test really scans what is saved here: loopback only.
const valid = "127.0.0.1/32, 127.0.0.2/32";

test.describe("Settings — subnets to scan", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test.afterEach(async ({ page }) => {
    // Empty is the state of a new database: the config file counts.
    const reset = await page.request.patch("/api/v1/settings", { data: { scan_subnets: "" } });
    expect(reset.ok()).toBeTruthy();
  });

  test("an invalid subnet is refused, a valid one survives a reload", async ({ page }) => {
    await page.goto("/settings/scanner");
    const subnets = page.locator("#scan-subnets");
    const save = page.getByRole("button", { name: "Save" });
    await expect(subnets).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("scan-subnets-help")).toContainText(
      "Leave empty to use the subnets from the config file.",
    );
    const before = await subnets.inputValue();

    for (const [typed, message] of [
      ["127.0.0.1/32, 127.0.0.300/32", 'Invalid subnet "127.0.0.300/32"'],
      ["127.0.0.0/8", 'Subnet "127.0.0.0/8" is too large'],
    ]) {
      await subnets.fill(typed);
      await save.click();
      await expect(page.getByText(message)).toBeVisible();
      const stored = await (await page.request.get("/api/v1/settings")).json();
      expect(stored.scan_subnets).toBe(before);
    }
    await page.screenshot({ path: "tests/screenshots/settings-scanner-subnet-refused.png" });

    await subnets.fill(valid);
    await save.click();
    await expect(page.getByText("Scanner settings saved.")).toBeVisible();

    await page.reload();
    await expect(subnets).toHaveValue(valid, { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/settings-scanner-subnets-persisted.png" });
  });
});
