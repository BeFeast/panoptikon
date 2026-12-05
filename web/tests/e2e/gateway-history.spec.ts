import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test.describe("Gateway history", () => {
  test("lists generations and diffs two of them", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    await mockGateway(page);
    await page.goto("/gateway/history/");
    await expect(page.getByRole("heading", { name: "History", level: 1 })).toBeVisible();
    await expect(page.getByTestId("history-row")).toHaveCount(5);
    await expect(page.locator('[data-testid="history-row"][data-generation="4"]')).toContainText("rolled back");
    await expect(page.getByTestId("kpi-current")).toContainText("5");
    await page.getByTestId("compare-a").selectOption("1");
    await page.getByTestId("compare-b").selectOption("2");
    await expect(page.getByTestId("compare-diff")).toContainText('"host": "printer"');
    await screenshotThemes(page, "gateway-history");

    await page.getByTestId("history-filter-rolled_back").click();
    await expect(page.getByTestId("history-row")).toHaveCount(1);

    await page.goto("/gateway/history/?gen=4");
    await expect(page.getByRole("heading", { name: "Generation 4", level: 1 })).toBeVisible();
    await expect(page.getByTestId("restore-generation")).toBeDisabled();
    await expect(page.getByTestId("restore-blocked")).toContainText("never confirmed");
  });

  test("loads older change records via the cursor and keeps the first page visible", async ({ authenticatedPage: page }, testInfo) => {
    await mockGateway(page);
    const newest = { id: "chg-new", created_at: 12, operation: "update_ddns", generation: null, status: "confirmed" };
    const older = { id: "chg-old", created_at: 11, operation: "restart_service", generation: null, status: "failed" };
    const cursor = `12.chg-${"a".repeat(64)}`;
    const pages: (string | null)[] = [];
    await page.route(
      (url) => url.pathname === "/api/v1/gateway/changes" && !url.searchParams.has("limit"),
      async (route) => {
        const before = new URL(route.request().url()).searchParams.get("before");
        pages.push(before);
        await route.fulfill({
          json: before === cursor
            ? { changes: [older], pending_change_id: null }
            : { changes: [newest], pending_change_id: null, next: cursor },
        });
      },
    );

    await page.goto("/gateway/history/");
    const history = page.getByTestId("gateway-change-history");
    await expect(history.getByText("update ddns")).toBeVisible();
    await expect(history.getByText("restart service")).toHaveCount(0);
    await history.getByRole("button", { name: "Load older" }).click();
    await expect(history.getByText("restart service")).toBeVisible();
    await expect(history.getByText("update ddns")).toBeVisible();
    await expect(history.getByRole("button", { name: "Load older" })).toHaveCount(0);
    expect(pages).toContain(cursor);
    await history.scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath("gateway-history-older.png") });
  });

  test("an older Gateway returns a single change page", async ({ authenticatedPage: page }) => {
    await mockGateway(page);
    await page.route(
      (url) => url.pathname === "/api/v1/gateway/changes" && !url.searchParams.has("limit"),
      (route) => route.fulfill({
        json: {
          changes: [{ id: "chg-legacy", created_at: 12, operation: "update_ddns", generation: null, status: "confirmed" }],
          pending_change_id: null,
        },
      }),
    );

    await page.goto("/gateway/history/");
    const history = page.getByTestId("gateway-change-history");
    await expect(history.getByText("update ddns")).toBeVisible();
    await expect(history.getByRole("button", { name: "Load older" })).toHaveCount(0);
  });

  test("restore creates a new generation through the banner; confirm keeps it, rollback restores", async ({ authenticatedPage: page }) => {
    test.setTimeout(90_000);
    const gw = await mockGateway(page);
    await page.goto("/gateway/history/?gen=3");
    await expect(page.getByRole("heading", { name: "Generation 3", level: 1 })).toBeVisible();
    await expect(page.getByTestId("generation-diff")).toContainText("8443");
    await screenshotThemes(page, "gateway-generation");

    await page.getByTestId("restore-generation").click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    await expect(dialog.getByTestId("gateway-apply-diff")).toContainText("8443");
    await page.screenshot({ path: "tests/screenshots/gateway-history-restore-dialog.png" });
    await dialog.getByTestId("gateway-apply-submit").click();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending");
    await expect(banner).toContainText("Restore generation 3");
    await expect(banner).toContainText("generation 5 → 6");
    const post = gw.requests.find((r) => r.method === "POST" && r.path === "/changes");
    expect(post?.body).toEqual({ confirm_timeout_seconds: 300, operation: "restore_generation", generation: 3 });
    expect(post?.headers["if-match"]).toBe('"g5"');
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed");

    await page.goto("/gateway/history/");
    const row6 = page.locator('[data-testid="history-row"][data-generation="6"]');
    await expect(row6).toContainText("Restore generation 3");
    await expect(row6).toContainText("confirmed");
    await expect(row6).toContainText("current");

    // A second restore, rolled back from the banner: generation 7 is kept as rolled back.
    await page.goto("/gateway/history/?gen=5");
    await page.getByTestId("restore-generation").click();
    await page.getByTestId("gateway-apply-dialog").getByTestId("gateway-apply-submit").click();
    await expect(banner).toHaveAttribute("data-state", "pending");
    await banner.getByRole("button", { name: "Roll back" }).click();
    await expect(banner).toHaveAttribute("data-state", "rolled_back");
    await expect(page.getByTestId("change-status")).toContainText("rolled back manually");
    expect(gw.confirmed()).toBe(6);
    await page.goto("/gateway/history/");
    await expect(page.locator('[data-testid="history-row"][data-generation="7"]')).toContainText("rolled back");
  });

  test("an unconfirmed restore is rolled back by the Gateway at the deadline", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    const gw = await mockGateway(page);
    await page.goto("/gateway/history/?gen=2");
    await page.getByTestId("restore-generation").click();
    await page.getByTestId("gateway-apply-dialog").getByTestId("gateway-apply-submit").click();
    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending");
    gw.expirePending();
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 15_000 });
    await expect(page.getByTestId("change-status")).toContainText("rolled back automatically");
    expect(gw.confirmed()).toBe(5);
  });
});
