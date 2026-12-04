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
    await expect(page.getByTestId("gw-card-wan")).toContainText("1492");
    await expect(page.getByTestId("gw-card-monitor")).toContainText("4 ms");
    await shot(page, "gateway-overview");
  });

  test("pending banner survives reload and navigation; confirm from another page", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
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
    // The decision names the transaction the banner showed.
    const confirmReq = mock.requests.find((r) => r.path === "/confirm")!;
    expect(confirmReq.body).toEqual({ transaction_id: mock.generations[mock.generations.length - 1].transaction_id });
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
    // Redacted fields go back as `<redacted>` (keeps the stored value); protected parts unchanged.
    expect(writes[0].body.host.wan_monitor.alert_command).toBe("<redacted>");
    expect(writes[0].body.lan).toEqual({ pfsense_nic: "lan0", address: "192.0.2.1", prefix: 24 });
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

  test("a change started with the gateway CLI is decided there: no buttons, edits locked", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dns");
    await expect(page.getByTestId("host-row-nas.home.example")).toBeVisible({ timeout: 15_000 });
    mock.startCliTransaction();
    await page.reload();
    const b = banner(page);
    await expect(b).toHaveAttribute("data-state", "pending-local", { timeout: 15_000 });
    await expect(b).toContainText("Change started on the gateway itself");
    await expect(b.getByRole("button", { name: "Confirm" })).toHaveCount(0);
    await expect(b.getByRole("button", { name: "Roll back" })).toHaveCount(0);
    await expect(page.getByTestId("add-host-override")).toBeDisabled();
    await shot(page, "gateway-cli-transaction");
    expect(mock.writes()).toHaveLength(0);
  });

  test("a pending header locks edits while the shared banner verifies the transaction", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dns");
    await expect(page.getByTestId("add-host-override")).toBeEnabled();
    await expect.poll(() => mock.requests.some((r) => r.path === "/transactions")).toBe(true);

    let release = () => {};
    const blocked = new Promise<void>((resolve) => { release = resolve; });
    await page.route("**/api/v1/gateway/transactions?*", async (route) => {
      await blocked;
      await route.fallback();
    });
    mock.startCliTransaction();
    try {
      await page.locator('aside nav a[href="/gateway/dhcp"], aside nav a[href="/gateway/dhcp/"]').click();
      await expect(banner(page)).toHaveAttribute("data-state", "checking");
      await expect(banner(page).getByRole("button", { name: "Confirm" })).toHaveCount(0);
      await expect(page.getByTestId("add-reservation")).toBeDisabled();
      await shot(page, "gateway-pending-header");
    } finally {
      release();
    }
    await expect(banner(page)).toHaveAttribute("data-state", "pending-local");
    await expect(page.getByTestId("gateway-tx-countdown")).toBeVisible();
    expect(mock.writes()).toHaveLength(0);
  });

  test("transaction_mismatch: the banner switches to the transaction that is really pending", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.locator("#pf-ext").fill("8081");
    await sheet.locator("#pf-target").fill("192.0.2.26");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    const otherId = mock.replacePendingId();

    await banner(page).getByRole("button", { name: "Confirm" }).click();
    await expect(page.getByText("Another change is pending now")).toBeVisible();
    await expect(banner(page)).toContainText("by other-user", { timeout: 15_000 });
    await expect(banner(page)).toHaveAttribute("data-state", "pending");
    await confirmPending(page);
    const confirms = mock.requests.filter((r) => r.path === "/confirm").map((r) => r.body.transaction_id);
    expect(confirms).toHaveLength(2);
    expect(confirms[0]).not.toBe(otherId);
    expect(confirms[1]).toBe(otherId);
  });

  test("store_write_failed: shown as failed and already rolled back", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/port-forwards");
    await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible({ timeout: 15_000 });
    mock.failNextWriteWithStoreError();
    await page.getByTestId("add-port-forward").click();
    const sheet = page.getByTestId("port-forward-sheet");
    await sheet.locator("#pf-ext").fill("9000");
    await sheet.locator("#pf-target").fill("192.0.2.27");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expect(sheet.getByTestId("gw-form-error")).toContainText("already rolled the change back");
    const b = banner(page);
    await expect(b).toHaveAttribute("data-state", "failed");
    await expect(b).toContainText("could not record the new generation");
    await shot(page, "gateway-store-write-failed");
    await page.reload();
    await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("forward-row-tcp-9000")).toHaveCount(0);
  });
});
