import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test("Gateway logs: firewall drops by default, quick journals, search, deep link survives reload", async ({ authenticatedPage: page }) => {
  test.setTimeout(60_000);
  const gw = await mockGateway(page);
  await page.goto("/gateway/logs/");
  await expect(page.getByRole("heading", { name: "Logs", level: 1 })).toBeVisible();
  await expect(page.getByTestId("log-line").first()).toContainText("pgw-drop IN=ppp0");
  await expect(page.getByTestId("log-line")).toHaveCount(30);
  expect(gw.requests.some((r) => r.path === "/logs")).toBe(true);
  await screenshotThemes(page, "gateway-logs");

  await page.getByTestId("logs-search").fill("DPT=3389");
  await expect(page.getByTestId("log-line")).toHaveCount(7);
  await page.getByTestId("logs-search").fill("");

  await page.getByTestId("logs-quick-panoptikon-gw-apply").click();
  await expect(page).toHaveURL(/unit=panoptikon-gw-apply/);
  await expect(page.getByTestId("logs-body")).toContainText("generation 4: Host override with no confirm · rolled back");

  await page.getByTestId("logs-quick-ppp@wan").click();
  await expect(page.getByTestId("logs-body")).toContainText("Using interface ppp0");
  await page.getByTestId("logs-since").selectOption("1d");
  await page.reload();
  await expect(page.getByTestId("logs-unit")).toHaveValue("ppp@wan");
  await expect(page.getByTestId("logs-since")).toHaveValue("1d");
  await expect(page.getByTestId("logs-body")).toContainText("Using interface ppp0");
  const last = gw.requests.filter((r) => r.path === "/logs").at(-1);
  expect(last).toBeTruthy();
});
