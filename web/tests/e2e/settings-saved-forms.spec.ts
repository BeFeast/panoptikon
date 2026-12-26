import { test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * Save and reload of the plain settings forms. Each form owns its keys: no
 * other spec writes them, so the file can run beside the others.
 */
type Form = {
  path: string;
  saved: string;
  /** Field, value to save. */
  fields: Record<string, string>;
  /** Brings the server back to its defaults. */
  defaults: Record<string, string | number>;
};

const forms: Form[] = [
  {
    path: "/settings/retention",
    saved: "Retention settings saved.",
    fields: { "#ret-traffic": "72", "#ret-alerts": "120", "#ret-agent": "14" },
    defaults: { retention_traffic_hours: 48, retention_alerts_days: 90, retention_agent_reports_days: 7 },
  },
  {
    path: "/settings/speedtest",
    saved: "Speed test settings saved.",
    fields: { "#speedtest-auto": "12", "#speedtest-ret": "45" },
    defaults: { speedtest_auto_interval_hours: 0, speedtest_retention_days: 90 },
  },
  {
    path: "/settings/webhook",
    saved: "Webhook URL saved.",
    fields: { "#webhook-url": "http://127.0.0.1:9/e2e-hook" },
    defaults: { webhook_url: "" },
  },
];

for (const { path, saved, fields, defaults } of forms) {
  test(`${path} keeps saved values after a reload`, async ({ page }, testInfo) => {
    await loginViaApi(page);
    const reset = async () => expect((await page.request.patch("/api/v1/settings", { data: defaults })).ok()).toBeTruthy();
    await reset();
    try {
      await page.goto(path);
      const save = page.getByRole("button", { name: "Save", exact: true });
      await expect(save).toBeDisabled({ timeout: 15_000 });
      for (const [field, value] of Object.entries(fields)) {
        await expect(page.locator(field)).not.toHaveValue(value);
        await page.locator(field).fill(value);
      }
      await save.click();
      await expect(page.getByText(saved)).toBeVisible({ timeout: 15_000 });

      await page.reload();
      for (const [field, value] of Object.entries(fields)) {
        await expect(page.locator(field)).toHaveValue(value, { timeout: 15_000 });
      }
      await page.screenshot({ path: testInfo.outputPath("reloaded.png") });
    } finally {
      await reset();
    }
  });
}
