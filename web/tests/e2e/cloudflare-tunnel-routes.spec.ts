import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * Route table of a configured tunnel. The E2E server has no tunnel, so the API
 * is mocked. What a save sends for the path is in
 * cloudflare-tunnel-path-normalization.spec.ts.
 */
const STATUS = {
  configured: true,
  connected: true,
  tunnel_id: "tunnel-1",
  tunnel_name: "e2e tunnel",
  created_at: "2026-05-22T00:00:00Z",
  connections: [],
};
const WEB = { hostname: "app.example.com", service: "http://192.0.2.10:8080", path: "/api" };
const SSH = { hostname: "ssh.example.com", service: "ssh://192.0.2.11:22", path: null };

type Change = { method: string; path: string; body: unknown };

async function openTunnel(page: Page, status: object = STATUS) {
  const changes: Change[] = [];
  let routes: { hostname: string }[] = [WEB, SSH];
  await loginViaApi(page);
  await page.route("**/api/v1/cloudflare-tunnel/status", (route) => route.fulfill({ json: status }));
  await page.route("**/api/v1/cloudflare-tunnel/routes", (route) => route.fulfill({ json: { routes } }));
  await page.route("**/api/v1/cloudflare-tunnel/routes/*", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const hostname = decodeURIComponent(path.split("/").pop() ?? "");
    const body = request.postDataJSON();
    changes.push({ method: request.method(), path, body });
    routes = request.method() === "DELETE"
      ? routes.filter((r) => r.hostname !== hostname)
      : routes.map((r) => (r.hostname === hostname ? { ...r, ...body } : r));
    await route.fulfill({ json: { success: true, message: "Tunnel updated" } });
  });
  await page.goto("/cloudflare-tunnel/");
  await expect(page.getByRole("heading", { name: "Cloudflare Tunnel", exact: true })).toBeVisible({ timeout: 15_000 });
  return changes;
}

const row = (page: Page, hostname: string) => page.getByRole("row").filter({ hasText: hostname });
// Icon buttons without a name: edit, then delete.
const editButton = (page: Page, hostname: string) => row(page, hostname).getByRole("button").first();
const deleteButton = (page: Page, hostname: string) => row(page, hostname).getByRole("button").last();

test.describe("Cloudflare Tunnel Routes", () => {
  test("only web services link to their host", async ({ page }) => {
    await openTunnel(page);
    const link = row(page, WEB.hostname).getByRole("link", { name: WEB.hostname });
    await expect(link).toHaveAttribute("href", `https://${WEB.hostname}`);
    await expect(link).toHaveAttribute("target", "_blank");
    await expect(link).toHaveAttribute("rel", "noopener noreferrer");

    await expect(row(page, SSH.hostname)).toContainText(SSH.service);
    await expect(row(page, SSH.hostname).getByRole("link")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/cloudflare-tunnel-hostname-links.png" });
  });

  test("the edit dialog shows the route; Cancel changes nothing", async ({ page }) => {
    const changes = await openTunnel(page);
    const dialog = page.getByRole("dialog", { name: "Edit Tunnel Route" });
    await editButton(page, WEB.hostname).click();
    await expect(dialog.getByLabel("Hostname")).toHaveValue(WEB.hostname);
    await expect(dialog.getByLabel("Backend Service")).toHaveValue(WEB.service);
    await expect(dialog.getByLabel("Path (optional)")).toHaveValue(WEB.path);
    await page.screenshot({ path: "tests/screenshots/cloudflare-tunnel-edit-dialog.png" });

    await dialog.getByLabel("Hostname").fill("changed.example.com");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(row(page, WEB.hostname)).toHaveCount(1);
    await expect(row(page, "changed.example.com")).toHaveCount(0);

    // Neither the cancelled edit nor the route reaches another dialog.
    await editButton(page, SSH.hostname).click();
    await expect(dialog.getByLabel("Hostname")).toHaveValue(SSH.hostname);
    await expect(dialog.getByLabel("Path (optional)")).toHaveValue("");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await page.getByRole("button", { name: "Add Route" }).click();
    const add = page.getByRole("dialog", { name: "Add Tunnel Route" });
    for (const field of ["Hostname", "Backend Service", "Path (optional)"]) {
      await expect(add.getByLabel(field)).toHaveValue("");
    }
    await expect(add.getByRole("button", { name: "Add Route" })).toBeDisabled();
    expect(changes).toEqual([]);
  });

  test("a renamed host is saved under its old name", async ({ page }) => {
    const changes = await openTunnel(page);
    await editButton(page, WEB.hostname).click();
    const dialog = page.getByRole("dialog", { name: "Edit Tunnel Route" });
    await dialog.getByLabel("Hostname").fill("new.example.com");
    await dialog.getByRole("button", { name: "Save Changes" }).click();
    await expect(dialog).toHaveCount(0, { timeout: 15_000 });
    await expect(row(page, "new.example.com")).toContainText(WEB.service);
    await expect(row(page, WEB.hostname)).toHaveCount(0);
    expect(changes).toEqual([{
      method: "PUT",
      path: `/api/v1/cloudflare-tunnel/routes/${WEB.hostname}`,
      body: { ...WEB, hostname: "new.example.com" },
    }]);
  });

  test("a route is removed only after confirmation", async ({ page }) => {
    const changes = await openTunnel(page);
    const confirm = page.getByRole("alertdialog", { name: "Remove Route" });
    await deleteButton(page, SSH.hostname).click();
    await expect(confirm).toContainText(SSH.hostname);
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(confirm).toHaveCount(0);
    expect(changes).toEqual([]);

    await deleteButton(page, SSH.hostname).click();
    await confirm.getByRole("button", { name: "Remove" }).click();
    await expect(row(page, SSH.hostname)).toHaveCount(0, { timeout: 15_000 });
    await expect(row(page, WEB.hostname)).toHaveCount(1);
    expect(changes).toMatchObject([{ method: "DELETE", path: `/api/v1/cloudflare-tunnel/routes/${SSH.hostname}` }]);
  });

  test("an unconfigured tunnel leads to its settings", async ({ page }) => {
    await openTunnel(page, { ...STATUS, configured: false, connected: false });
    await expect(page.getByRole("heading", { name: "Cloudflare Tunnel Not Configured" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Add Route" })).toHaveCount(0);
    await expect(page.getByText("Tunnel Routes", { exact: true })).toHaveCount(0);
    await page.getByRole("main").getByRole("link", { name: "Settings" }).click();
    await expect(page).toHaveURL(/\/settings\/cloudflare-tunnel\/?$/);
  });
});
