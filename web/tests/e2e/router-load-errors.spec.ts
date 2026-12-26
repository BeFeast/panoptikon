import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { PFSENSE_STATUS, mockRouter, openRouterTab } from "../../e2e/router-view-mock";

/**
 * A failed load is an error with a retry, never an empty list (#1086). The
 * tabs "Services" and "DHCP" have this test in their own specs.
 */
const PFSENSE = [
  { tab: "Interfaces", path: "interfaces", empty: "No interfaces found" },
  { tab: "Firewall", path: "firewall/rules", empty: "No filter rules" },
  { tab: "Firewall", subTab: "NAT", path: "nat/rules", empty: "No NAT rules" },
  { tab: "Firewall", subTab: "Aliases", path: "aliases", empty: "No aliases" },
  { tab: "DNS", path: "dns/config", empty: "Disabled", loaded: { resolver_enabled: false, servers: [] } },
  { tab: "DNS", path: "dns/overrides", empty: "No host overrides" },
  { tab: "Routing", path: "gateways", empty: "No gateways" },
  { tab: "Routing", path: "routes", empty: "No static routes" },
  { tab: "Config & Audit", path: "config-backups", empty: "No config backups" },
  { tab: "Config & Audit", path: "audit", empty: "No audit entries" },
];
const PFSENSE_DATA = Object.fromEntries(PFSENSE.map(({ path, loaded }) => [path, loaded ?? []]));

test.describe("Failed loads of the full router views", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  for (const tab of [...new Set(PFSENSE.map((entry) => entry.tab))]) {
    test(`pfSense: ${tab}`, async ({ page }) => {
      const router = await mockRouter(page, "pfsense", { status: PFSENSE_STATUS, ...PFSENSE_DATA });
      const parts = PFSENSE.filter((entry) => entry.tab === tab);
      for (const { path, subTab, empty } of parts) {
        router.failing.add(path);
        await openRouterTab(page, "pfsense", tab);
        if (subTab) await page.getByRole("tab", { name: subTab, exact: true }).click();
        // Only the failed part shows an error.
        await expect(page.getByText(/router did not answer/)).toHaveCount(1);
        await expect(page.getByText(empty, { exact: true })).toHaveCount(0);
        router.failing.delete(path);
        await page.getByRole("button", { name: "Try again" }).click();
        await expect(page.getByText(empty, { exact: true })).toBeVisible();
        await expect(page.getByText(/router did not answer/)).toHaveCount(0);
      }
    });
  }

  test("Xiaomi: WAN, Wi-Fi and firmware", async ({ page }) => {
    const firmware = { configured: true, reachable: false, rom_version: "1.0.67", hardware: "RB03", update_available: false };
    const router = await mockRouter(page, "xiaomi", {
      status: { configured: true, reachable: true },
      "wan-info": { ip: "203.0.113.42" }, "wifi-bands": [], "wifi-devices": [], firmware,
    });
    router.failing.add("wan-info").add("wifi-bands");
    await page.goto("/router/xiaomi/?legacy=1");
    const parts = [
      { error: /WAN info: .*router did not answer/, card: "203.0.113.42", repair: () => router.failing.delete("wan-info") },
      { error: /WiFi bands: .*router did not answer/, card: "No WiFi bands detected.", repair: () => router.failing.delete("wifi-bands") },
      // The server answers here even when the router does not.
      { error: "Firmware: the router did not answer", card: "1.0.67", repair: () => (firmware.reachable = true) },
    ];
    const retries = page.getByRole("button", { name: "Try again" });
    await expect(retries).toHaveCount(3, { timeout: 20_000 });
    for (const [i, { error, card, repair }] of parts.entries()) {
      await expect(page.getByText(error)).toBeVisible();
      repair();
      await retries.first().click();
      await expect(page.getByText(card, { exact: true })).toBeVisible();
      await expect(page.getByText(error)).toHaveCount(0);
      await expect(retries).toHaveCount(parts.length - 1 - i);
    }
  });
});
