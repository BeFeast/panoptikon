import { test, expect } from "../../e2e/fixtures";
import { banner, confirmPending, expectPending, openGateway, shot } from "../../e2e/gateway-helpers";

test.describe("Gateway port forwards", () => {
  test("create → banner → confirm → reload persists; outbound is listed", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
    await expect(page.getByRole("heading", { name: "Port Forwards", level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("forward-row-tcp-443")).toContainText("192.0.2.20");
    await expect(page.getByTestId("outbound-nat")).toContainText("192.0.2.40/32");
    await expect(page.getByTestId("outbound-nat")).toContainText("Mode: hybrid");

    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.getByRole("combobox", { name: "Protocol" }).click();
    await page.getByRole("option", { name: "TCP+UDP" }).click();
    await sheet.locator("#pf-ext").fill("51820");
    // Target port follows the external port until edited.
    await expect(sheet.locator("#pf-target-port")).toHaveValue("51820");
    await sheet.locator("#pf-target").fill("192.0.2.40");
    await sheet.locator("#pf-description").fill("VPN");
    await sheet.getByRole("button", { name: "Save & apply" }).click();

    await expectPending(page, "51820");
    expect(mock.writes()[0]).toMatchObject({
      method: "POST",
      path: "/nat/forwards",
      body: { protocol: "tcp/udp", external_port: 51820, target: "192.0.2.40", target_port: 51820, description: "VPN" },
    });
    await shot(page, "gateway-port-forward-pending");
    await confirmPending(page);
    await page.reload();
    const row = page.getByTestId("forward-row-tcpudp-51820");
    await expect(row).toBeVisible({ timeout: 15_000 });
    await expect(row).toContainText("TCP+UDP");
    await expect(row).toContainText("VPN");
    await shot(page, "gateway-port-forward-persisted");
  });

  test("edit and delete", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
    await page.getByRole("button", { name: "Edit TCP 443" }).click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.locator("#pf-target-port").fill("8443");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    expect(mock.writes()[0]).toMatchObject({ method: "PUT", path: "/nat/forwards/tcp-443" });
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("forward-row-tcp-443")).toContainText("8443", { timeout: 15_000 });

    await page.getByRole("button", { name: "Delete TCP 443" }).click();
    await page.getByRole("button", { name: "Delete & apply" }).click();
    await expectPending(page);
    await confirmPending(page);
    await page.reload();
    await expect(page.getByText("No port forwards")).toBeVisible({ timeout: 15_000 });
  });

  test("validation: overlapping port and bad target", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.getByRole("combobox", { name: "Protocol" }).click();
    await page.getByRole("option", { name: "TCP+UDP" }).click();
    await sheet.locator("#pf-ext").fill("443");
    await sheet.locator("#pf-target").fill("192.0.2.999");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expect(sheet.getByTestId("pf-ext-error")).toContainText("TCP 443 is already forwarded to 192.0.2.20");
    await expect(sheet.getByTestId("pf-target-error")).toContainText("Not an IPv4 address");
    await sheet.locator("#pf-ext").fill("70000");
    await expect(sheet.getByTestId("pf-ext-error")).toContainText("Port 1–65535");
    await shot(page, "gateway-port-forward-validation");
    expect(mock.writes()).toHaveLength(0);
  });

  test("not confirmed → rolled back after the deadline", async ({ page }) => {
    await openGateway(page, "/gateway/port-forwards", { confirmTimeoutOverride: 4 });
    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.locator("#pf-ext").fill("2222");
    await sheet.locator("#pf-target").fill("192.0.2.50");
    await sheet.locator("#pf-target-port").fill("22");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    await expect(page.getByTestId("forward-row-tcp-2222")).toBeVisible();
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 20_000 });
    await expect(banner(page)).toContainText("Confirm deadline expired");
    await shot(page, "gateway-port-forward-rolled-back");
    await page.reload();
    await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("forward-row-tcp-2222")).toHaveCount(0);
  });
});
