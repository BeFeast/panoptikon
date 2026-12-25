import { expect, type Page } from "@playwright/test";

export const SKELETON = "stored-settings-loading";
export const LOAD_ERROR = "stored-settings-error";

/** A Save button the operator could press right now. */
export function enabledSave(page: Page) {
  return page.locator("button:enabled").filter({ hasText: /^Save$/ });
}

/** Hold every GET of `url` until `release()`, which resolves once an answer has arrived. */
export async function holdLoad(page: Page, url: string) {
  let open: () => void = () => {};
  const held = new Promise<void>((resolve) => (open = resolve));
  let requested = false;
  await page.route(url, async (route) => {
    if (route.request().method() === "GET") {
      requested = true;
      await held;
    }
    await route.continue();
  });
  return {
    async release() {
      await expect.poll(() => requested).toBe(true);
      const answer = page.waitForResponse((r) => r.request().method() === "GET" && new URL(r.url()).pathname === url.replace("**", ""));
      open();
      await answer;
    },
  };
}

/** Fail every GET of `url` until `recover()`. */
export async function failLoad(page: Page, url: string) {
  let failing = true;
  await page.route(url, (route) =>
    failing && route.request().method() === "GET"
      ? route.fulfill({ status: 500, json: { error: "settings unavailable" } })
      : route.continue(),
  );
  return { recover: () => { failing = false; } };
}
