import { test, expect } from "../../e2e/fixtures";
import { banner, confirmPending, expectPending, openGateway, shot } from "../../e2e/gateway-helpers";

test.describe("Gateway transactions", () => {
  test("sidebar has the Gateway section", async ({ page }) => {
    await openGateway(page, "/gateway");
    const nav = page.locator("aside nav");
    for (const href of ["/gateway", "/gateway/dns", "/gateway/dhcp", "/gateway/port-forwards"]) {
      // The static export (trailingSlash) renders hrefs with a trailing slash.
      await expect(nav.locator(`a[href="${href}"], a[href="${href}/"]`)).toBeVisible({ timeout: 15_000 });
    }
    await expect(page.getByRole("heading", { name: "Gateway", level: 1 })).toBeVisible();
    await expect(page.getByText("203.0.113.7")).toBeVisible();
    await shot(page, "gateway-overview");
  });

  test("pending banner survives reload and navigation; confirm from another page", async ({ page }) => {
    await openGateway(page, "/gateway/port-forwards");
    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.locator("#pf-ext").fill("8080");
    await sheet.locator("#pf-target").fill("192.0.2.25");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    const before = await page.getByTestId("gateway-tx-countdown").textContent();

    await page.reload();
    await expectPending(page, "8080");
    await page.goto("/dashboard");
    await expectPending(page);
    const after = await page.getByTestId("gateway-tx-countdown").textContent();
    expect(after! <= before!).toBe(true);
    await shot(page, "gateway-banner-on-dashboard");

    await confirmPending(page);
    await page.goto("/gateway/port-forwards");
    await expect(page.getByTestId("forward-row-tcp-8080")).toBeVisible({ timeout: 15_000 });
  });

  test("batch: stage edits on two screens, apply once with If-Match", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dns");
    await expect(page.getByTestId("host-row-nas.home.example")).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("add-host-override").click();
    let sheet = page.getByTestId("host-override-sheet");
    await sheet.locator("#ho-host").fill("camera");
    await sheet.locator("#ho-ips").fill("192.0.2.33");
    await sheet.getByRole("button", { name: "Add to batch" }).click();
    await expect(page.getByTestId("gw-staged-panel")).toContainText("1 staged change");

    await page.goto("/gateway/port-forwards");
    await expect(page.getByTestId("gw-staged-panel")).toContainText("1 staged change", { timeout: 15_000 });
    await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible();
    await page.getByRole("button", { name: "Delete TCP 443" }).click();
    await page.getByRole("button", { name: "Add to batch" }).click();
    const panel = page.getByTestId("gw-staged-panel");
    await expect(panel).toContainText("2 staged changes");
    await expect(panel).toContainText("camera.home.example");
    await expect(panel).toContainText("tcp-443");
    await shot(page, "gateway-batch-staged");
    expect(mock.writes()).toHaveLength(0);

    await panel.getByRole("button", { name: "Apply 2 changes" }).click();
    await expectPending(page, "camera");
    const writes = mock.writes();
    expect(writes).toHaveLength(1);
    expect(writes[0].method).toBe("PUT");
    expect(writes[0].path).toBe("/desired-state");
    expect(writes[0].ifMatch).toMatch(/^".+"$/);
    await expect(page.getByTestId("gw-staged-panel")).toHaveCount(0);

    await confirmPending(page);
    await page.reload();
    await expect(page.getByText("No port forwards")).toBeVisible({ timeout: 15_000 });
    await page.goto("/gateway/dns");
    await expect(page.getByTestId("host-row-camera.home.example")).toBeVisible({ timeout: 15_000 });
  });

  test("read-only role cannot edit", async ({ page }) => {
    await openGateway(page, "/gateway/dhcp#leases", { canWrite: false });
    await expect(page.getByText("Read-only", { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("button", { name: "Reserve 192.0.2.120" })).toBeDisabled();
    await page.getByRole("tab", { name: /Reservations/ }).click();
    await expect(page.getByTestId("add-reservation")).toBeDisabled();
    await page.getByTestId("add-reservation-locked").hover();
    await expect(page.getByRole("tooltip")).toContainText("read-only");
    await shot(page, "gateway-read-only");
    await expect(banner(page)).toHaveCount(0);
  });
});
