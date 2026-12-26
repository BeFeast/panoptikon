import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

const DEFAULTS = { dnssec_enabled: false, dot_enabled: false, dot_servers: [] };

test.describe("DNS Security settings page", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    expect((await page.request.patch("/api/v1/dns-security", { data: DEFAULTS })).ok()).toBeTruthy();
    await page.goto("/settings/dns-security/");
  });

  test.afterEach(async ({ page }) => {
    await page.request.patch("/api/v1/dns-security", { data: DEFAULTS });
  });

  test("DNSSEC and DoT switches stay on after a reload", async ({ page }) => {
    const dnssec = page.getByTestId("dnssec-toggle");
    const dot = page.getByTestId("dot-toggle");
    await expect(dnssec).not.toBeChecked({ timeout: 15_000 });
    await expect(dot).not.toBeChecked();

    await dnssec.click();
    await expect(page.getByText("DNSSEC enabled")).toBeVisible({ timeout: 15_000 });
    await dot.click();
    await expect(page.getByText("DNS-over-TLS enabled")).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await expect(dnssec).toBeChecked({ timeout: 15_000 });
    await expect(dot).toBeChecked();
    await page.screenshot({ path: "tests/screenshots/dns-security-persisted.png", fullPage: true });
  });

  test("a DoT server can be added and removed", async ({ page }) => {
    await page.getByRole("button", { name: "Add Server" }).click({ timeout: 15_000 });
    const dialog = page.getByRole("dialog", { name: "Add DoT Upstream Server" });
    await expect(dialog.getByLabel("Port")).toHaveValue("853");
    await dialog.getByLabel("Name").fill("e2e resolver");
    await dialog.getByLabel("Address").fill("192.0.2.53");
    await dialog.getByLabel("Port").fill("8853");
    await dialog.getByRole("button", { name: "Add Server" }).click();
    await expect(dialog).toHaveCount(0, { timeout: 15_000 });

    await page.reload();
    const server = page.getByRole("row", { name: /e2e resolver/ });
    await expect(server).toContainText("192.0.2.53", { timeout: 15_000 });
    await expect(server).toContainText("8853");
    await expect(server.getByRole("switch")).toBeChecked();
    await page.screenshot({ path: "tests/screenshots/dns-security-server.png", fullPage: true });

    // The only plain button of the row deletes the server.
    await server.getByRole("button").click();
    await expect(page.getByText("Removed DoT server")).toBeVisible({ timeout: 15_000 });
    await page.reload();
    await expect(page.getByText("No DoT upstream servers configured")).toBeVisible({ timeout: 15_000 });
  });
});
