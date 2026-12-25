import type { Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { holdLoad, failLoad, enabledSave, SKELETON, LOAD_ERROR } from "../../e2e/stored-settings";

// Xiaomi and MikroTik have the full save and reload roundtrip in settings.spec.ts.
// These checks save nothing, so they cannot disturb specs that share the database.
type Form = { path: string; field: string; typed: string; url?: string; open?: (page: Page) => Promise<void> };

const forms: Form[] = [
  { path: "/settings/cloudflare-tunnel", field: "#cf-account-id", typed: "1a2b3c4d5e6f7890abcdef1234567890" },
  { path: "/settings/dns", field: "#control-path", typed: "/run/typed.ctl", open: (page) => page.getByRole("button", { name: "Configure" }).click() },
  { path: "/settings/email", field: "#smtp-host", typed: "smtp.typed.example.com" },
  { path: "/settings/gateway", field: "#gateway_api_url", typed: "https://gateway.example.com" },
  { path: "/settings/pfsense", field: "#pf-host", typed: "192.168.1.1" },
  { path: "/settings/retention", field: "#ret-traffic", typed: "73" },
  { path: "/settings/scanner", field: "#scan-subnets", typed: "192.168.1.0/24" },
  { path: "/settings/snmp", field: "#snmp-community", typed: "typed-community", url: "**/api/v1/snmp/config" },
  { path: "/settings/speedtest", field: "#speedtest-ret", typed: "45" },
  { path: "/settings/webhook", field: "#webhook-url", typed: "https://example.com/typed" },
];

for (const { path, field: selector, typed: value, url = "**/api/v1/settings", open } of forms) {
  test.describe(`${path} stored settings`, () => {
    test.beforeEach(({ page }) => loginViaApi(page));

    test("form stays closed until the stored settings load", async ({ page }, testInfo) => {
      const load = await holdLoad(page, url);
      await page.goto(path);
      await open?.(page);

      const field = page.locator(selector);
      const typed = field.fill(value);
      // Soft, so that a form that opens too early also shows what it does to the input.
      await expect.soft(page.getByTestId(SKELETON).first()).toBeVisible();
      await expect.soft(field).toHaveCount(0);
      await expect.soft(enabledSave(page)).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("loading.png") });

      await load.release();
      await typed;
      await expect(page.getByTestId(SKELETON)).toHaveCount(0);
      await expect(field).toHaveValue(value);
      await page.screenshot({ path: testInfo.outputPath("typed.png") });
    });

    test("failed load is shown and can be retried", async ({ page }, testInfo) => {
      const load = await failLoad(page, url);
      await page.goto(path);
      await open?.(page);
      await expect(page.getByTestId(LOAD_ERROR)).toHaveCount(1, { timeout: 15000 });
      await expect(page.locator(selector)).toHaveCount(0);
      await expect(enabledSave(page)).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("load-failed.png") });

      load.recover();
      await page.getByRole("button", { name: "Try again" }).click();
      await expect(page.locator(selector)).toBeVisible();
      await expect(page.getByTestId(LOAD_ERROR)).toHaveCount(0);
    });
  });
}
