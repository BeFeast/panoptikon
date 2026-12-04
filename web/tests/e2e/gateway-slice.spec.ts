import { randomUUID } from "node:crypto";
import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test";
import { login } from "../../e2e/fixtures";

const gatewayUrl = process.env.GATEWAY_E2E_URL;
const gatewayDir = process.env.GATEWAY_E2E_DIR;

test.skip(!gatewayUrl || !gatewayDir, "Run with scripts/test-gateway-ui.sh and the Gateway API fixture.");

test.beforeEach(async ({ page }) => {
  await login(page);
  const settings = await page.request.patch("/api/v1/settings", {
    data: {
      gateway_api_url: gatewayUrl,
      gateway_api_client_cert_path: `${gatewayDir}/client/client.crt`,
      gateway_api_client_key_path: `${gatewayDir}/client/client.key`,
      gateway_api_ca_cert_path: `${gatewayDir}/client/ca.crt`,
    },
  });
  expect(settings.ok(), await settings.text()).toBeTruthy();
  await page.reload();
});

test.afterEach(async ({ page }, info) => {
  if (info.status === info.expectedStatus) return;
  // Release the shared fixture's apply lock if an assertion failed mid-change.
  const changes = await page.request.get("/api/v1/gateway/changes?limit=1");
  const pending = changes.headers()["x-panoptikon-pending"];
  if (pending) {
    await page.request.post(`/api/v1/gateway/changes/${encodeURIComponent(pending)}/rollback`, {
      headers: { "Idempotency-Key": randomUUID(), "Content-Type": "application/json" },
    });
  }
});

const pendingBanner = (page: Page) => page.getByTestId("gw-pending-banner");
const outcome = (page: Page) => page.getByTestId("gw-change-outcome");
const save = (page: Page) => page.getByRole("button", { name: "Save to draft" }).click();

async function screenshot(page: Page, info: TestInfo, name: string) {
  await page.screenshot({ path: info.outputPath(`${name}.png`), animations: "disabled" });
}

async function reviewAndApply(page: Page, expectedDiff: string, beforeApply?: () => Promise<void>) {
  await page.getByRole("button", { name: "Review changes" }).click();
  const dialog = page.getByRole("dialog", { name: "Review Gateway changes" });
  await expect(dialog.getByRole("region", { name: "Desired state diff" })).toContainText(expectedDiff);
  await beforeApply?.();
  await dialog.getByRole("button", { name: "Apply changes" }).click();
  await expect(pendingBanner(page).getByRole("timer")).toBeVisible();
}

async function confirmAndReload(page: Page) {
  await pendingBanner(page).getByRole("button", { name: "Confirm", exact: true }).click();
  await expect(outcome(page)).toContainText("Gateway change confirmed");
  await page.reload();
}

async function stageDeletion(page: Page, row: Locator) {
  await row.getByRole("button", { name: /^Delete / }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Stage deletion" }).click();
}

async function openModule(page: Page, name: string) {
  await page.getByRole("link", { name, exact: true }).click();
  await expect(page.getByRole("heading", { name, exact: true, level: 1 })).toBeVisible();
}

test("Gateway DNS stages and persists host overrides and all split horizon zone types", async ({ page }, info) => {
  test.setTimeout(90_000);
  await openModule(page, "DNS");
  const fqdn = "slice-ui.example.test";
  const host = page.getByTestId(`host-row-${fqdn}`);
  await page.getByTestId("add-host-override").click();
  await page.getByLabel("Host", { exact: true }).fill("slice-ui");
  await page.getByLabel("Domain", { exact: true }).fill("example.test");
  await page.getByLabel("IP addresses").fill("192.0.2.60");
  await save(page);
  await expect(host).toHaveCount(0);
  await reviewAndApply(page, "192.0.2.60", () => screenshot(page, info, "dns-review"));
  await page.goto("/dashboard/");
  await expect(page.getByRole("link", { name: "Gateway Available" })).toHaveAttribute("href", /\/gateway\/dns\/?$/);
  await expect(pendingBanner(page).getByRole("timer")).toBeVisible();
  await pendingBanner(page).getByText("Apply steps").click();
  await expect(pendingBanner(page).getByRole("list", { name: "Apply steps" })).toContainText("render · succeeded");
  await screenshot(page, info, "gateway-global-confirm");
  await confirmAndReload(page);
  await openModule(page, "DNS");
  await expect(host).toContainText("192.0.2.60");

  await host.getByRole("button", { name: /^Edit / }).click();
  await page.getByLabel("IP addresses").fill("192.0.2.61");
  await save(page);
  await page.getByRole("tab", { name: "Zones" }).click();
  const zone = "split-slice.example.test";
  for (const [name, type, ips] of [
    [zone, "Redirect zone", "192.0.2.62"],
    [`public.${zone}`, "Carve out", ""],
    ["single-slice.example.test", "Single name", "192.0.2.63"],
  ]) {
    await page.getByTestId("add-zone").click();
    await page.getByLabel("Zone name").fill(name);
    await page.getByRole("combobox", { name: "Zone type" }).click();
    await page.getByRole("option", { name: type, exact: true }).click();
    await page.getByLabel(/IPv4 addresses/).fill(ips);
    await save(page);
  }
  await reviewAndApply(page, "192.0.2.61");
  await confirmAndReload(page);
  const zoneRow = page.getByTestId(`zone-row-${zone}`);
  const carveOut = page.getByTestId(`zone-row-public.${zone}`);
  const singleName = page.getByTestId("zone-row-single-slice.example.test");
  await expect(zoneRow).toContainText("192.0.2.62");
  await expect(carveOut).toContainText("upstream");
  await expect(singleName).toContainText("192.0.2.63");
  await screenshot(page, info, "dns-zones-reloaded");
  await zoneRow.getByRole("button", { name: /^Edit / }).click();
  await page.getByLabel("IPv4 addresses").fill("192.0.2.64");
  await save(page);
  await reviewAndApply(page, "192.0.2.64");
  await confirmAndReload(page);
  await expect(zoneRow).toContainText("192.0.2.64");

  await stageDeletion(page, carveOut);
  await stageDeletion(page, singleName);
  await stageDeletion(page, zoneRow);
  await page.getByRole("tab", { name: "Host overrides" }).click();
  await expect(host).toContainText("192.0.2.61");
  await stageDeletion(page, host);
  await reviewAndApply(page, "192.0.2.64");
  await confirmAndReload(page);
  await expect(page.getByTestId("host-row-alpha.example.test")).toBeVisible();
  await expect(host).toHaveCount(0);
  await page.getByRole("tab", { name: "Zones" }).click();
  await expect(page.getByText("No zones", { exact: true })).toBeVisible();
  await expect(zoneRow.or(carveOut).or(singleName)).toHaveCount(0);
});

test("Gateway DHCP reads leases, validates reservations, confirms edits and rolls back an expired edit", async ({ page }, info) => {
  test.setTimeout(90_000);
  await openModule(page, "DHCP");
  const reservation = page.getByTestId("reservation-row-02:00:00:00:00:55");
  await expect(page.getByTestId("reservation-row-aa:bb:cc:00:00:01")).toBeVisible();
  await page.getByRole("tab", { name: /^Leases/ }).click();
  const lease = page.getByTestId("lease-row-02:00:00:00:00:55");
  await expect(lease).toContainText("e2e-phone");
  await lease.getByRole("button", { name: "Reserve 10.99.0.155" }).click();
  await expect(page.getByTestId("res-ip-warning")).toContainText("Inside the dynamic pool");
  await page.getByLabel("IP address").fill("10.99.0.10");
  await save(page);
  await expect(page.getByTestId("res-ip-error")).toContainText("Already reserved");
  await screenshot(page, info, "dhcp-duplicate-ip");
  await page.getByLabel("IP address").fill("10.99.0.44");
  await expect(page.getByTestId("res-ip-warning")).toHaveCount(0);
  await page.getByLabel("Description").fill("Slice reservation");
  await save(page);
  await reviewAndApply(page, "10.99.0.44");
  await confirmAndReload(page);
  await page.getByRole("tab", { name: /^Reservations/ }).click();
  await expect(reservation).toContainText("Slice reservation");

  await reservation.getByRole("button", { name: /^Edit / }).click();
  await page.getByLabel("Hostname").fill("slice-confirmed");
  await save(page);
  await reviewAndApply(page, "slice-confirmed");
  await confirmAndReload(page);
  await expect(reservation).toContainText("slice-confirmed");
  await screenshot(page, info, "dhcp-reservation-reloaded");

  await page.getByLabel("Confirm within").click();
  await page.getByRole("option", { name: "10 seconds" }).click();
  await reservation.getByRole("button", { name: /^Edit / }).click();
  await page.getByLabel("Hostname").fill("slice-expiring");
  await save(page);
  await reviewAndApply(page, "slice-expiring");
  await expect(reservation).toContainText("slice-expiring");
  await screenshot(page, info, "dhcp-before-auto-rollback");
  await expect(outcome(page)).toContainText("Gateway change rolled back", { timeout: 18_000 });
  await expect(reservation).toContainText("slice-confirmed");
  await screenshot(page, info, "dhcp-after-auto-rollback");
  await page.reload();
  await expect(reservation).toContainText("slice-confirmed");

  await stageDeletion(page, reservation);
  await reviewAndApply(page, "slice-confirmed");
  await confirmAndReload(page);
  await expect(page.getByTestId("reservation-row-aa:bb:cc:00:00:01")).toBeVisible();
  await expect(reservation).toHaveCount(0);
});

test("Gateway port forwards save the protocol and mapping and support manual rollback", async ({ page }, info) => {
  test.setTimeout(90_000);
  await openModule(page, "Port forwards");
  const forward = page.getByTestId("forward-row-udp-55123");
  await page.getByTestId("add-port-forward").click();
  await page.getByRole("combobox", { name: "Protocol" }).click();
  await page.getByRole("option", { name: "UDP", exact: true }).click();
  await page.getByLabel("External port").fill("55123");
  await page.getByLabel("Target IP").fill("10.99.0.44");
  await page.getByLabel("Target port").fill("55000");
  await page.getByLabel("Description").fill("Slice forward");
  await save(page);
  await reviewAndApply(page, "55123");
  await confirmAndReload(page);
  await expect(forward).toContainText("Slice forward");
  await expect(forward).toContainText("55000");

  await forward.getByRole("button", { name: /^Edit / }).click();
  await page.getByLabel("Target port").fill("55001");
  await save(page);
  await reviewAndApply(page, "55001");
  await confirmAndReload(page);
  await expect(forward).toContainText("55001");
  await screenshot(page, info, "port-forward-reloaded");

  await stageDeletion(page, forward);
  await reviewAndApply(page, "55123");
  await pendingBanner(page).getByRole("button", { name: "Rollback", exact: true }).click();
  await expect(outcome(page)).toContainText("Gateway change rolled back");
  await page.reload();
  await expect(forward).toContainText("55001");
  await stageDeletion(page, forward);
  await reviewAndApply(page, "55123");
  await confirmAndReload(page);
  await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible();
  await expect(forward).toHaveCount(0);
});
