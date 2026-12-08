import type { Page, TestInfo } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";

/**
 * The sidebar footer names the role of the signed-in session (from
 * `/api/v1/gateway/access`), not a fixed "operator". Refs #1024.
 */

const PASSWORD = "readonly-pass1";

async function shot(page: Page, info: TestInfo, name: string) {
  const path = `tests/screenshots/${name}.png`;
  await page.screenshot({ path, fullPage: true });
  await info.attach(name, { path, contentType: "image/png" });
}

test.describe("Sidebar session role", () => {
  test("a read-only session is labelled read-only", async ({ page, browser }, info) => {
    await login(page);
    const username = `ro-side-${Date.now() % 100000}`;
    const created = await page.request.post("/api/v1/users", {
      data: { username, password: PASSWORD, role: "read-only" },
    });
    expect(created.status(), await created.text()).toBe(201);
    const user = (await created.json()) as { id: string };
    const ctx = await browser.newContext({ baseURL: test.info().project.use.baseURL });
    try {
      const signIn = await ctx.request.post("/api/v1/auth/login", { data: { username, password: PASSWORD } });
      expect(signIn.ok(), await signIn.text()).toBeTruthy();
      const ro = await ctx.newPage();
      await ro.setViewportSize({ width: 1280, height: 800 });
      await ro.goto("/dashboard");
      const label = ro.getByTestId("sidebar-session-role");
      await expect(label).toHaveText("read-only", { timeout: 15_000 });
      await expect(label).not.toHaveText("operator");
      await shot(ro, info, "sidebar-session-role-readonly");
    } finally {
      await ctx.close();
      await page.request.delete(`/api/v1/users/${user.id}`);
    }
  });

  test("an admin session is labelled admin", async ({ page }, info) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await login(page);
    await page.goto("/dashboard");
    await expect(page.getByTestId("sidebar-session-role")).toHaveText("admin", { timeout: 15_000 });
    await shot(page, info, "sidebar-session-role-admin");
  });
});
