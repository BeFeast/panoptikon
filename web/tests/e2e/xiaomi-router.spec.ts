import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { mockRouter, routerHeader } from "../../e2e/router-view-mock";
import type { Page } from "@playwright/test";

/** The full Xiaomi view: system, WAN, Wi-Fi bands and firmware (#489, #545, #548). */

const STATUS = {
  configured: true, reachable: true, cpu_cores: 4, cpu_freq: "880MHz", cpu_load: 0.12, mem_usage: 0.42,
  mem_total: "256MB", mem_type: "DDR3", temperature: 46, wan_download: "2048", wan_upload: "0",
  devices_online: 7, devices_total: 11, uptime: "93600",
};
const NO_VALUES = {
  ...Object.fromEntries(Object.keys(STATUS).map((key) => [key, null])), configured: true, reachable: true,
};
const band = (label: string, channel: string | null) => ({
  band: label, ssid: "TestNetwork", channel, bandwidth: "0", encryption: "mixed-psk", signal: null, status: "1", band_steering: "0",
});
const client = (n: number, label: string | null) => ({ mac: `02:00:00:00:00:0${n}`, ip: `192.0.2.1${n}`, name: `client-${n}`, signal: -50, band: label });

async function open(page: Page, data: Record<string, unknown>) {
  await mockRouter(page, "xiaomi", { status: STATUS, "wifi-devices": [], ...data });
  await page.goto("/router/xiaomi/?legacy=1");
  await expect(page.getByText("System Stats")).toBeVisible({ timeout: 20_000 });
}

/** The value below a caption. */
const value = (page: Page, caption: string) => page.getByText(caption, { exact: true }).locator("xpath=following-sibling::p");

test.describe("Xiaomi router", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("system, WAN and firmware", async ({ page }) => {
    await open(page, {
      status: STATUS,
      "wan-info": { ip: "203.0.113.42", gateway: "203.0.113.1", dns: "198.51.100.53, 198.51.100.54", wan_type: "dhcp", mask: "255.255.255.0", ipv6_status: "disabled" },
      firmware: {
        configured: true, reachable: true, router_name: "Test node", language: "en", rom_version: "1.0.67", hardware: "RB03",
        model: "xiaomi.router.rb03", country_code: "US", update_available: true, update_version: "1.0.70",
      },
    });
    await expect(page.getByText("CPU (4-core @ 880MHz)").locator("xpath=following-sibling::span")).toHaveText("12%");
    await expect(page.getByText("RAM (256MB DDR3)").locator("xpath=following-sibling::span")).toHaveText("42%");
    await expect(value(page, "Temperature")).toHaveText("46°C");
    await expect(value(page, "Uptime")).toHaveText("1d 2h 0m");
    await expect(value(page, "Devices Online")).toHaveText(/^7\s*\/ 11$/);
    await expect(routerHeader(page)).toContainText("7 devices online");
    await expect(value(page, "WAN IP")).toHaveText("203.0.113.42");
    await expect(value(page, "Gateway")).toHaveText("203.0.113.1");
    await expect(page.getByText("198.51.100.54", { exact: true })).toBeVisible();
    await expect(value(page, "Firmware Version")).toHaveText("1.0.67");
    await expect(value(page, "Update Available")).toHaveText("1.0.70");
  });

  test("a value the router did not report is not shown as zero", async ({ page }) => {
    await open(page, { status: NO_VALUES });
    await expect(page.getByText(/^CPU \(\?-core/).locator("xpath=following-sibling::span")).toHaveText("—");
    await expect(page.getByText(/^RAM \(\?/).locator("xpath=following-sibling::span")).toHaveText("—");
    await expect(value(page, "Temperature")).toHaveText("—");
    await expect(value(page, "Devices Online")).toHaveText(/^—\s*\/ —$/);
    await expect(page.getByText("0 B/s")).toHaveCount(0);
    await expect(routerHeader(page)).toContainText("number of devices not known");
  });

  test("the temperature tile has no degrees without a value", async ({ page }) => {
    await mockRouter(page, "xiaomi", { status: NO_VALUES, "wifi-devices": [] });
    await page.goto("/router/xiaomi/");
    const tile = page.getByText("Temperature", { exact: true }).first().locator("xpath=following-sibling::div");
    await expect(tile).toHaveText("—", { timeout: 20_000 });
    await page.screenshot({ path: "tests/screenshots/xiaomi-temperature-unknown.png" });
  });

  test("each band has one card, also when the router picks the channel", async ({ page }) => {
    await open(page, { "wifi-bands": [band("2.4GHz", "0"), band("5GHz", null), band("5GHz", "0")] });
    await expect(page.getByText(/^(2\.4|5|6) GHz$/)).toHaveText(["2.4 GHz", "5 GHz"]);
    await expect(value(page, "Channel")).toHaveText(["Auto", "Auto"]);
    // Nothing is known about the clients of a band.
    await expect(value(page, "Clients")).toHaveText(["—", "—"]);
  });

  test("clients are counted per band when the router reports the band", async ({ page }) => {
    await open(page, {
      "wifi-bands": [band("2.4GHz", "6"), band("5GHz", "36")],
      "wifi-devices": [client(1, "2.4G"), client(2, "5G"), client(3, "5G"), client(4, null)],
    });
    await expect(value(page, "Channel")).toHaveText(["6", "36"]);
    await expect(value(page, "Clients")).toHaveText(["1", "2"]);
  });

  test("clients without a band leave the counts unknown", async ({ page }) => {
    await open(page, { "wifi-bands": [band("2.4GHz", "6"), band("5GHz", "36")], "wifi-devices": [client(1, null), client(2, null)] });
    await expect(value(page, "Clients")).toHaveText(["—", "—"]);
  });
});
