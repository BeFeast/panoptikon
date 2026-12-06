import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test.describe("Gateway firewall", () => {
  test("renders the loaded ruleset, WAN exposure and the read-only custom rules note", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    await mockGateway(page);
    await page.goto("/gateway/firewall/");
    await expect(page.getByRole("heading", { name: "Firewall", level: 1 })).toBeVisible();
    await expect(page.getByTestId("kpi-input-policy")).toContainText("drop");
    await expect(page.getByTestId("kpi-wan-input")).toContainText("0");
    await expect(page.getByTestId("kpi-forwards")).toContainText("2");
    const ruleset = page.getByTestId("firewall-ruleset");
    await expect(ruleset).toContainText("iifname ppp0");
    await expect(ruleset).toContainText("dnat to 192.168.50.20:443");
    await expect(ruleset).toContainText("ct state established,related");
    await expect(page.locator('[data-testid="firewall-policy"][data-chain="input"]')).toContainText("drop");
    await screenshotThemes(page, "gateway-firewall");

    await page.getByTestId("tab-exposure").click();
    const exposed = page.getByTestId("exposed-forward");
    await expect(exposed).toHaveCount(2);
    await expect(exposed.first()).toContainText("tcp 443");
    await expect(exposed.first()).toContainText("in desired state");
    await expect(page.getByTestId("firewall-wan-input")).toContainText("answers nothing");
    await screenshotThemes(page, "gateway-firewall-exposure");

    await page.getByTestId("tab-custom").click();
    await expect(page.getByTestId("firewall-custom-unsupported")).toContainText("not part of Gateway API v1.1");
  });

  test("logging WAN drops is a generation: dry-run diff, banner, confirm, persists after reload", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    const gw = await mockGateway(page);
    await page.goto("/gateway/firewall/#logging");
    await expect(page.getByTestId("kpi-log-drops")).toContainText("off");
    await page.getByTestId("log-drops-toggle").click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    await expect(dialog.getByTestId("gateway-apply-diff")).toContainText('log prefix "pgw-drop "');
    await expect(dialog).toContainText("5-minute confirm window");
    await dialog.getByTestId("gateway-apply-submit").click();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending");
    await expect(banner).toContainText("log dropped WAN traffic");
    await expect(page.getByTestId("change-countdown")).toHaveText(/^[45]:\d\d$/);
    await expect(page.getByTestId("gateway-generation-pill")).toContainText("awaiting confirm");
    const dry = gw.requests.find((r) => r.method === "POST" && r.path === "/dry-run");
    expect(dry?.headers["if-match"]).toBe('"g5"');
    const post = gw.requests.find((r) => r.method === "POST" && r.path === "/changes");
    expect(post?.headers["if-match"]).toBe('"g5"');
    expect(post?.body).toMatchObject({ plan_digest: "a".repeat(64) });
    expect((post?.body as { operation: string; state: { firewall: { log_drops: boolean } }; confirm_timeout_seconds: number }).operation).toBe("apply_desired_state");
    expect((post?.body as { state: { firewall: { log_drops: boolean } } }).state.firewall.log_drops).toBe(true);
    expect((post?.body as { confirm_timeout_seconds: number }).confirm_timeout_seconds).toBe(300);
    await page.screenshot({ path: "tests/screenshots/gateway-firewall-pending.png" });

    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed");
    expect(gw.confirmed()).toBe(6);

    await page.reload();
    await expect(page.getByTestId("kpi-log-drops")).toContainText("on");
    await page.getByTestId("tab-ruleset").click();
    await expect(page.getByTestId("firewall-ruleset")).toContainText('log prefix "pgw-drop "');
  });
});

test("Gateway v1.1 supports Apply without a dry-run digest", async ({ authenticatedPage: page }, info) => {
  const gw = await mockGateway(page, { legacyPlan: true });
  await page.goto("/gateway/firewall/#logging");
  await page.getByTestId("log-drops-toggle").click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  await expect(dialog.getByText("Gateway is older — plan binding off")).toBeVisible();
  const apply = dialog.getByTestId("gateway-apply-submit");
  await expect(apply).toBeEnabled();
  await page.screenshot({ path: info.outputPath("gateway-legacy-plan.png") });
  await apply.click();

  const banner = page.getByTestId("change-banner");
  await expect(banner).toHaveAttribute("data-state", "pending");
  const submit = gw.requests.find((r) => r.method === "POST" && r.path === "/changes");
  expect(submit?.headers["if-match"]).toBe('"g5"');
  expect(submit?.headers["idempotency-key"]).toBeTruthy();
  expect(submit?.body).not.toHaveProperty("plan_digest");
  await banner.getByRole("button", { name: "Confirm" }).click();
  await expect(banner).toHaveAttribute("data-state", "confirmed");
  await page.reload();
  await expect(page.getByTestId("kpi-log-drops")).toContainText("on");
});
