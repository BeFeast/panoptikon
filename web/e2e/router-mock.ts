import { expect, type Page } from "@playwright/test";

/** Answer of `/status` when a router is set up and returns no values. */
export const EMPTY_ROUTER_STATUS = {
  configured: true, reachable: false, version: null, uptime: null, cpu_load: null, total_memory: null,
  free_memory: null, board_name: null, architecture: null, platform: null, hostname: null, domain: null,
  cpu_usage: null, memory_total: null, memory_used: null, cpu_cores: null, cpu_freq: null, mem_usage: null,
  mem_total: null, mem_type: null, temperature: null, wan_download: null, wan_upload: null,
  devices_online: null, devices_total: null,
};

/**
 * Open a router page with mocked answers. A path without an answer fails with
 * 503. Requests other than GET are refused and recorded in `writes`.
 */
export async function openRouter(page: Page, vendor: string, answers: Record<string, unknown>, hash = "") {
  const writes: string[] = [];
  const settings = await (await page.request.get("/api/v1/settings")).json();
  await page.route("**/api/v1/settings", (route) => route.fulfill({
    json: { ...settings, mikrotik_enabled: true, pfsense_enabled: true, xiaomi_mesh_enabled: true },
  }));
  await page.route(`**/api/v1/${vendor}/**`, (route) => {
    const path = new URL(route.request().url()).pathname.split(`/api/v1/${vendor}/`)[1];
    if (route.request().method() !== "GET") writes.push(path);
    else if (path in answers) return route.fulfill({ json: answers[path] });
    return route.fulfill({ status: 503, json: { code: "service_unavailable", message: "router not reachable" } });
  });
  await page.goto(`/router/${vendor}/${hash}`);
  const router = page.getByTestId("router-page");
  await expect(router).toBeVisible({ timeout: 15_000 });
  return { router, writes };
}
