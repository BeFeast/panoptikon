import { test, expect, login } from "../../e2e/fixtures";
import { installGatewayMock, WAN_IP, WAN_PEER } from "../../e2e/gateway-management-mock";

/**
 * Gateway management pages against the in-memory gateway mock behind
 * `/api/v1/gateway/*` (no gateway in CI).
 */

test.describe("Gateway management", () => {
  test("dashboard renders every widget and flags a degraded WAN", async ({ page }) => {
    await installGatewayMock(page, { wan: "degraded" });
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway");

    await expect(page.getByRole("heading", { name: "Gateway", level: 1 })).toBeVisible({ timeout: 15000 });
    for (const id of [
      "gw-card-wan",
      "gw-card-monitor",
      "gw-card-throughput",
      "gw-card-system",
      "gw-card-services",
      "gw-card-config",
      "gw-card-ddns",
    ]) {
      await expect(page.getByTestId(id)).toBeVisible();
    }

    const wan = page.getByTestId("gw-card-wan");
    await expect(wan).toContainText(WAN_IP);
    await expect(wan).toContainText(WAN_PEER);
    await expect(wan).toContainText("1492");
    await expect(wan).toContainText("2d 1h");

    const alert = page.getByTestId("gateway-wan-alert");
    await expect(alert).toBeVisible();
    await expect(alert).toContainText("WAN degraded");
    await expect(alert).toContainText("failed target secondary=192.0.2.53");
    await expect(page.getByTestId("gw-card-monitor")).toContainText("degraded");
    await expect(page.getByTestId("gw-card-monitor")).toContainText("15%");

    await expect(page.getByTestId("gw-card-services")).toContainText("unbound");
    await expect(page.getByTestId("gw-card-services")).toContainText("failed");
    await expect(page.getByTestId("gw-card-config")).toContainText("Current generation");
    await expect(page.getByTestId("gw-card-config")).toContainText("3");
    await expect(page.getByTestId("gw-card-ddns")).toContainText("home.example.test");
    await expect(page.getByTestId("gw-card-ddns")).toContainText("stale");

    // Second poll (5 s) gives a counter delta: 2.5 MB/s = 20 Mbit/s down.
    await expect(page.getByTestId("gw-rx-rate")).toHaveText("20.0 Mbit/s", { timeout: 15000 });
    await expect(page.getByTestId("gw-tx-rate")).toHaveText("2.0 Mbit/s");

    await page.screenshot({ path: "tests/screenshots/gateway-dashboard-degraded.png", fullPage: true });
  });

  test("dashboard shows a down WAN as down", async ({ page }) => {
    await installGatewayMock(page, { wan: "down" });
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway");
    const alert = page.getByTestId("gateway-wan-alert");
    await expect(alert).toBeVisible({ timeout: 15000 });
    await expect(alert).toContainText("WAN down");
    await expect(alert).toContainText("ppp@wan is activating");
    await page.screenshot({ path: "tests/screenshots/gateway-dashboard-down.png", fullPage: true });
  });

  test("DDNS force update brings the record in sync", async ({ page }) => {
    const mock = await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/ddns");

    const row = page.getByTestId("ddns-row-home.example.test");
    await expect(row).toBeVisible({ timeout: 15000 });
    await expect(row).toContainText("203.0.113.99");
    await expect(row).toContainText("out of sync");

    await page.getByRole("button", { name: "Force update" }).click();
    await expect(page.getByTestId("gw-ddns-result")).toContainText("updated");
    await expect(row).toContainText("in sync");
    await expect(row).not.toContainText("out of sync");
    expect(mock.ddnsUpdates).toBe(1);
    await page.screenshot({ path: "tests/screenshots/gateway-ddns-force-update.png", fullPage: true });
  });

  test("firewall lists what is exposed from the internet", async ({ page }) => {
    await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/firewall");

    const exposed = page.getByTestId("gw-fw-exposed");
    await expect(exposed).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("gw-fw-exposed-row")).toHaveCount(4);
    await expect(page.getByTestId("gw-fw-exposure-summary")).toContainText("4 port forwards");
    await expect(page.getByTestId("gw-fw-exposure-summary")).toContainText("serves nothing on ppp0");
    await expect(exposed).toContainText("10.99.0.30:443");
    await expect(exposed).toContainText("10.99.0.10:22");
    await expect(exposed).toContainText("tcp/udp");

    await expect(page.getByTestId("gw-fw-group-wan-input")).toContainText("WAN: nothing is served");
    await expect(page.getByTestId("gw-fw-group-forward")).toContainText("port forwards only");
    await expect(page.getByTestId("gw-fw-group-nat")).toContainText("masquerade random");
    await expect(page.getByTestId("gw-fw-drops")).toContainText("pgw-drop IN=ppp0");

    await page.getByRole("button", { name: "Show JSON" }).click();
    await expect(page.getByTestId("gw-fw-raw")).toContainText('"nftables"');
    await page.screenshot({ path: "tests/screenshots/gateway-firewall.png", fullPage: true });
  });

  test("dashboard status discovers a pending transaction before history is available", async ({ page }) => {
    await installGatewayMock(page, { cliPending: true });
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    let release = () => {};
    const blocked = new Promise<void>((resolve) => { release = resolve; });
    await page.route("**/api/v1/gateway/transactions?*", async (route) => {
      await blocked;
      await route.fallback();
    });
    const pending = page.getByTestId("gateway-tx-banner");
    try {
      await page.goto("/gateway");
      await expect(pending).toHaveAttribute("data-state", "checking");
      await expect(pending.getByRole("button", { name: "Confirm", exact: true })).toHaveCount(0);
      await page.screenshot({ path: "tests/screenshots/gateway-dashboard-pending-header.png", fullPage: true });
    } finally {
      release();
    }
    await expect(pending).toHaveAttribute("data-state", "pending-local");
    await expect(page.getByTestId("gateway-tx-countdown")).toBeVisible();
  });

  test("history: diff, restore a generation, then confirm the pending change", async ({ page }) => {
    const mock = await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/history");

    await expect(page.getByTestId("gw-gen-3")).toContainText("current", { timeout: 15000 });

    await page.getByRole("button", { name: "Diff generation 3" }).click();
    const diff = page.getByTestId("gw-diff");
    await expect(diff).toContainText("+");
    await expect(diff).toContainText("51820");
    await page.screenshot({ path: "tests/screenshots/gateway-history-diff.png", fullPage: true });
    await page.keyboard.press("Escape");

    await page.getByTestId("gw-gen-2").getByRole("button", { name: "Restore" }).click();
    await expect(page.getByRole("alertdialog")).toContainText("Restore generation 2?");
    await page.getByRole("button", { name: "Restore and apply" }).click();

    const pending = page.getByTestId("gateway-tx-banner");
    await expect(pending).toBeVisible();
    await expect(pending).toHaveAttribute("data-state", "pending");
    await expect(pending).toContainText("generation 4");
    await expect(page.getByTestId("gateway-tx-countdown")).toHaveText(/^\d{2}:\d{2}$/);
    await expect(page.getByTestId("gw-gen-4")).toContainText("pending");
    await expect(page.getByTestId("gw-gen-4")).toContainText("restore of gen 2");
    const restoreCall = mock.calls.find((c) => c.path.startsWith("/generations/2/restore"));
    expect(restoreCall?.headers["if-match"]).toBe('"etag-3"');
    await page.screenshot({ path: "tests/screenshots/gateway-history-pending.png", fullPage: true });

    await page.reload();
    await expect(pending).toHaveAttribute("data-state", "pending");
    await pending.getByRole("button", { name: "Confirm", exact: true }).click();
    await expect(pending).toHaveAttribute("data-state", "confirmed");
    await expect(page.getByTestId("gw-gen-4")).toContainText("current");
    await expect(page.getByTestId("gw-gen-4")).toContainText("confirmed");
    expect(mock.confirms).toBe(1);
    // The decision names the transaction the operator reviewed.
    expect(mock.decisions).toEqual([{ op: "confirm", body: { transaction_id: "tx-4" }, result: "ok" }]);
    await page.screenshot({ path: "tests/screenshots/gateway-history-confirmed.png", fullPage: true });
  });

  test("history: a CLI transaction is decided on the gateway; the alert command stays hidden", async ({ page }) => {
    const mock = await installGatewayMock(page, { cliPending: true });
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/history");

    const pending = page.getByTestId("gateway-tx-banner");
    await expect(pending).toBeVisible({ timeout: 15000 });
    await expect(pending).toHaveAttribute("data-state", "pending-local");
    await expect(pending).toContainText("decide there");
    await expect(pending.getByRole("button", { name: "Confirm", exact: true })).toHaveCount(0);
    await expect(pending.getByRole("button", { name: "Roll back" })).toHaveCount(0);
    // Restore stays disabled while anything is pending.
    await expect(page.getByTestId("gw-gen-2").getByRole("button", { name: "Restore" })).toBeDisabled();

    // The redacted alert command never reaches the screen.
    await expect(page.getByTestId("gw-gen-4")).toContainText("wan.mtu: 1492 -> 1480");
    await expect(page.getByTestId("gw-history")).not.toContainText("redacted");
    await page.getByRole("button", { name: "Diff generation 1" }).click();
    const diff = page.getByTestId("gw-diff");
    await expect(diff).toContainText("wan_monitor");
    await expect(diff).not.toContainText("alert_command");
    await expect(page.getByRole("dialog")).not.toContainText("redacted");
    expect(mock.decisions).toEqual([]);
    await page.screenshot({ path: "tests/screenshots/gateway-history-cli-pending.png", fullPage: true });
  });

  test("history: a restore the gateway could not record is shown as rolled back", async ({ page }) => {
    await installGatewayMock(page, { restoreFails: true });
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/history");

    await expect(page.getByTestId("gw-gen-3")).toContainText("current", { timeout: 15000 });
    await page.getByTestId("gw-gen-2").getByRole("button", { name: "Restore" }).click();
    await page.getByRole("button", { name: "Restore and apply" }).click();

    const problem = page.getByTestId("gw-restore-problem");
    await expect(problem).toContainText("Restore of generation 2 was rolled back");
    await expect(problem).toContainText("already rolled it back; nothing changed");
    await expect(page.getByTestId("gateway-tx-banner")).toHaveCount(0);
    await expect(page.getByTestId("gw-gen-3")).toContainText("current");
    await page.screenshot({ path: "tests/screenshots/gateway-history-store-write-failed.png", fullPage: true });
  });

  test("diagnostics: ping shows the gateway's output", async ({ page }) => {
    await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/diagnostics");

    await page.getByLabel("Host").fill("192.0.2.53");
    await page.getByRole("button", { name: "Ping", exact: true }).click();
    const result = page.getByTestId("ping-result");
    await expect(result).toContainText("64 bytes from 192.0.2.53", { timeout: 15000 });
    await expect(result).toContainText("Exit 0");
    await page.screenshot({ path: "tests/screenshots/gateway-diagnostics-ping.png", fullPage: true });

    await page.getByRole("tab", { name: "ARP table" }).click();
    await expect(page.getByTestId("arp-table")).toContainText("02:00:00:00:00:10");
  });

  test("logs render and switch units", async ({ page }) => {
    await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/logs");

    const logs = page.getByTestId("gw-logs");
    await expect(logs).toContainText(`local  IP address ${WAN_IP}`, { timeout: 15000 });
    await expect(page.getByTestId("gw-log-line")).toHaveCount(4);

    await page.getByRole("combobox", { name: "Unit" }).click();
    await page.getByRole("option", { name: "firewall (dropped packets)" }).click();
    await expect(logs).toContainText("pgw-drop IN=ppp0");
    await expect(page.getByTestId("gw-log-line")).toHaveCount(2);

    await page.getByLabel("Follow").click();
    await expect(logs).toContainText("following");
    await page.screenshot({ path: "tests/screenshots/gateway-logs.png", fullPage: true });
  });

  test("services: restart asks for confirmation, then restarts", async ({ page }) => {
    const mock = await installGatewayMock(page);
    if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
    await page.goto("/gateway/services");

    const row = page.getByTestId("gw-service-unbound");
    await expect(row).toContainText("active", { timeout: 15000 });
    await expect(page.getByTestId("gw-service-nftables")).toContainText("managed by apply");

    await row.getByRole("button", { name: "Restart unbound" }).click();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog).toContainText("Restart unbound?");
    await page.screenshot({ path: "tests/screenshots/gateway-services-confirm.png", fullPage: true });
    await dialog.getByRole("button", { name: "Restart" }).click();

    await expect(page.getByTestId("gw-restart-result")).toContainText("systemctl restart unbound");
    expect(mock.restarts).toEqual(["unbound"]);
    await page.screenshot({ path: "tests/screenshots/gateway-services-restarted.png", fullPage: true });
  });
});
