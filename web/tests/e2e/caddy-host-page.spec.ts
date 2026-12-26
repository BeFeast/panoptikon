import type { Page, TestInfo } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";
import { createCaddyHost } from "../../e2e/caddy";
import { waitForNoPendingChange } from "../../e2e/changes";

/**
 * Host page `/caddy/host?id=…`: Overview, Edit (test → diff → Apply →
 * shared change banner → Confirm), auto-rollback, undo from History,
 * Access log, and the light theme.
 */

/** Short confirm window for the auto-rollback test (the server clamps 5..600 s). */
const E2E_WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
const SELF = new URL(process.env.PANOPTIKON_URL || "http://localhost:8080");
const SELF_HOST = SELF.hostname === "localhost" ? "127.0.0.1" : SELF.hostname;
const SELF_PORT = SELF.port || "80";

async function shot(page: Page, info: TestInfo, name: string) {
  const path = `tests/screenshots/${name}.png`;
  await page.screenshot({ path, fullPage: true });
  await info.attach(name, { path, contentType: "image/png" });
}

async function openTab(page: Page, name: "Overview" | "Edit" | "Access log" | "History") {
  await page.getByRole("tab", { name }).click();
  await expect(page.getByRole("tab", { name })).toHaveAttribute("data-state", "active");
}

/** Edit tab: set the upstream port, Test, Apply…, Apply in the dialog → banner pending. */
async function applyPort(page: Page, port: string) {
  await openTab(page, "Edit");
  await page.locator("#forward-port").fill(port);
  await expect(page.getByTestId("field-diff")).toContainText(port);
  await waitForNoPendingChange(page);
  await page.getByTestId("apply-open").click();
  const dialog = page.getByTestId("apply-change-dialog");
  await expect(dialog).toBeVisible({ timeout: 30_000 });
  await expect(dialog.getByTestId("change-fields")).toContainText(port);
  await dialog.getByRole("button", { name: "Apply", exact: true }).click();
  const banner = page.getByTestId("change-banner");
  await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
  return banner;
}

test.describe("Caddy host page", () => {
  test.describe.configure({ mode: "serial" });

  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("overview, edit → diff → apply → confirm, then save→reload", async ({ page }, info) => {
    test.setTimeout(180_000);
    const domain = `hp-edit-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, SELF_HOST, SELF_PORT);

    // Overview is the default tab.
    await expect(page.getByRole("tab", { name: "Overview" })).toHaveAttribute("data-state", "active");
    await expect(page.getByTestId("host-overview")).toBeVisible();
    await expect(page.getByTestId("state-desired")).toContainText("enabled, 1 route");
    await expect(page.getByTestId("host-settings")).toContainText(`http://${SELF_HOST}:${SELF_PORT}`);
    await expect(page.getByTestId("recent-changes")).toContainText("create");
    await page.getByRole("button", { name: "Test now" }).click();
    await expect(page.getByTestId("upstream-health")).toHaveAttribute("data-state", "up", { timeout: 30_000 });
    await shot(page, info, "caddy-host-overview-dark");

    // Edit: draft → test → per-field and Caddy JSON diff.
    await openTab(page, "Edit");
    await expect(page).toHaveURL(/tab=edit/);
    await expect(page.getByTestId("what-changes")).toContainText("No changes yet");
    await page.locator("summary", { hasText: "Advanced" }).click();
    await page.locator("#upstream-timeout").fill("7200");
    await page.locator("#max-body").fill("64");
    await expect(page.getByTestId("draft-state")).toContainText("2 changes");
    await expect(page.getByTestId("field-diff")).toContainText("Upstream timeout, s");
    await expect(page.getByTestId("field-diff")).toContainText("7200");
    await page.getByTestId("test-panel-run").click();
    await expect(page.getByTestId("test-valid")).toContainText("valid", { timeout: 30_000 });
    await expect(page.getByTestId("test-verdict")).not.toHaveAttribute("data-state", "blocked");
    await expect(page.getByTestId("json-diff")).toContainText("read_timeout");
    await shot(page, info, "caddy-host-edit-tested-dark");

    // Apply → shared banner → Confirm.
    await waitForNoPendingChange(page);
    await page.getByTestId("apply-open").click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    await expect(dialog).toContainText("2 min");
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();
    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
    await expect(banner.getByTestId("change-countdown")).toBeVisible();
    await expect(page.getByTestId("host-pending")).toBeVisible();
    await shot(page, info, "caddy-host-apply-pending-dark");
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 30_000 });
    await expect(page.getByTestId("host-pending")).toHaveCount(0);

    // Save → reload: the values persisted.
    await page.reload();
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15_000 });
    await expect(page.getByRole("tab", { name: "Edit" })).toHaveAttribute("data-state", "active");
    await expect(page.locator("#upstream-timeout")).toHaveValue("7200");
    await expect(page.locator("#max-body")).toHaveValue("64");
    await openTab(page, "Overview");
    await expect(page.getByTestId("host-settings")).toContainText("7200 s (read/write)");
  });

  test("an unconfirmed edit rolls back automatically", async ({ page }) => {
    test.setTimeout(180_000);
    const domain = `hp-rollback-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "192.0.2.41", "8080");
    await page.evaluate((k) => localStorage.setItem(k, "8"), E2E_WINDOW_KEY);

    const banner = await applyPort(page, "9091");
    await expect(page.locator("#forward-port")).toHaveValue("9091");
    // No Confirm: the server restores the previous definition at the deadline.
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 60_000 });
    await expect(banner.getByTestId("change-status")).toContainText("rolled back automatically");
    await expect(page.locator("#forward-port")).toHaveValue("8080", { timeout: 15_000 });
    await page.reload();
    await expect(page.locator("#forward-port")).toHaveValue("8080", { timeout: 15_000 });
  });

  test("undo from History goes through the banner", async ({ page }, info) => {
    test.setTimeout(180_000);
    const domain = `hp-undo-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "192.0.2.42", "8080");
    const banner = await applyPort(page, "9090");
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 30_000 });

    await openTab(page, "History");
    const update = page.getByTestId("revision").filter({ hasText: "update" }).first();
    await expect(update).toBeVisible({ timeout: 15_000 });
    await update.locator("summary").click();
    await expect(update).toContainText("9090");
    await shot(page, info, "caddy-host-history-dark");

    await waitForNoPendingChange(page);
    await update.getByRole("button", { name: /Undo/ }).click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    await expect(dialog.getByTestId("change-fields")).toContainText("8080");
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 30_000 });

    const url = new URL(page.url());
    url.searchParams.set("tab", "edit");
    await page.goto(url.toString());
    await expect(page.locator("#forward-port")).toHaveValue("8080", { timeout: 15_000 });
  });

  test("access log tab and light theme", async ({ page }, info) => {
    test.setTimeout(90_000);
    const domain = `hp-light-${Date.now()}.example.com`;
    await createCaddyHost(page, domain, "127.0.0.1", "8080");
    await openTab(page, "Access log");
    await expect(page.getByTestId("logs-off")).toBeVisible({ timeout: 15_000 });

    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveClass(/\blight\b/);
    // The theme survives a reload (stored per browser).
    await page.reload();
    await expect(page.locator("html")).toHaveClass(/\blight\b/);
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15_000 });
    await openTab(page, "Overview");
    await expect(page.getByTestId("host-overview")).toBeVisible();
    // Light surfaces: the host title is dark text on a light card.
    const title = await page.getByTestId("host-title").evaluate((el) => getComputedStyle(el).color);
    expect(title).not.toBe("rgb(233, 240, 252)");
    await shot(page, info, "caddy-host-overview-light");

    await openTab(page, "Edit");
    await page.locator("#forward-port").fill("8081");
    await page.getByTestId("test-panel-run").click();
    await expect(page.getByTestId("test-valid")).toContainText("valid", { timeout: 30_000 });
    await shot(page, info, "caddy-host-edit-light");

    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).not.toHaveClass(/\blight\b/);
  });

  test("clone host goes through the change banner: roll back cancels, confirm persists", async ({ page }, info) => {
    test.setTimeout(180_000);
    const ts = Date.now();
    const sourceDomain = `hp-src-${ts}.example.com`;
    const cloneDomain = `hp-clone-${ts}.example.com`;
    await createCaddyHost(page, sourceDomain, SELF_HOST, SELF_PORT, async (p) => {
      await p.locator("summary", { hasText: "Advanced" }).click();
      await p.locator("#notes").fill("cloned note");
    });

    await page.getByRole("link", { name: "Clone" }).click();
    await expect(page).toHaveURL(/\/caddy\/host\/\?clone=/);
    await expect(page.getByTestId("host-title")).toHaveText("Clone host", { timeout: 15_000 });
    await expect(page.locator("#forward-host")).toHaveValue(SELF_HOST);
    await expect(page.locator("#forward-port")).toHaveValue(SELF_PORT);
    await page.locator("#domain").fill(cloneDomain);

    await waitForNoPendingChange(page);
    await page.getByTestId("create-host").click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    await expect(dialog).toContainText(cloneDomain);
    await expect(dialog).toContainText("2 min");
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
    await expect(banner.getByTestId("change-title")).toHaveText(`Add ${cloneDomain}`);
    await expect(banner.getByTestId("change-countdown")).toBeVisible();
    await expect(page.getByTestId("create-pending-hint")).toBeVisible();
    await expect(page.getByTestId("create-host")).toBeDisabled();
    await shot(page, info, "caddy-clone-pending");

    // Manual rollback removes the created host and preserves the form draft.
    await banner.getByRole("button", { name: "Roll back" }).click();
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 30_000 });
    await expect(banner.getByTestId("change-status")).toHaveText("rolled back manually");
    await expect(page.locator("#domain")).toHaveValue(cloneDomain);
    const hostsAfterRollback = await (await page.request.get("/api/v1/caddy/proxy-hosts")).json();
    expect(hostsAfterRollback.some((h: { domain: string }) => h.domain === cloneDomain)).toBe(false);
    await shot(page, info, "caddy-clone-rolled-back");

    // Re-apply and confirm: opens the new host page and persists across reload.
    await page.getByTestId("create-host").click();
    await expect(dialog).toBeVisible({ timeout: 30_000 });
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 30_000 });
    await banner.getByRole("button", { name: "Confirm" }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 30_000 });

    await expect(page).toHaveURL(/\/caddy\/host\/\?id=/, { timeout: 30_000 });
    await expect(page.getByTestId("host-title")).toHaveText(cloneDomain, { timeout: 15_000 });
    await page.reload();
    await expect(page.getByTestId("host-title")).toHaveText(cloneDomain, { timeout: 15_000 });
    await openTab(page, "Edit");
    await expect(page.locator("#forward-host")).toHaveValue(SELF_HOST);
    await expect(page.locator("#forward-port")).toHaveValue(SELF_PORT);
    await page.locator("summary", { hasText: "Advanced" }).click();
    await expect(page.locator("#notes")).toHaveValue("cloned note");
    await shot(page, info, "caddy-clone-confirmed");
  });
});
