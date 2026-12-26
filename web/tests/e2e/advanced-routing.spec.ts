import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { MIKROTIK_STATUS, field, mockRouter, openRouterTab, rowWith } from "../../e2e/router-view-mock";

/** Policy routing, gateway monitors and dynamic routing of the full MikroTik view (#668). */
test.describe("MikroTik advanced routing", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("policy routing: tables, rules, and a mangle rule added and deleted", async ({ page }) => {
    const mangle = (id: string, src: string, mark: string) => ({
      id, chain: "prerouting", action: "mark-routing", src_address: src, dst_address: null, protocol: null,
      new_routing_mark: mark, passthrough: true, disabled: false,
    });
    const rules = [mangle("*A", "192.0.2.0/25", "wan1-mark")];
    const router = await mockRouter(page, "mikrotik", {
      status: MIKROTIK_STATUS,
      "routing/tables": [{ id: "*1", name: "wan2-table", fib: true, disabled: false, comment: null }],
      "routing/rules": [{
        id: "*1", src_address: "192.0.2.64/26", dst_address: null, routing_mark: "voip-mark", action: "lookup",
        table: "voip-table", disabled: true, comment: null,
      }],
      "routing/mangle": rules,
    }, ({ method, path, body }) => {
      if (method === "POST") rules.push(mangle("*B", String(body?.src_address), String(body?.new_routing_mark)));
      if (method === "DELETE") rules.splice(rules.findIndex((r) => path.endsWith(r.id)), 1);
    });
    await openRouterTab(page, "mikrotik", "Policy Routing");

    await expect(rowWith(page, "wan2-table")).toContainText("Active");
    const rule = rowWith(page, "voip-mark");
    await expect(rule).toContainText("192.0.2.64/26");
    await expect(rule).toContainText("voip-table");
    await expect(rule).toContainText("Disabled");
    await expect(rowWith(page, "wan1-mark")).toContainText("192.0.2.0/25");

    await page.getByRole("button", { name: "Add Rule" }).click();
    const dialog = page.getByRole("dialog", { name: "Create Mangle Rule" });
    await field(dialog, "Source Address").fill("198.51.100.0/24");
    await field(dialog, "New Routing Mark").fill("wan2-mark");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(rowWith(page, "wan2-mark")).toContainText("198.51.100.0/24");

    await rowWith(page, "wan2-mark").getByRole("button").click();
    const confirm = page.getByRole("alertdialog", { name: "Delete Mangle Rule?" });
    await expect(confirm).toContainText("198.51.100.0/24");
    expect(router.writes).toHaveLength(1); // Nothing is deleted before the operator confirms.
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(rowWith(page, "wan2-mark")).toHaveCount(0);
    await expect(rowWith(page, "wan1-mark")).toBeVisible();
    expect(router.writes).toEqual([
      {
        method: "POST", path: "routing/mangle",
        body: { chain: "prerouting", action: "mark-routing", src_address: "198.51.100.0/24", new_routing_mark: "wan2-mark" },
      },
      { method: "DELETE", path: "routing/mangle/*B", body: null },
    ]);
  });

  test("gateways: counts by state, and a monitor added and deleted", async ({ page }) => {
    const monitor = (id: string, host: string, status: string | null, disabled = false) => ({
      id, host, check_type: "icmp", interval: "10s", timeout: "1000ms", status, since: null, disabled, comment: null,
    });
    const monitors = [
      monitor("*1", "192.0.2.1", "up"), monitor("*2", "192.0.2.2", "up"),
      monitor("*3", "198.51.100.1", "down"), monitor("*4", "203.0.113.1", null, true),
    ];
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, "routing/netwatch": monitors }, ({ method, path, body }) => {
      if (method === "POST") monitors.push(monitor("*5", String(body?.host), "down"));
      if (method === "DELETE") monitors.splice(monitors.findIndex((m) => path.endsWith(m.id)), 1);
    });
    await openRouterTab(page, "mikrotik", "Gateways");

    const count = (label: string) => page.getByText(label, { exact: true }).locator("xpath=following-sibling::p");
    await expect(count("Gateways Up")).toHaveText("2");
    await expect(count("Gateways Down")).toHaveText("1");
    await expect(count("Total Monitors")).toHaveText("4");
    await expect(rowWith(page, "192.0.2.1")).toContainText("Up");
    await expect(rowWith(page, "198.51.100.1")).toContainText("Down");
    await expect(rowWith(page, "203.0.113.1")).toContainText("Disabled");

    await page.getByRole("button", { name: "Add Monitor" }).click();
    const dialog = page.getByRole("dialog", { name: "Add Gateway Monitor" });
    await expect(dialog.getByRole("button", { name: "Create" })).toBeDisabled();
    await field(dialog, "Host / Gateway IP").fill("198.51.100.9");
    await field(dialog, "Interval").fill("30s");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(rowWith(page, "198.51.100.9")).toContainText("Down");
    await expect(count("Gateways Down")).toHaveText("2");

    await rowWith(page, "198.51.100.9").getByRole("button").click();
    const confirm = page.getByRole("alertdialog", { name: "Delete Gateway Monitor?" });
    await expect(confirm).toContainText("198.51.100.9");
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(rowWith(page, "198.51.100.9")).toHaveCount(0);
    expect(router.writes).toEqual([
      { method: "POST", path: "routing/netwatch", body: { host: "198.51.100.9", check_type: "icmp", interval: "30s", timeout: "1000ms" } },
      { method: "DELETE", path: "routing/netwatch/*5", body: null },
    ]);
  });

  test("dynamic routing: BGP, OSPF and IPv6 advertisements", async ({ page }) => {
    await mockRouter(page, "mikrotik", {
      status: MIKROTIK_STATUS,
      "routing/dynamic": {
        bgp_connections: [{
          id: "*1", name: "transit-a", remote_address: "203.0.113.7", remote_as: "64500", local_as: "64496",
          local_role: "ebgp", routing_table: null, disabled: false, comment: null,
        }],
        ospf_instances: [{ id: "*1", name: "ospf-main", router_id: "192.0.2.1", version: "2", disabled: true, comment: null }],
        ospf_areas: [{ id: "*1", name: "backbone", area_id: "0.0.0.0", instance: "ospf-main", disabled: false, comment: null }],
      },
      "routing/ipv6-nd": [],
    });
    await openRouterTab(page, "mikrotik", "Dynamic Routing");
    const bgp = rowWith(page, "transit-a");
    for (const text of ["203.0.113.7", "64500", "64496", "ebgp", "main", "Active"]) await expect(bgp).toContainText(text);
    await expect(rowWith(page, "192.0.2.1")).toContainText("Disabled");
    await expect(rowWith(page, "backbone")).toContainText("0.0.0.0");
    await expect(page.getByText("No IPv6 ND interfaces configured")).toBeVisible();
  });

  test("a failed load is not shown as an empty list", async ({ page }) => {
    const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS });
    router.failing.add("routing/mangle");
    await openRouterTab(page, "mikrotik", "Policy Routing");
    await expect(page.getByText(/router did not answer/)).toBeVisible();
    await expect(page.getByText("No mangle rules configured")).toHaveCount(0);
  });
});
