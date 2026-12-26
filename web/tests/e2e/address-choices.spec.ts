import type { Page } from "@playwright/test";
import { test, expect } from "../../e2e/fixtures";
import { ingressHosts, mockGateway as mockCatalogGateway, randomDocMac } from "../../e2e/catalog-fixture";
import { GATEWAY_CAPABILITIES, mockGateway } from "../../e2e/gateway-mock";
import type { CaddyProxyHost } from "../../src/lib/types";

/**
 * Filters and tabs kept in the address (#1097). A choice is in the address at
 * once, so the next one, or a reload, does not lose it. Addresses are from the
 * documentation ranges and all hosts are mocked.
 */

const HOST: CaddyProxyHost = {
  ...ingressHosts({ mac: "", ip: "192.0.2.10" })[0],
  kind: "proxy",
  npm_id: null,
  needs_review: false,
  redirect_preserve_path: true,
  upstream_read_timeout_ms: null,
  upstream_write_timeout_ms: null,
  custom_routes: [],
  tags: [],
  notes: null,
  source: "manual",
  npm_kind: null,
  npm_advanced_config: null,
  review_reasons: [],
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
};

async function mockIngress(page: Page) {
  await page.route("**/api/v1/changes/pending", (r) => r.fulfill({ json: { change: null, server_time: new Date().toISOString() } }));
  await page.route(`**/api/v1/caddy/proxy-hosts/${HOST.id}`, (r) => r.fulfill({ json: HOST }));
  await page.route("**/api/v1/caddy/access-logs*", (r) => {
    const line = { ts: 1_790_000_000, host: HOST.domain, host_id: HOST.id, method: "GET", uri: "/", status: 502, duration_ms: 3, size: 10, remote_ip: "198.51.100.7" };
    return r.fulfill({
      json: {
        listening: true,
        target: "127.0.0.1:9",
        received_total: 1,
        lines: [line],
        counts: { all: 1, s2xx: 0, s3xx: 0, s4xx: 0, s5xx: 1 },
        hosts: [{ id: HOST.id, domain: HOST.domain }],
      },
    });
  });
}

/** Choose a tab and return the query of the address in the same task, before the page can render or navigate. */
function chooseTab(page: Page, name: string) {
  return page.getByRole("tab", { name }).evaluate((tab: HTMLElement) => {
    // Radix tabs react to mousedown, the plain ones to click.
    tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    tab.click();
    return Object.fromEntries(new URLSearchParams(window.location.search));
  });
}

test("Ingress access logs: two quick choices are both in the address; Back, Forward and reload keep them", async ({ authenticatedPage: page }) => {
  await mockIngress(page);
  await page.goto("/ingress/access-logs/");
  await expect(page.getByTestId("log-row")).toHaveCount(1, { timeout: 15_000 });
  const search = await page.evaluate(() => {
    document.querySelector<HTMLElement>('[data-testid="status-chip-5xx"]')!.click();
    const time = document.querySelector<HTMLSelectElement>("#log-window")!;
    time.value = "1h";
    time.dispatchEvent(new Event("change", { bubbles: true }));
    return window.location.search;
  });
  const chosen = { status: "5xx", window: "1h" };
  expect(Object.fromEntries(new URLSearchParams(search))).toEqual(chosen);

  const expectChosen = async () => {
    await expect(page.getByTestId("status-chip-5xx")).toHaveAttribute("aria-pressed", "true", { timeout: 15_000 });
    await expect(page.locator("#log-window")).toHaveValue("1h");
    expect(Object.fromEntries(new URL(page.url()).searchParams)).toEqual(chosen);
  };
  await expectChosen();
  await page.screenshot({ path: "tests/screenshots/address-choices-ingress.png" });
  await page.reload();
  await expectChosen();

  // A link adds a history entry, a tab on the next page replaces it.
  await page.getByTestId("log-host-link").click();
  await expect(page.getByRole("tab", { name: "Access log" })).toHaveAttribute("data-state", "active", { timeout: 15_000 });
  await page.getByRole("tab", { name: "History" }).click();
  await expect(page).toHaveURL(/tab=history/);
  await page.goBack();
  await expectChosen();
  await page.goForward();
  await expect(page.getByRole("tab", { name: "History" })).toHaveAttribute("data-state", "active", { timeout: 15_000 });

  // Back to the default value removes the parameter.
  await page.goBack();
  await expectChosen();
  await page.getByTestId("status-chip-all").click();
  await expect(page).toHaveURL(/access-logs\/\?window=1h$/);
});

test("Caddy host: a chosen tab is in the address at once", async ({ authenticatedPage: page }) => {
  await mockIngress(page);
  await page.goto(`/caddy/host/?id=${HOST.id}`);
  await expect(page.getByTestId("host-title")).toHaveText(HOST.domain, { timeout: 15_000 });
  expect(await chooseTab(page, "History")).toEqual({ id: HOST.id, tab: "history" });
  await page.reload();
  await expect(page.getByRole("tab", { name: "History" })).toHaveAttribute("data-state", "active", { timeout: 15_000 });
  await page.screenshot({ path: "tests/screenshots/address-choices-host.png" });
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(page).toHaveURL(new RegExp(`/caddy/host/\\?id=${HOST.id}$`));
});

test("Gateway tabs: a chosen tab is in the address at once", async ({ authenticatedPage: page }) => {
  await mockGateway(page);
  await page.route("**/api/v1/modules", (r) => r.fulfill({ json: { ui_lab_enabled: false, capabilities: [...GATEWAY_CAPABILITIES, "gateway:port-forwards"] } }));
  await page.goto("/gateway/port-forwards/");
  const outbound = page.getByRole("tab", { name: "Outbound NAT" });
  await expect(outbound).toBeVisible({ timeout: 15_000 });
  expect(await chooseTab(page, "Outbound NAT")).toEqual({ tab: "outbound" });
  await page.reload();
  await expect(outbound).toHaveAttribute("aria-selected", "true", { timeout: 15_000 });
  await page.screenshot({ path: "tests/screenshots/address-choices-gateway.png" });
  await page.getByRole("tab", { name: "Port forwards" }).click();
  await expect(page).toHaveURL(/\/gateway\/port-forwards\/$/);
});

test("Device page: a tab chosen during a save stays when the save gives the device a new id", async ({ authenticatedPage: page }) => {
  // Only the Gateway knows this device; the first save creates its record.
  const mac = randomDocMac();
  await mockCatalogGateway(page, { mac, ip: `203.0.113.${1 + Math.floor(Math.random() * 254)}` });
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  let saving = false;
  await page.route("**/api/v1/devices/*", async (r) => {
    if (r.request().method() !== "PATCH") return r.fallback();
    saving = true;
    await held;
    await r.fallback();
  });

  await page.goto(`/network/devices/detail/?id=${encodeURIComponent(`mac:${mac}`)}`);
  await expect(page.getByTestId("device-page")).toBeVisible({ timeout: 15_000 });
  await page.locator("#dev-owner").fill("Address test");
  await page.getByTestId("save-owner-tags").click();
  await expect.poll(() => saving).toBe(true);
  await page.getByRole("tab", { name: "Network" }).click();
  await expect(page).toHaveURL(/id=mac.*&tab=network$/);

  release();
  await expect(page).not.toHaveURL(/id=mac/, { timeout: 15_000 });
  await expect(page).toHaveURL(/\/network\/devices\/detail\/\?id=[^&]+&tab=network$/);
  const network = page.getByRole("tab", { name: "Network" });
  await expect(network).toHaveAttribute("data-state", "active");
  await page.reload();
  await expect(network).toHaveAttribute("data-state", "active", { timeout: 15_000 });
  await page.screenshot({ path: "tests/screenshots/address-choices-device.png" });
});
