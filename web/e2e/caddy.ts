import { expect, type Page } from "@playwright/test";
import { applyFromDialog, confirmFromBanner, waitForNoPendingChange } from "./changes";

/**
 * Create a Caddy proxy host through the host page: fill, Create, apply in the
 * shared change dialog, confirm in the banner, and wait for the host page.
 */
export async function createCaddyHost(
  page: Page,
  domain: string,
  host: string,
  port: string,
  extra?: (page: Page) => Promise<void>,
) {
  await page.goto("/caddy/host/");
  await expect(page.locator("#domain")).toBeVisible({ timeout: 15000 });
  await page.locator("#domain").fill(domain);
  await page.locator("#forward-host").fill(host);
  await page.locator("#forward-port").fill(port);
  if (extra) await extra(page);
  await waitForNoPendingChange(page);
  await page.getByRole("button", { name: "Create" }).click();
  await applyFromDialog(page);
  await confirmFromBanner(page);
  await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 30000 });
}
