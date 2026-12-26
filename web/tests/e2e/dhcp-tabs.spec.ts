import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { PFSENSE_STATUS, field, mockRouter, openRouterTab, rowWith } from "../../e2e/router-view-mock";

/** Leases and static mappings of the full pfSense view. */
test.describe("pfSense DHCP", () => {
  const mapping = (id: string, mac: string, ip: string, hostname: string) => ({ id, mac, ip, hostname, description: null, interface: "lan" });
  const LEASE = {
    ip: "192.0.2.100", mac: "02:00:00:00:00:01", hostname: "laptop", start: "2026-03-22T10:00:00Z",
    end: "2026-03-23T10:00:00Z", status: "active", interface: "lan",
  };

  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("leases first; a mapping can be added and deleted", async ({ page }) => {
    const mappings = [mapping("m1", "02:00:00:00:00:02", "192.0.2.200", "nas")];
    const router = await mockRouter(page, "pfsense", {
      status: PFSENSE_STATUS, "dhcp/leases": [LEASE], "dhcp/static-mappings": mappings,
    }, ({ method, path, body }) => {
      if (method === "POST") mappings.push(mapping("m2", String(body?.mac), String(body?.ip), String(body?.hostname)));
      if (method === "DELETE") mappings.splice(mappings.findIndex((m) => path.endsWith(m.id)), 1);
    });
    await openRouterTab(page, "pfsense", "DHCP");
    await expect(rowWith(page, "192.0.2.100")).toContainText("laptop");
    await expect(rowWith(page, "192.0.2.200")).toHaveCount(0);

    await page.getByRole("tab", { name: "Static Mappings" }).click();
    await expect(rowWith(page, "192.0.2.200")).toContainText("nas");
    await expect(rowWith(page, "192.0.2.100")).toHaveCount(0);

    await page.getByRole("button", { name: "Add Mapping" }).click();
    const dialog = page.getByRole("dialog", { name: "Add Static Mapping" });
    await field(dialog, "MAC Address").fill("02:00:00:00:00:03");
    await expect(dialog.getByRole("button", { name: "Create" })).toBeDisabled();
    await field(dialog, "IP Address").fill("192.0.2.201");
    await field(dialog, "Hostname").fill("camera");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(rowWith(page, "192.0.2.201")).toContainText("camera");

    await rowWith(page, "192.0.2.201").getByRole("button").click();
    const confirm = page.getByRole("alertdialog", { name: "Delete Static Mapping" });
    await expect(confirm).toContainText("192.0.2.201");
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(rowWith(page, "192.0.2.201")).toHaveCount(0);
    await expect(rowWith(page, "192.0.2.200")).toBeVisible();
    expect(router.writes).toEqual([
      {
        method: "POST", path: "dhcp/static-mappings",
        body: { mac: "02:00:00:00:00:03", ip: "192.0.2.201", hostname: "camera", description: "", interface: "lan" },
      },
      { method: "DELETE", path: "dhcp/static-mappings/m2", body: null },
    ]);
  });

  test("a failed load is not shown as empty and can be retried", async ({ page }) => {
    const router = await mockRouter(page, "pfsense", {
      status: PFSENSE_STATUS, "dhcp/leases": [LEASE], "dhcp/static-mappings": [mapping("m1", "02:00:00:00:00:02", "192.0.2.200", "nas")],
    });
    router.failing.add("dhcp/leases").add("dhcp/static-mappings");
    await openRouterTab(page, "pfsense", "DHCP");
    await expect(page.getByText(/router did not answer/)).toBeVisible();
    await expect(page.getByText("No active leases")).toHaveCount(0);
    router.failing.delete("dhcp/leases");
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(rowWith(page, "192.0.2.100")).toBeVisible();

    await page.getByRole("tab", { name: "Static Mappings" }).click();
    await expect(page.getByText(/router did not answer/)).toBeVisible();
    await expect(page.getByText("No static mappings")).toHaveCount(0);
    router.failing.delete("dhcp/static-mappings");
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(rowWith(page, "192.0.2.200")).toBeVisible();
  });
});
