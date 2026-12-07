import type { Browser, Page, TestInfo } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";

/**
 * The read-only role sees Ingress pages but every write control follows
 * `can_write` from `/api/v1/gateway/access` (the API answers 403 anyway).
 * Refs #1015.
 */

const PASSWORD = "readonly-pass1";

async function shot(page: Page, info: TestInfo, name: string) {
  const path = `tests/screenshots/${name}.png`;
  await page.screenshot({ path, fullPage: true });
  await info.attach(name, { path, contentType: "image/png" });
}

/** Creates a read-only user as admin and returns a page signed in as that user. */
async function readOnlyPage(admin: Page, browser: Browser) {
  const username = `ro-acl-${Date.now() % 100000}`;
  const created = await admin.request.post("/api/v1/users", { data: { username, password: PASSWORD, role: "read-only" } });
  expect(created.status(), await created.text()).toBe(201);
  const user = (await created.json()) as { id: string };
  const ctx = await browser.newContext({ baseURL: test.info().project.use.baseURL });
  const signIn = await ctx.request.post("/api/v1/auth/login", { data: { username, password: PASSWORD } });
  expect(signIn.ok(), await signIn.text()).toBeTruthy();
  const page = await ctx.newPage();
  const access = await page.request.get("/api/v1/gateway/access");
  expect(await access.json()).toMatchObject({ can_write: false, role: "read-only" });
  return {
    page,
    cleanup: async () => {
      await ctx.close();
      await admin.request.delete(`/api/v1/users/${user.id}`);
    },
  };
}

test.describe("Ingress write controls for the read-only role", () => {
  test("access lists: New, Edit and Delete are disabled", async ({ page, browser }, info) => {
    await login(page);
    const ro = await readOnlyPage(page, browser);
    try {
      // One list so the row controls render; the test is about the controls, not the data.
      await ro.page.route("**/api/v1/caddy/access-lists", (route) =>
        route.request().method() === "GET"
          ? route.fulfill({
              status: 200,
              json: [
                {
                  id: "ro-acl-1",
                  name: "ro-office",
                  npm_id: null,
                  allow_cidrs: ["192.0.2.0/24"],
                  deny_cidrs: [],
                  users: [],
                  satisfy_any: false,
                  host_count: 0,
                },
              ],
            })
          : route.continue(),
      );
      await ro.page.goto("/caddy/access-lists/");
      await expect(ro.page.getByRole("heading", { name: "Access lists", level: 1 })).toBeVisible({ timeout: 15_000 });
      const panel = ro.page.getByTestId("access-lists");
      await expect(panel).toContainText("ro-office", { timeout: 15_000 });
      await expect(ro.page.getByTestId("access-lists-readonly")).toContainText("read-only");

      await expect(ro.page.getByRole("button", { name: "New access list" })).toBeDisabled();
      await expect(ro.page.getByRole("button", { name: "Edit ro-office" })).toBeDisabled();
      await expect(ro.page.getByRole("button", { name: "Delete ro-office" })).toBeDisabled();
      await shot(ro.page, info, "ingress-acl-readonly");

      // Proxy hosts: adding a host is off as well.
      await ro.page.goto("/caddy/");
      await expect(ro.page.getByRole("heading", { name: "Hosts", level: 1 })).toBeVisible({ timeout: 15_000 });
      await expect(ro.page.getByRole("button", { name: "Add host" })).toBeDisabled();
      await shot(ro.page, info, "ingress-hosts-readonly");
    } finally {
      await ro.cleanup();
    }
  });

  test("an admin still gets enabled controls", async ({ page }) => {
    await login(page);
    await page.goto("/caddy/access-lists/");
    await expect(page.getByTestId("access-lists")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("button", { name: "New access list" })).toBeEnabled();
    await expect(page.getByTestId("access-lists-readonly")).toHaveCount(0);
  });
});
