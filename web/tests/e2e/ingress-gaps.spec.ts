import dgram from "node:dgram";
import type { Page } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";
import { changeBanner, waitForNoPendingChange } from "../../e2e/changes";

/**
 * Ingress gaps (mockups 09 / 10 / 11 / 18): registry breadcrumbs, the
 * global access log, the read-only cutover plan with its dry-run
 * simulation, and the access-list IP check. Dark and light theme each.
 */

async function createHost(page: Page, host: Record<string, unknown>): Promise<string> {
  const r = await page.request.post("/api/v1/caddy/proxy-hosts", {
    data: { forward_scheme: "http", tls_enabled: false, ...host },
  });
  expect(r.ok(), await r.text()).toBeTruthy();
  return (await r.json()).id;
}

async function toLight(page: Page) {
  await page.getByTestId("theme-toggle").click();
  await expect(page.locator("html")).toHaveClass(/light/);
}

async function toDark(page: Page) {
  await page.getByTestId("theme-toggle").click();
  await expect(page.locator("html")).toHaveClass(/dark/);
}

function sendUdp(port: number, lines: string[]): Promise<void> {
  return new Promise((resolve, reject) => {
    const sock = dgram.createSocket("udp4");
    sock.send(Buffer.from(lines.join("\n")), port, "127.0.0.1", (err) => {
      sock.close();
      if (err) reject(err);
      else resolve();
    });
  });
}

function caddyLine(host: string, status: number, ip: string, uri: string, ts: number): string {
  return JSON.stringify({
    level: "info",
    ts,
    logger: "http.log.access.panoptikon",
    msg: "handled request",
    request: { remote_ip: ip, proto: "HTTP/2.0", method: "GET", host, uri, headers: {} },
    duration: 0.012,
    size: 512,
    status,
  });
}

test.describe("Ingress gaps", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test("breadcrumbs show section › page from the registry", async ({ page }) => {
    const crumbs = page.getByTestId("breadcrumb");
    const cases: [string, string[]][] = [
      ["/caddy/", ["Ingress", "Hosts"]],
      ["/caddy/new/", ["Ingress", "Add host"]],
      ["/certificates/", ["Ingress", "Certificates"]],
      ["/caddy/access-lists/", ["Ingress", "Access lists"]],
      ["/ingress/access-logs/", ["Ingress", "Access logs"]],
      ["/ingress/cutover/", ["Ingress", "Cutover"]],
      ["/settings/email/", ["Settings", "Email"]],
    ];
    for (const [path, trail] of cases) {
      await page.goto(path);
      await expect(crumbs).toHaveText(trail, { timeout: 15_000 });
    }
    await page.goto("/caddy/new/");
    await expect(crumbs).toHaveText(["Ingress", "Add host"], { timeout: 15_000 });
    await expect(page.getByTestId("breadcrumbs")).not.toContainText("core.lan");
    // One trail only: the top bar (no second, path-derived trail under it).
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toHaveCount(1);
    await page.goto("/caddy/access-lists/");
    await expect(crumbs).toHaveText(["Ingress", "Access lists"], { timeout: 15_000 });
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toHaveCount(1);
    await page.goto("/caddy/new/");
    await expect(crumbs).toHaveText(["Ingress", "Add host"], { timeout: 15_000 });
    await page.getByTestId("breadcrumbs").screenshot({ path: "tests/screenshots/ingress-breadcrumbs-dark.png" });
    await page.screenshot({ path: "tests/screenshots/ingress-breadcrumbs-page-dark.png" });
    await toLight(page);
    await expect(crumbs).toHaveText(["Ingress", "Add host"]);
    await page.getByTestId("breadcrumbs").screenshot({ path: "tests/screenshots/ingress-breadcrumbs-light.png" });
    await page.screenshot({ path: "tests/screenshots/ingress-breadcrumbs-page-light.png" });
    await toDark(page);
  });

  test("access logs: one stream across hosts with filters and host links", async ({ page }) => {
    test.setTimeout(120_000);
    const tag = `logs${Date.now()}`;
    const a = `app-${tag}.example.com`;
    const b = `api-${tag}.example.com`;
    const aId = await createHost(page, { domain: a, forward_host: "127.0.0.1", forward_port: 9 });
    await createHost(page, { domain: b, forward_host: "127.0.0.1", forward_port: 9 });

    // Listen only (no target): the host-page "logs off" state of other specs is unchanged.
    const port = 20_000 + Math.floor(Math.random() * 20_000);
    const set = await page.request.put("/api/v1/caddy/settings", {
      data: { caddy_access_log_listen: `127.0.0.1:${port}` },
    });
    expect(set.ok(), await set.text()).toBeTruthy();
    const now = Date.now() / 1000;
    await sendUdp(port, [
      caddyLine(a, 200, "198.51.100.7", "/", now - 30),
      caddyLine(a, 502, "198.51.100.8", "/broken", now - 20),
      caddyLine(b, 404, "198.51.100.7", "/missing", now - 10),
      caddyLine(b, 301, "198.51.100.9", "/old", now - 5),
    ]);
    await expect
      .poll(async () => (await (await page.request.get(`/api/v1/caddy/access-logs?client=198.51.100.`)).json()).lines.length, {
        timeout: 10_000,
      })
      .toBeGreaterThanOrEqual(4);

    await page.goto("/ingress/access-logs/");
    await expect(page.getByRole("heading", { name: "Access logs", level: 1 })).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("log-name-filter").fill(tag);
    const rows = page.getByTestId("log-row");
    await expect(rows).toHaveCount(4, { timeout: 15_000 });
    // Newest first across hosts.
    await expect(rows.first()).toContainText(b);
    await expect(rows.first()).toContainText("301");
    await expect(page.getByTestId("logs-off")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/ingress-access-logs-dark.png" });

    // Status class (server-side), chip counts stay.
    await page.getByTestId("status-chip-5xx").click();
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toHaveAttribute("data-status", "502");
    await expect(page).toHaveURL(/status=5xx/);
    await page.getByTestId("status-chip-all").click();
    await expect(rows).toHaveCount(4);

    // Host filter.
    await page.locator("#log-host").selectOption({ label: b });
    await expect(rows).toHaveCount(2);
    await page.locator("#log-host").selectOption("");
    await expect(rows).toHaveCount(4);

    // Client filter.
    await page.getByTestId("log-client-filter").fill("198.51.100.7");
    await expect(rows).toHaveCount(2);
    await expect(page).toHaveURL(/client=198\.51\.100\.7/);
    await page.getByTestId("log-client-filter").fill("");
    await expect(rows).toHaveCount(4);

    // Time filter keeps recent lines.
    await page.locator("#log-window").selectOption("5m");
    await expect(rows).toHaveCount(4);

    // Light theme.
    await toLight(page);
    await expect(rows).toHaveCount(4);
    await page.screenshot({ path: "tests/screenshots/ingress-access-logs-light.png" });
    await toDark(page);

    // Row → host card (Access log tab).
    await rows.filter({ hasText: "/broken" }).getByTestId("log-host-link").click();
    await expect(page).toHaveURL(new RegExp(`/caddy/host/\\?id=${aId}&tab=logs`));
    await expect(page.getByTestId("host-title")).toHaveText(a, { timeout: 15_000 });
    await expect(page.getByRole("tab", { name: "Access log" })).toHaveAttribute("data-state", "active");

    await page.request.put("/api/v1/caddy/settings", { data: { caddy_access_log_listen: "" } });
  });

  test("cutover: read-only plan and a dry-run simulation through the banner", async ({ page }) => {
    test.setTimeout(240_000);
    const tag = `cut${Date.now()}`;
    await page.goto("/caddy/");
    const selfPort = Number(new URL(page.url()).port || 80);
    const failId = await createHost(page, { domain: `fail-${tag}.example.com`, forward_host: "127.0.0.1", forward_port: selfPort });
    const deadId = await createHost(page, { domain: `dead-${tag}.example.com`, forward_host: "127.0.0.1", forward_port: 9 });
    const newId = await createHost(page, { domain: `new-${tag}.example.com`, forward_host: "127.0.0.1", forward_port: selfPort });
    const offId = await createHost(page, { domain: `off-${tag}.example.com`, forward_host: "127.0.0.1", forward_port: 9 });
    await page.request.post(`/api/v1/caddy/proxy-hosts/${offId}/toggle`, { data: { enabled: false } });
    await page.request.post(`/api/v1/caddy/proxy-hosts/${failId}/check`);
    await page.request.post(`/api/v1/caddy/proxy-hosts/${deadId}/check`);

    await page.goto("/ingress/cutover/");
    await expect(page.getByRole("heading", { name: "LAN cutover: NPM → Caddy", level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("cutover-manual-note")).toContainText("does not change DNS");
    await expect(page.getByTestId("run-cutover")).toBeDisabled();

    const hostRow = (id: string) => page.getByTestId("cutover-host").filter({ has: page.locator(`a[href*="${id}"]`) });
    await expect(hostRow(failId)).toHaveAttribute("data-verdict", "fail", { timeout: 20_000 });
    await expect(hostRow(deadId)).toHaveAttribute("data-verdict", "broken");
    await expect(hostRow(newId)).toHaveAttribute("data-verdict", "unchecked");
    await expect(hostRow(offId)).toHaveAttribute("data-verdict", "disabled");
    await expect(hostRow(failId)).toContainText("stays on NPM");
    await expect(hostRow(deadId)).toContainText("owner decision");

    await expect(page.getByTestId("stay-group-lane_fail")).toContainText(`fail-${tag}.example.com`);
    await expect(page.getByTestId("stay-group-unchecked")).toContainText(`new-${tag}.example.com`);
    await expect(page.getByTestId("cutover-stays")).not.toContainText(`dead-${tag}.example.com`);
    await expect(page.getByTestId("cutover-diff")).toContainText(`fail-${tag}.example.com`);
    await expect(page.getByTestId("cutover-steps").locator("li")).toHaveCount(7);
    await expect(page.getByTestId("readiness-item").filter({ hasText: "Owner approval" })).toHaveAttribute("data-state", "manual");
    await expect(page.getByTestId("readiness-item").filter({ hasText: "FAIL stay on NPM" })).toBeVisible();
    await expect(page.getByTestId("cutover-rollback")).toContainText("Restore the records");
    await expect(page.getByTestId("ttl-note")).toContainText("TTL");
    await page.screenshot({ path: "tests/screenshots/ingress-cutover-dark.png", fullPage: true });

    // Simulate: a dry-run change in the shared banner.
    const banner = changeBanner(page);
    await expect(async () => {
      await waitForNoPendingChange(page);
      await page.reload();
      await page.getByTestId("simulate-cutover").click();
      await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 10_000 });
      await expect(banner.getByTestId("change-title")).toHaveText("LAN cutover to Caddy (simulation)");
    }).toPass({ timeout: 180_000 });
    await expect(banner.getByTestId("change-note")).toContainText("DNS is not touched");
    await expect(banner.locator('[data-step="apply"]')).toHaveAttribute("data-state", "skipped");
    await expect(banner.locator('[data-step="confirm"]')).toHaveAttribute("data-state", "active");
    await expect(banner.getByTestId("change-countdown")).toHaveText(/^[45]:\d\d$/);
    await expect(page.getByTestId("simulate-cutover")).toBeDisabled();
    await page.screenshot({ path: "tests/screenshots/ingress-cutover-sim-dark.png" });

    await banner.getByRole("button", { name: "Diff", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByRole("heading", { name: "DNS records" })).toBeVisible();
    await expect(dialog).toContainText("Simulation only");
    await page.keyboard.press("Escape");

    await toLight(page);
    await page.screenshot({ path: "tests/screenshots/ingress-cutover-sim-light.png" });

    const changeId = await banner.getAttribute("data-change-id");
    await banner.getByRole("button", { name: "Roll back", exact: true }).click();
    await expect(banner).toHaveAttribute("data-state", "rolled_back", { timeout: 15_000 });
    const c = await (await page.request.get(`/api/v1/changes/${changeId}`)).json();
    expect(c.module).toBe("cutover");
    expect(c.steps.find((s: { key: string }) => s.key === "rollback").detail).toContain("nothing to restore");
    await banner.getByRole("button", { name: "Dismiss" }).click();
    await page.screenshot({ path: "tests/screenshots/ingress-cutover-light.png", fullPage: true });
    await toDark(page);
  });

  test("access lists: IP check names the lists and the hosts behind them", async ({ page }) => {
    const tag = `acl${Date.now()}`;
    const name = `lan-${tag}`;
    const created = await page.request.post("/api/v1/caddy/access-lists", {
      data: { name, allow_cidrs: ["192.0.2.0/24"], deny_cidrs: ["192.0.2.20"], users: [], satisfy_any: false },
    });
    expect(created.ok(), await created.text()).toBeTruthy();
    const aclId = ((await created.json()) as { id: string; name: string }[]).find((l) => l.name === name)!.id;
    const domain = `lan-${tag}.example.com`;
    await createHost(page, { domain, forward_host: "127.0.0.1", forward_port: 9, access_list_id: aclId });

    await page.goto("/caddy/access-lists/");
    await expect(page.getByRole("heading", { name: "Access lists", level: 1 })).toBeVisible({ timeout: 15_000 });
    const check = page.getByTestId("acl-ip-check");
    const verdict = check.locator(`[data-testid="acl-ip-verdict"][data-list="${name}"]`);

    await check.getByTestId("acl-ip-input").fill("192.0.2.20");
    await check.getByTestId("acl-ip-submit").click();
    await expect(verdict).toHaveAttribute("data-verdict", "deny", { timeout: 15_000 });
    await expect(verdict).toContainText("gets 403");
    await expect(verdict).toContainText("192.0.2.20/32");
    await expect(verdict.getByTestId("acl-ip-host")).toHaveText(domain);
    await expect(check.getByTestId("acl-open-hosts")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/ingress-acl-check-dark.png" });

    await check.getByTestId("acl-ip-input").fill("192.0.2.21");
    await check.getByTestId("acl-ip-submit").click();
    await expect(verdict).toHaveAttribute("data-verdict", "allow");
    await expect(verdict).toContainText("192.0.2.0/24");

    await check.getByTestId("acl-ip-input").fill("198.51.100.1");
    await check.getByTestId("acl-ip-submit").click();
    await expect(verdict).toHaveAttribute("data-verdict", "deny");
    await expect(verdict).toContainText("no allowed range matches");

    await toLight(page);
    await expect(verdict).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/ingress-acl-check-light.png" });
    await toDark(page);

    await check.getByTestId("acl-ip-input").fill("not-an-ip");
    await check.getByTestId("acl-ip-submit").click();
    await expect(check.getByTestId("acl-ip-error")).toContainText("not an IP address");

    // Host chip → host card.
    await check.getByTestId("acl-ip-input").fill("192.0.2.20");
    await check.getByTestId("acl-ip-submit").click();
    await verdict.getByTestId("acl-ip-host").click();
    await expect(page).toHaveURL(/\/caddy\/host\/\?id=/);
    await expect(page.getByTestId("host-title")).toHaveText(domain, { timeout: 15_000 });
  });
});
