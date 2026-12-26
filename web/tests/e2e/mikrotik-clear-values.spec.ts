import type { Locator, Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/**
 * Emptying a field of a MikroTik entry has to remove the value (#1085).
 * Every router request is mocked, so no router is contacted.
 */

type Json = Record<string, unknown>;

const SCHEDULE = "e.g. 08:00:00-17:00:00,mon,tue,wed,thu,fri";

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

interface Failure { message: string; /** Fields that the router still changes. */ applied?: string[] }

/** Answers from `data`, which a test can change to play another session. */
async function mockRouter(page: Page, failure?: Failure) {
  const data = entries();
  const writes: { method: string; path: string; body: Json }[] = [];
  await page.route("**/api/v1/settings", (route) => route.fulfill({ json: { mikrotik_enabled: true } }));
  await page.route((url) => url.pathname.startsWith("/api/v1/mikrotik/"), async (route) => {
    const request = route.request();
    const path = decodeURIComponent(new URL(request.url()).pathname.slice("/api/v1/mikrotik/".length));
    if (request.method() !== "GET") {
      const body = request.postDataJSON() as Json;
      writes.push({ method: request.method(), path, body });
      const entry = Object.values(data).find((item) => path.endsWith(`/${item.id}`));
      for (const [key, value] of Object.entries(body)) {
        if (entry && (!failure || failure.applied?.includes(key))) entry[key] = value === "" ? null : value;
      }
      return failure
        ? route.fulfill({ status: 502, json: { code: "bad_gateway", message: failure.message } })
        : route.fulfill({ status: 204 });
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
  return { data, writes };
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

  test("filter rule: an emptied schedule and source are sent empty, and nothing else is sent", async ({ page }) => {
    const { writes } = await mockRouter(page);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await dialog.getByPlaceholder(SCHEDULE).fill("");
    await field(dialog, "Src Address").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Filter rule updated.")).toBeVisible();
    await expect(dialog).toHaveCount(0);
    await expect(row(page, "office hours")).not.toContainText("192.0.2.0/24");
    await page.screenshot({ path: "tests/screenshots/mikrotik-clear-filter.png" });
    expect(writes).toEqual([{ method: "PATCH", path: "firewall/filter/*1", body: { src_address: "", time: "" } }]);
  });

  test("filter rule: a change made elsewhere after the dialog opened is kept", async ({ page }) => {
    const { data, writes } = await mockRouter(page);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    Object.assign(data.filter, { src_address: "192.0.2.10", action: "drop", disabled: true });
    await dialog.getByPlaceholder(SCHEDULE).fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Filter rule updated.")).toBeVisible();
    for (const text of ["192.0.2.10", "drop", "disabled"]) await expect(row(page, "office hours")).toContainText(text);
    await page.screenshot({ path: "tests/screenshots/mikrotik-clear-two-sessions.png" });
    expect(writes).toEqual([{ method: "PATCH", path: "firewall/filter/*1", body: { time: "" } }]);
  });

  test("filter rule: after a failure the page shows what the router has", async ({ page }) => {
    const message = "MikroTik accepted the update, but kept these values: time=8h-17h,mon,tue";
    const { writes } = await mockRouter(page, { message, applied: ["src_address"] });
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await dialog.getByPlaceholder(SCHEDULE).fill("");
    await field(dialog, "Src Address").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText(message)).toBeVisible();
    await expect(page.getByText("Filter rule updated.")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/mikrotik-clear-filter-refused.png" });

    // The draft stays open. The source is gone on the router, so the old value is a change now.
    await expect(dialog.getByPlaceholder(SCHEDULE)).toHaveValue("");
    await field(dialog, "Src Address").fill("192.0.2.0/24");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect.poll(() => writes.length).toBe(2);
    expect(writes[1].body).toEqual({ src_address: "192.0.2.0/24", time: "" });

    await field(dialog, "Src Address").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect.poll(() => writes.length).toBe(3);
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(row(page, "office hours")).not.toContainText("192.0.2.0/24");
    const next = await openEdit(page, "office hours", "Edit Filter Rule");
    await expect(field(next, "Src Address")).toHaveValue("");
    await expect(next.getByPlaceholder(SCHEDULE)).toHaveValue("8h-17h,mon,tue");
  });

  test("a value of spaces only is refused and nothing is sent", async ({ page }) => {
    const { writes } = await mockRouter(page);
    await openTab(page, "firewall");
    const message = page.getByText('The field "src address" cannot be only spaces.');
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await field(dialog, "Src Address").fill(" ");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(message).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(message).toHaveCount(0, { timeout: 15_000 });

    await page.getByRole("button", { name: "Add Rule", exact: true }).click();
    const add = page.getByRole("dialog", { name: "Create Filter Rule" });
    await field(add, "Src Address").fill(" ");
    await add.getByRole("button", { name: "Create" }).click();
    await expect(message).toBeVisible();
    expect(writes).toEqual([]);
  });

  test("an untouched value is not sent, and a dialog without a change sends nothing", async ({ page }) => {
    const { data, writes } = await mockRouter(page);
    data.address.comment = " scanner ";
    await openTab(page, "firewall");
    const first = await openEdit(page, "scanner", "Edit Address List Entry");
    await first.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Nothing was changed.")).toBeVisible();
    await expect(first).toHaveCount(0);
    expect(writes).toEqual([]);

    const second = await openEdit(page, "scanner", "Edit Address List Entry");
    await field(second, "Address").fill("198.51.100.8");
    await second.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Address list entry updated.")).toBeVisible();
    expect(writes).toEqual([{ method: "PATCH", path: "firewall/address-list/*3", body: { address: "198.51.100.8" } }]);
  });

  test("filter rule: a port that is still set stays visible without a protocol", async ({ page }) => {
    const { writes } = await mockRouter(page);
    await openTab(page, "firewall");
    const dialog = await openEdit(page, "office hours", "Edit Filter Rule");
    await field(dialog, "Protocol").selectOption("");
    await expect(field(dialog, "Dst Port")).toHaveValue("443");
    await field(dialog, "Dst Port").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Filter rule updated.")).toBeVisible();
    expect(writes[0].body).toEqual({ protocol: "", dst_port: "" });
  });

  test("NAT rule and address list entry", async ({ page }) => {
    const { writes } = await mockRouter(page);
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
      { method: "PATCH", path: "firewall/nat/*2", body: { dst_address: "", to_ports: "" } },
      { method: "PATCH", path: "firewall/address-list/*3", body: { comment: "" } },
    ]);
  });

  test("DHCP network", async ({ page }) => {
    const { writes } = await mockRouter(page);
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
      body: { gateway: "", domain: "" },
    }]);
  });

  test("IP pool", async ({ page }) => {
    const { writes } = await mockRouter(page);
    await openTab(page, "dhcp", "IP Pools");
    const dialog = await openEdit(page, "lan-pool", "Edit IP Pool");
    await field(dialog, "Comment").fill("");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("IP pool updated")).toBeVisible();
    expect(writes).toEqual([{
      method: "PUT",
      path: "dhcp/pools/*5",
      body: { comment: "" },
    }]);
  });

  test("a required field that is emptied gives a message and no request", async ({ page }) => {
    const { writes } = await mockRouter(page);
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

  test("VLAN: only the changed name is sent", async ({ page }) => {
    const { writes } = await mockRouter(page);
    await openTab(page, "vlans");
    const vlan = await openEdit(page, "guest", "Edit VLAN");
    await vlan.getByLabel("Name").fill("visitors");
    await vlan.getByRole("button", { name: "Save Changes" }).click();
    await expect(page.getByText("VLAN visitors updated.")).toBeVisible();
    expect(writes).toEqual([{ method: "PUT", path: "vlans/*7", body: { name: "visitors" } }]);
  });

  test("queue page: only the emptied comment is sent", async ({ page }) => {
    const writes: Json[] = [];
    const queue: Json = {
      id: "*8", name: "pc-limit", target: "192.0.2.5/32", max_limit: "10M/10M", burst_limit: "0/0", burst_threshold: "0/0",
      burst_time: "0s/0s", priority: "8/8", comment: "slow lane", disabled: false, parent: "none", bytes: "0/0",
      packets: "0/0", rate: "0/0", packet_rate: "0/0", dynamic: false,
    };
    await page.route("**/api/v1/qos/summary", (route) => route.fulfill({
      json: { mikrotik_available: true, mikrotik_simple_queue_count: 1, mikrotik_queue_tree_count: 0 },
    }));
    await page.route("**/api/v1/qos/mikrotik/queue-tree", (route) => route.fulfill({ json: [] }));
    await page.route((url) => url.pathname.startsWith("/api/v1/qos/mikrotik/simple-queues"), (route) => {
      if (route.request().method() === "GET") return route.fulfill({ json: [queue] });
      writes.push(route.request().postDataJSON() as Json);
      return route.fulfill({ status: 204 });
    });
    await page.goto("/qos/");
    const dialog = await openEdit(page, "pc-limit", "Edit Simple Queue");
    await dialog.locator("input").last().fill("");
    await dialog.getByRole("button", { name: /Save|Update/ }).click();
    await expect(page.getByText("Updated queue 'pc-limit'")).toBeVisible();
    expect(writes).toEqual([{ comment: "" }]);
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
    // The page does not know the in-interface, so it must not send it.
    expect(writes).toEqual([{ dst_address: "" }]);
  });
});
