import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { MIKROTIK_STATUS, field, mockRouter, openRouterTab, rowWith, type RouterWrite } from "../../e2e/router-view-mock";
import type { Page } from "@playwright/test";

/**
 * Filter rules, NAT rules and address lists of the full MikroTik view. An edit
 * is checked by the field it changes; how a dialog sends the others is not
 * the subject here.
 */

type Item = Record<string, unknown> & { id: string; disabled: boolean };
interface Firewall { filter_rules: Item[]; nat_rules: Item[]; address_lists: Item[] }

const firewall = (): Firewall => ({
  filter_rules: [{
    id: "*1", chain: "input", action: "accept", protocol: "tcp", src_address: "192.0.2.0/24", dst_address: null,
    src_port: null, dst_port: "22", in_interface: null, out_interface: null, comment: "ssh from office",
    disabled: false, bytes: "2048", packets: "12", time: null,
  }],
  nat_rules: [{
    id: "*1", chain: "srcnat", action: "masquerade", protocol: null, src_address: null, dst_address: null,
    dst_port: null, to_addresses: null, to_ports: null, in_interface: null, out_interface: "ether1",
    comment: "internet access", disabled: false,
  }],
  address_lists: [
    { id: "*1", list: "blocked", address: "203.0.113.66", comment: "scanner", disabled: false, dynamic: false },
    { id: "*2", list: "blocked", address: "203.0.113.77", comment: "from a rule", disabled: false, dynamic: true },
  ],
});

/** Applies a write as the router would. */
function apply(items: Item[], write: RouterWrite, base: string) {
  const [id, action] = write.path.slice(base.length).split("/").filter(Boolean);
  const at = items.findIndex((item) => item.id === id);
  if (write.method === "DELETE") items.splice(at, 1);
  else if (action === "toggle" || write.method === "PATCH") Object.assign(items[at], write.body);
  else items.push({ id: "*9", disabled: false, dynamic: false, ...write.body });
}

async function open(page: Page) {
  const data = firewall();
  const router = await mockRouter(page, "mikrotik", { status: MIKROTIK_STATUS, firewall: data }, (write) => {
    if (write.path.startsWith("firewall/filter")) apply(data.filter_rules, write, "firewall/filter");
    if (write.path.startsWith("firewall/nat")) apply(data.nat_rules, write, "firewall/nat");
    if (write.path.startsWith("firewall/address-list")) apply(data.address_lists, write, "firewall/address-list");
  });
  await openRouterTab(page, "mikrotik", "Firewall");
  return router;
}

test.describe("MikroTik firewall", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("a filter rule can be added, changed, switched off and deleted", async ({ page }) => {
    const router = await open(page);
    await expect(rowWith(page, "ssh from office")).toContainText("192.0.2.0/24");

    await page.getByRole("button", { name: "Add Rule", exact: true }).click();
    const add = page.getByRole("dialog", { name: "Create Filter Rule" });
    // Ports belong to tcp and udp only.
    await expect(add.getByText("Dst Port", { exact: true })).toHaveCount(0);
    await field(add, "Chain").selectOption("input");
    await field(add, "Action").selectOption("accept");
    await field(add, "Protocol").selectOption("tcp");
    await field(add, "Src Address").fill("198.51.100.0/24");
    await field(add, "Dst Port").fill("443");
    await field(add, "Comment").fill("web from branch");
    await add.getByRole("button", { name: "Create" }).click();
    await expect(add).toHaveCount(0);
    const row = rowWith(page, "web from branch");
    for (const text of ["input", "accept", "tcp", "198.51.100.0/24", "443", "enabled"]) await expect(row).toContainText(text);

    const [toggle, editButton, remove] = [1, 2, 3].map((n) => row.getByRole("button").nth(n));
    await editButton.click();
    const edit = page.getByRole("dialog", { name: "Edit Filter Rule" });
    await expect(field(edit, "Src Address")).toHaveValue("198.51.100.0/24");
    await field(edit, "Action").selectOption("reject");
    await edit.getByRole("button", { name: "Update" }).click();
    await expect(row).toContainText("reject");

    await toggle.click();
    await expect(row).toContainText("disabled");
    await toggle.click();
    await expect(row).toContainText("enabled");

    await remove.click();
    const confirm = page.getByRole("alertdialog", { name: "Delete Filter Rule" });
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(row).toBeVisible();
    await remove.click();
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(row).toHaveCount(0);
    await expect(rowWith(page, "ssh from office")).toBeVisible();

    const created = {
      chain: "input", action: "accept", protocol: "tcp", src_address: "198.51.100.0/24", dst_port: "443",
      comment: "web from branch", disabled: false,
    };
    expect(router.writes).toEqual([
      { method: "POST", path: "firewall/filter", body: created },
      { method: "PATCH", path: "firewall/filter/*9", body: expect.objectContaining({ action: "reject" }) },
      { method: "POST", path: "firewall/filter/*9/toggle", body: { disabled: true } },
      { method: "POST", path: "firewall/filter/*9/toggle", body: { disabled: false } },
      { method: "DELETE", path: "firewall/filter/*9", body: null },
    ]);
  });

  test("a NAT rule can be added, changed, switched off and deleted", async ({ page }) => {
    const router = await open(page);
    await expect(rowWith(page, "internet access")).toContainText("masquerade");

    await page.getByRole("button", { name: "Add NAT Rule" }).click();
    const add = page.getByRole("dialog", { name: "Create NAT Rule" });
    await field(add, "Protocol").selectOption("tcp");
    await field(add, "Dst Address").fill("203.0.113.1");
    await field(add, "Dst Port").fill("8443");
    await field(add, "To Addresses").fill("192.0.2.20");
    await field(add, "To Ports").fill("443");
    await field(add, "Comment").fill("web server");
    await add.getByRole("button", { name: "Create" }).click();
    const row = rowWith(page, "web server");
    for (const text of ["dstnat", "dst-nat", "203.0.113.1", "8443", "192.0.2.20:443"]) await expect(row).toContainText(text);

    const [toggle, editButton, remove] = [0, 1, 2].map((n) => row.getByRole("button").nth(n));
    await editButton.click();
    const edit = page.getByRole("dialog", { name: "Edit NAT Rule" });
    await field(edit, "To Addresses").fill("192.0.2.21");
    await edit.getByRole("button", { name: "Update" }).click();
    await expect(row).toContainText("192.0.2.21:443");
    await toggle.click();
    await expect(row).toContainText("disabled");
    await remove.click();
    await page.getByRole("alertdialog", { name: "Delete NAT Rule" }).getByRole("button", { name: "Delete" }).click();
    await expect(row).toHaveCount(0);

    const created = {
      chain: "dstnat", action: "dst-nat", protocol: "tcp", dst_address: "203.0.113.1", dst_port: "8443",
      to_addresses: "192.0.2.20", to_ports: "443", comment: "web server", disabled: false,
    };
    expect(router.writes).toEqual([
      { method: "POST", path: "firewall/nat", body: created },
      { method: "PATCH", path: "firewall/nat/*9", body: expect.objectContaining({ to_addresses: "192.0.2.21" }) },
      { method: "POST", path: "firewall/nat/*9/toggle", body: { disabled: true } },
      { method: "DELETE", path: "firewall/nat/*9", body: null },
    ]);
  });

  test("an address list entry can be added, changed, switched off and deleted", async ({ page }) => {
    const router = await open(page);
    await expect(rowWith(page, "203.0.113.66")).toContainText("static");
    // The router owns dynamic entries.
    await expect(rowWith(page, "203.0.113.77")).toContainText("dynamic");
    await expect(rowWith(page, "203.0.113.77").getByRole("button")).toHaveCount(0);

    await page.getByRole("button", { name: "Add Entry" }).click();
    const add = page.getByRole("dialog", { name: "Add Address List Entry" });
    await field(add, "List Name").fill("trusted");
    await add.getByRole("button", { name: "Add", exact: true }).click();
    await expect(page.getByText("List name and address are required.")).toBeVisible();
    await field(add, "Address").fill("198.51.100.7");
    await add.getByRole("button", { name: "Add", exact: true }).click();
    const row = rowWith(page, "198.51.100.");
    await expect(row).toContainText("198.51.100.7");
    await expect(page.getByText("trusted", { exact: true })).toBeVisible();

    const [toggle, editButton, remove] = [0, 1, 2].map((n) => row.getByRole("button").nth(n));
    await editButton.click();
    const edit = page.getByRole("dialog", { name: "Edit Address List Entry" });
    await expect(field(edit, "List Name")).toHaveValue("trusted");
    await field(edit, "Address").fill("198.51.100.8");
    await edit.getByRole("button", { name: "Save" }).click();
    await expect(row).toContainText("198.51.100.8");
    await toggle.click();
    await expect(row).toContainText("disabled");
    await remove.click();
    const confirm = page.getByRole("alertdialog", { name: "Delete Address List Entry" });
    await expect(confirm).toContainText("198.51.100.8");
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(row).toHaveCount(0);
    expect(router.writes).toEqual([
      { method: "POST", path: "firewall/address-list", body: { list: "trusted", address: "198.51.100.7" } },
      { method: "PATCH", path: "firewall/address-list/*9", body: expect.objectContaining({ address: "198.51.100.8" }) },
      { method: "POST", path: "firewall/address-list/*9/toggle", body: { disabled: true } },
      { method: "DELETE", path: "firewall/address-list/*9", body: null },
    ]);
  });

  test("a rejected rule stays in the dialog with the reason", async ({ page }) => {
    const router = await open(page);
    router.failing.add("firewall/filter");
    await page.getByRole("button", { name: "Add Rule", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Create Filter Rule" });
    await field(dialog, "Comment").fill("kept text");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(page.getByText(/router did not answer/)).toBeVisible();
    await expect(field(dialog, "Comment")).toHaveValue("kept text");
    await expect(dialog.getByRole("button", { name: "Create" })).toBeEnabled();
  });
});
