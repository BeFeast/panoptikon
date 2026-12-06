import { expect, type Page } from "@playwright/test";

/**
 * Change-workflow helpers shared by the Ingress specs. One change can be
 * pending at a time across the whole Controller. Wait for the slot in case a
 * previous test exited before its pending change was resolved.
 */
export async function waitForNoPendingChange(page: Page, timeoutMs = 150_000) {
  await expect
    .poll(
      async () => {
        const r = await page.request.get("/api/v1/changes/pending");
        return r.ok() ? (await r.json()).change === null : false;
      },
      { timeout: timeoutMs, intervals: [500, 1000, 2000] },
    )
    .toBe(true);
}

/** The global banner of the pending change. */
export function changeBanner(page: Page) {
  return page.getByTestId("change-banner");
}

/** Click Apply in the Apply dialog and wait for the pending banner. */
export async function applyFromDialog(page: Page) {
  const dialog = page.getByTestId("apply-change-dialog");
  await expect(dialog).toBeVisible({ timeout: 30_000 });
  await dialog.getByRole("button", { name: "Apply", exact: true }).click();
  await expect(changeBanner(page)).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
}

/** Confirm the pending change from the banner. */
export async function confirmFromBanner(page: Page) {
  await changeBanner(page).getByRole("button", { name: "Confirm", exact: true }).click();
  await expect(changeBanner(page)).toHaveAttribute("data-state", "confirmed", { timeout: 15_000 });
}

/**
 * Fill the Hosts search once the list is hydrated (the static heading is
 * there before React; a value typed earlier is reset on hydration).
 */
export async function searchHosts(page: Page, text: string) {
  await expect(page.getByTestId("host-row").first()).toBeVisible({ timeout: 20_000 });
  const search = page.getByPlaceholder("Domain, upstream, #id… ( / )");
  await search.fill(text);
  await expect(search).toHaveValue(text);
}
