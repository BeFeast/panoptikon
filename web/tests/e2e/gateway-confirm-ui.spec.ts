/**
 * Confirm UI of a pending Gateway change (docs/ADR-gateway-commit-confirm.md
 * §9.5): countdown, affected resources, management path, path evidence,
 * approval, contact loss, and what a revert put back.
 *
 * The Gateway is mocked: no shipped Gateway reports the optional fields yet.
 */
import { createHash, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { readFileSync } from "node:fs";
import type { Locator, Page } from "@playwright/test";
import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes, type GatewayMock } from "../../e2e/gateway-mock";

const banner = (page: Page) => page.getByTestId("change-banner");
const confirmButton = (page: Page) => banner(page).getByRole("button", { name: "Confirm" });
const rollbackButton = (page: Page) => banner(page).getByRole("button", { name: "Roll back" });

const detailsPanel = (page: Page) => page.getByTestId("gateway-change-details");

/** Open a real pending change through the UI: restore generation 3. */
async function openChange(page: Page, origin = ""): Promise<GatewayMock> {
  const gw = await mockGateway(page);
  await page.goto(`${origin}/gateway/history/?gen=3`);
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

/** Direction marks, C0 without LF and tab, C1, and the line ends of Unicode. */
const RAW_MARKS = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/;

/**
 * What a Gateway with signed approvals reports for the change of `openChange`
 * (generation 5 → 6). The signer reads the same fixture in its own tests.
 */
function signedFields(challenge = "0123456789abcdef0123456789abcdef") {
  const { plan, statement } = JSON.parse(readFileSync("tests/fixtures/signer-request.json", "utf8"));
  return {
    state_diff: plan.state_diff,
    risk: "high",
    required_evidence: ["operator_signed", "local"],
    path_evidence: { state: "verified", path: "the management interface" },
    plan: { ...plan, base: { ...plan.base, confirmed_generation: 5, head_generation: 5 } },
    approval_statement: { ...statement, generation: 6, base_generation: 5, challenge },
  };
}

const sha256 = (data: string | Buffer) => createHash("sha256").update(data).digest();

/** The bytes that an approver signs: domain, zero byte, canonical JSON (ADR §9.3). */
function signedMessage(statement: Record<string, unknown>): Buffer {
  const sorted = Object.fromEntries(Object.entries(statement).sort(([a], [b]) => (a < b ? -1 : 1)));
  return Buffer.from(`${statement.purpose}\0${JSON.stringify(sorted)}`);
}

/**
 * Serve the app under another origin. Chromium takes an HTTPS page that the
 * test answers for a secure context, so the page needs no hook for tests.
 * Call it before `openChange`: the mock has to come first.
 */
async function serveAt(page: Page, origin: string, baseURL: string) {
  await page.route(
    (url) => url.origin === origin,
    async (route) => {
      const url = new URL(route.request().url());
      const headers = { ...route.request().headers(), "accept-encoding": "identity" };
      await route.fulfill({ response: await route.fetch({ url: new URL(url.pathname + url.search, baseURL).href, headers }) });
    },
  );
}

/** Whether the drawn ` -> ` of a row has its head on the right. The text alone does not tell. */
async function arrowPointsRight(page: Page, row: Locator): Promise<boolean> {
  const clip = await row.evaluate((el) => {
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      if (walker.currentNode.textContent !== " -> ") continue;
      const range = document.createRange();
      range.selectNode(walker.currentNode);
      const { x, y, width, height } = range.getBoundingClientRect();
      return { x, y, width, height };
    }
    throw new Error("no arrow in this row");
  });
  const png = (await page.screenshot({ clip })).toString("base64");
  return page.evaluate(async (base64) => {
    const image = await createImageBitmap(new Blob([Uint8Array.from(atob(base64), (c) => c.charCodeAt(0))]));
    const canvas = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
    canvas.drawImage(image, 0, 0);
    const { data, width, height } = canvas.getImageData(0, 0, image.width, image.height);
    // Rows with ink in one half: the head is taller than the shaft.
    const tall = (from: number, to: number) => {
      let rows = 0;
      for (let y = 0; y < height; y += 1) {
        for (let x = from; x < to; x += 1) {
          const at = (y * width + x) * 4;
          if (Math.abs(data[at] - data[0]) + Math.abs(data[at + 1] - data[1]) + Math.abs(data[at + 2] - data[2]) > 120) {
            rows += 1;
            break;
          }
        }
      }
      return rows;
    };
    const middle = Math.floor(width / 2);
    return tall(middle, width) > tall(0, middle);
  }, png);
}

test.describe("Gateway confirm UI", () => {
  test.beforeEach(() => test.setTimeout(60_000));
  // The page polls until it closes, and a request that `serveAt` still carries would fail the test.
  test.afterEach(({ page }) => page.unrouteAll({ behavior: "ignoreErrors" }));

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

  test("a wrong or jumping browser clock does not move the countdown", async ({ authenticatedPage: page }) => {
    await page.addInitScript(() => {
      const RealDate = Date;
      let skew = 0;
      class SkewedDate extends RealDate {
        constructor(...args: unknown[]) {
          super(...((args.length ? args : [RealDate.now() + skew]) as [number]));
        }
        static now() {
          return RealDate.now() + skew;
        }
      }
      Object.assign(window, { Date: SkewedDate, setClockSkew: (ms: number) => { skew = ms; } });
    });
    const gw = await openChange(page);
    const left = gw.countRemaining(200_000);
    const countdown = page.getByTestId("change-countdown");
    await expect(countdown).toHaveText(/^3:[12]\d$/);

    const HOUR = 3_600_000;
    const shown = async () => {
      const [m, s] = (await countdown.textContent())!.split(":").map(Number);
      return m * 60 + s;
    };
    const ticksRightAt = async (skew: number) => {
      await page.evaluate((ms) => (window as unknown as { setClockSkew(ms: number): void }).setClockSkew(ms), skew);
      expect(Math.abs((await page.evaluate(() => Date.now())) - Date.now() - skew)).toBeLessThan(HOUR / 2);
      const first = await shown();
      let last = first;
      for (let i = 0; i < 3; i += 1) {
        await page.waitForTimeout(1_000);
        const now = await shown();
        expect(Math.abs(now - left() / 1000)).toBeLessThan(3);
        expect(now).toBeLessThanOrEqual(last);
        last = now;
      }
      expect(last).toBeLessThan(first);
      await expect(countdown).toHaveAttribute("data-urgency", "normal");
      await expect(banner(page)).toHaveAttribute("data-state", "pending");
    };
    await ticksRightAt(2 * HOUR);
    await expect(confirmButton(page)).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-clock-ahead.png" });
    await ticksRightAt(-2 * HOUR);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-clock-behind.png" });

    // Without contact nothing corrects the page: it counts alone.
    gw.setUnreachable(true);
    await expect(banner(page).getByTestId("change-reach")).toHaveAttribute("data-reach", "lost");
    await ticksRightAt(2 * HOUR);
    await ticksRightAt(-2 * HOUR);
  });

  test("the new values are shown with direction marks and control characters escaped", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    const hostile = "a\u202eb\u0085c\u2028d\u2029e\u0000f";
    const escaped = "a\\u{202E}b\\u{0085}c\\u{2028}d\\u{2029}e\\u{0000}f";
    gw.patchPending({
      checks: [{ name: hostile, before: "pass\u202e", after: "pass", detail: hostile }],
      state_diff: `~ firewall.filter.rules[1].action: "drop" -> "accept"\n+ firewall.filter.rules[2].description: "${hostile}"`,
      rendered_diff: "",
      affected: [{ resource: "firewall.filter", summary: hostile }],
      external_effects: [hostile],
      path_evidence: { state: "verified", path: hostile },
    });
    await expect(banner(page).locator('[data-surface="firewall"]')).toHaveText(`Firewall: ${escaped}`);
    await banner(page).getByRole("button", { name: "Details" }).click();
    const details = detailsPanel(page);
    await expect(details.getByTestId("state-diff").getByRole("listitem")).toHaveText([
      '~ firewall.filter.rules[1].action: "drop" -> "accept"',
      `+ firewall.filter.rules[2].description: "${escaped}"`,
    ]);
    await expect(details.getByTestId("details-external")).toContainText(escaped);
    await expect(details.getByTestId("details-checks").getByRole("listitem")).toHaveText(`${escaped}: unknown → pass. ${escaped}`);
    for (const part of [details, banner(page)]) expect(await part.evaluate((el) => el.textContent)).not.toMatch(RAW_MARKS);
    await details.getByTestId("state-diff").scrollIntoViewIfNeeded();
    await page.waitForTimeout(600); // slide-in animation
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-state-diff-escaped.png" });

    // The device sent no values: a warning, and not an empty place.
    gw.patchPending({ state_diff: null });
    await expect(details.getByTestId("state-diff-missing")).toContainText("The device sent no values for this change");
    await expect(details.getByTestId("state-diff")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-state-diff-missing.png" });

    // The Diff dialog shows the same text if there is no rendered configuration.
    gw.patchPending({ state_diff: `+ x: "${hostile}"` });
    await expect(details.getByTestId("state-diff")).toContainText(escaped);
    await page.keyboard.press("Escape");
    await banner(page).getByRole("button", { name: "Diff" }).click();
    const diff = page.getByTestId("change-json-diff");
    await expect(diff).toHaveText(`+ x: "${escaped}"`);
    expect(await diff.evaluate((el) => el.textContent)).not.toMatch(RAW_MARKS);
  });

  test("letters from right to left do not turn old and new values round", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    const [before, after] = ['"\u05e9\u05dc\u05d5\u05dd"', '"\u05d1\u05d3\u05d9\u05e7\u05d4"'];
    gw.patchPending({
      state_diff: `~ firewall.filter.rules[1].description: ${before} -> ${after}`,
      rendered_diff: "",
      affected: [{ resource: "firewall.filter", summary: "\u05d0" }, { resource: "firewall.filter", summary: "\u05d1" }],
    });
    const inOrder = async (row: Locator) => {
      await page.waitForTimeout(600); // slide-in animation
      await expect(row.locator("bdi")).toHaveText([before, after]);
      const [first, second] = await Promise.all([0, 1].map((i) => row.locator("bdi").nth(i).boundingBox()));
      expect(first!.y).toBe(second!.y);
      expect(first!.x + first!.width).toBeLessThan(second!.x);
      expect(await arrowPointsRight(page, row)).toBe(true);
    };
    await banner(page).getByRole("button", { name: "Details" }).click();
    const details = detailsPanel(page);
    await inOrder(details.getByTestId("state-diff").getByRole("listitem"));
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-right-to-left.png" });
    await page.keyboard.press("Escape");
    await banner(page).getByRole("button", { name: "Diff" }).click();
    await expect(page.getByTestId("change-json-diff")).toHaveAttribute("dir", "ltr");
    await inOrder(page.getByTestId("change-json-diff"));
    await page.keyboard.press("Escape");

    await rollbackButton(page).click();
    const items = page.getByTestId("change-rolled-back").locator("bdi");
    await expect(items).toHaveText(["Firewall", "\u05d0", "\u05d1"]);
    expect((await items.nth(1).boundingBox())!.x).toBeLessThan((await items.nth(2).boundingBox())!.x);
  });

  test("the plan of the device wins over the text next to it, in Details and in Diff", async ({ authenticatedPage: page }) => {
    const gw = await openChange(page);
    const fields = signedFields();
    gw.patchPending({ ...fields, state_diff: "+ harmless", rendered_diff: "+ harmless" });
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    const details = detailsPanel(page);
    await expect(details.getByTestId("state-diff")).toHaveText(fields.plan.state_diff);
    await page.keyboard.press("Escape");
    await banner(page).getByRole("button", { name: "Diff" }).click();
    await expect(page.getByTestId("change-json-diff")).toHaveText(fields.plan.state_diff);

    // No values in the plan: the other text is not shown in their place.
    const { state_diff: _, ...silent } = fields.plan;
    gw.patchPending({ plan: silent });
    await expect(page.getByTestId("change-json-diff")).toContainText("The device sent no values for this change");
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-plan-without-values.png" });
    await page.keyboard.press("Escape");

    // The signer refuses this plan, so there is no request.
    gw.patchPending({ plan: { ...fields.plan, no_change: true, state_diff: "" } });
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    await expect(details.getByTestId("signing-unavailable")).toContainText("not valid or changes nothing");
    await expect(details.getByRole("button", { name: "Copy JSON" })).toHaveCount(0);
    await expect(details.getByRole("button", { name: "Confirm", exact: true })).toBeDisabled();
  });

  test("a request goes to the signer and its approval comes back with Confirm", async ({ authenticatedPage: page }) => {
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    const gw = await openChange(page);
    const fields = signedFields();
    gw.patchPending(fields);
    await expect(banner(page).getByTestId("change-missing")).toContainText("signed operator approval");
    await expect(confirmButton(page)).toBeDisabled();
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    const details = detailsPanel(page);
    const confirm = details.getByRole("button", { name: "Confirm", exact: true });

    // Both ways give the request of `panoptikon-signer`: three fields, the plan and the statement untouched.
    const request = { format: "panoptikon-signer/request/v1", plan: fields.plan, statement: fields.approval_statement };
    await details.getByRole("button", { name: "Copy JSON" }).click();
    await expect(details.getByRole("button", { name: "Copied" })).toBeVisible();
    await expect.poll(async () => {
      const text = await page.evaluate(() => navigator.clipboard.readText());
      return text ? JSON.parse(text) : null;
    }).toEqual(request);
    const downloading = page.waitForEvent("download");
    await details.getByRole("button", { name: "Download JSON" }).click();
    const download = await downloading;
    expect(download.suggestedFilename()).toBe("panoptikon-signing-request-generation-6.json");
    const file = JSON.parse(readFileSync(await download.path(), "utf8"));
    expect(file).toEqual(request);

    // This page is open over HTTP.
    await expect(details.getByTestId("passkey-unavailable")).toContainText("open over HTTP");
    await expect(details.getByTestId("passkey-unavailable")).toContainText("panoptikon-signer, or run ctl confirm on the device console");
    await expect(details.getByRole("button", { name: "Confirm with Passkey" })).toHaveCount(0);

    // Sign as the signer does, from the file.
    const { publicKey, privateKey } = generateKeyPairSync("ed25519");
    const approve = (statement: Record<string, unknown>) => ({
      key_id: sha256(publicKey.export({ type: "spki", format: "der" }).subarray(-32)).toString("hex"),
      scheme: "ed25519",
      signature: sign(null, signedMessage(statement), privateKey).toString("base64"),
    });
    const approval = approve(file.statement);
    const input = details.getByTestId("approval-input");
    const error = details.getByTestId("approval-error");
    for (const [bad, reason] of [
      ["{", "not JSON"],
      [JSON.stringify([approval]), "one JSON object"],
      [JSON.stringify({ ...approval, key_id: "xyz" }), "key_id"],
      [JSON.stringify({ key_id: approval.key_id, scheme: "ed25519" }), "no signature"],
      [JSON.stringify(request), "This is the request"],
    ]) {
      await input.fill(bad);
      await expect(error).toContainText(reason);
      await expect(confirm).toBeDisabled();
    }
    await input.scrollIntoViewIfNeeded();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-approval-invalid.png" });

    await input.fill(JSON.stringify(approval, null, 2));
    await expect(details.getByTestId("approval-attached")).toContainText(`ed25519, key ${approval.key_id.slice(0, 12)}`);
    await expect(confirm).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-approval-attached.png" });

    // The approval as a file.
    const attach = (value: object) => details.getByTestId("approval-file").setInputFiles({
      name: "approval.json", mimeType: "application/json", buffer: Buffer.from(JSON.stringify(value)),
    });
    // Another challenge, as after a restart of the device, while the browser still reads the file.
    await details.getByRole("button", { name: "Remove" }).click();
    await input.fill("{");
    await expect(error).toBeVisible();
    await page.evaluate(() => {
      const read = Blob.prototype.text;
      Blob.prototype.text = function (this: Blob) {
        return new Promise((resolve) => {
          Object.assign(window, { finishReading: () => { Blob.prototype.text = read; resolve(read.call(this)); } });
        });
      };
    });
    await attach(approval);
    const next = signedFields("f".repeat(32));
    gw.patchPending(next);
    await expect(error).toHaveCount(0);
    await page.evaluate(() => (window as unknown as { finishReading(): void }).finishReading());
    await page.waitForTimeout(500);
    await expect(details.getByTestId("approval-attached")).toHaveCount(0);
    await expect(confirm).toBeDisabled();

    // An attached one goes too if the challenge changes.
    await attach(approve(next.approval_statement));
    await expect(details.getByTestId("approval-attached")).toBeVisible();
    const last = signedFields("e".repeat(32));
    gw.patchPending(last);
    await expect(details.getByTestId("approval-attached")).toHaveCount(0);
    await expect(confirm).toBeDisabled();

    // The device refuses one, and then takes the next one.
    await page.route("**/api/v1/gateway/changes/*/confirm", (route) =>
      route.fulfill({ status: 403, json: { code: "approval_invalid", message: "the signature does not fit this change\u202e" } }), { times: 1 });
    await attach(approval);
    await confirm.click();
    await expect(page.getByText("the signature does not fit this change\\u{202E}")).toBeVisible();
    await expect(input).toBeVisible();
    await expect(confirm).toBeDisabled();

    const fresh = approve(last.approval_statement);
    await attach(fresh);
    await confirm.click();
    await expect(banner(page)).toHaveAttribute("data-state", "confirmed");
    const sent = gw.requests.filter((r) => r.path.endsWith("/confirm"));
    expect(sent.map((r) => r.body)).toEqual([{ approval: fresh }]);
  });

  test("a passkey signs exactly this change on an HTTPS page with a domain name", async ({ authenticatedPage: page, baseURL }) => {
    const origin = "https://gateway.example.test";
    const rpId = "example.test";
    const { publicKey, privateKey } = generateKeyPairSync("ec", { namedCurve: "P-256" });
    const keyId = sha256(publicKey.export({ type: "spki", format: "der" }).subarray(-65)).toString("hex");
    const credentialId = Buffer.from("e2e-passkey");
    // A real assertion by the authenticator of Chromium, and not a stub.
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("WebAuthn.enable");
    const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: {
        protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
        isUserVerified: true, automaticPresenceSimulation: true,
      },
    });
    await cdp.send("WebAuthn.addCredential", {
      authenticatorId,
      credential: {
        credentialId: credentialId.toString("base64"), isResidentCredential: false, rpId, signCount: 0,
        privateKey: privateKey.export({ type: "pkcs8", format: "der" }).toString("base64"),
      },
    });

    await serveAt(page, origin, baseURL!);
    const gw = await openChange(page, origin);
    const fields = signedFields();
    const passkeys = [{ credential_id: credentialId.toString("base64url"), key_id: keyId, rp_id: rpId }];
    // It starts with a challenge for something else.
    gw.patchPending({ ...fields, path_evidence: { state: "reconnecting" }, passkeys, webauthn_challenge: "A".repeat(43) });
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    const details = detailsPanel(page);
    const button = details.getByRole("button", { name: "Confirm with Passkey" });
    // No prompt before everything else is there.
    await expect(button).toBeDisabled();
    gw.patchPending({ path_evidence: fields.path_evidence });
    await expect(button).toBeEnabled();
    await expect(details.getByRole("button", { name: "Confirm", exact: true })).toBeDisabled();
    await expect(details.getByTestId("passkey-unavailable")).toHaveCount(0);

    // Nobody signs values that are not there.
    const { state_diff: _, ...silent } = fields.plan;
    gw.patchPending({ plan: silent });
    await expect(details.getByTestId("state-diff-missing")).toBeVisible();
    await expect(details.getByTestId("passkey-unavailable")).toContainText("nobody can see");
    await expect(button).toHaveCount(0);
    gw.patchPending({ plan: fields.plan });
    await expect(button).toBeEnabled();

    // That one is never signed.
    await button.click();
    await expect(details.getByTestId("passkey-error")).toContainText("does not belong to this change");
    expect(gw.requests.filter((r) => r.path.endsWith("/confirm"))).toHaveLength(0);
    const message = signedMessage(fields.approval_statement);
    const challenge = sha256(message).toString("base64url");
    // The second poll from now begins after the page has the right challenge.
    const polled = () => gw.requests.filter((r) => r.path.startsWith("/changes/")).length;
    gw.patchPending({ webauthn_challenge: challenge });
    const before = polled();
    await expect.poll(polled).toBeGreaterThan(before + 1);
    // The old error does not stay with the new challenge.
    await expect(details.getByTestId("passkey-error")).toHaveCount(0);
    await button.scrollIntoViewIfNeeded();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-passkey.png" });

    // With a key for the host itself too, the one of the parent domain stays within reach.
    gw.patchPending({ passkeys: [...passkeys, { credential_id: "AAAA", key_id: "a".repeat(64), rp_id: "gateway.example.test" }] });
    await expect(details.getByRole("button", { name: /^Confirm with Passkey/ })).toHaveText([
      "Confirm with Passkey of gateway.example.test", "Confirm with Passkey of example.test",
    ]);
    await details.getByRole("button", { name: "Confirm with Passkey of example.test" }).click();
    await expect(banner(page)).toHaveAttribute("data-state", "confirmed");
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-passkey-confirmed.png" });
    const sent = gw.requests.filter((r) => r.path.endsWith("/confirm"));
    expect(sent).toHaveLength(1);
    const { approval } = sent[0].body as { approval: Record<string, string> };
    expect(Object.keys(approval).sort()).toEqual(["authenticator_data", "client_data", "key_id", "scheme", "signature"]);
    expect(approval).toMatchObject({ key_id: keyId, scheme: "webauthn" });

    // The checks of routerd (ADR §9.3).
    const clientData = Buffer.from(approval.client_data, "base64");
    const data = Buffer.from(approval.authenticator_data, "base64");
    const client = JSON.parse(clientData.toString("utf8"));
    expect(client).toMatchObject({ type: "webauthn.get", challenge, origin });
    expect(client.crossOrigin ?? false).toBe(false);
    expect(data.subarray(0, 32)).toEqual(sha256(rpId));
    expect(client).not.toHaveProperty("topOrigin");
    const has = (flag: number) => (data[32] & flag) === flag;
    expect(has(0x01) && has(0x04)).toBe(true);
    expect(has(0x40)).toBe(false);
    expect(has(0x10) && !has(0x08)).toBe(false);
    expect(has(0x80)).toBe(data.length > 37);
    const key = createPublicKey(publicKey.export({ type: "spki", format: "pem" }) as string);
    expect(verify("sha256", Buffer.concat([data, sha256(clientData)]), key, Buffer.from(approval.signature, "base64"))).toBe(true);
  });

  test("a cancelled passkey prompt confirms nothing", async ({ authenticatedPage: page, baseURL }) => {
    const origin = "https://gateway.example.test";
    await page.addInitScript(() => {
      navigator.credentials.get = () => Promise.reject(new DOMException("cancelled", "NotAllowedError"));
    });
    await serveAt(page, origin, baseURL!);
    const gw = await openChange(page, origin);
    gw.patchPending({ ...signedFields(), passkeys: [{ credential_id: "AAAA", key_id: "a".repeat(64), rp_id: "gateway.example.test" }] });
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    const details = detailsPanel(page);
    await details.getByRole("button", { name: "Confirm with Passkey" }).click();
    await expect(details.getByTestId("passkey-error")).toContainText("cancelled or timed out. Nothing was confirmed.");
    await expect(details.getByRole("button", { name: "Confirm with Passkey" })).toBeEnabled();
    await expect(details.getByRole("button", { name: "Confirm", exact: true })).toBeDisabled();
    expect(gw.requests.filter((r) => r.path.endsWith("/confirm"))).toHaveLength(0);
  });

  test("a page opened by IP address explains why there is no passkey", async ({ authenticatedPage: page, baseURL }) => {
    const origin = "https://192.0.2.10";
    await serveAt(page, origin, baseURL!);
    const gw = await openChange(page, origin);
    gw.patchPending({ ...signedFields(), passkeys: [{ credential_id: "AAAA", key_id: "a".repeat(64) }] });
    await banner(page).getByRole("button", { name: "Details and approval" }).click();
    const note = detailsPanel(page).getByTestId("passkey-unavailable");
    await expect(note).toContainText("open by IP address");
    await expect(note).toContainText("panoptikon-signer, or run ctl confirm on the device console");
    await expect(detailsPanel(page).getByRole("button", { name: "Confirm with Passkey" })).toHaveCount(0);
    await note.scrollIntoViewIfNeeded();
    await page.screenshot({ path: "tests/screenshots/gateway-confirm-passkey-ip.png" });
  });
});
