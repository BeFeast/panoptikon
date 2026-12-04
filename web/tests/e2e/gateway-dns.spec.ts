import { test, expect } from "../../e2e/fixtures";
import { banner, confirmPending, expectPending, openGateway, shot } from "../../e2e/gateway-helpers";

test.describe("Gateway DNS", () => {
  test("host override: create → banner → confirm → reload persists", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dns");
    await expect(page.getByRole("heading", { name: "DNS Resolver", level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("host-row-nas.home.example")).toBeVisible();

    await page.getByTestId("add-host-override").click();
    const sheet = page.getByTestId("host-override-sheet");
    await sheet.locator("#ho-host").fill("media");
    await sheet.locator("#ho-domain").fill("home.example");
    await sheet.locator("#ho-ips").fill("192.0.2.30, 192.0.2.31");
    await sheet.locator("#ho-description").fill("Media server");
    await sheet.getByRole("button", { name: "Save & apply" }).click();

    await expectPending(page, "media");
    await shot(page, "gateway-dns-pending-banner");
    expect(mock.writes().map((w) => `${w.method} ${w.path}`)).toEqual(["POST /dns/hosts"]);
    expect(mock.writes()[0].query).toContain("confirm_timeout=300");

    await confirmPending(page);
    await page.reload();
    const row = page.getByTestId("host-row-media.home.example");
    await expect(row).toBeVisible({ timeout: 15_000 });
    await expect(row).toContainText("192.0.2.30, 192.0.2.31");
    await expect(row).toContainText("Media server");
    await shot(page, "gateway-dns-host-persisted");
  });

  test("host override: edit and delete", async ({ page }) => {
    await openGateway(page, "/gateway/dns");
    await page.getByRole("button", { name: "Edit proxy.home.example" }).click();
    const sheet = page.getByTestId("host-override-sheet");
    await expect(sheet.locator("#ho-ips")).toHaveValue("192.0.2.20");
    await sheet.locator("#ho-ips").fill("192.0.2.21");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("host-row-proxy.home.example")).toContainText("192.0.2.21", { timeout: 15_000 });

    await page.getByRole("button", { name: "Delete proxy.home.example" }).click();
    await page.getByRole("button", { name: "Delete & apply" }).click();
    await expectPending(page);
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("host-row-nas.home.example")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("host-row-proxy.home.example")).toHaveCount(0);
    await shot(page, "gateway-dns-host-deleted");
  });

  test("host override: validation errors next to fields, nothing sent", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dns");
    await page.getByTestId("add-host-override").click();
    const sheet = page.getByTestId("host-override-sheet");
    await sheet.locator("#ho-host").fill("nas");
    await sheet.locator("#ho-domain").fill("home.example");
    await sheet.locator("#ho-ips").fill("192.0.2.300");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expect(sheet.getByTestId("ho-ips-error")).toContainText("Not an IP address: 192.0.2.300");
    await expect(sheet.getByTestId("ho-host-error")).toContainText("already exists");
    await shot(page, "gateway-dns-validation");
    expect(mock.writes()).toHaveLength(0);
    await expect(banner(page)).toHaveCount(0);
  });

  test("zone: not confirmed → rolled back after the deadline", async ({ page }) => {
    await openGateway(page, "/gateway/dns#zones", { confirmTimeoutOverride: 4 });
    await expect(page.getByTestId("zone-row-lab.example")).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("add-zone").click();
    const sheet = page.getByTestId("zone-sheet");
    await sheet.locator("#zone-name").fill("app.lab.example");
    await sheet.getByRole("combobox", { name: "Zone type" }).click();
    await page.getByRole("option", { name: "Transparent carve-out" }).click();
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    await expect(page.getByTestId("zone-row-app.lab.example")).toBeVisible();

    const b = banner(page);
    await expect(b).toHaveAttribute("data-state", "rolled_back", { timeout: 20_000 });
    await expect(b).toContainText("Change rolled back");
    await expect(b).toContainText("Confirm deadline expired");
    await shot(page, "gateway-dns-rolled-back");
    await page.reload();
    await expect(page.getByTestId("zone-row-lab.example")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("zone-row-app.lab.example")).toHaveCount(0);
    // The outcome survives the reload until dismissed.
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back");
  });

  test("domain override: create → confirm → reload persists; settings are read-only", async ({ page }) => {
    await openGateway(page, "/gateway/dns#domains");
    await expect(page.getByTestId("domain-row-corp.example")).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("add-domain-override").click();
    const sheet = page.getByTestId("domain-override-sheet");
    await sheet.locator("#do-domain").fill("partner.example");
    await sheet.locator("#do-servers").fill("198.51.100.20@5353, 198.51.100.21");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page, "partner.example");
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("domain-row-partner.example")).toContainText("198.51.100.20@5353, 198.51.100.21", { timeout: 15_000 });

    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.getByText("DNS over TLS to upstream")).toBeVisible();
    await expect(page.getByText("DNS rebinding protection")).toBeVisible();
    await expect(page.getByText("198.51.100.53, 198.51.100.54")).toBeVisible();
    await shot(page, "gateway-dns-settings");
  });
});
