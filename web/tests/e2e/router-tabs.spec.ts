import type { Locator, Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { EMPTY_ROUTER_STATUS, openRouter } from "../../e2e/router-mock";

/** Every tab of the router pages shows its own content, also after a reload (#1083). */

const MIKROTIK = {
  status: { ...EMPTY_ROUTER_STATUS, reachable: true, version: "7.99-e2e" },
  interfaces: [{
    name: "ether-e2e", iface_type: "ether", mac: "02:00:00:00:05:01", ip_address: "192.0.2.1/24", mtu: "1500",
    disabled: false, running: true, comment: null, tx_bytes: null, rx_bytes: null,
  }],
  vlans: [{ id: "*1", vlan_id: "30", name: "cameras-e2e", interface: "bridge1", mtu: "1500" }],
  routes: [{
    dst_address: "198.51.100.0/24", gateway: "192.0.2.254", distance: "1", routing_table: "main",
    active: true, dynamic: false, disabled: false, comment: null,
  }],
  "dhcp-leases": [{
    address: "192.0.2.77", mac_address: "02:00:00:00:05:02", host_name: "lease-e2e", status: "bound",
    expires_after: "9m", server: "dhcp1", dynamic: true, disabled: false, comment: null,
  }],
  firewall: {
    filter_rules: [{
      id: "*1", chain: "input", action: "drop", protocol: null, src_address: null, dst_address: null, src_port: null,
      dst_port: null, in_interface: null, out_interface: null, comment: "filter-e2e", disabled: false, bytes: null,
      packets: "12", time: null,
    }],
    nat_rules: [{
      id: "*2", chain: "dstnat", action: "dst-nat", protocol: "tcp", src_address: null, dst_address: null,
      dst_port: "8443", to_addresses: "192.0.2.80", to_ports: "443", in_interface: null, out_interface: null,
      comment: "nat-e2e", disabled: false,
    }],
    address_lists: [],
  },
  dns: { servers: ["192.0.2.53"], allow_remote_requests: true, cache_size: "2048", cache_used: "10" },
  wireguard: { interfaces: [{ name: "wg-e2e", listen_port: "51820", public_key: null, running: true, disabled: false, peers: [] }] },
};

const XIAOMI = {
  status: { ...EMPTY_ROUTER_STATUS, reachable: true, cpu_load: 0.25 },
  topology: { nodes: [{ mac: "02:00:00:00:06:01", name: "node-e2e", locale: null, ip: "192.0.2.2", online: 3, hardware: null, model: null }], leafs: [] },
  "wifi-bands": [{ band: "5GHz", ssid: "ssid-e2e", channel: "40", bandwidth: "160", encryption: null, signal: null, status: "1", band_steering: "0" }],
  "wifi-devices": [],
  "wan-info": { ip: "198.51.100.7", gateway: "198.51.100.1", dns: null, wan_type: "dhcp", mask: null, ipv6_status: null },
  "lan-info": { ip: "192.0.2.1", mask: "255.255.255.0", ports: [{ port: 4, link_status: "up", speed: "2500" }] },
};

const vendors: { vendor: string; answers: Record<string, unknown>; tabs: Record<string, string> }[] = [
  {
    vendor: "mikrotik",
    answers: MIKROTIK,
    tabs: {
      system: "7.99-e2e", interfaces: "ether-e2e", vlans: "cameras-e2e", routes: "198.51.100.0/24", dhcp: "lease-e2e",
      firewall: "filter-e2e", nat: "192.0.2.80:443", dns: "192.0.2.53", wireguard: "wg-e2e",
    },
  },
  {
    vendor: "xiaomi",
    answers: XIAOMI,
    tabs: { system: "System Stats", mesh: "node-e2e", wifi: "ssid-e2e", wan: "198.51.100.1", lan: "lan4" },
  },
];

const panel = (router: Locator) => router.getByRole("tabpanel");

async function expectOnly(page: Page, router: Locator, tabs: Record<string, string>, tab: string) {
  await expect(router.getByTestId(`router-tab-${tab}`)).toHaveAttribute("aria-selected", "true", { timeout: 15_000 });
  await expect(panel(router)).toContainText(tabs[tab], { timeout: 15_000 });
  for (const [other, text] of Object.entries(tabs)) {
    if (other !== tab) await expect(panel(router).getByText(text, { exact: true }), `${other} in ${tab}`).toHaveCount(0);
  }
  await expect.poll(() => new URL(page.url()).hash).toBe(`#${tab}`);
}

for (const { vendor, answers, tabs } of vendors) {
  test(`each ${vendor} tab shows its own content, also after a reload`, async ({ page }) => {
    test.setTimeout(90_000);
    await loginViaApi(page);
    const { router, writes } = await openRouter(page, vendor, answers);
    await expect(router.getByRole("tab")).toHaveCount(Object.keys(tabs).length);
    for (const tab of Object.keys(tabs)) {
      await router.getByTestId(`router-tab-${tab}`).click();
      await expectOnly(page, router, tabs, tab);
      // Nothing to press but the tabs; the mesh map can be loaded again.
      await expect(router.getByRole("button")).toHaveText(tab === "mesh" ? ["Refresh"] : []);
      await page.screenshot({ path: `tests/screenshots/router-tab-${vendor}-${tab}.png`, fullPage: true });
      await page.reload();
      await expectOnly(page, router, tabs, tab);
    }
    expect(writes).toEqual([]);
  });
}

test("an old link to the removed Xiaomi tab opens the first one", async ({ page }) => {
  await loginViaApi(page);
  const { router } = await openRouter(page, "xiaomi", XIAOMI, "#devices");
  await expect(router.getByTestId("router-tab-system")).toHaveAttribute("aria-selected", "true");
  await expect(panel(router)).toContainText("System Stats");
});

test("the pfSense page has no buttons outside its tabs", async ({ page }) => {
  await loginViaApi(page);
  const { router } = await openRouter(page, "pfsense", { status: { ...EMPTY_ROUTER_STATUS, reachable: true } }, "#system");
  await expect(router.getByText("CONNECTED", { exact: true })).toBeVisible();
  await expect(router.getByRole("button")).toHaveCount(0);
});
