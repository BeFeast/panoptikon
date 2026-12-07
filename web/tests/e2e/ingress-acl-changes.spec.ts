import type { Page, TestInfo } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";
import { applyFromDialog, changeBanner, confirmFromBanner, waitForNoPendingChange } from "../../e2e/changes";

/**
 * Ingress access lists (`/caddy/access-lists/`): create goes through plan → Apply →
 * ChangeBanner confirm; roll back drops a pending create.
 * Refs #1010 — stacks on the ingress ACL UI/backend workflow PRs.
 */

async function shot(page: Page, info: TestInfo, name: string) {
  const path = `tests/screenshots/${name}.png`;
  await page.screenshot({ path, fullPage: true });
  await info.attach(name, { path, contentType: "image/png" });
}

async function createViaUi(page: Page, name: string, allow: string) {
  await waitForNoPendingChange(page);
  await page.getByRole("button", { name: "New access list" }).click();
  await page.locator("#acl-name").fill(name);
  await page.locator("#acl-allow").fill(allow);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await applyFromDialog(page);
  await expect(page.getByTestId("access-lists")).toContainText(name, { timeout: 15_000 });
}

test.describe("Ingress access list change banner", () => {
  test.describe.configure({ mode: "serial" });

  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto("/caddy/access-lists/");
    await expect(page.getByRole("heading", { name: "Access lists", level: 1 })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByTestId("access-lists")).toBeVisible({ timeout: 15_000 });
  });

  test("create → confirm → reload persists", async ({ page }, info) => {
    test.setTimeout(180_000);
    const name = `e2e-acl-${Date.now()}`;
    await createViaUi(page, name, "192.0.2.0/24");
    await expect(changeBanner(page).getByTestId("change-status")).toHaveText("applied, awaiting confirm");
    await shot(page, info, "ingress-acl-create-pending");

    await confirmFromBanner(page);
    await page.reload();
    await expect(page.getByRole("heading", { name: "Access lists", level: 1 })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByTestId("access-lists")).toContainText(name, { timeout: 15_000 });
    await expect(page.getByTestId("access-lists")).toContainText("1 allowed ranges");
    await shot(page, info, "ingress-acl-confirmed");

    // Leave no stray lists for the rollback test.
    await waitForNoPendingChange(page);
    await page.getByRole("button", { name: `Delete ${name}` }).click();
    await applyFromDialog(page);
    await confirmFromBanner(page);
    await expect(page.getByTestId("access-lists")).not.toContainText(name, { timeout: 15_000 });
  });

  test("create → roll back removes the list", async ({ page }, info) => {
    test.setTimeout(180_000);
    const name = `e2e-acl-rollback-${Date.now()}`;
    await createViaUi(page, name, "198.51.100.0/24");
    await shot(page, info, "ingress-acl-rollback-pending");

    const banner = changeBanner(page);
    await banner.getByRole("button", { name: "Roll back" }).click();
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 30_000 });
    await expect(banner.getByTestId("change-status")).toHaveText("rolled back manually");

    await page.reload();
    await expect(page.getByTestId("access-lists")).not.toContainText(name, { timeout: 15_000 });
    const lists = await (await page.request.get("/api/v1/caddy/access-lists")).json();
    expect(lists.some((a: { name: string }) => a.name === name)).toBe(false);
    await shot(page, info, "ingress-acl-rolled-back");
  });
});