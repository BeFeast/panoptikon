import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { PFSENSE_STATUS, mockRouter, openRouterTab, rowWith } from "../../e2e/router-view-mock";

/** Services of the full pfSense view. */
test.describe("pfSense services", () => {
  const services = () => [
    { name: "unbound", description: "DNS Resolver", running: true },
    { name: "syslogd", description: "System Logger", running: false },
    { name: "dhcpd", description: "DHCP Server", running: true },
  ];

  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("a service can be restarted, stopped and started", async ({ page }) => {
    const list = services();
    const router = await mockRouter(page, "pfsense", { status: PFSENSE_STATUS, services: list }, ({ path, body }) => {
      const service = list.find((s) => path === `services/${s.name}/action`);
      if (service) service.running = body?.action !== "stop";
    });
    await openRouterTab(page, "pfsense", "Services");
    await expect(page.getByText("2 / 3 running")).toBeVisible();
    await expect(page.getByRole("row")).toContainText([/Service/, /dhcpd/, /syslogd/, /unbound/]);
    const unbound = rowWith(page, "unbound");
    await expect(unbound).toContainText("DNS Resolver");
    await expect(rowWith(page, "syslogd")).toContainText("Stopped");
    // A stopped service can only be started.
    await expect(rowWith(page, "syslogd").getByRole("button")).toHaveText(["Start"]);
    await expect(unbound.getByRole("button")).toHaveText(["Restart", "Stop"]);

    await unbound.getByRole("button", { name: "Restart" }).click();
    await expect(page.getByText("Service unbound: restart successful")).toBeVisible();
    await unbound.getByRole("button", { name: "Stop" }).click();
    await expect(unbound).toContainText("Stopped");
    await expect(page.getByText("1 / 3 running")).toBeVisible();
    await unbound.getByRole("button", { name: "Start", exact: true }).click();
    await expect(unbound).toContainText("Running");
    expect(router.writes).toEqual(["restart", "stop", "start"].map((action) => ({
      method: "POST", path: "services/unbound/action", body: { action },
    })));
  });

  test("a failed action is reported and changes nothing", async ({ page }) => {
    const router = await mockRouter(page, "pfsense", { status: PFSENSE_STATUS, services: services() });
    router.failing.add("services/unbound/action");
    await openRouterTab(page, "pfsense", "Services");
    await rowWith(page, "unbound").getByRole("button", { name: "Stop" }).click();
    await expect(page.getByText(/Failed to stop unbound:.*router did not answer/)).toBeVisible();
    await expect(rowWith(page, "unbound")).toContainText("Running");
    await expect(rowWith(page, "unbound").getByRole("button", { name: "Stop" })).toBeEnabled();
  });

  test("a failed load is not shown as empty and can be retried", async ({ page }) => {
    const router = await mockRouter(page, "pfsense", { status: PFSENSE_STATUS, services: services() });
    router.failing.add("services");
    await openRouterTab(page, "pfsense", "Services");
    await expect(page.getByText(/router did not answer/)).toBeVisible();
    await expect(page.getByText("No services found")).toHaveCount(0);
    router.failing.delete("services");
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(rowWith(page, "unbound")).toBeVisible();
  });
});
