import { test, expect } from "../../e2e/fixtures";
import { WAN_IP, mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test("Gateway DDNS: record status and Force update as a direct command", async ({ authenticatedPage: page }) => {
  test.setTimeout(60_000);
  const gw = await mockGateway(page);
  await page.goto("/gateway/ddns/");
  await expect(page.getByRole("heading", { name: "DDNS", level: 1 })).toBeVisible();
  const record = page.getByTestId("ddns-record");
  await expect(record).toHaveCount(1);
  await expect(record).toContainText("home.example.net");
  await expect(record).toContainText(WAN_IP);
  await expect(record).toContainText("in sync");
  await expect(page.getByTestId("kpi-ddns-state")).toContainText("in sync");
  await expect(page.getByTestId("ddns-protected")).toContainText("protected in contract v1.1");
  await screenshotThemes(page, "gateway-ddns");

  await page.getByTestId("ddns-force").click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  await expect(dialog).toContainText("direct command");
  await dialog.getByTestId("gateway-apply-submit").click();
  const banner = page.getByTestId("change-banner");
  await expect(banner).toHaveAttribute("data-state", "confirmed");
  await expect(banner).toContainText("Force DDNS update");
  expect(gw.requests.find((r) => r.method === "POST" && r.path === "/changes")?.body).toEqual({ operation: "update_ddns" });
  await expect(page.getByTestId("ddns-run").filter({ hasText: "ddns-force" })).toContainText("success");
});
