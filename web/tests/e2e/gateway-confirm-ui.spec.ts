/**
 * Confirm UI of a pending Gateway change (docs/ADR-gateway-commit-confirm.md
 * §9.5): countdown, affected resources, management path, path evidence,
 * approval, contact loss, and what a revert put back.
 *
 * The Gateway is mocked: no shipped Gateway reports the optional fields yet.
 */
import type { Page } from "@playwright/test";
import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes, type GatewayMock } from "../../e2e/gateway-mock";

const banner = (page: Page) => page.getByTestId("change-banner");
const confirmButton = (page: Page) => banner(page).getByRole("button", { name: "Confirm" });
const rollbackButton = (page: Page) => banner(page).getByRole("button", { name: "Roll back" });

/** Open a real pending change through the UI: restore generation 3. */
async function openChange(page: Page): Promise<GatewayMock> {
  const gw = await mockGateway(page);
  await page.goto("/gateway/history/?gen=3");
  await page.getByTestId("restore-generation").click();
  await page.getByTestId("gateway-apply-dialog").getByTestId("gateway-apply-submit").click();
  await expect(banner(page)).toHaveAttribute("data-state", "pending");
  return gw;
}

const AFFECTED = [
  { resource: "firewall.nat", disruption: "sessions", summary: "TCP 8443 on WAN" },
  { resource: "dhcp.v4", disruption: "none", summary: "DHCP range" },
  { resource: "dns.resolver", disruption: "none", summary: "Host override printer.home.test" },
];

test.describe("Gateway confirm UI", () => {
  test.beforeEach(() => test.setTimeout(60_000));

  test("a Gateway without the new fields: resources from the diff, Confirm enabled", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    gw.patchPending({ state_diff: "+ nat.port_forwards[tcp 8443].target: 192.0.2.20\n~ firewall.log_drops: false -> true" });
    await expect(banner(page).locator('[data-surface="nat"]')).toHaveText("NAT: TCP 8443 on WAN");
    await expect(banner(page).locator('[data-surface="firewall"]')).toHaveText("Firewall: log drops");
    await expect(page.getByTestId("change-management-touched")).toHaveCount(0);
    await expect(page.getByTestId("change-reach")).toHaveCount(0);
    await expect(confirmButton(page)).toBeEnabled();

    await banner(page).getByRole("button", { name: "Details" }).click();
    const details = page.getByTestId("gateway-change-details");
    await expect(details.getByTestId("details-management")).toContainText("not reported by this Gateway");
    await expect(details.getByTestId("details-external")).toContainText("Not reported by this Gateway");
    await expect(details.getByTestId("details-countdown")).toHaveText(/^[45]:\d\d$/);
    await details.getByRole("button", { name: "Confirm" }).click();
    await expect(banner(page)).toHaveAttribute("data-state", "confirmed");
    expect(gw.confirmed()).toBe(6);
  });

  test("the countdown ticks, warns below a minute and waits for the device at zero", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    const countdown = page.getByTestId("change-countdown");
    await expect(countdown).toHaveAttribute("data-urgency", "normal");
    const first = await countdown.textContent();
    await expect(countdown).not.toHaveText(first!);

    gw.patchPending({ remaining_ms: 45_000 });
    await expect(countdown).toHaveAttribute("data-urgency", "urgent");
    await expect(countdown).toHaveText(/^0:4\d$/);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-urgent.png" });

    // The device has not reported an outcome yet: neither failed nor applied.
    gw.patchPending({ remaining_ms: 0 });
    await expect(countdown).toHaveAttribute("data-urgency", "expired");
    await expect(countdown).toHaveText("0:00");
    await expect(banner(page).getByTestId("change-status")).toHaveText("waiting for the device");
    await expect(banner(page).getByTestId("change-note")).toContainText("Waiting for the device");
    await expect(banner(page)).toHaveAttribute("data-state", "pending");
    await expect(confirmButton(page)).toBeDisabled();
    await expect(rollbackButton(page)).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-expired.png" });

    gw.expirePending();
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 15_000 });
  });

  test("a management change stays blocked until a second path and the approval are there", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    gw.patchPending({
      affected: AFFECTED,
      management_touched: true,
      external_effects: ["Clients keep the old DHCP lease for up to 1 h"],
      risk: "high",
      required_evidence: ["operator_signed", "local"],
      checks: [{ name: "WAN next hop", before: "pass", after: "fail" }, { name: "Resolver", before: "pass", after: "pass" }],
      path_evidence: { state: "reconnecting" },
    });
    await expect(page.getByTestId("change-management-touched")).toBeVisible();
    await expect(page.getByTestId("change-external-effects")).toContainText("1 effect a revert cannot undo");
    await expect(page.getByTestId("change-affected-item")).toHaveText([
      "NAT: TCP 8443 on WAN", "DHCP: DHCP range", "DNS: Host override printer.home.test",
    ]);
    const reach = banner(page).getByTestId("change-reach");
    await expect(reach).toContainText("Reconnecting to verify reachability");
    await expect(confirmButton(page)).toBeDisabled();
    await screenshotThemes(page, "gateway-confirm-reconnecting");

    gw.patchPending({ path_evidence: { state: "insufficient", path: "LAN", required_path: "the management interface" } });
    await expect(reach).toHaveAttribute("data-reach", "second_path");
    await expect(reach).toContainText("Reconnect through the management interface");
    gw.patchPending({ path_evidence: { state: "console_required" } });
    await expect(reach).toContainText("Out-of-band console recovery required");
    await expect(confirmButton(page)).toBeDisabled();

    // The path is proven; the signed approval is still missing.
    gw.patchPending({ path_evidence: { state: "verified", path: "the management interface" } });
    await expect(reach).toHaveAttribute("data-reach", "verified");
    await expect(banner(page).getByTestId("change-missing")).toContainText("signed operator approval");
    await expect(confirmButton(page)).toBeDisabled();

    await banner(page).getByRole("button", { name: "Details" }).click();
    const details = page.getByTestId("gateway-change-details");
    await expect(details.locator('[data-surface="nat"]')).toContainText("sessions drop");
    await expect(details.locator('[data-regression="true"]')).toContainText("WAN next hop");
    await expect(details.getByTestId("details-external")).toContainText("Clients keep the old DHCP lease");
    await expect(details.getByTestId("details-recovery")).toContainText("out-of-band console");
    await page.waitForTimeout(600); // slide-in animation
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-details.png" });

    gw.patchPending({ approval: { status: "accepted", type: "operator_signed", actor: "admin", key_id: "ab".repeat(32) } });
    await expect(details.getByTestId("details-approval")).toContainText("Accepted: signed operator approval by admin");
    await expect(details.getByTestId("details-missing")).toContainText("Confirm is available");
    await details.getByRole("button", { name: "Confirm" }).click();
    await expect(banner(page)).toHaveAttribute("data-state", "confirmed");
  });

  test("lost contact keeps the change pending and recovers by itself", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    await expect(confirmButton(page)).toBeEnabled();
    gw.setUnreachable(true);
    const reach = banner(page).getByTestId("change-reach");
    await expect(reach).toHaveAttribute("data-reach", "lost");
    const pill = banner(page).getByTestId("change-status");
    await expect(pill).toHaveText("no contact, outcome unknown");
    await expect(reach).toContainText("the device reverts by itself when the window ends");
    await expect(reach).toContainText("out-of-band console");
    await expect(banner(page)).toHaveAttribute("data-state", "pending");
    await expect(confirmButton(page)).toBeDisabled();
    await expect(rollbackButton(page)).toBeEnabled();
    const before = await page.getByTestId("change-countdown").textContent();
    await expect(page.getByTestId("change-countdown")).not.toHaveText(before!);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-lost-contact.png" });

    gw.setUnreachable(false);
    await expect(reach).toHaveCount(0);
    await expect(pill).toHaveText("applied, awaiting confirm");
    await expect(confirmButton(page)).toBeEnabled();
  });

  test("a health regression shows next to Confirm without opening Details, and does not block it", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    await expect(banner(page).getByTestId("change-regressions")).toHaveCount(0);
    gw.patchPending({
      checks: [
        { name: "WAN next hop", before: "pass", after: "fail", detail: "no reply" },
        { name: "Resolver", before: "pass", after: "pass" },
        { name: "DHCP", before: "fail", after: "fail" },
      ],
    });
    const regressions = banner(page).getByTestId("change-regressions");
    await expect(regressions).toBeVisible();
    await expect(regressions).toHaveText("Health regression (advisory): WAN next hop (no reply)");
    await expect(page.getByTestId("gateway-change-details")).toHaveCount(0);
    await expect(confirmButton(page)).toBeEnabled();
    await screenshotThemes(page, "gateway-confirm-regression");
    await confirmButton(page).click();
    await expect(banner(page)).toHaveAttribute("data-state", "confirmed");
  });

  test("a new change is polled every second from the start", async ({ authenticatedPage: page }) => {
    const gw = await mockGateway(page);
    await page.clock.install();
    await page.goto("/gateway/history/?gen=3");
    await expect(page.getByTestId("restore-generation")).toBeVisible({ timeout: 15_000 });
    // Stop the clock after a poll without a change: the next idle one is seconds away.
    let polls = 0;
    page.on("response", (r) => { if (r.url().endsWith("/api/v1/changes/pending")) polls += 1; });
    await page.clock.pauseAt(Date.now() + 60_000);
    const before = polls;
    await expect.poll(async () => {
      await page.clock.runFor(1_000);
      return polls;
    }, { timeout: 20_000 }).toBeGreaterThan(before);

    await page.getByTestId("restore-generation").click();
    await page.getByTestId("gateway-apply-dialog").getByTestId("gateway-apply-submit").click();
    await expect(banner(page)).toHaveAttribute("data-state", "pending");
    gw.patchPending({ checks: [{ name: "WAN next hop", before: "pass", after: "fail" }] });
    await expect(banner(page).getByTestId("change-regressions")).toHaveCount(0);
    await page.clock.runFor(1_000);
    await expect(banner(page).getByTestId("change-regressions")).toContainText("WAN next hop");
  });

  test("a v1.1 local recovery sends the operator to the device console", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    gw.patchPending({ operation: "local_recovery", source: "local_recovery", decision_scope: "local", steps: [] });
    const reach = banner(page).getByTestId("change-reach");
    await expect(reach).toHaveAttribute("data-reach", "console");
    await expect(reach).toContainText("device's local console");
    await expect(banner(page).getByTestId("change-missing")).toHaveText("Confirm needs: A decision on the device's local console");
    await expect(page.getByTestId("change-countdown")).toHaveText(/^[45]:\d\d$/);
    await expect(confirmButton(page)).toBeDisabled();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-local-only.png" });

    // Decided on the console: the Gateway no longer knows the change.
    await page.route("**/api/v1/gateway/changes/*", (route) =>
      route.fulfill({ status: 404, json: { code: "not_found", message: "Unknown change" } }),
    );
    await expect(banner(page)).toHaveCount(0);
    expect(gw.requests.filter((r) => r.path.endsWith("/confirm"))).toHaveLength(0);
  });

  test("the summary survives navigation and reload; a rollback says exactly what went back", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    gw.patchPending({ affected: AFFECTED, management_touched: false, external_effects: ["Clients keep the old DHCP lease for up to 1 h"] });
    await expect(page.getByTestId("change-affected-item")).toHaveCount(3);
    for (const go of [() => page.getByRole("link", { name: "Dashboard" }).first().click(), () => page.reload()]) {
      await go();
      await expect(banner(page)).toHaveAttribute("data-state", "pending", { timeout: 15_000 });
      await expect(page.getByTestId("change-title")).toHaveText("Restore generation 3");
      await expect(page.getByTestId("change-affected-item")).toHaveCount(3);
    }

    await rollbackButton(page).click();
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back");
    await expect(page.getByTestId("change-status")).toHaveText("rolled back manually");
    const summary = page.getByTestId("change-rolled-back");
    await expect(summary).toContainText(
      "Rolled back: NAT (TCP 8443 on WAN), DHCP (DHCP range), DNS (Host override printer.home.test)",
    );
    await expect(summary).toContainText("Not undone: Clients keep the old DHCP lease for up to 1 h");
    expect(gw.confirmed()).toBe(5);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-rolled-back.png" });
  });

  test("Roll back works while a Confirm hangs", async ({ authenticatedPage: page }) => {
    await openChange(page);
    await page.route("**/api/v1/gateway/changes/*/confirm", () => undefined); // never answers
    await confirmButton(page).click();
    await expect(confirmButton(page)).toBeDisabled();
    await rollbackButton(page).click();
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back");
  });

  test("the banner fits a phone", async ({ authenticatedPage: page }) => {
    await page.setViewportSize({ width: 375, height: 812 });
    const gw = await openChange(page);
    gw.patchPending({ affected: AFFECTED, management_touched: true, path_evidence: { state: "reconnecting" } });
    await expect(page.getByTestId("change-management-touched")).toBeVisible();
    await expect(confirmButton(page)).toBeInViewport({ ratio: 1 });
    expect(await banner(page).evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-phone.png" });
  });
});
