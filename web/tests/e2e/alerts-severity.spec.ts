import { test, expect, loginViaApi } from "../../e2e/fixtures";
import type { Alert } from "../../src/lib/types";

/** Severity on the alerts page: the counts in the header and the mark of each row. */
const alert = (n: number, severity: Alert["severity"], acknowledged = false): Alert => ({
  id: `0b00000${n}-0000-4000-8000-000000000000`, type: "device_offline", device_id: null, agent_id: null,
  message: `E2E alert ${n}`, details: null, is_read: acknowledged, severity,
  acknowledged_at: acknowledged ? new Date().toISOString() : null, acknowledged_by: null,
  created_at: new Date().toISOString(),
});

test("severities are counted without acknowledged alerts, and each row has its own", async ({ page }) => {
  await loginViaApi(page);
  await page.route("**/api/v1/alerts?*", (route) => route.fulfill({
    json: [alert(1, "CRITICAL"), alert(2, "WARNING"), alert(3, "WARNING"), alert(4, "INFO"), alert(5, "CRITICAL", true)],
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
