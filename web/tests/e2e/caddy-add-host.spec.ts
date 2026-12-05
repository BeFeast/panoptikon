import { test, expect, login } from "../../e2e/fixtures";
import type { Page } from "@playwright/test";
import { applyFromDialog, changeBanner, confirmFromBanner, waitForNoPendingChange } from "../../e2e/changes";

/**
 * Add host page (/caddy/new): live checks and diff on the right, Save → plan →
 * Apply → shared change banner → Confirm → the new host's page.
 *
 * The upstream is the Panoptikon server itself (always reachable in CI); a
 * closed port stands in for a dead upstream.
 */

const SELF = new URL(process.env.PANOPTIKON_URL || "http://localhost:8080");
const SELF_HOST = SELF.hostname === "localhost" ? "127.0.0.1" : SELF.hostname;
const SELF_PORT = SELF.port || "80";

async function addDomain(page: Page, name: string) {
  await page.locator("#domains").fill(name);
  await page.locator("#domains").press("Enter");
}

async function shoot(page: Page, name: string) {
  for (const scheme of ["dark", "light"] as const) {
    // Same switch as the top-bar theme toggle (class on <html> + stored choice).
    await page.evaluate((s) => {
      document.documentElement.classList.toggle("dark", s === "dark");
      document.documentElement.classList.toggle("light", s === "light");
      try {
        localStorage.setItem("panoptikon-theme", s);
      } catch {}
    }, scheme);
    // Cards fade their background over 150 ms: let the theme switch settle first.
    await page.waitForTimeout(500);
    await page.screenshot({ path: `tests/screenshots/${name}-${scheme}.png`, fullPage: true, animations: "disabled" });
  }
  await page.evaluate(() => {
    document.documentElement.classList.replace("light", "dark");
    try {
      localStorage.setItem("panoptikon-theme", "dark");
    } catch {}
  });
}

test.describe("Caddy add host page", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("add host → checks → diff → apply → confirm → host in the list after reload", async ({ page }) => {
    test.setTimeout(150_000);
    const ts = Date.now();
    const domain = `e2e-add-${ts}.example.com`;
    const alias = `www-${ts}.example.com`;

    await page.goto("/caddy/");
    await page.getByRole("link", { name: "Add Host" }).click();
    await expect(page).toHaveURL(/\/caddy\/new\/?$/);
    await expect(page.getByTestId("add-host-title")).toHaveText("Add host");
    await expect(page.locator("header")).toContainText("Add host");

    await addDomain(page, domain);
    await addDomain(page, alias);
    await expect(page.getByTestId("domain-tag")).toHaveCount(2);
    // Pasting a URL fills scheme, host and port at once.
    await page.locator("#upstream-host").fill(`http://${SELF_HOST}:${SELF_PORT}`);
    await expect(page.locator("#upstream-host")).toHaveValue(SELF_HOST);
    await expect(page.locator("#upstream-port")).toHaveValue(SELF_PORT);

    await expect(page.getByTestId("check-names")).toHaveAttribute("data-state", "ok", { timeout: 15_000 });
    await expect(page.getByTestId("check-tls")).toHaveAttribute("data-state", "ok");
    await expect(page.getByTestId("tls-help")).toContainText("TLS is automatic");
    await expect(page.getByTestId("check-upstream")).toHaveAttribute("data-state", "ok", { timeout: 45_000 });
    await expect(page.getByTestId("check-upstream")).toContainText("accepts connections");
    await expect(page.getByTestId("check-definition")).toHaveAttribute("data-state", "ok");
    await expect(page.getByTestId("ready-callout")).toBeVisible();

    const diff = page.getByTestId("diff");
    await expect(diff.getByTestId("field-diff")).toContainText(domain);
    await expect(diff.getByTestId("field-diff")).toContainText(alias);
    await expect(diff.getByTestId("field-diff")).toContainText(`http://${SELF_HOST}:${SELF_PORT}`);
    await expect(diff.getByTestId("route-diff")).toContainText(domain);
    await shoot(page, "caddy-add-host-checks");

    // One pending change at a time across the controller: wait for the slot.
    await waitForNoPendingChange(page);
    await page.getByTestId("save-host").click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    await expect(dialog).toContainText(domain);
    await expect(dialog).toContainText(`http://${SELF_HOST}:${SELF_PORT}`);
    await expect(dialog).toContainText("2 min");
    await shoot(page, "caddy-add-host-apply");

    await applyFromDialog(page);
    await expect(changeBanner(page)).toContainText(domain);
    await expect(page.getByTestId("save-hint")).toContainText("Confirm in the banner");
    await shoot(page, "caddy-add-host-pending");
    await confirmFromBanner(page);

    // After Confirm the new host's page opens.
    await expect(page).toHaveURL(/\/caddy\/host\/?\?id=/, { timeout: 30_000 });
    await expect(page.getByText(domain).first()).toBeVisible({ timeout: 15_000 });

    await page.goto("/caddy/");
    await page.reload();
    await expect(page.getByTestId("host-row").filter({ hasText: domain })).toBeVisible({ timeout: 15_000 });
  });

  test("an unreachable or invalid upstream blocks save", async ({ page }) => {
    test.setTimeout(90_000);
    await page.goto("/caddy/new/");
    await addDomain(page, `e2e-dead-${Date.now()}.example.com`);
    await page.locator("#upstream-host").fill(SELF_HOST);
    await page.locator("#upstream-port").fill("1");
    await expect(page.getByTestId("check-upstream")).toHaveAttribute("data-state", "bad", { timeout: 45_000 });
    await expect(page.getByTestId("check-upstream")).toContainText("unreachable");
    await expect(page.getByTestId("save-host")).toBeDisabled();
    await expect(page.getByTestId("save-hint")).toContainText("not reachable");

    await page.locator("#upstream-host").fill("bad host!");
    await expect(page.getByTestId("check-definition")).toHaveAttribute("data-state", "bad", { timeout: 30_000 });
    await expect(page.getByTestId("check-definition")).toContainText("forward host");
    await expect(page.getByTestId("save-host")).toBeDisabled();
    await shoot(page, "caddy-add-host-invalid");
  });

  test("a domain served by another host is a clash and blocks save", async ({ page }) => {
    test.setTimeout(90_000);
    const domain = `e2e-taken-${Date.now()}.example.com`;
    const created = await page.request.post("/api/v1/caddy/proxy-hosts", {
      data: { domain, forward_host: SELF_HOST, forward_port: Number(SELF_PORT), forward_scheme: "http", tls_enabled: true },
    });
    expect(created.ok()).toBeTruthy();

    await page.goto("/caddy/new/");
    await addDomain(page, domain.toUpperCase());
    await page.locator("#upstream-host").fill(`http://${SELF_HOST}:${SELF_PORT}`);
    const names = page.getByTestId("check-names");
    await expect(names).toHaveAttribute("data-state", "bad", { timeout: 15_000 });
    await expect(names).toContainText(`${domain} is already served by`);
    await expect(names.getByRole("link", { name: domain })).toBeVisible();
    await expect(page.getByTestId("save-host")).toBeDisabled();
    await expect(page.getByTestId("save-hint")).toContainText("already served by");
    await shoot(page, "caddy-add-host-duplicate");
  });
});
