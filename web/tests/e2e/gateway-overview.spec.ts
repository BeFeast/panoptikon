import { test, expect } from "../../e2e/fixtures";
import { WAN_IP, mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test.describe("Gateway overview", () => {
  test("shows WAN, monitor, system, services and the generation strip; menu has both Gateway groups", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    await mockGateway(page);
    await page.goto("/gateway/");
    await expect(page.getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
    await expect(page.getByTestId("wan-ipv4")).toHaveText(WAN_IP);
    await expect(page.getByTestId("kpi-wan")).toContainText("up");
    await expect(page.getByTestId("kpi-monitor")).toContainText("0% loss");
    await expect(page.getByTestId("gateway-generation-pill")).toHaveText(/gen 5 · in sync/);
    await expect(page.getByTestId("gw-desired")).toContainText("generation 5 confirmed");
    await expect(page.getByTestId("gw-observed")).toContainText("matches applied");
    await expect(page.getByTestId("gateway-service")).toHaveCount(7);
    await expect(page.getByTestId("gateway-system")).toContainText("Memory");
    await expect(page.getByTestId("gateway-recent-generations")).toContainText("Port forward removed: tcp 8443");
    // Rates come from counter deltas between polls.
    await expect(page.getByTestId("traffic-trend")).toHaveAttribute("data-points", /^[2-9]|\d{2,}$/, { timeout: 20_000 });
    await expect(page.getByTestId("rate-down")).toContainText("bit/s");

    const nav = page.getByRole("navigation", { name: "Main navigation" });
    for (const name of ["Firewall", "DDNS", "Diagnostics", "Logs", "History"]) {
      await expect(nav.getByRole("link", { name, exact: true })).toBeVisible();
    }
    // Pages of the other lane and unadvertised Gateway services stay hidden.
    for (const name of ["DNS", "DHCP", "Port forwards", "VPN", "Multi-WAN"]) {
      await expect(nav.getByRole("link", { name, exact: true })).toHaveCount(0);
    }
    await screenshotThemes(page, "gateway-overview");
  });

  test("restarting ppp@wan needs the typed name and runs as a direct command", async ({ authenticatedPage: page }) => {
    const gw = await mockGateway(page);
    await page.goto("/gateway/");
    await page.locator('[data-testid="gateway-service"][data-unit="ppp@wan"]').getByRole("button", { name: "Restart" }).click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    await expect(dialog).toContainText("The internet goes down");
    const submit = dialog.getByTestId("gateway-apply-submit");
    await expect(submit).toBeDisabled();
    await dialog.getByTestId("restart-typed").fill("ppp@wan");
    await expect(submit).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/gateway-overview-restart.png" });
    await submit.click();
    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "confirmed");
    await expect(banner).toContainText("Restart ppp@wan");
    const post = gw.requests.find((r) => r.method === "POST" && r.path === "/changes");
    expect(post?.body).toEqual({ operation: "restart_service", service: "ppp@wan" });
    expect(post?.headers["idempotency-key"]).toBeTruthy();
    expect(post?.headers["content-type"]).toContain("application/json");
  });

  test("the read-only role sees the page without restart buttons enabled", async ({ authenticatedPage: page }) => {
    await mockGateway(page, { canWrite: false });
    await page.goto("/gateway/");
    await expect(page.getByTestId("wan-ipv4")).toHaveText(WAN_IP);
    await expect(page.locator('[data-testid="gateway-service"][data-unit="unbound"]').getByRole("button", { name: "Restart" })).toBeDisabled();
  });
});
