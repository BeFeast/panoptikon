import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

const seen = new Date().toISOString();
const base = { icon: "device", notes: null, is_favorite: false, first_seen_at: seen, last_seen_at: seen, name: null };
const SWITCH = {
  ...base, id: "e2e-switch", mac: "02:00:00:00:00:10", custom_name: "Rack switch", hostname: "core-switch",
  vendor: "MikroTik", ips: ["192.0.2.10"], is_online: true, is_known: true,
};
const NAS = {
  ...base, id: "e2e-nas", mac: "02:00:00:00:00:20", hostname: "nas-basement",
  vendor: "Synology", ips: ["192.0.2.20"], is_online: false, is_known: true,
};
/** Nothing but an address and a MAC is known about it. */
const UNNAMED = {
  ...base, id: "e2e-unnamed", mac: "02:00:00:00:00:30", hostname: null,
  vendor: "Espressif", ips: ["192.0.2.30"], is_online: true, is_known: false,
};

const rows = (page: Page) => page.getByTestId("device-row");
const drawer = (page: Page) => page.getByTestId("device-drawer");
const title = (page: Page, name: string) => drawer(page).getByRole("heading", { name, level: 1, exact: true });

test.describe("Devices page with a fixed inventory", () => {
  test.use({ timezoneId: "Africa/Lagos" });
  let inventory: object[];

  test.beforeEach(async ({ page }) => {
    inventory = [SWITCH, NAS, UNNAMED];
    await loginViaApi(page);
    await page.route("**/api/v1/devices", (route) => route.fulfill({ json: inventory }));
    await page.route("**/api/v1/devices/*/events*", (route) => route.fulfill({ json: [] }));
    await page.route("**/api/v1/devices/*/scan", (route) => route.fulfill({
      json: {
        device_id: "e2e-switch",
        scanned_at: seen,
        ports: [
          { port: 22, protocol: "tcp", state: "open", service: "ssh", version: "OpenSSH 9.9" },
          { port: 8291, protocol: "tcp", state: "open", service: "winbox", version: null },
        ],
      },
    }));
    await page.goto("/devices/");
    await expect(rows(page)).toHaveCount(3, { timeout: 15_000 });
  });

  test("status filters count and show the matching devices", async ({ page }) => {
    for (const [chip, count, names] of [
      ["online", 2, ["Rack switch", "192.0.2.30"]],
      ["offline", 1, ["nas-basement"]],
      ["unknown", 1, ["192.0.2.30"]],
      ["all", 3, ["Rack switch", "nas-basement", "192.0.2.30"]],
    ] as const) {
      const filter = page.getByTestId(`filter-chip-${chip}`);
      await expect(filter).toContainText(String(count));
      await filter.click();
      await expect(filter).toHaveAttribute("aria-selected", "true");
      await expect(rows(page)).toHaveCount(count);
      for (const name of names) await expect(rows(page).filter({ hasText: name })).toHaveCount(1);
    }
    await page.screenshot({ path: "tests/screenshots/devices-filters.png", fullPage: true });
  });

  test("search matches name, host name, address, MAC and vendor", async ({ page }) => {
    const search = page.getByLabel("Search devices");
    for (const [query, match] of [
      ["rack SW", SWITCH.mac],
      ["core-switch", SWITCH.mac],
      ["192.0.2.20", NAS.mac],
      ["00:00:30", UNNAMED.mac],
      ["synology", NAS.mac],
    ]) {
      await search.fill(query);
      await expect(rows(page)).toHaveCount(1);
      await expect(rows(page)).toContainText(match);
    }
    await search.fill("no such device");
    await expect(page.getByText("No devices match")).toBeVisible();
    await search.fill("");
    await expect(rows(page)).toHaveCount(3);
  });

  test("the drawer names the device, lists its ports and closes", async ({ page }) => {
    await rows(page).filter({ hasText: SWITCH.mac }).click();
    // The name given by the operator goes before the detected host name.
    await expect(title(page, "Rack switch")).toBeVisible();
    await expect(drawer(page)).toContainText("192.0.2.10");
    for (const tab of ["Overview", "Traffic", "Ports", "DNS", "Alerts", "Audit"]) {
      await expect(drawer(page).getByRole("tab", { name: tab })).toBeVisible();
    }
    await drawer(page).getByRole("tab", { name: "Ports" }).click();
    await expect(drawer(page).getByRole("heading", { name: /Listening · 2 ports/ })).toBeVisible();
    await expect(drawer(page)).toContainText("OpenSSH 9.9");
    await page.screenshot({ path: "tests/screenshots/devices-drawer-ports.png", fullPage: true });

    await drawer(page).getByRole("button", { name: "Close", exact: true }).click();
    await expect(drawer(page)).toHaveCount(0);
    await rows(page).filter({ hasText: NAS.mac }).click();
    await expect(title(page, "nas-basement")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(drawer(page)).toHaveCount(0);
  });

  for (const width of [375, 768, 1024]) {
    test(`name, address and status can be read at ${width} px`, async ({ page }) => {
      const long = "a-very-long-host-name-of-a-device-in-the-basement.example.com";
      inventory = [SWITCH, { ...NAS, hostname: long }, UNNAMED];
      await page.setViewportSize({ width, height: 800 });
      await page.reload();
      await expect(rows(page)).toHaveCount(3, { timeout: 15_000 });
      await page.screenshot({ path: `tests/screenshots/devices-width-${width}.png` });
      for (const [index, title] of ["Rack switch", long, "192.0.2.30"].entries()) {
        const row = rows(page).nth(index);
        const name = await row.getByText(title, { exact: true }).first().boundingBox();
        expect(name!.width).toBeGreaterThan(60);
        const boxes = [name!];
        // Measure the text, which may stick out of its element. Only the name is cut off with an ellipsis.
        for (const text of [/^192\.0\.2\.\d+$/, /^(online|offline)$/i, /^02:00/]) {
          const part = row.getByText(text).last();
          if (String(text).includes("02:00") && !(await part.isVisible())) continue;
          await expect(part).toBeVisible();
          boxes.push(await part.evaluate((element) => {
            const range = document.createRange();
            range.selectNodeContents(element);
            const { x, y, width: w, height } = range.getBoundingClientRect();
            return { x, y, width: w, height };
          }));
        }
        for (const [i, a] of boxes.entries()) {
          expect(a.x).toBeGreaterThanOrEqual(0);
          expect(a.x + a.width).toBeLessThanOrEqual(width);
          for (const b of boxes.slice(i + 1)) {
            const apart = a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y;
            expect(apart, JSON.stringify([a, b])).toBe(true);
          }
        }
      }
    });
  }

  test("measured traffic is drawn, and nothing is drawn without it", async ({ page }) => {
    const hours = [8, 9, 10].map((h) => ({
      time: `2026-01-15T${String(h).padStart(2, "0")}:00:00`,
      rx_bps: h * 1_000_000, tx_bps: 500_000, max_rx_bps: null, max_tx_bps: null,
    }));
    await page.route("**/api/v1/devices/*/traffic?*", (route) => {
      const url = new URL(route.request().url());
      const measured = url.pathname.includes(SWITCH.id) && url.searchParams.get("range") === "24h";
      return route.fulfill({ json: measured ? hours : [] });
    });
    const curves = drawer(page).locator(".recharts-area-curve");
    // Only columns that have data, and nothing about VLANs, which are not known.
    await expect(page.getByTestId("devices-table-card")).not.toContainText(/24h|GB|Mbps|vlan|grouped/i);
    await expect(page.getByTestId("query-bar")).not.toContainText(/vlan|warning/i);

    await rows(page).filter({ hasText: NAS.mac }).click();
    await expect(drawer(page).getByText("No traffic data for this device in the last hour.")).toBeVisible();
    // Every traffic curve in this app is filled with a gradient; the icons are not.
    await expect(page.getByTestId("devices-root").locator("svg linearGradient")).toHaveCount(0);
    await expect(drawer(page)).not.toContainText(/buckets|points|Mbps|vlan|WAN|Path/);
    await page.screenshot({ path: "tests/screenshots/devices-traffic-empty.png", fullPage: true });
    await page.keyboard.press("Escape");

    await rows(page).filter({ hasText: SWITCH.mac }).click();
    await drawer(page).getByRole("button", { name: "24h" }).click();
    await expect(curves).toHaveCount(2);
    // The server sends UTC; the browser of this test is one hour ahead.
    await expect(drawer(page).getByText(/^11:00/)).toBeVisible();
    await expect(drawer(page).getByText("No traffic data")).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/devices-traffic-chart.png", fullPage: true });

    await drawer(page).getByRole("tab", { name: "Traffic" }).click();
    await drawer(page).getByRole("button", { name: "24h" }).click();
    await expect(curves).toHaveCount(2);
  });

  test("a device without a name is titled by its address, not its MAC", async ({ page }) => {
    const row = rows(page).filter({ hasText: UNNAMED.mac });
    await expect(row).toContainText("NEW");
    await row.click();
    await expect(title(page, "192.0.2.30")).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/devices-unnamed.png", fullPage: true });
  });

  test("Rescan shows its progress, the result and the new device", async ({ page }) => {
    let finish = () => {};
    const finished = new Promise<void>((resolve) => { finish = resolve; });
    await page.route("**/api/v1/scanner/trigger", async (route) => {
      await finished;
      inventory = [...inventory, { ...NAS, id: "e2e-new", mac: "02:00:00:00:00:40", hostname: "found-by-scan" }];
      await route.fulfill({ json: { new_devices: 1, updated_devices: 1, offline_devices: 0, total_scanned: 4 } });
    });

    await page.getByRole("button", { name: "Rescan" }).click();
    await expect(page.getByRole("button", { name: "Scanning…" })).toBeDisabled();
    finish();
    await expect(page.getByText("Network scan complete")).toBeVisible();
    await expect(page.getByText("4 scanned — 1 new, 1 updated")).toBeVisible();
    await expect(rows(page).filter({ hasText: "found-by-scan" })).toHaveCount(1);
    await expect(page.getByRole("button", { name: "Rescan" })).toBeEnabled();
    await page.screenshot({ path: "tests/screenshots/devices-scan-complete.png" });
  });
});

/** The API cannot delete a device, so each test leaves one with a name of its own. */
test.describe("Devices page against the server", () => {
  let name: string;
  let address: string;

  test.beforeEach(async ({ page }) => {
    const n = Date.now();
    name = `e2e-device-${n}`;
    // Documentation range (RFC 5737): never a real host.
    address = `198.51.100.${1 + (n % 254)}`;
    await loginViaApi(page);
  });

  const createDevice = async (page: Page) => {
    const created = await page.request.post("/api/v1/devices", {
      data: { is_manual: true, custom_name: name, custom_vendor: "E2E Works", ip: address },
    });
    expect(created.status(), await created.text()).toBe(201);
    return (await created.json()) as { id: string; mac: string };
  };

  test("an added device can be pinned, and both survive a reload", async ({ page }) => {
    await page.goto("/devices/");
    await page.getByRole("button", { name: "Add device" }).click();
    const dialog = page.getByRole("dialog", { name: "Add Asset" });
    await dialog.getByPlaceholder("e.g. Office Switch, Main Printer").fill(name);
    await dialog.getByPlaceholder("e.g. 192.0.2.10").fill(address);
    await dialog.getByRole("button", { name: "Create Asset" }).click();
    await expect(dialog).toHaveCount(0, { timeout: 15_000 });

    const row = rows(page).filter({ hasText: name });
    await expect(row).toContainText(address, { timeout: 15_000 });
    await row.click();
    await drawer(page).getByRole("button", { name: "Pin", exact: true }).click();
    await expect(page.getByText("Pinned · critical")).toBeVisible({ timeout: 15_000 });

    await page.reload();
    await row.click({ timeout: 15_000 });
    await expect(drawer(page).getByRole("button", { name: "Unpin" })).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/devices-pinned.png", fullPage: true });
  });

  test("a link opens the device; a device never scanned says so", async ({ page }) => {
    const device = await createDevice(page);
    const scan = page.waitForResponse((r) => r.url().endsWith(`/api/v1/devices/${device.id}/scan`));
    await page.goto(`/devices?selected=${device.id}`);
    await expect(title(page, name)).toBeVisible({ timeout: 15_000 });
    await expect(page).toHaveURL(/\/devices\/?$/);

    await expect(drawer(page).getByText("No traffic data for this device in the last hour.")).toBeVisible();

    // The page shows the same text after an error, so check the answer too.
    expect((await scan).status()).toBe(200);
    await drawer(page).getByRole("tab", { name: "Ports" }).click();
    await expect(drawer(page).getByText("No port scan on record yet.")).toBeVisible();

    await drawer(page).getByRole("button", { name: "Asset detail" }).click();
    await expect(page.getByRole("heading", { name, level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("heading", { name: "Hardware" })).toBeVisible();
    await expect(page.getByText("E2E Works").first()).toBeVisible();
    await expect(page.getByText(device.mac).first()).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/asset-detail.png", fullPage: true });
  });

  test("sidebar search opens the chosen device", async ({ page }) => {
    await createDevice(page);
    await page.goto("/alerts/");
    const sidebar = page.getByRole("complementary").first();
    await sidebar.getByPlaceholder("Search").fill(name);
    await sidebar.getByRole("button", { name: address }).click({ timeout: 15_000 });
    await expect(title(page, name)).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/devices-sidebar-search.png", fullPage: true });
  });

  test("the command palette opens the chosen device", async ({ page }) => {
    await createDevice(page);
    await page.goto("/alerts/");
    await expect(page.getByRole("heading", { name: "Alerts", level: 1 })).toBeVisible({ timeout: 15_000 });
    const palette = page.getByRole("dialog", { name: "Command palette" });
    await page.keyboard.press("Control+k");
    await palette.getByRole("combobox").fill(name);
    await palette.getByRole("option", { name }).click({ timeout: 15_000 });
    await expect(title(page, name)).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/devices-command-palette.png", fullPage: true });
  });
});
