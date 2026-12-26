import { test, expect, login } from "../../e2e/fixtures";
import { PRINTER, gatewayData, ingressHosts, mockGateway, randomDocMac, type CatalogDeviceRef } from "../../e2e/catalog-fixture";
import type { Alert, AlertCounts, Device } from "../../src/lib/types";
import type { Page, Route } from "@playwright/test";

/**
 * Network → Devices / Services catalog: the Controller device list merged
 * with the Gateway (mocked at the Controller proxy), owner and tags saved
 * in the Controller, and Reserve IP through the Gateway change workflow.
 */

interface Created extends CatalogDeviceRef {
  id: string;
  name: string;
}

async function createDevice(page: Page, address?: string): Promise<Created> {
  const mac = randomDocMac();
  const existing = await page.request.get("/api/v1/devices");
  const used = new Set((await existing.json() as Device[]).flatMap((d) => d.ips));
  const ip = address ?? Array.from({ length: 175 }, (_, i) => `192.0.2.${30 + i}`).find((candidate) => !used.has(candidate) && candidate !== PRINTER.ip);
  if (!ip) throw new Error("No free address for catalog fixture.");
  const name = `catalog-${mac.slice(-2)}-${Date.now() % 100000}`;
  const r = await page.request.post("/api/v1/devices", { data: { mac, ip, name, hostname: name } });
  expect(r.status(), await r.text()).toBe(201);
  const body = await r.json();
  return { id: body.id, mac, ip, name };
}

async function isolate(page: Page, dev: CatalogDeviceRef) {
  await page.route("**/api/v1/caddy/proxy-hosts", (r: Route) =>
    r.request().method() === "GET" ? r.fulfill({ json: ingressHosts(dev) }) : r.fallback(),
  );
  // Other specs may hold the Controller's own change slot; this spec only uses the Gateway's.
  await page.route("**/api/v1/changes/pending", (r: Route) =>
    r.fulfill({ json: { change: null, server_time: new Date().toISOString() } }),
  );
}

function splitTagsForTest(tags: string | null | undefined): string[] {
  return (tags ?? "").split(",").map((t) => t.trim()).filter(Boolean);
}

/** Serve the Controller device list with `edit` applied to the spec's device. */
async function patchDeviceList(page: Page, id: string, edit: (d: Device) => Partial<Device>) {
  await page.route("**/api/v1/devices", async (r) => {
    if (r.request().method() !== "GET") return r.fallback();
    const response = await r.fetch();
    const devices: Device[] = await response.json();
    await r.fulfill({ response, json: devices.map((d) => (d.id === id ? { ...d, ...edit(d) } : d)) });
  });
}

/** The scanner last saw the device on its IP at `seen`. */
function seenAt(dev: CatalogDeviceRef, seen: string) {
  return (d: Device): Partial<Device> => ({ last_seen_at: seen, is_online: false, ip_seen_at: { ...d.ip_seen_at, [dev.ip]: seen } });
}

/** Gateway leases: only the given ones plus the printer's. */
async function routeLeases(page: Page, dev: CatalogDeviceRef, leases: () => object[]) {
  const printer = gatewayData(dev).leases[1];
  await page.route("**/api/v1/gateway/dhcp/leases", (r) => r.fulfill({ json: { leases: [...leases(), printer] } }));
}

async function setTheme(page: Page, theme: "dark" | "light") {
  await page.evaluate((t) => {
    localStorage.setItem("panoptikon-theme", t);
    document.documentElement.classList.toggle("light", t === "light");
    document.documentElement.classList.toggle("dark", t === "dark");
  }, theme);
}

test.describe("Network catalog", () => {
  // Each test creates a device, mocks the Gateway and walks several pages.
  test.describe.configure({ timeout: 90_000 });

  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 1000 });
    await login(page);
  });

  test("devices list merges Controller and Gateway sources and filters", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto("/network/devices/");
    await expect(page.getByRole("heading", { name: "Devices", level: 1 })).toBeVisible();

    const row = page.getByTestId("catalog-row").filter({ hasText: dev.name });
    await expect(row).toHaveCount(1, { timeout: 15000 });
    // One row per device: scanner record + lease + DNS name, merged by MAC / IP.
    await expect(row.getByTestId("device-sources")).toContainText("lease");
    await expect(row.getByTestId("device-sources")).toContainText("DNS");
    await expect(row.getByTestId("device-sources")).toContainText("scan");
    await expect(row.getByTestId("device-online")).toHaveAttribute("data-state", "online");
    await expect(row).toContainText("new");

    // The printer exists only on the Gateway; its names disagree.
    const printer = page.getByTestId("catalog-row").filter({ hasText: PRINTER.reserved });
    await expect(printer).toHaveCount(1);
    await expect(printer.getByTestId("device-sources")).toContainText("DHCP res");

    await page.getByTestId("chip-conflict").click();
    await expect(page).toHaveURL(/f=conflict/);
    await expect(page.getByTestId("catalog-row").filter({ hasText: PRINTER.reserved })).toHaveCount(1);
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toHaveCount(0);

    await page.getByTestId("chip-all").click();
    await page.getByTestId("filter-source").selectOption("res");
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toHaveCount(0);
    await expect(page.getByTestId("catalog-row").filter({ hasText: PRINTER.reserved })).toHaveCount(1);
    await page.getByTestId("filter-source").selectOption("");

    await page.getByTestId("catalog-search").fill(dev.mac);
    await expect(page.getByTestId("catalog-row")).toHaveCount(1);
    await expect(page.getByTestId("catalog-row").first()).toContainText(dev.name);
    await page.getByTestId("catalog-search").fill("");

    await page.getByTestId("chip-new").click();
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toHaveCount(1);
    await page.getByTestId("chip-all").click();
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/catalog-devices-dark.png", fullPage: true });
    await setTheme(page, "light");
    await expect(page.getByRole("heading", { name: "Devices", level: 1 })).toHaveCSS("color", "rgb(10, 22, 48)");
    await page.screenshot({ path: "tests/screenshots/catalog-devices-light.png", fullPage: true });
  });

  test("device page tabs; owner and tags save, reload and filter", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto(`/network/devices/detail/?id=${dev.id}`);
    await expect(page.getByTestId("page-title")).toHaveText(dev.name, { timeout: 15000 });
    await expect(page.getByTestId("device-subtitle")).toContainText(dev.mac);
    await expect(page.getByTestId("device-identity")).toContainText(`catalog-nas.home.test`);
    await page.screenshot({ path: "tests/screenshots/catalog-device-overview-dark.png", fullPage: true });

    await page.getByRole("tab", { name: "Network" }).click();
    await expect(page).toHaveURL(/tab=network/);
    await expect(page.getByTestId("device-lease")).toContainText("catalog-e2e");
    await expect(page.getByTestId("device-dns-names")).toContainText("catalog-nas.home.test");
    await expect(page.getByTestId("device-exposure")).toContainText("tcp 8443");

    await page.getByRole("tab", { name: /Services/ }).click();
    await expect(page.getByTestId("device-service")).toHaveCount(3);
    await expect(page.getByTestId("device-services")).toContainText("Catalog web");
    await expect(page.getByRole("link", { name: "photos.example.com" })).toHaveAttribute("href", /\/caddy\/host\/\?id=cat-ing-1/);

    await page.getByRole("tab", { name: /Alerts/ }).click();
    await expect(page.getByTestId("device-alerts")).toBeVisible();
    await page.getByRole("tab", { name: "History" }).click();
    await expect(page.getByTestId("device-history")).toContainText("first seen");

    // Owner & tags: Controller only, saved at once.
    await page.getByRole("tab", { name: "Overview" }).click();
    const owner = `Owner ${dev.mac.slice(-2)}`;
    await page.locator("#dev-owner").fill(owner);
    await page.locator("#dev-tags").fill("Server, media");
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller")).toBeVisible();
    await page.reload();
    await expect(page.locator("#dev-owner")).toHaveValue(owner, { timeout: 15000 });
    await expect(page.locator("#dev-tags")).toHaveValue("server, media");
    await expect(page.getByTestId("owner-tags")).toContainText("server");

    await page.goto("/network/devices/");
    await page.getByTestId("filter-owner").selectOption(owner);
    await expect(page.getByTestId("catalog-row")).toHaveCount(1, { timeout: 15000 });
    await expect(page.getByTestId("catalog-owner").first()).toHaveText(owner);
    await page.getByTestId("filter-tag").selectOption("media");
    await expect(page.getByTestId("catalog-row")).toHaveCount(1);
    await page.goto(`/network/devices/detail/?id=${dev.id}`);
    await setTheme(page, "light");
    await expect(page.getByTestId("page-title")).toHaveText(dev.name, { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/catalog-device-overview-light.png", fullPage: true });
  });

  const openAlerts = (page: Page) => page.getByTestId("device-state").locator("dt", { hasText: "Open alerts" }).locator("+ dd");

  /** Alerts of the device: the list the server sends and the numbers over all of them. */
  async function openDeviceWithAlerts(page: Page, list: Partial<Alert>[], counts: AlertCounts | null) {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    const ofDevice = (r: Route) => new URL(r.request().url()).searchParams.get("device_id") === dev.id;
    const alerts = list.map((a, n) => ({
      id: `e2e-${n}`, type: "device_offline", device_id: dev.id, agent_id: null, message: `E2E alert ${n}`, details: null, is_read: false,
      severity: "WARNING", acknowledged_at: null, acknowledged_by: null, created_at: "2026-12-04T10:00:00Z", resolved_at: null, ...a,
    })) satisfies Alert[];
    await page.route("**/api/v1/alerts?*", (r) => (ofDevice(r) ? r.fulfill({ json: alerts }) : r.fallback()));
    await page.route(/\/api\/v1\/alerts\/counts/, (r) =>
      !ofDevice(r) ? r.fallback() : counts ? r.fulfill({ json: counts }) : r.fulfill({ status: 500, json: { error: "e2e" } }));
    await page.goto(`/network/devices/detail/?id=${dev.id}`);
    await expect(page.getByTestId("page-title")).toHaveText(dev.name, { timeout: 15000 });
  }

  test("device page: a solved alert is not open", async ({ page }) => {
    const over = "2026-12-04T11:00:00Z";
    await openDeviceWithAlerts(
      page,
      [
        { is_read: true },
        { severity: "CRITICAL", resolved_at: over },
        { type: "device_online", severity: "INFO" },
        { severity: "CRITICAL", acknowledged_at: over },
      ],
      { total: 4, critical: 0, warning: 1, info: 1, solved: 1, acknowledged: 1 },
    );
    await expect(openAlerts(page)).toHaveText("1");
    await page.getByRole("tab", { name: "Alerts (1)", exact: true }).click();
    await expect(page.getByTestId("device-alert-state")).toHaveText(["open, read", "solved", "unread", "acknowledged"]);
    await expect(page.getByTestId("device-alerts-limited")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/device-alerts-solved.png", fullPage: true });
  });

  test("device page: open alerts are counted beyond the list, and the cut is named", async ({ page }) => {
    await openDeviceWithAlerts(page, Array.from({ length: 200 }, () => ({})), {
      total: 1578, critical: 3, warning: 900, info: 600, solved: 70, acknowledged: 5,
    });
    await expect(openAlerts(page)).toHaveText("903");
    await page.getByRole("tab", { name: "Alerts (903)", exact: true }).click();
    await expect(page.getByTestId("device-alert")).toHaveCount(200);
    await expect(page.getByTestId("device-alerts-limited")).toHaveText("1578 total, the list shows the latest 200:");
    await page.screenshot({ path: "tests/screenshots/device-alerts-limited.png" });
  });

  test("device page: a number that the server did not give is not shown as zero", async ({ page }) => {
    await openDeviceWithAlerts(page, [{}], null);
    await expect(openAlerts(page)).toHaveText("—");
    await page.getByRole("tab", { name: "Alerts", exact: true }).click();
    await expect(page.getByTestId("device-alert")).toHaveCount(1);
  });

  test("Reserve IP opens the Gateway change flow and confirms", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.getByTestId("device-reservation")).toBeVisible({ timeout: 15000 });
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip);
    await page.locator("#res-host").fill("catalog-box");
    await page.getByTestId("reserve-ip").click();

    const dialog = page.getByTestId("gateway-apply-dialog");
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText(`Reserve ${dev.ip} for ${dev.name}`);
    await expect(dialog).toContainText(`${dev.mac} → ${dev.ip}`);
    await expect(dialog).toContainText("dnsmasq");
    await expect(dialog).toContainText("5 min");
    await page.screenshot({ path: "tests/screenshots/catalog-reserve-dialog-dark.png", fullPage: true });
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();

    const banner = page.getByTestId("change-banner");
    await expect(banner).toHaveAttribute("data-state", "pending", { timeout: 15000 });
    await expect(banner).toContainText("Gateway");
    await expect(page.getByTestId("change-countdown")).toHaveText(/^[45]:\d\d$/);
    await expect(dialog).toBeHidden();
    expect(gw.submits).toHaveLength(1);
    const sent = gw.submits[0];
    expect(sent.headers["if-match"]).toBe('"gen-7"');
    expect(sent.headers["idempotency-key"]).toMatch(/^[A-Za-z0-9][A-Za-z0-9._~-]{15,127}$/);
    expect(sent.body.operation).toBe("apply_desired_state");
    expect(sent.body.confirm_timeout_seconds).toBe(300);
    expect(sent.body.state.dhcp.reservations).toContainEqual(expect.objectContaining({ mac: dev.mac, ip: dev.ip, hostname: "catalog-box" }));
    await page.screenshot({ path: "tests/screenshots/catalog-reserve-pending-dark.png", fullPage: true });
    await setTheme(page, "light");
    await page.screenshot({ path: "tests/screenshots/catalog-reserve-pending-light.png", fullPage: true });

    await banner.getByRole("button", { name: "Confirm", exact: true }).click();
    await expect(banner).toHaveAttribute("data-state", "confirmed", { timeout: 15000 });
    expect(gw.decisions).toEqual([expect.objectContaining({ id: "gwc-e2e-1", decision: "confirm" })]);
    // The confirmed reservation shows up on the device.
    await expect(page.getByTestId("device-reservation")).toContainText("catalog-box", { timeout: 15000 });
  });

  test("address choice excludes expired leases and stale scans for both actions", async ({ page }) => {
    const dev = await createDevice(page);
    const current = "198.51.100.21";
    const expired = "198.51.100.22";
    const stale = "198.51.100.23";
    await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    await page.route("**/api/v1/gateway/dhcp/leases", (r) => r.fulfill({
      json: { leases: [lease, { ...lease, ip: current }, { ...lease, ip: expired, expires: 1 }] },
    }));
    await page.route("**/api/v1/devices", async (r) => {
      const response = await r.fetch();
      const devices: Device[] = await response.json();
      await r.fulfill({ response, json: devices.map((d) => d.id === dev.id ? {
        ...d, ips: [...d.ips, stale],
        ip_seen_at: { ...d.ip_seen_at, [stale]: "2000-01-01T00:00:00Z" },
      } : d) });
    });
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    const choice = page.getByTestId("catalog-address-dialog");
    const diff = page.getByTestId("gateway-apply-dialog");
    for (const action of ["reserve-ip", "add-dns"]) {
      // Wait for both lease candidates to reach the tab before opening the form.
      await expect(page.getByTestId(action)).toBeEnabled();
      await expect(page.locator("#res-ip")).toHaveCount(0);
      await page.getByTestId(action).click();
      const addresses = choice.getByLabel("IP address");
      await expect(addresses).toHaveValue("");
      await expect(addresses.locator("option")).toHaveText([
        "Select an address", dev.ip, current, ...(action === "reserve-ip" ? ["Enter another address"] : []),
      ]);
      const review = choice.getByRole("button", { name: "Review change" });
      await expect(review).toBeDisabled();
      await page.screenshot({ path: `tests/screenshots/catalog-address-${action}.png` });
      await addresses.selectOption(current);
      await review.click();
      await expect(diff).toContainText(current);
      await diff.getByRole("button", { name: "Cancel" }).click();
    }
  });

  test("reopening Apply requires acknowledging the lease warning again", async ({ page }, info) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    const lease = gatewayData(dev).leases[0];
    let holder = dev.mac;
    await page.route("**/api/v1/gateway/dhcp/leases", (r) =>
      r.fulfill({ json: { leases: [{ ...lease, mac: holder, online: false }] } }),
    );

    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    const reserve = page.getByTestId("reserve-ip");
    await expect(reserve).toBeVisible();
    holder = randomDocMac();
    await reserve.click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    const warning = dialog.getByTestId("gateway-lease-warning");
    const acknowledgment = dialog.getByRole("checkbox", { name: "Apply anyway" });
    const apply = dialog.getByRole("button", { name: "Apply", exact: true });
    await expect(warning).toContainText(holder);
    await acknowledgment.check();
    await expect(apply).toBeEnabled();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();

    // Apply stays clickable (it re-reads the leases), but without a fresh
    // "Apply anyway" for this opening nothing is submitted.
    let submitted = 0;
    page.on("request", (r) => {
      if (r.method() === "POST" && /\/api\/v1\/gateway\/changes(\?|$)/.test(r.url())) submitted += 1;
    });
    await reserve.click();
    await expect(warning).toContainText(holder);
    await expect(acknowledgment).not.toBeChecked();
    await page.screenshot({ path: info.outputPath("catalog-lease-warning-reopened.png") });
    await apply.click();
    await expect(dialog).toBeVisible();
    await expect(warning).toContainText(holder);
    await expect(acknowledgment).not.toBeChecked();
    expect(submitted).toBe(0);
  });

  test("Apply rechecks lease ownership, requires acknowledgment and reuses the plan key", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    const lease = gatewayData(dev).leases[0];
    let holder = dev.mac;
    let firstKey = "";
    await page.route("**/api/v1/gateway/dhcp/leases", (r) =>
      r.fulfill({ json: { leases: [{ ...lease, mac: holder, online: false }] } }),
    );
    await page.route("**/api/v1/gateway/changes", (r) => {
      if (r.request().method() !== "POST" || firstKey) return r.fallback();
      firstKey = r.request().headers()["idempotency-key"];
      return r.fulfill({ status: 504, json: { code: "timeout", message: "Gateway submission timed out." } });
    });

    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await page.getByTestId("reserve-ip").click();
    const diff = page.getByTestId("gateway-apply-dialog");
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    holder = randomDocMac();
    await apply.click();
    const warning = diff.getByTestId("gateway-lease-warning");
    await expect(warning).toContainText(`${dev.ip} is currently leased to MAC ${holder}`);
    // Apply stays clickable (each click re-reads the leases), but needs the acknowledgment.
    await expect(apply).toBeEnabled();
    await apply.click();
    await expect(warning).toContainText(holder);
    expect(firstKey).toBe("");
    expect(gw.submits).toHaveLength(0);
    await page.screenshot({ path: "tests/screenshots/catalog-lease-warning.png" });
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    holder = randomDocMac();
    await apply.click();
    await expect(warning).toContainText(holder);
    // A changed warning set clears the earlier acknowledgment.
    await expect(diff.getByRole("checkbox", { name: "Apply anyway" })).not.toBeChecked();
    expect(gw.submits).toHaveLength(0);
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff.getByText("Gateway submission timed out.")).toBeVisible();
    await apply.click();
    await expect(diff).toBeHidden();
    expect(firstKey).toBeTruthy();
    expect(gw.submits.map((request) => request.headers["idempotency-key"])).toEqual([firstKey]);
  });

  test("scanner addresses stay current for three scan intervals", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await routeLeases(page, dev, () => []);
    // Scan interval 1 h: an IP seen 40 min ago is current (window = max(15 min, 3 × interval)).
    await page.route("**/api/v1/settings", async (r) => {
      if (r.request().method() !== "GET") return r.fallback();
      const response = await r.fetch();
      await r.fulfill({ response, json: { ...(await response.json()), scan_interval_seconds: 3600 } });
    });
    await patchDeviceList(page, dev.id, seenAt(dev, new Date(Date.now() - 40 * 60_000).toISOString()));
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    await expect(page.getByTestId("add-dns")).toBeEnabled();
    await expect(page.getByTestId("device-dns")).toContainText(`to ${dev.ip}`);
    await expect(page.getByLabel("DNS address")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/catalog-scan-interval-fresh.png", fullPage: true });
  });

  test("Add DNS name takes a typed address when none is current, behind the lease warning", async ({ page }) => {
    const dev = await createDevice(page);
    const other = { ip: "198.51.100.50", mac: randomDocMac() };
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    await routeLeases(page, dev, () => [{ ...lease, ip: other.ip, mac: other.mac, hostname: "other-box" }]);
    await patchDeviceList(page, dev.id, seenAt(dev, "2000-01-01T00:00:00Z"));
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);

    const address = page.getByLabel("DNS address");
    await expect(address).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("device-dns")).toContainText("No current IPv4 address: enter the address to point at.");
    await expect(page.getByTestId("add-dns")).toBeDisabled();
    // Not a host address: refused before planning.
    for (const [bad, why] of [["127.0.0.1", "loopback"], ["224.0.0.1", "multicast"], ["255.255.255.255", "broadcast"], ["169.254.1.1", "link-local"], ["0.0.0.0", "not a host address"]]) {
      await address.fill(bad);
      await expect(page.getByTestId("device-dns")).toContainText(why);
      await expect(page.getByTestId("add-dns")).toBeDisabled();
    }
    // The LAN network and broadcast addresses are known from the Gateway's desired state (192.0.2.1/24).
    for (const [bad, why] of [["192.0.2.0", "LAN network address"], ["192.0.2.255", "LAN broadcast address"]]) {
      await address.fill(bad);
      await page.getByTestId("add-dns").click();
      await expect(page.getByText(`${bad} is the ${why}.`)).toBeVisible();
      await expect(page.getByTestId("gateway-apply-dialog")).toHaveCount(0);
    }
    await page.screenshot({ path: "tests/screenshots/catalog-dns-bad-address.png" });
    await address.fill(other.ip);
    await expect(page.getByTestId("add-dns")).toBeEnabled();
    await page.getByTestId("add-dns").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    await expect(diff).toContainText(`A ${other.ip}`);
    const warning = diff.getByTestId("gateway-lease-warning");
    await expect(warning).toContainText(`${other.ip} is currently leased to MAC ${other.mac}`);
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await page.screenshot({ path: "tests/screenshots/catalog-dns-custom-address.png" });
    await apply.click();
    await expect(warning).toBeVisible();
    expect(gw.submits).toHaveLength(0);
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
    // The device name (catalog-xx-nnnnn) is already a DNS label.
    expect(gw.submits[0].body.state.dns.host_overrides).toContainEqual(expect.objectContaining({ host: dev.name, ips: [other.ip] }));
    await expect(page.getByTestId("change-banner")).toHaveAttribute("data-state", "pending", { timeout: 15000 });
  });

  test("a typed DNS address reserved for another MAC warns even without a lease", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    // No active leases at all: the printer is offline, only its reservation holds the address.
    await page.route("**/api/v1/gateway/dhcp/leases", (r) => r.fulfill({ json: { leases: [] } }));
    await patchDeviceList(page, dev.id, seenAt(dev, "2000-01-01T00:00:00Z"));
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    const address = page.getByLabel("DNS address");
    await expect(address).toBeVisible({ timeout: 15000 });
    await address.fill(PRINTER.ip);
    await page.getByTestId("add-dns").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    const warning = diff.getByTestId("gateway-lease-warning");
    await expect(warning).toContainText(`${PRINTER.ip} is reserved for MAC ${PRINTER.mac} (${PRINTER.reserved})`);
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await apply.click();
    // The open-time and Apply-time lease reads are clean; the reservation conflict stays.
    await expect(warning).toContainText(PRINTER.mac);
    expect(gw.submits).toHaveLength(0);
    await page.screenshot({ path: "tests/screenshots/catalog-dns-reserved-address.png" });
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("a stale scanner IP gives way to the current lease holder without a conflict", async ({ page }) => {
    const dev = await createDevice(page);
    const holder = randomDocMac();
    await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    // DHCP gave the offline device's address to another client.
    await routeLeases(page, dev, () => [{ ...lease, mac: holder, hostname: "new-holder" }]);
    await patchDeviceList(page, dev.id, seenAt(dev, "2000-01-01T00:00:00Z"));
    await page.goto("/network/devices/");

    const holderRow = page.getByTestId("catalog-row").filter({ hasText: "new-holder" });
    await expect(holderRow).toHaveCount(1, { timeout: 15000 });
    // The holder keeps the DNS name pointing at its address.
    await expect(holderRow.getByTestId("device-sources")).toContainText("DNS");
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toHaveCount(1);
    await page.getByTestId("chip-conflict").click();
    await expect(page.getByTestId("catalog-row").filter({ hasText: PRINTER.reserved })).toHaveCount(1);
    await expect(page.getByTestId("catalog-row").filter({ hasText: "new-holder" })).toHaveCount(0);
    await expect(page.getByTestId("catalog-row").filter({ hasText: dev.name })).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/catalog-stale-ip-no-conflict.png", fullPage: true });

    await page.getByTestId("chip-all").click();
    await holderRow.getByTestId("catalog-name").click();
    await expect(page.getByTestId("device-identity")).toContainText("catalog-nas.home.test", { timeout: 15000 });
    await expect(page.getByTestId("device-conflicts")).toHaveCount(0);
  });

  test("Apply drops a plan-time lease warning that no longer holds", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    const stranger = randomDocMac();
    let strangerOnce = false;
    await routeLeases(page, dev, () => {
      // One read (the plan) sees another holder; the next ones see the device again.
      const mac = strangerOnce ? stranger : dev.mac;
      strangerOnce = false;
      return [{ ...lease, mac, online: false }];
    });
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    strangerOnce = true;
    await page.getByTestId("reserve-ip").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    await expect(diff).toBeVisible();
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    await expect(diff.getByTestId("gateway-lease-warning")).toHaveCount(0);
    await expect(diff.getByRole("checkbox", { name: "Apply anyway" })).toHaveCount(0);
    expect(strangerOnce).toBe(false);
    await page.screenshot({ path: "tests/screenshots/catalog-lease-warning-cleared.png" });
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("Apply submits without acknowledgment once a shown conflict clears", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    let holder = dev.mac;
    await routeLeases(page, dev, () => [{ ...lease, mac: holder, online: false }]);
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    holder = randomDocMac();
    await page.getByTestId("reserve-ip").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    await expect(diff.getByTestId("gateway-lease-warning")).toContainText(holder);
    // The other client releases the address while the dialog is open.
    holder = dev.mac;
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  for (const [what, failure] of [
    ["an error", { status: 502, json: { code: "gateway_unreachable", message: "The Controller cannot reach the Gateway." } }],
    ["a body without leases", { status: 200, json: {} }],
    ["the Gateway's unreadable-file 503", { status: 503, json: { code: "leases_unreadable", message: "the DHCP leases could not be read" } }],
  ] as const) test(`a lease re-read returning ${what} keeps the known conflict and still needs Apply anyway`, async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    let holder = dev.mac;
    let failing = false;
    const printer = gatewayData(dev).leases[1];
    await page.route("**/api/v1/gateway/dhcp/leases", (r) =>
      failing ? r.fulfill(failure) : r.fulfill({ json: { leases: [{ ...lease, mac: holder, online: false }, printer] } }),
    );
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    holder = randomDocMac();
    await page.getByTestId("reserve-ip").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    const warning = diff.getByTestId("gateway-lease-warning");
    await expect(warning).toContainText(holder);
    failing = true;
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await apply.click();
    await expect(diff.getByTestId("gateway-lease-unreadable")).toContainText("last known");
    await expect(warning).toContainText(holder);
    expect(gw.submits).toHaveLength(0);
    await page.screenshot({ path: `tests/screenshots/catalog-lease-reread-failed-${failure.status}.png` });
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("a late open-time lease read does not overwrite the Apply-time result; a double click submits once", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    const lease = gatewayData(dev).leases[0];
    const printer = gatewayData(dev).leases[1];
    const stranger = randomDocMac();
    // Scripted lease reads: a holder MAC and, optionally, a gate the answer waits for.
    // Unscripted reads see the device itself.
    const script: { mac: string; gate?: Promise<void> }[] = [];
    let served = 0;
    await page.route("**/api/v1/gateway/dhcp/leases", async (r) => {
      const step = script.shift() ?? { mac: dev.mac };
      served++;
      if (step.gate) await step.gate;
      await r.fulfill({ json: { leases: [{ ...lease, mac: step.mac, online: false }, printer] } }).catch(() => {});
    });
    const held = () => {
      let open!: () => void;
      const gate = new Promise<void>((done) => (open = done));
      return { gate, open };
    };
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    // Plan read: clean. Open-time read: clean, held until released below.
    const openRead = held();
    script.push({ mac: dev.mac }, { mac: dev.mac, gate: openRead.gate });
    const before = served;
    await page.getByTestId("reserve-ip").click();
    const diff = page.getByTestId("gateway-apply-dialog");
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    await expect.poll(() => served - before).toBe(2); // the open-time read is in flight
    // The Apply-time read (answered at once) finds another holder.
    script.push({ mac: stranger });
    await apply.click();
    const warning = diff.getByTestId("gateway-lease-warning");
    await expect(warning).toContainText(stranger);
    expect(gw.submits).toHaveLength(0);
    // Now the clean open-time answer arrives late; it must not clear the warning.
    openRead.open();
    await page.waitForLoadState("networkidle");
    await expect(warning).toContainText(stranger);
    await expect(diff.getByRole("checkbox", { name: "Apply anyway" })).not.toBeChecked();
    expect(gw.submits).toHaveLength(0);

    // A held Apply-time read and a double click: one submission.
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    const applyRead = held();
    script.push({ mac: stranger, gate: applyRead.gate });
    await apply.dblclick();
    applyRead.open();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("Reserve IP refuses a typed address that is not a host address", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    const field = page.locator("#res-ip");
    await expect(field).toHaveValue(dev.ip, { timeout: 15000 });
    for (const [bad, why] of [["127.0.0.1", "loopback"], ["239.1.1.1", "multicast"], ["0.0.0.0", "not a host address"]]) {
      await field.fill(bad);
      await expect(page.getByTestId("device-reservation")).toContainText(why);
      await expect(page.getByTestId("reserve-ip")).toBeDisabled();
    }
    await field.fill("192.0.2.0");
    await page.getByTestId("reserve-ip").click();
    await expect(page.getByText("192.0.2.0 is the LAN network address.")).toBeVisible();
    await expect(page.getByTestId("gateway-apply-dialog")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/catalog-reserve-bad-address.png" });
  });

  for (const [what, reply] of [
    ["an error", { status: 502, json: { code: "gateway_unreachable", message: "The Controller cannot reach the Gateway." } }],
    ["a body without leases", { status: 200, json: {} }],
    ["the Gateway's unreadable-file 503", { status: 503, json: { code: "leases_unreadable", message: "the DHCP leases could not be read" } }],
  ] as const) test(`unreadable leases (${what}) need Apply anyway, never count as no conflict`, async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    await page.route("**/api/v1/gateway/dhcp/leases", (r) => r.fulfill(reply));
    await patchDeviceList(page, dev.id, seenAt(dev, new Date().toISOString()));
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    await page.getByTestId("reserve-ip").click();

    const diff = page.getByTestId("gateway-apply-dialog");
    await expect(diff.getByTestId("gateway-lease-unreadable")).toContainText("lease conflicts are unknown");
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    await page.screenshot({ path: `tests/screenshots/catalog-leases-unreadable-${reply.status}.png` });
    await apply.click();
    await expect(diff.getByTestId("gateway-lease-unreadable")).toBeVisible();
    expect(gw.submits).toHaveLength(0);
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("a clean check followed by a failed Apply-time read is never sent silently", async ({ page }) => {
    const dev = await createDevice(page);
    const gw = await mockGateway(page, dev);
    await isolate(page, dev);
    let failing = false;
    const data = gatewayData(dev);
    await page.route("**/api/v1/gateway/dhcp/leases", (r) =>
      failing
        ? r.fulfill({ status: 503, json: { code: "leases_unreadable", message: "the DHCP leases could not be read" } })
        : r.fulfill({ json: { leases: data.leases } }),
    );
    await page.goto(`/network/devices/detail/?id=${dev.id}&tab=network`);
    await expect(page.locator("#res-ip")).toHaveValue(dev.ip, { timeout: 15000 });
    await page.getByTestId("reserve-ip").click();
    const diff = page.getByTestId("gateway-apply-dialog");
    const apply = diff.getByRole("button", { name: "Apply", exact: true });
    await expect(apply).toBeEnabled();
    await expect(diff.getByTestId("gateway-lease-warning")).toHaveCount(0);
    await expect(diff.getByTestId("gateway-lease-unreadable")).toHaveCount(0);
    failing = true;
    await apply.click();
    await expect(diff.getByTestId("gateway-lease-unreadable")).toContainText("could not re-check the DHCP leases");
    expect(gw.submits).toHaveLength(0);
    await page.screenshot({ path: "tests/screenshots/catalog-lease-recheck-failed-clean.png" });
    await diff.getByRole("checkbox", { name: "Apply anyway" }).check();
    await apply.click();
    await expect(diff).toBeHidden({ timeout: 15000 });
    expect(gw.submits).toHaveLength(1);
  });

  test("detail tags edit keeps a tag added concurrently; read-only cannot edit", async ({ page, browser }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto(`/network/devices/detail/?id=${dev.id}`);
    await expect(page.locator("#dev-tags")).toHaveValue("", { timeout: 15000 });
    const writes: { url: string; method: string; body: unknown }[] = [];
    page.on("request", (r) => {
      if (r.method() !== "GET" && r.url().includes(`/api/v1/devices/${dev.id}`)) writes.push({ url: r.url(), method: r.method(), body: r.postDataJSON() });
    });
    await page.locator("#dev-owner").fill("Tag Owner");
    await page.locator("#dev-tags").fill("server, media");
    // A bulk Add tag from another tab lands before Save.
    expect((await page.request.post(`/api/v1/devices/${dev.id}/tags`, { data: { tag: "iot" } })).ok()).toBeTruthy();
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller")).toBeVisible();
    // Owner and tags go in one PATCH (one server transaction).
    expect(writes).toEqual([
      { url: expect.stringMatching(new RegExp(`/api/v1/devices/${dev.id}$`)), method: "PATCH", body: { owner: "Tag Owner", tags_add: ["server", "media"], tags_order: ["server", "media"] } },
    ]);
    await page.reload();
    // The operator's order first; the tag added meanwhile is kept after it.
    await expect(page.locator("#dev-tags")).toHaveValue("server, media, iot", { timeout: 15000 });
    await expect(page.locator("#dev-owner")).toHaveValue("Tag Owner");
    await page.screenshot({ path: "tests/screenshots/catalog-tags-diff.png", fullPage: true });

    // Removing a tag (and reordering) is saved.
    await page.locator("#dev-tags").fill("iot, server");
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller").first()).toBeVisible();
    await page.reload();
    await expect(page.locator("#dev-tags")).toHaveValue("iot, server", { timeout: 15000 });

    // A reorder alone is saved too (as on a full replace).
    await page.locator("#dev-tags").fill("server, iot");
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller").first()).toBeVisible();
    await page.reload();
    await expect(page.locator("#dev-tags")).toHaveValue("server, iot", { timeout: 15000 });

    // Saving only tags leaves out the owner, so another client's owner change survives.
    await expect(page.locator("#dev-owner")).toHaveValue("Tag Owner");
    expect((await page.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "Other Owner" } })).ok()).toBeTruthy();
    writes.length = 0;
    await page.locator("#dev-tags").fill("server, iot, media");
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller").first()).toBeVisible();
    expect(writes.map((w) => w.body)).toEqual([{ tags_add: ["media"], tags_order: ["server", "iot", "media"] }]);
    await page.reload();
    await expect(page.locator("#dev-owner")).toHaveValue("Other Owner", { timeout: 15000 });
    await expect(page.locator("#dev-tags")).toHaveValue("server, iot, media");

    // The read-only role is refused by the global write guard.
    const username = `ro-tags-${Date.now() % 100000}`;
    const created = await page.request.post("/api/v1/users", { data: { username, password: "readonly-pass1", role: "read-only" } });
    expect(created.status(), await created.text()).toBe(201);
    const user = await created.json();
    const ro = await browser.newContext({ baseURL: test.info().project.use.baseURL });
    try {
      expect((await ro.request.post("/api/v1/auth/login", { data: { username, password: "readonly-pass1" } })).ok()).toBeTruthy();
      const refused = await ro.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "ro", tags_add: ["x"] } });
      expect(refused.status()).toBe(403);
    } finally {
      await ro.close();
      await page.request.delete(`/api/v1/users/${user.id}`);
    }
  });

  test("bulk tag continues after a failed row and keeps that row selected", async ({ page }) => {
    const failed = await createDevice(page, "203.0.113.11");
    const saved = await createDevice(page, "203.0.113.12");
    await mockGateway(page, saved);
    await page.route(`**/api/v1/devices/${failed.id}/tags`, (r) =>
      r.fulfill({ status: 409, json: { message: "The tag could not be saved." } }),
    );
    await page.goto("/network/devices/");
    const failedCheck = page.getByRole("checkbox", { name: `Select ${failed.name}` });
    const savedCheck = page.getByRole("checkbox", { name: `Select ${saved.name}` });
    await failedCheck.check();
    await savedCheck.check();
    await page.getByLabel("Tag for selected").fill("media");
    // The list still holds the old tags when another client edits the device.
    expect((await page.request.patch(`/api/v1/devices/${saved.id}`, { data: { tags: "office" } })).ok()).toBeTruthy();
    await page.getByRole("button", { name: "Add tag", exact: true }).click();

    const results = page.getByTestId("catalog-bulk-results");
    await expect(results.getByRole("listitem").filter({ hasText: failed.name })).toContainText("Failed. API error 409: The tag could not be saved.");
    await expect(results.getByRole("listitem").filter({ hasText: saved.name })).toContainText("Saved");
    await expect(failedCheck).toBeChecked();
    await expect(savedCheck).not.toBeChecked();
    const tags = page.getByTestId("catalog-row").filter({ has: savedCheck }).getByTestId("catalog-tags");
    await expect(tags).toContainText("office");
    await expect(tags).toContainText("media");
    await page.screenshot({ path: "tests/screenshots/catalog-bulk-results.png", fullPage: true });
  });

  test("services catalog groups by exposure and links Ingress hosts", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto("/network/services/");
    await expect(page.getByRole("heading", { name: "Services", level: 1 })).toBeVisible();
    await expect(page.getByTestId("service-row").filter({ hasText: "Catalog web" })).toHaveAttribute("data-exposure", "public-forward", { timeout: 15000 });
    await expect(page.getByTestId("service-row").filter({ hasText: "photos.example.com" })).toHaveAttribute("data-exposure", "public-ingress");
    await expect(page.getByTestId("service-row").filter({ hasText: "media.home.test" })).toHaveAttribute("data-exposure", "lan");

    await page.getByTestId("svc-chip-lan").click();
    await expect(page.getByTestId("service-row").filter({ hasText: "Catalog web" })).toHaveCount(0);
    await expect(page.getByTestId("service-row").filter({ hasText: "media.home.test" })).toHaveCount(1);
    await page.getByTestId("svc-chip-public").click();
    await expect(page.getByTestId("service-row").filter({ hasText: "media.home.test" })).toHaveCount(0);
    await expect(page.getByTestId("service-ingress-link").filter({ hasText: "photos.example.com" })).toHaveAttribute("href", /\/caddy\/host\/\?id=cat-ing-1/);
    await page.screenshot({ path: "tests/screenshots/catalog-services-dark.png", fullPage: true });
    await setTheme(page, "light");
    await page.screenshot({ path: "tests/screenshots/catalog-services-light.png", fullPage: true });
  });

  test("detail page: after a catalog refresh, saving one field keeps a concurrent owner and tag change", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    expect((await page.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "Alex", tags: "server" } })).ok()).toBeTruthy();
    await page.goto(`/network/devices/detail/?id=${dev.id}`);
    await expect(page.locator("#dev-owner")).toHaveValue("Alex", { timeout: 15000 });
    // Another client changes the owner and adds a tag. The catalog refreshes on an
    // in-app round trip to the list (SWR revalidates on mount; focus revalidation is off).
    expect((await page.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "Sam" } })).ok()).toBeTruthy();
    expect((await page.request.post(`/api/v1/devices/${dev.id}/tags`, { data: { tag: "iot" } })).ok()).toBeTruthy();
    await page.getByRole("link", { name: "Devices" }).first().click();
    await expect(page.getByRole("heading", { name: "Devices", level: 1 })).toBeVisible();
    // SWR dedupes identical requests for 2 s (SWRProvider); stay past that so the next mount refetches.
    await page.waitForTimeout(2500);
    await page.getByTestId("catalog-row").filter({ hasText: dev.name }).getByTestId("catalog-name").click();
    await expect(page.getByTestId("owner-tags")).toContainText("iot", { timeout: 15000 });
    await expect(page.locator("#dev-owner")).toHaveValue("Sam");
    const writes: unknown[] = [];
    page.on("request", (r) => {
      if (r.method() === "PATCH" && r.url().endsWith(`/api/v1/devices/${dev.id}`)) writes.push(r.postDataJSON());
    });
    // Change only the tags: add one.
    const tags = await page.locator("#dev-tags").inputValue();
    await page.locator("#dev-tags").fill(`${tags}, media`);
    await page.getByTestId("save-owner-tags").click();
    await expect(page.getByText("Saved to the Controller")).toBeVisible();
    expect(writes).toHaveLength(1);
    expect(writes[0]).not.toHaveProperty("owner");
    expect(writes[0]).not.toHaveProperty("tags_remove");
    const saved = (await (await page.request.get("/api/v1/devices")).json() as Device[]).find((d) => d.id === dev.id)!;
    expect(saved.owner).toBe("Sam");
    expect(splitTagsForTest(saved.tags)).toEqual(expect.arrayContaining(["server", "iot", "media"]));
    await page.screenshot({ path: "tests/screenshots/catalog-detail-refresh-save.png", fullPage: true });
  });

  test("edit page: a notes-only save keeps a concurrent owner and tag change", async ({ page }) => {
    const dev = await createDevice(page);
    await mockGateway(page, dev);
    await isolate(page, dev);
    expect((await page.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "Alex", tags: "server" } })).ok()).toBeTruthy();
    await page.goto(`/network/devices/edit/?id=${dev.id}`);
    await expect(page.locator("#nd-owner")).toHaveValue("Alex", { timeout: 15000 });
    await expect(page.locator("#nd-tags")).toHaveValue("server");
    // Another client changes the owner and adds a tag while the form is open.
    expect((await page.request.patch(`/api/v1/devices/${dev.id}`, { data: { owner: "Sam" } })).ok()).toBeTruthy();
    expect((await page.request.post(`/api/v1/devices/${dev.id}/tags`, { data: { tag: "iot" } })).ok()).toBeTruthy();
    const writes: unknown[] = [];
    page.on("request", (r) => {
      if (r.method() === "PATCH" && r.url().endsWith(`/api/v1/devices/${dev.id}`)) writes.push(r.postDataJSON());
    });
    await page.locator("#nd-notes").fill("rack 3");
    await page.getByTestId("save-device").click();
    await expect(page.getByText("Saved to the Controller")).toBeVisible();
    expect(writes).toEqual([{ notes: "rack 3" }]);
    const saved = (await (await page.request.get("/api/v1/devices")).json() as Device[]).find((d) => d.id === dev.id)!;
    expect(saved.owner).toBe("Sam");
    expect(splitTagsForTest(saved.tags)).toEqual(["server", "iot"]);
    expect(saved.notes).toBe("rack 3");
    await page.screenshot({ path: "tests/screenshots/catalog-edit-notes-only.png", fullPage: true });
  });

  test("add device page creates a known Controller record", async ({ page }) => {
    const dev: CatalogDeviceRef = { mac: randomDocMac(), ip: `192.0.2.${100 + Math.floor(Math.random() * 90)}` };
    await mockGateway(page, dev);
    await isolate(page, dev);
    await page.goto("/network/devices/edit/");
    await expect(page.getByRole("heading", { name: "Add device", level: 1 })).toBeVisible();
    const name = `added-${dev.mac.slice(-2)}-${Date.now() % 100000}`;
    await page.locator("#nd-name").fill(name);
    await page.locator("#nd-mac").fill("not-a-mac");
    await expect(page.getByTestId("device-checks")).toContainText("format aa:bb:cc:dd:ee:ff");
    await expect(page.getByTestId("save-device")).toBeDisabled();
    await page.locator("#nd-mac").fill(dev.mac.toUpperCase());
    await page.locator("#nd-owner").fill("Lab");
    await page.locator("#nd-tags").fill("iot");
    await expect(page.getByTestId("device-checks")).toContainText(`${name} is free`);
    await page.screenshot({ path: "tests/screenshots/catalog-add-device-dark.png", fullPage: true });
    await page.getByTestId("save-device").click();
    await expect(page).toHaveURL(/\/network\/devices\/detail\/\?id=/, { timeout: 15000 });
    await expect(page.getByTestId("page-title")).toHaveText(name, { timeout: 15000 });
    await page.reload();
    await expect(page.locator("#dev-owner")).toHaveValue("Lab", { timeout: 15000 });
    await expect(page.getByTestId("device-subtitle")).toContainText(dev.mac);
  });
});

test.describe("Alerts grouping", () => {
  test("folds alerts by type and device", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 1000 });
    await login(page);
    await page.route("**/api/v1/alerts?limit=200", (r: Route) =>
      r.fulfill({
        json: [{
          id: "a1",
          type: "device_offline",
          device_id: "d1",
          agent_id: null,
          message: "nas went offline",
          details: null,
          is_read: false,
          severity: "WARNING",
          acknowledged_at: null,
          acknowledged_by: null,
          created_at: "2026-12-04T10:00:00Z",
        }] satisfies Alert[],
      }),
    );
    await page.route("**/api/v1/alerts/groups*", (r: Route) =>
      r.fulfill({
        json: {
          total: 732,
          groups: [
            { key: "device_offline:device:d1", type: "device_offline", device_id: "d1", device_name: "nas", agent_id: null, severity: "WARNING", count: 700, unread: 700, first_at: "2026-12-01T00:00:00Z", last_at: "2026-12-04T10:00:00Z", latest_id: "a1", latest_message: "nas went offline" },
            { key: "new_device:device:d2", type: "new_device", device_id: "d2", device_name: "phone", agent_id: null, severity: "INFO", count: 32, unread: 1, first_at: "2026-12-01T00:00:00Z", last_at: "2026-12-04T09:00:00Z", latest_id: "a2", latest_message: "New device" },
          ],
        },
      }),
    );
    await page.goto("/alerts/");
    const card = page.getByTestId("alert-groups");
    await expect(card).toBeVisible({ timeout: 15000 });
    await expect(page.getByTestId("alert-groups-summary")).toHaveText("732 alerts not acknowledged → 2 groups by type and device");
    await expect(card.getByTestId("alert-group").first()).toHaveAttribute("data-count", "700");
    await expect(card.getByRole("link", { name: "nas" })).toHaveAttribute("href", /\/network\/devices\/detail\/\?id=d1&tab=alerts/);
    await page.screenshot({ path: "tests/screenshots/catalog-alert-groups-dark.png", fullPage: true });
  });

  test("the groups endpoint answers from the real server", async ({ page }) => {
    await login(page);
    const r = await page.request.get("/api/v1/alerts/groups");
    expect(r.ok()).toBeTruthy();
    const body = await r.json();
    expect(typeof body.total).toBe("number");
    expect(Array.isArray(body.groups)).toBe(true);
    const sum = body.groups.reduce((n: number, g: { count: number }) => n + g.count, 0);
    expect(sum).toBe(body.total);
  });
});
