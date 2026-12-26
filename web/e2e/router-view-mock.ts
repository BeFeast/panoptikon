import { expect, type Locator, type Page } from "@playwright/test";

type Vendor = "mikrotik" | "pfsense" | "xiaomi";
type Json = Record<string, unknown>;
export interface RouterWrite {
  method: string;
  /** Path below `/api/v1/<vendor>/`. */
  path: string;
  body: Json | null;
}

const SETTINGS_KEY = { mikrotik: "mikrotik_enabled", pfsense: "pfsense_enabled", xiaomi: "xiaomi_mesh_enabled" };

/**
 * Answers every request to one router integration, so that no test can reach
 * a router. `data` holds the GET answers by path; a missing path is a 404.
 * `failing` names the paths that answer 502. Writes are recorded, and
 * `onWrite` can change `data`, so that the page shows the result when it
 * loads again.
 */
export async function mockRouter(
  page: Page,
  vendor: Vendor,
  data: Record<string, unknown>,
  onWrite?: (write: RouterWrite) => void,
) {
  const mock = { data, failing: new Set<string>(), writes: [] as RouterWrite[] };
  const prefix = `/api/v1/${vendor}/`;
  await page.route("**/api/v1/settings", (route) =>
    route.request().method() === "GET"
      ? route.fulfill({ json: { [SETTINGS_KEY[vendor]]: true } })
      : route.fulfill({ status: 405, json: { message: "settings are read-only in this test" } }),
  );
  await page.route((url) => url.pathname.startsWith(prefix), async (route) => {
    const request = route.request();
    const path = decodeURIComponent(new URL(request.url()).pathname.slice(prefix.length));
    if (mock.failing.has(path)) {
      return route.fulfill({ status: 502, json: { code: "bad_gateway", message: "router did not answer" } });
    }
    if (request.method() === "GET") {
      return path in data
        ? route.fulfill({ json: data[path] })
        : route.fulfill({ status: 404, json: { code: "not_found", message: `no mock for ${path}` } });
    }
    const write = { method: request.method(), path, body: request.postDataJSON() as Json | null };
    mock.writes.push(write);
    onWrite?.(write);
    return route.fulfill({ status: 204 });
  });
  return mock;
}

/** Opens a tab of the full router view, which is behind `?legacy=1`. */
export async function openRouterTab(page: Page, vendor: Vendor, tab: string) {
  await page.goto(`/router/${vendor}/?legacy=1`);
  const trigger = page.getByRole("tab", { name: tab, exact: true });
  await trigger.click({ timeout: 20_000 });
  await expect(trigger).toHaveAttribute("aria-selected", "true");
}

/** The header card of the full router view. The wrapper and the card share a test id. */
export function routerHeader(page: Page) {
  return page.getByTestId("router-header").first();
}

/** The input or select below a label. The labels of these dialogs are not linked to their fields. */
export function field(scope: Locator, label: string) {
  return scope
    .locator("div")
    .filter({ has: scope.page().getByText(label, { exact: true }) })
    .last()
    .locator("input, select");
}

/** The table row that holds `text`. */
export function rowWith(page: Page, text: string) {
  return page.getByRole("row").filter({ hasText: text });
}

export const MIKROTIK_STATUS = {
  configured: true, reachable: true, version: "7.14.3", uptime: "3d12h30m", cpu_load: "5",
  total_memory: "268435456", free_memory: "134217728", board_name: "hAP ac3", architecture: "arm", platform: "MikroTik",
};

export const PFSENSE_STATUS = {
  configured: true, reachable: true, hostname: "fw-test", domain: "example.com", version: "2.7.0", uptime: "1 day",
  cpu_usage: 5, memory_total: 8589934592, memory_used: 2147483648, platform: "amd64",
};
