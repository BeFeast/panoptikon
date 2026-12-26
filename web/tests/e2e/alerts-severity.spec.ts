import { test, expect, loginViaApi } from "../../e2e/fixtures";
import type { Alert, AlertCounts } from "../../src/lib/types";

/** Severity on the alerts page: the counts in the header and the mark of each row. */
const alert = (n: number, severity: Alert["severity"], acknowledged = false): Alert => ({
  id: `0b00000${n}-0000-4000-8000-000000000000`, type: "device_offline", device_id: null, agent_id: null,
  message: `E2E alert ${n}`, details: null, is_read: acknowledged, severity,
  acknowledged_at: acknowledged ? new Date().toISOString() : null, acknowledged_by: null,
  created_at: new Date().toISOString(),
});

const COUNTS = /\/api\/v1\/alerts\/counts/;

test("severities are counted without acknowledged alerts, and each row has its own", async ({ page }) => {
  await loginViaApi(page);
  await page.route("**/api/v1/alerts?*", (route) => route.fulfill({
    json: [alert(1, "CRITICAL"), alert(2, "WARNING"), alert(3, "WARNING"), alert(4, "INFO"), alert(5, "CRITICAL", true)],
  }));
  await page.route(COUNTS, (route) => route.fulfill({
    json: { total: 5, critical: 1, warning: 2, info: 1, solved: 0, acknowledged: 1 } satisfies AlertCounts,
  }));
  await page.goto("/alerts/");
  const rows = page.getByTestId("alert-row");
  await expect(rows).toHaveCount(5, { timeout: 15_000 });
  await expect(page.getByText(/5 total/)).toHaveText(/5 total ·\s+1 critical · 2 warning · 1 info · 1 acknowledged/);

  const severities = (list: typeof rows) => list.evaluateAll((all) => all.map((row) => row.getAttribute("data-severity")));
  expect((await severities(rows)).sort()).toEqual(["acknowledged", "critical", "info", "warning", "warning"]);
  await page.getByRole("tab", { name: "Open" }).click();
  await expect(rows).toHaveCount(4);
  expect((await severities(rows)).sort()).toEqual(["critical", "info", "warning", "warning"]);
  await page.screenshot({ path: "tests/screenshots/alerts-severity-rows.png", fullPage: true });
});

test("the numbers count also the alerts that the list does not have", async ({ page }) => {
  await loginViaApi(page);
  const list = Array.from({ length: 200 }, (_, n) => ({ ...alert(1, "INFO"), id: `e2e-${n}` }));
  await page.route("**/api/v1/alerts?*", (route) => route.fulfill({ json: list }));
  const all: AlertCounts = { total: 1578, critical: 3, warning: 900, info: 600, solved: 70, acknowledged: 5 };
  const device: AlertCounts = { total: 240, critical: 1, warning: 230, info: 9, solved: 0, acknowledged: 0 };
  await page.route(COUNTS, (route) =>
    route.fulfill({ json: new URL(route.request().url()).searchParams.get("device_id") === "dev-a" ? device : all }));

  const root = page.getByTestId("alerts-root");
  await page.goto("/alerts/");
  await expect(root).toContainText(
    /1578 total, the list shows the latest 200 ·\s+3 critical · 900 warning · 600 info · 70 solved · 5 acknowledged/, { timeout: 15_000 });
  await expect(page.getByTestId("alerts-count-critical")).toContainText("3");
  await page.screenshot({ path: "tests/screenshots/alerts-counts-all.png" });

  await page.goto("/alerts/?device=dev-a");
  await expect(root).toContainText(/240 total, the list shows the latest 200 ·\s+1 critical · 230 warning/, { timeout: 15_000 });
  await expect(page.getByTestId("alerts-count-critical")).toContainText("1");
});

test("numbers that the server did not give are not shown as zero", async ({ page }) => {
  await loginViaApi(page);
  await page.route("**/api/v1/alerts?*", (route) => route.fulfill({ json: [alert(1, "CRITICAL")] }));
  await page.route(COUNTS, (route) => route.fulfill({ status: 500, json: { error: "e2e" } }));
  await page.goto("/alerts/");
  await expect(page.getByTestId("alert-row")).toHaveCount(1, { timeout: 15_000 });
  await expect(page.getByTestId("alerts-count-critical")).toContainText("—");
  await expect(page.getByTestId("alerts-root")).not.toContainText("0 critical");
});

test("a solved problem is not critical, an open one stays critical", async ({ page }) => {
  await loginViaApi(page);
  const solved = { ...alert(1, "CRITICAL"), type: "device_offline", resolved_at: new Date().toISOString() } as Alert;
  await page.route("**/api/v1/alerts?*", (route) => route.fulfill({ json: [solved, alert(2, "CRITICAL")] }));
  await page.route(COUNTS, (route) => route.fulfill({
    json: { total: 2, critical: 1, warning: 0, info: 0, solved: 1, acknowledged: 0 } satisfies AlertCounts,
  }));
  const group = {
    device_id: null, device_name: null, agent_id: null, count: 2, unread: 2,
    first_at: "2026-12-01T00:00:00Z", last_at: "2026-12-04T10:00:00Z",
  };
  await page.route(/\/api\/v1\/alerts\/groups/, (route) => route.fulfill({
    json: {
      total: 4,
      groups: [
        { ...group, key: "mesh_node_degraded:none", type: "mesh_node_degraded", severity: "CRITICAL", solved: false, latest_id: "b", latest_message: "Node B does not answer" },
        { ...group, key: "mesh_drift:none", type: "mesh_drift", severity: "INFO", solved: true, latest_id: "a", latest_message: "All satellites are verified" },
      ],
    },
  }));
  await page.goto("/alerts/");
  const groups = page.getByTestId("alert-group");
  await expect(groups).toHaveCount(2, { timeout: 15_000 });
  await expect(groups.filter({ hasText: "All satellites are verified" })).toContainText("solved");
  await expect(groups.filter({ hasText: "All satellites are verified" })).not.toContainText("critical");
  await expect(groups.filter({ hasText: "Node B does not answer" })).toContainText("critical");
  // The old alert stays in the list, with its own mark.
  await expect(page.locator('[data-testid="alert-row"][data-severity="solved"]')).toHaveCount(1);
  await expect(page.locator('[data-testid="alert-row"][data-severity="critical"]')).toHaveCount(1);
  await page.screenshot({ path: "tests/screenshots/alerts-solved-group.png", fullPage: true });
});
