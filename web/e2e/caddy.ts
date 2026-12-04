import { expect, type Page } from "@playwright/test";

/**
 * Create a Caddy proxy host through the host page: fill, Create, confirm the
 * diff dialog ("Save & push"), wait for the page to switch to the saved host.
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
  await page.getByRole("button", { name: "Create" }).click();
  await expect(page.getByTestId("save-confirm")).toBeVisible({ timeout: 30000 });
  await page.getByRole("button", { name: "Save & push" }).click();
  await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 30000 });
}
