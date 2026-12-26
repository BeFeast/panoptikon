import type { Locator, Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * Emptying a field of a MikroTik entry has to remove the value (#1085).
 * Every router request is mocked, so no router is contacted.
 */

type Json = Record<string, unknown>;

const STATUS = {
  configured: true, reachable: true, version: "7.20", uptime: "1d", cpu_load: "5", total_memory: "268435456",
  free_memory: "134217728", board_name: "test", architecture: "arm64", platform: "MikroTik",
};

const entries = () => ({
  filter: {
    id: "*1", chain: "forward", action: "accept", protocol: "tcp", src_address: "192.0.2.0/24", dst_address: null,
    src_port: null, dst_port: "443", in_interface: null, out_interface: null, comment: "office hours",
    disabled: false, bytes: "0", packets: "0", time: "8h-17h,mon,tue",
  } as Json,
  nat: {
    id: "*2", chain: "dstnat", action: "dst-nat", protocol: "tcp", src_address: null, dst_address: "203.0.113.1",
    dst_port: "8443", to_addresses: "192.0.2.10", to_ports: "443", in_interface: null, out_interface: null,
    comment: "web server", disabled: false,
  } as Json,
  address: { id: "*3", list: "blocked", address: "198.51.100.7", comment: "scanner", disabled: false, dynamic: false } as Json,
  network: {
    id: "*4", address: "192.0.2.0/24", gateway: "192.0.2.1", dns_server: "192.0.2.53", domain: "example.com",
    ntp_server: null, comment: null, dynamic: false,
  } as Json,
  pool: { id: "*5", name: "lan-pool", ranges: "192.0.2.100-192.0.2.200", comment: "clients", dynamic: false } as Json,
  server: {
    id: "*6", name: "lan", interface: "bridge", address_pool: "lan-pool", lease_time: "1d", disabled: false,
    authoritative: "yes", dynamic: false, invalid: false,
  } as Json,
  vlan: { id: "*7", vlan_id: "20", name: "guest", interface: "bridge", mtu: "1400" } as Json,
});

/** `failure` is the message of a 502 answer to every write. */
async function mockRouter(page: Page, failure?: string) {
  const data = entries();
  const writes: { method: string; path: string; body: Json }[] = [];
  await page.route("**/api/v1/settings", (route) => route.fulfill({ json: { mikrotik_enabled: true } }));
  await page.route((url) => url.pathname.startsWith("/api/v1/mikrotik/"), async (route) => {
    const request = route.request();
    const path = decodeURIComponent(new URL(request.url()).pathname.slice("/api/v1/mikrotik/".length));
    if (request.method() !== "GET") {
      const body = request.postDataJSON() as Json;
      writes.push({ method: request.method(), path, body });
      if (failure) return route.fulfill({ status: 502, json: { code: "bad_gateway", message: failure } });
      const entry = Object.values(data).find((item) => path.endsWith(`/${item.id}`))!;
      for (const [key, value] of Object.entries(body)) entry[key] = value === "" ? null : value;
      return route.fulfill({ status: 204 });
    }
    const answers: Record<string, unknown> = {
      status: STATUS,
      firewall: { filter_rules: [data.filter], nat_rules: [data.nat], address_lists: [data.address] },
      vlans: [data.vlan],
      "dhcp-leases": [],
      "dhcp/networks": [data.network],
      "dhcp/pools": [data.pool],
      "dhcp/servers": [data.server],
    };
    return path in answers
      ? route.fulfill({ json: answers[path] })
      : route.fulfill({ status: 404, json: { code: "not_found", message: "not mocked" } });
  });
  return writes;
}

async function openTab(page: Page, tab: string, subTab?: string) {
  await page.goto("/router/mikrotik/?legacy=1");
  await page.getByTestId(`router-tab-${tab}`).click({ timeout: 20_000 });
  if (subTab) await page.getByRole("tab", { name: subTab, exact: true }).click();
}

const row = (page: Page, text: string) => page.getByRole("row").filter({ hasText: text });

/** The input below a label. The labels of these dialogs are not linked to their inputs. */
const field = (scope: Locator, label: string) =>
  scope.locator("div").filter({ has: scope.page().getByText(label, { exact: true }) }).last().locator("input, select");

async function openEdit(page: Page, rowText: string, title: string) {
  await row(page, rowText).getByRole("button").filter({ has: page.locator("svg.lucide-pencil") }).click();
  const dialog = page.getByRole("dialog", { name: title });
  await expect(dialog).toBeVisible();
  return dialog;
}

test.describe("MikroTik edit dialogs remove an emptied value", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("filter rule: an emptied schedule and source are sent empty, the rest is kept", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await dialog.getByPlaceholder("e.g. 08:00:00-17:00:00,mon,tue,wed,thu,fri").fill("");
    await field(dialog, "Src Address").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Filter rule updated.")).toBeVisible();
    await expect(dialog).toHaveCount(0);
    await expect(row(page, "office hours")).not.toContainText("192.0.2.0/24");
    await page.screenshot({ path: "tests/screenshots/mikrotik-clear-filter.png" });
    // Fields that never had a value are left out.
    expect(writes).toEqual([{
      method: "PATCH",
      path: "firewall/filter/*1",
      body: {
        chain: "forward", action: "accept", protocol: "tcp", src_address: "", dst_port: "443",
        comment: "office hours", disabled: false, time: "",
      },
    }]);
  });

  test("filter rule: a value that the router keeps is an error, not a success", async ({ page }) => {
    const failure = "MikroTik did not remove these values: time=8h-17h,mon,tue.";
    const writes = await mockRouter(page, failure);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await dialog.getByPlaceholder("e.g. 08:00:00-17:00:00,mon,tue,wed,thu,fri").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText(failure)).toBeVisible();
    await expect(dialog).toBeVisible();
    await expect(page.getByText("Filter rule updated.")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/mikrotik-clear-filter-refused.png" });
    expect(writes).toHaveLength(1);
    expect(writes[0].body).toMatchObject({ time: "" });
  });

  test("filter rule: a port that is still set stays visible without a protocol", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await field(dialog, "Protocol").selectOption("");
    await expect(field(dialog, "Dst Port")).toHaveValue("443");
    await field(dialog, "Dst Port").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Filter rule updated.")).toBeVisible();
    expect(writes[0].body).toMatchObject({ protocol: "", dst_port: "", src_address: "192.0.2.0/24" });
  });

  test("NAT rule and address list entry", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "firewall");
    const nat = await openEdit(page, "web server", "Edit NAT Rule");
    await field(nat, "Dst Address").fill("");
    await field(nat, "To Ports").fill("");
    await nat.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("NAT rule updated.")).toBeVisible();

    const address = await openEdit(page, "scanner", "Edit Address List Entry");
    await field(address, "Comment").fill("");
    await address.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Address list entry updated.")).toBeVisible();

    expect(writes).toEqual([
      {
        method: "PATCH",
        path: "firewall/nat/*2",
        body: {
          chain: "dstnat", action: "dst-nat", protocol: "tcp", dst_address: "", dst_port: "8443",
          to_addresses: "192.0.2.10", to_ports: "", comment: "web server", disabled: false,
        },
      },
      {
        method: "PATCH",
        path: "firewall/address-list/*3",
        body: { list: "blocked", address: "198.51.100.7", comment: "" },
      },
    ]);
  });

  test("DHCP network", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "dhcp", "Networks");
    const dialog = await openEdit(page, "192.0.2.0/24", "Edit DHCP Network");
    await field(dialog, "Gateway").fill("");
    await field(dialog, "Domain").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("DHCP network updated")).toBeVisible();
    await expect(row(page, "192.0.2.0/24")).not.toContainText("example.com");
    expect(writes).toEqual([{
      method: "PATCH",
      path: "dhcp/networks/*4",
      body: { address: "192.0.2.0/24", gateway: "", dns_server: "192.0.2.53", domain: "" },
    }]);
  });

  test("IP pool", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "dhcp", "IP Pools");
    const dialog = await openEdit(page, "lan-pool", "Edit IP Pool");
    await field(dialog, "Comment").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("IP pool updated")).toBeVisible();
    expect(writes).toEqual([{
      method: "PUT",
      path: "dhcp/pools/*5",
      body: { name: "lan-pool", ranges: "192.0.2.100-192.0.2.200", comment: "" },
    }]);
  });

  test("a required field that is emptied gives a message and no request", async ({ page }) => {
    const writes = await mockRouter(page);
    await openTab(page, "firewall");
    const address = await openEdit(page, "scanner", "Edit Address List Entry");
    await field(address, "Address").fill("");
    await address.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("List name and address are required.")).toBeVisible();

    await openTab(page, "dhcp", "Networks");
    const network = await openEdit(page, "192.0.2.0/24", "Edit DHCP Network");
    await field(network, "Network Address (CIDR)").fill("");
    await network.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Network address is required.")).toBeVisible();

    await openTab(page, "dhcp", "IP Pools");
    const pool = await openEdit(page, "lan-pool", "Edit IP Pool");
    await field(pool, "IP Ranges").fill("");
    await pool.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Pool name and IP ranges are required.")).toBeVisible();

    await openTab(page, "dhcp", "Servers");
    await row(page, "lan-pool").getByRole("button").click();
    await page.getByPlaceholder("e.g. 1d").fill("");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Lease time is required.")).toBeVisible();

    await openTab(page, "vlans");
    const vlan = await openEdit(page, "guest", "Edit VLAN");
    await vlan.getByLabel("MTU").fill("");
    await vlan.getByRole("button", { name: "Save Changes" }).click();
    await expect(page.getByText("MTU cannot be empty. The RouterOS default is 1500.")).toBeVisible();
    expect(writes).toEqual([]);
  });

  test("NAT page", async ({ page }) => {
    const writes: Json[] = [];
    const rule = entries().nat;
    await page.route("**/api/v1/nat/summary", (route) => route.fulfill({
      json: { mikrotik_available: true, mikrotik_rule_count: 1, dnat_count: 1, snat_count: 0 },
    }));
    await page.route((url) => url.pathname.startsWith("/api/v1/nat/mikrotik/rules"), (route) => {
      if (route.request().method() === "GET") return route.fulfill({ json: [rule] });
      writes.push(route.request().postDataJSON() as Json);
      return route.fulfill({ status: 204 });
    });
    await page.goto("/nat/");
    const dialog = await openEdit(page, "web server", "Edit NAT Rule");
    await dialog.getByPlaceholder("e.g. 203.0.113.10").fill("");
    await dialog.getByRole("button", { name: /Save|Update/ }).click();
    await expect(page.getByText("MikroTik NAT rule updated")).toBeVisible();
    expect(writes).toHaveLength(1);
    expect(writes[0]).toMatchObject({ dst_address: "", to_addresses: "192.0.2.10" });
    // The page does not know this field, so it must not remove it.
    expect(writes[0]).not.toHaveProperty("in_interface");
  });
});
