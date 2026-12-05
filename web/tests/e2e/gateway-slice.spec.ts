/**
 * Gateway DNS / DHCP / Port forwards against a real Controller and a real
 * Gateway API fixture (loopback mTLS, isolated apply engine). Run with
 * scripts/test-gateway-ui.sh; skipped otherwise.
 *
 * Every write is one change through the shared change workflow: Check
 * (dry run) → Apply… → Apply → the global banner → Confirm, Roll back, or
 * the Gateway rolls back by itself after the deadline.
 */
import { randomUUID } from "node:crypto";
import { expect, test, type Page, type TestInfo } from "@playwright/test";
import { login } from "../../e2e/fixtures";

const gatewayUrl = process.env.GATEWAY_E2E_URL;
const gatewayDir = process.env.GATEWAY_E2E_DIR;
const WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";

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
  await page.evaluate((k) => localStorage.removeItem(k), WINDOW_KEY);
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

const banner = (page: Page) => page.getByTestId("change-banner");

/** Dark and light screenshots of the current page (same switch as the theme toggle). */
async function shoot(page: Page, info: TestInfo, name: string) {
  for (const scheme of ["dark", "light"] as const) {
    await page.evaluate((s) => {
      document.documentElement.classList.toggle("dark", s === "dark");
      document.documentElement.classList.toggle("light", s === "light");
      try {
        localStorage.setItem("panoptikon-theme", s);
      } catch {}
    }, scheme);
    await page.waitForTimeout(400);
    await page.screenshot({ path: info.outputPath(`${name}-${scheme}.png`), fullPage: true, animations: "disabled" });
  }
  await page.evaluate(() => {
    document.documentElement.classList.replace("light", "dark");
    try {
      localStorage.setItem("panoptikon-theme", "dark");
    } catch {}
  });
}

/** Check (dry run) and open the Apply dialog; returns once the change is pending in the banner. */
async function checkAndApply(page: Page, expectDiff?: string) {
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("ready-callout")).toBeVisible({ timeout: 30_000 });
  if (expectDiff) await expect(page.getByTestId("gateway-diff")).toContainText(expectDiff);
  await page.getByTestId("apply-gateway-change").click();
  const dialog = page.getByTestId("apply-change-dialog");
  await expect(dialog).toContainText("5 min");
  await dialog.getByRole("button", { name: "Apply", exact: true }).click();
  await expect(dialog).toBeHidden({ timeout: 30_000 });
  await expect(banner(page)).toHaveAttribute("data-state", "pending");
}

async function confirm(page: Page) {
  const button = banner(page).getByRole("button", { name: "Confirm", exact: true });
  await expect(button).toBeEnabled({ timeout: 30_000 });
  await button.click();
  await expect(banner(page)).toHaveAttribute("data-state", "confirmed", { timeout: 30_000 });
}

/** Delete… on a detail page → Apply → Confirm → back on the list. */
async function deleteEntry(page: Page, listUrl: RegExp) {
  await page.getByRole("button", { name: "Delete…" }).click();
  const dialog = page.getByTestId("apply-change-dialog");
  await dialog.getByRole("button", { name: "Apply", exact: true }).click();
  await expect(banner(page)).toHaveAttribute("data-state", "pending");
  await confirm(page);
  await expect(page).toHaveURL(listUrl);
}

test("Gateway DNS: add, edit and delete a host override; split horizon carve-out from the redirect warning", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/dashboard/");
  // The Gateway group of the menu appears once /api/v1/modules reports the capabilities.
  await page.getByRole("link", { name: "DNS", exact: true }).click();
  await expect(page.getByRole("heading", { name: "DNS", level: 1 })).toBeVisible();
  await expect(page.getByTestId("host-row-alpha.example.test")).toBeVisible();
  await shoot(page, info, "dns-list");

  // Add
  const fqdn = "slice-ui.example.test";
  await page.getByTestId("add-dns-record").click();
  await expect(page.getByRole("heading", { name: "Add DNS record" })).toBeVisible();
  await page.locator("#dns-name").fill(fqdn);
  await page.locator("#dns-address").fill("10.99.0.60");
  await page.locator("#dns-description").fill("Slice UI");
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("check-duplicate")).toHaveAttribute("data-state", "ok");
  await expect(page.getByTestId("check-dry-run")).toHaveAttribute("data-state", /ok|warn/, { timeout: 30_000 });
  await shoot(page, info, "dns-add-checked");
  await checkAndApply(page, "10.99.0.60");
  await expect(banner(page)).toContainText(`Host override added: ${fqdn}`);
  await expect(banner(page).getByTestId("change-countdown")).toHaveText(/^[45]:\d\d$/);
  await shoot(page, info, "gateway-banner-pending");
  await confirm(page);
  // Confirmed: the record page opens; the value survives a reload.
  await expect(page).toHaveURL(/\/gateway\/dns\/record\/\?kind=host&name=slice-ui\.example\.test/);
  await page.reload();
  await expect(page.getByTestId("record-settings")).toContainText("10.99.0.60");
  await shoot(page, info, "dns-record-overview");

  // Edit
  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#dns-address").fill("10.99.0.61");
  await checkAndApply(page, "10.99.0.61");
  await confirm(page);
  await page.reload();
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(page.getByTestId("record-settings")).toContainText("10.99.0.61");
  await page.getByRole("tab", { name: "History" }).click();
  await expect(page.getByTestId("entry-history")).toContainText("10.99.0.61");

  // Redirect zone, then a name inside it → warning → one-click carve-out.
  const zone = "split-slice.example.test";
  await page.goto("/gateway/dns/new/?kind=redirect");
  await page.locator("#dns-name").fill(zone);
  await page.locator("#dns-address").fill("10.99.0.62");
  await checkAndApply(page, "10.99.0.62");
  await confirm(page);
  await page.goto("/gateway/dns/new/");
  await page.locator("#dns-name").fill(`app.${zone}`);
  await page.locator("#dns-address").fill("10.99.0.63");
  const warning = page.getByTestId("redirect-warning");
  await expect(warning).toContainText(`inside redirect zone ${zone}`);
  await shoot(page, info, "dns-redirect-warning");
  await warning.getByRole("button", { name: "Make it a carve-out with this address" }).click();
  await expect(page.getByRole("radio", { name: "Carve-out" })).toHaveAttribute("aria-checked", "true");
  await expect(warning).toHaveCount(0);
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("check-parent")).toContainText(zone);
  await checkAndApply(page, "10.99.0.63");
  await expect(banner(page)).toContainText(`Carve-out added: app.${zone}`);
  await confirm(page);
  await page.goto("/gateway/dns/?tab=zones");
  await expect(page.getByTestId(`zone-row-${zone}`)).toContainText("Redirect zone");
  await expect(page.getByTestId(`zone-row-app.${zone}`)).toContainText("Carve-out");
  await expect(page.getByTestId(`zone-row-app.${zone}`)).toContainText("10.99.0.63");
  await page.getByLabel("Name to resolve").fill(`app.${zone}`);
  await expect(page.getByTestId("resolver-answer")).toContainText("10.99.0.63");
  await shoot(page, info, "dns-zones");

  // Delete the carve-out, the zone and the host override.
  for (const href of [`/gateway/dns/record/?kind=zone&name=app.${zone}`, `/gateway/dns/record/?kind=zone&name=${zone}`]) {
    await page.goto(href);
    await deleteEntry(page, /\/gateway\/dns\/\?tab=zones/);
  }
  await page.goto(`/gateway/dns/record/?kind=host&name=${fqdn}`);
  await deleteEntry(page, /\/gateway\/dns\/$/);
  await page.reload();
  await expect(page.getByTestId("host-row-alpha.example.test")).toBeVisible();
  await expect(page.getByTestId(`host-row-${fqdn}`)).toHaveCount(0);
  await page.goto("/gateway/dns/?tab=zones");
  await expect(page.getByTestId(`zone-row-${zone}`)).toHaveCount(0);
});

test("Gateway DHCP: reserve a lease, reject a duplicate address, auto-rollback after the deadline", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/gateway/dhcp/");
  await expect(page.getByRole("heading", { name: "DHCP", level: 1 })).toBeVisible();
  const lease = page.getByTestId("lease-row-02:00:00:00:00:55");
  await expect(lease).toContainText("e2e-phone");
  await shoot(page, info, "dhcp-leases");

  await lease.getByRole("link", { name: "Reserve 10.99.0.155" }).click();
  await expect(page.getByRole("heading", { name: "Add reservation" })).toBeVisible();
  await expect(page.locator("#res-mac")).toHaveValue("02:00:00:00:00:55");
  await expect(page.getByTestId("res-ip-warning")).toContainText("Inside the dynamic pool");
  await page.locator("#res-ip").fill("10.99.0.10");
  await expect(page.getByTestId("res-ip-error")).toContainText("Already reserved");
  await expect(page.getByTestId("apply-gateway-change")).toBeDisabled();
  await shoot(page, info, "dhcp-duplicate-ip");
  await page.locator("#res-ip").fill("10.99.0.44");
  await expect(page.getByTestId("res-ip-warning")).toHaveCount(0);
  await page.locator("#res-description").fill("Slice reservation");
  await checkAndApply(page, "10.99.0.44");
  await confirm(page);
  await expect(page).toHaveURL(/\/gateway\/dhcp\/reservation\/\?mac=02%3A00%3A00%3A00%3A00%3A55/);
  await page.reload();
  await expect(page.getByTestId("reservation-settings")).toContainText("Slice reservation");
  await shoot(page, info, "dhcp-reservation");

  // A 10-second window (automation hook) and no Confirm: the Gateway restores the previous generation.
  await page.evaluate((k) => localStorage.setItem(k, "10"), WINDOW_KEY);
  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#res-hostname").fill("slice-expiring");
  await checkAndApply(page, "slice-expiring");
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(page.getByTestId("reservation-settings")).toContainText("slice-expiring");
  await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 40_000 });
  await expect(banner(page)).toContainText("rolled back automatically");
  await expect(banner(page).getByTestId("change-result")).toContainText("Not confirmed in time");
  await expect(page.getByTestId("reservation-settings")).not.toContainText("slice-expiring");
  await shoot(page, info, "dhcp-after-auto-rollback");
  await page.reload();
  await expect(page.getByTestId("reservation-settings")).not.toContainText("slice-expiring");
  await page.evaluate((k) => localStorage.removeItem(k), WINDOW_KEY);

  await deleteEntry(page, /\/gateway\/dhcp\/\?tab=reservations/);
  await page.reload();
  await expect(page.getByTestId("reservation-row-aa:bb:cc:00:00:01")).toBeVisible();
  await expect(page.getByTestId("reservation-row-02:00:00:00:00:55")).toHaveCount(0);
});

test("Gateway port forwards: add, edit with manual rollback, delete; outbound static-port mapping", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/gateway/port-forwards/");
  await expect(page.getByRole("heading", { name: "Port forwards", level: 1 })).toBeVisible();
  await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible();
  await shoot(page, info, "port-forwards");

  await page.getByTestId("add-port-forward").click();
  await page.getByRole("radio", { name: "UDP" }).click();
  await page.locator("#pf-wan-port").fill("55123");
  await page.locator("#pf-target").fill("10.99.0.44");
  await page.locator("#pf-target-port").fill("55000");
  await page.locator("#pf-description").fill("Slice forward");
  await checkAndApply(page, "55123");
  await shoot(page, info, "port-forward-pending");
  await confirm(page);
  await expect(page).toHaveURL(/\/gateway\/port-forwards\/rule\/\?id=udp-55123/);
  await page.reload();
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.44:55000");

  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#pf-target-port").fill("55001");
  await checkAndApply(page, "55001");
  await banner(page).getByRole("button", { name: "Roll back", exact: true }).click();
  await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 30_000 });
  await expect(banner(page)).toContainText("rolled back manually");
  await page.reload();
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.44:55000");

  await deleteEntry(page, /\/gateway\/port-forwards\/$/);
  await page.reload();
  await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible();
  await expect(page.getByTestId("forward-row-udp-55123")).toHaveCount(0);

  // Outbound NAT: a static-port mapping.
  await page.goto("/gateway/port-forwards/new/?type=outbound");
  await page.locator("#ob-source").fill("10.99.0.44");
  await page.locator("#ob-port").fill("51820");
  await page.locator("#ob-description").fill("Slice static port");
  await checkAndApply(page, "51820");
  await confirm(page);
  await expect(page).toHaveURL(/tab=outbound/);
  await page.reload();
  const mapping = page.getByTestId("outbound-row-10.99.0.44/32/udp:51820");
  await expect(mapping).toContainText("static");
  await shoot(page, info, "outbound-nat");
  await mapping.getByRole("button", { name: /^Delete / }).click();
  await page.getByTestId("apply-change-dialog").getByRole("button", { name: "Apply", exact: true }).click();
  await confirm(page);
  await page.reload();
  await expect(mapping).toHaveCount(0);
});
