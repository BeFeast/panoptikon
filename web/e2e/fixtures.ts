import { test as base, expect, Page } from "@playwright/test";
import { CONTROLLER_CHANGES_PROJECT, rollBackLeftoverChange } from "./changes";

export const PASSWORD = process.env.PANOPTIKON_PASSWORD || "panoptikon";

/**
 * Complete initial setup if needed. Fresh DB requires setup before login.
 * Returns true if authentication was completed (either via setup or we're already on dashboard).
 */
export async function setupIfNeeded(page: Page): Promise<boolean> {
  await page.goto("/login");
  
  // Wait for either the Sign In button (login page ready) or Complete Setup button (setup page ready)
  // or dashboard content. This handles client-side redirects after auth status check.
  const signInButton = page.getByRole('button', { name: 'Sign In' });
  const setupButton = page.getByRole('button', { name: 'Complete Setup' });
  const dashboardHeading = page.getByTestId('dashboard-title');
  
  // Wait for one of these to appear (whichever page we end up on)
  await Promise.race([
    signInButton.waitFor({ state: "visible", timeout: 20000 }),
    setupButton.waitFor({ state: "visible", timeout: 20000 }),
    dashboardHeading.waitFor({ state: "visible", timeout: 20000 }),
  ]);
  
  // Now check which page we're on
  if (await dashboardHeading.isVisible()) {
    // Already authenticated
    return true;
  }
  
  if (await setupButton.isVisible()) {
    // On setup page - complete initial setup
    await page.locator("#password").fill(PASSWORD);
    await page.locator("#confirm").fill(PASSWORD);
    await setupButton.click();
    
    // Parallel CI workers can race initial setup. If this attempt loses
    // the race, the app may stay on setup with an error; fall through to login.
    await Promise.race([
      page.waitForURL(/\/(dashboard|login)/, { timeout: 15000 }).catch(() => null),
      dashboardHeading.waitFor({ state: "visible", timeout: 15000 }).catch(() => null),
      signInButton.waitFor({ state: "visible", timeout: 15000 }).catch(() => null),
      page.getByText("Setup failed. Please try again.").waitFor({ state: "visible", timeout: 15000 }).catch(() => null),
    ]);

    if (page.url().includes("/dashboard") || await dashboardHeading.isVisible()) {
      return true;
    }

    await page.goto("/login");
    await signInButton.waitFor({ state: "visible", timeout: 20000 });
    return false;
  }
  
  // On login page - not yet authenticated
  return false;
}

/** Perform login via the UI and wait for redirect. */
export async function login(page: Page) {
  // First ensure setup is done (might redirect to /setup on fresh DB)
  const didSetup = await setupIfNeeded(page);
  if (didSetup) {
    return;
  }
  
  // On login page - form is already visible (setupIfNeeded waited for Sign In button)
  await page.locator("#password").fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign In' }).click();

  await page.waitForURL(/\/(dashboard|agents|devices)/, { timeout: 30000 });
}

/** Authenticate an API-backed UI spec without waiting on the login page redirect. */
export async function loginViaApi(page: Page) {
  const status = await page.request.get("/api/v1/auth/status");
  await expect(status).toBeOK();
  const auth = await status.json();
  if (auth.authenticated || (auth.needs_setup && await setupIfNeeded(page))) return;
  const response = await page.request.post("/api/v1/auth/login", { data: { password: PASSWORD } });
  await expect(response).toBeOK();
  const session = await page.request.get("/api/v1/auth/status");
  await expect(session).toBeOK();
  expect(await session.json()).toMatchObject({ authenticated: true });
}

/** Returns bounding rect of an element. */
export async function rect(page: Page, selector: string) {
  return page.locator(selector).boundingBox();
}

/**
 * Extended Playwright test that provides an `authenticatedPage` fixture.
 * The fixture logs in once before each test, so individual tests don't need
 * to call login() in beforeEach.
 *
 * `noLeftoverChange` runs by itself before each test of the
 * controller-changes project and does nothing in the other projects.
 */
export const test = base.extend<{ authenticatedPage: Page; noLeftoverChange: void }>({
  noLeftoverChange: [async ({ playwright, baseURL }, use, testInfo) => {
    if (testInfo.project.name === CONTROLLER_CHANGES_PROJECT) {
      const request = await playwright.request.newContext({ baseURL });
      try {
        const status = await request.get("/api/v1/auth/status");
        await expect(status).toBeOK();
        // Before the initial setup there is no change and no password to sign in with.
        if (!(await status.json()).needs_setup) {
          await expect(await request.post("/api/v1/auth/login", { data: { password: PASSWORD } })).toBeOK();
          await rollBackLeftoverChange(request);
        }
      } finally {
        await request.dispose();
      }
    }
    await use();
  }, { auto: true }],
  authenticatedPage: async ({ page }, use) => {
    await login(page);
    await use(page);
  },
});

/** Existing integration tests may opt into Lab without changing the shared test database. */
export const labTest = test.extend<{ labEnabled: void }>({
  labEnabled: [async ({ page }, use) => {
    await page.route("**/api/v1/modules", (route) => route.fulfill({
      json: { ui_lab_enabled: true, capabilities: ["controller"] },
    }));
    await use();
  }, { auto: true }],
});

export { expect };
