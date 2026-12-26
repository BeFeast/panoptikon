import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { MIKROTIK_STATUS, field, mockRouter, openRouterTab, rowWith } from "../../e2e/router-view-mock";
import type { Page } from "@playwright/test";

/** DHCP management of the full MikroTik view: leases, servers, pools, networks and the log. */

const lease = (address: string, host: string, dynamic: boolean) => ({
  address, mac_address: `02:00:00:00:00:${address.split(".")[3].padStart(2, "0").slice(-2)}`, host_name: host,
  status: "bound", expires_after: dynamic ? "23h55m" : null, server: "office", dynamic, disabled: false, comment: null,
});

const openSubTab = async (page: Page, name: string) => {
  await openRouterTab(page, "mikrotik", "DHCP");
  await page.getByRole("tab", { name, exact: true }).click();
};

test.describe("MikroTik DHCP management", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("a dynamic lease can be reserved, a static one cannot", async ({ page }) => {
    const leases = [lease("192.0.2.50", "workstation", true), lease("192.0.2.60", "printer", false)];
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, "dhcp-leases": leases }, () => {
      leases[0] = lease("192.0.2.50", "workstation", false);
    });
    await openRouterTab(page, "mikrotik", "DHCP");
    await expect(page.getByRole("tab", { name: "Leases", exact: true })).toHaveAttribute("aria-selected", "true");
    await expect(rowWith(page, "printer")).toContainText("static");
    await expect(rowWith(page, "printer").getByRole("button")).toHaveCount(0);
    await expect(rowWith(page, "workstation")).toContainText("bound");
    await rowWith(page, "workstation").getByTitle("Reserve (create static mapping)").click();
    await expect(rowWith(page, "workstation")).toContainText("static");
    expect(router.writes).toEqual([{
      method: "POST", path: "dhcp-static-mappings",
      body: { address: "192.0.2.50", mac_address: "02:00:00:00:00:50", comment: "Reserved for workstation" },
    }]);
  });

  test("the lease time of a server can be changed", async ({ page }) => {
    const server = {
      id: "*1", name: "office", interface: "bridge1", address_pool: "office-pool", lease_time: "1d",
      disabled: false, authoritative: "yes", dynamic: false, invalid: false,
    };
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, "dhcp-leases": [], "dhcp/servers": [server] }, ({ body }) => {
      server.lease_time = String(body?.lease_time);
    });
    await openSubTab(page, "Servers");
    const row = rowWith(page, "office-pool");
    for (const text of ["office", "bridge1", "1d", "active"]) await expect(row).toContainText(text);

    await row.getByRole("button").click();
    await row.getByPlaceholder("e.g. 1d").fill("2h");
    await row.getByRole("button", { name: "Cancel" }).click();
    await expect(row).toContainText("1d");
    expect(router.writes).toEqual([]);

    await row.getByRole("button").click();
    await row.getByPlaceholder("e.g. 1d").fill("12h");
    await row.getByRole("button", { name: "Save" }).click();
    await expect(row).toContainText("12h");
    await expect(row.getByPlaceholder("e.g. 1d")).toHaveCount(0);
    expect(router.writes).toEqual([{ method: "PATCH", path: "dhcp/servers/*1", body: { lease_time: "12h" } }]);
  });

  test("an address pool can be added, changed and deleted", async ({ page }) => {
    const pools = [{ id: "*1", name: "office-pool", ranges: "192.0.2.100-192.0.2.150", comment: "Office", dynamic: false }];
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, "dhcp-leases": [], "dhcp/pools": pools }, ({ method, path, body }) => {
      if (method === "POST") pools.push({ id: "*2", dynamic: false, comment: "", ...(body as { name: string; ranges: string }) });
      const at = pools.findIndex((p) => path.endsWith(p.id));
      if (method === "PUT") Object.assign(pools[at], body);
      if (method === "DELETE") pools.splice(at, 1);
    });
    await openSubTab(page, "IP Pools");
    await expect(rowWith(page, "office-pool")).toContainText("192.0.2.100-192.0.2.150");

    await page.getByRole("button", { name: "Add Pool" }).click();
    const add = page.getByRole("dialog", { name: "Add IP Pool" });
    await expect(add.getByRole("button", { name: "Create" })).toBeDisabled();
    await field(add, "Pool Name").fill("guest-pool");
    await field(add, "IP Ranges").fill("198.51.100.10-198.51.100.20");
    await add.getByRole("button", { name: "Create" }).click();
    await expect(rowWith(page, "guest-pool")).toContainText("198.51.100.10-198.51.100.20");

    await rowWith(page, "guest-pool").getByRole("button").first().click();
    const edit = page.getByRole("dialog", { name: "Edit IP Pool" });
    await expect(field(edit, "Pool Name")).toHaveValue("guest-pool");
    await field(edit, "IP Ranges").fill("198.51.100.10-198.51.100.99");
    await edit.getByRole("button", { name: "Update" }).click();
    await expect(rowWith(page, "guest-pool")).toContainText("198.51.100.99");

    await rowWith(page, "guest-pool").getByRole("button").last().click();
    const confirm = page.getByRole("alertdialog", { name: "Delete IP Pool" });
    await expect(confirm).toContainText("guest-pool");
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(rowWith(page, "guest-pool")).toHaveCount(0);
    await expect(rowWith(page, "office-pool")).toBeVisible();
    expect(router.writes.map((w) => `${w.method} ${w.path}`)).toEqual(["POST dhcp/pools", "PUT dhcp/pools/*2", "DELETE dhcp/pools/*2"]);
    expect(router.writes[0].body).toMatchObject({ name: "guest-pool", ranges: "198.51.100.10-198.51.100.20" });
    expect(router.writes[1].body).toMatchObject({ ranges: "198.51.100.10-198.51.100.99" });
  });

  test("a network with its options can be added, changed and deleted", async ({ page }) => {
    const network = (id: string, address: string) => ({
      id, address, gateway: "192.0.2.1", dns_server: "192.0.2.53,192.0.2.54", domain: "office.example.com",
      ntp_server: "192.0.2.123", comment: null as string | null, dynamic: false,
    });
    const networks = [network("*1", "192.0.2.0/24")];
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, "dhcp-leases": [], "dhcp/networks": networks }, ({ method, path, body }) => {
      if (method === "POST") networks.push({ ...network("*2", ""), ...body });
      const at = networks.findIndex((n) => path.endsWith(n.id));
      if (method === "PATCH") Object.assign(networks[at], body);
      if (method === "DELETE") networks.splice(at, 1);
    });
    await openSubTab(page, "Networks");
    const office = rowWith(page, "192.0.2.0/24");
    for (const text of ["192.0.2.1", "192.0.2.53,192.0.2.54", "office.example.com", "192.0.2.123"]) await expect(office).toContainText(text);

    await page.getByRole("button", { name: "Add Network" }).click();
    const add = page.getByRole("dialog", { name: "Add DHCP Network" });
    await expect(add.getByRole("button", { name: "Create" })).toBeDisabled();
    const values = {
      address: "198.51.100.0/24", gateway: "198.51.100.1", dns_server: "198.51.100.53", domain: "guest.example.com",
      ntp_server: "198.51.100.123", comment: "Guests",
    };
    await field(add, "Network Address (CIDR)").fill(values.address);
    await field(add, "Gateway").fill(values.gateway);
    await field(add, "DNS Servers (comma-separated)").fill(values.dns_server);
    await field(add, "Domain").fill(values.domain);
    await field(add, "NTP Server").fill(values.ntp_server);
    await field(add, "Comment").fill(values.comment);
    await add.getByRole("button", { name: "Create" }).click();
    const guest = rowWith(page, values.address);
    await expect(guest).toContainText(values.domain);

    await guest.getByRole("button").first().click();
    const edit = page.getByRole("dialog", { name: "Edit DHCP Network" });
    await expect(field(edit, "Gateway")).toHaveValue(values.gateway);
    await field(edit, "Gateway").fill("198.51.100.254");
    await edit.getByRole("button", { name: "Update" }).click();
    await expect(guest).toContainText("198.51.100.254");

    await guest.getByRole("button").last().click();
    const confirm = page.getByRole("alertdialog", { name: "Delete DHCP Network" });
    await expect(confirm).toContainText(values.address);
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(guest).toHaveCount(0);
    expect(router.writes).toEqual([
      { method: "POST", path: "dhcp/networks", body: values },
      { method: "PATCH", path: "dhcp/networks/*2", body: expect.objectContaining({ gateway: "198.51.100.254" }) },
      { method: "DELETE", path: "dhcp/networks/*2", body: null },
    ]);
  });

  test("the log shows the newest entry first", async ({ page }) => {
    await mockRouter(page, "mikrotik", {
      status: MIKROTIK_STATUS, "dhcp-leases": [],
      "dhcp/logs": [
        { id: "*1", time: "09:10:00", topics: "dhcp", message: "office deassigned 192.0.2.101" },
        { id: "*2", time: "09:15:00", topics: "dhcp", message: "office assigned 192.0.2.100" },
      ],
    });
    await openSubTab(page, "Logs");
    await expect(page.getByRole("row")).toContainText([/Time/, /09:15:00.*office assigned 192\.0\.2\.100/, /09:10:00.*office deassigned/]);
  });
});
