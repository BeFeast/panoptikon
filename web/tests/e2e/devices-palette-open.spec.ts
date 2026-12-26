import type { Page } from "@playwright/test";
import { test, expect, loginViaApi } from "../../e2e/fixtures";

const seen = new Date().toISOString();
const device = (n: number, hostname: string) => ({
  id: `e2e-palette-${n}`, mac: `02:00:00:00:01:0${n}`, hostname, name: null, vendor: "E2E Works", icon: "device",
  notes: null, is_favorite: false, is_known: true, is_online: true, first_seen_at: seen, last_seen_at: seen,
  ips: [`192.0.2.${n}`],
});
const SWITCH = device(1, "palette-switch");
const PRINTER = device(2, "palette-printer");
const LATE = device(3, "palette-late");

const rows = (page: Page) => page.getByTestId("device-row");
const drawer = (page: Page) => page.getByTestId("device-drawer");

async function choose(page: Page, hostname: string) {
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Command palette" });
  await palette.getByRole("combobox").fill(hostname);
  await palette.getByRole("option", { name: hostname }).click();
}

async function expectOpen(page: Page, hostname: string, timeout = 5_000) {
  await expect(drawer(page).getByRole("heading", { name: hostname, level: 1, exact: true })).toBeVisible({ timeout });
  await expect(page).toHaveURL(/\/devices\/?$/);
}

async function close(page: Page) {
  await drawer(page).getByRole("button", { name: "Close", exact: true }).click();
  await expect(drawer(page)).toHaveCount(0);
}

test.describe("Command palette on the open devices page (#1069)", () => {
  let inventory: object[];
  let answerPolls: boolean;

  test.beforeEach(async ({ page }) => {
    inventory = [SWITCH, PRINTER];
    answerPolls = true;
    await loginViaApi(page);
    await page.route("**/api/v1/devices", (route) =>
      answerPolls ? route.fulfill({ json: inventory }) : undefined,
    );
    await page.route("**/api/v1/devices/*/events*", (route) => route.fulfill({ json: [] }));
    await page.route("**/api/v1/devices/*/scan", (route) => route.fulfill({ json: null }));
    await page.route("**/api/v1/search?*", (route) => {
      const q = new URL(route.request().url()).searchParams.get("q") ?? "";
      const devices = [SWITCH, PRINTER, LATE]
        .filter((d) => d.hostname.includes(q))
        .map((d) => ({ id: d.id, name: d.hostname, hostname: null, vendor: null, ip_address: d.ips[0], mac_address: d.mac, is_online: true }));
      return route.fulfill({ json: { devices, agents: [], ssh_targets: [], assets: [], alerts: [] } });
    });
    await page.clock.install();
    await page.goto("/devices/");
    await expect(rows(page)).toHaveCount(2, { timeout: 15_000 });
  });

  test("each choice opens its device without waiting for a poll", async ({ page }) => {
    // From here on, only the list that is already loaded can open a drawer.
    answerPolls = false;
    await choose(page, SWITCH.hostname);
    await expectOpen(page, SWITCH.hostname);
    await page.screenshot({ path: "tests/screenshots/devices-palette-open.png" });
    await close(page);

    await choose(page, PRINTER.hostname);
    await expectOpen(page, PRINTER.hostname);
    await close(page);

    await choose(page, PRINTER.hostname);
    await expectOpen(page, PRINTER.hostname);
    // Another device while a drawer is open.
    await choose(page, SWITCH.hostname);
    await expectOpen(page, SWITCH.hostname);
  });

  test("links from other pages still open the device", async ({ page }) => {
    for (const param of ["selected", "id"]) {
      await page.goto(`/devices?${param}=${SWITCH.id}`);
      await expectOpen(page, SWITCH.hostname, 15_000);
    }
    // The same client-side navigation as the device button of the topology page.
    await page.goto("/alerts/");
    await expect(page.getByRole("heading", { name: "Alerts", level: 1 })).toBeVisible({ timeout: 15_000 });
    await choose(page, PRINTER.hostname);
    await expectOpen(page, PRINTER.hostname, 15_000);
  });

  test("a closed drawer stays closed at the next poll", async ({ page }) => {
    await choose(page, SWITCH.hostname);
    await expectOpen(page, SWITCH.hostname);
    await close(page);

    inventory = [SWITCH, PRINTER, LATE];
    await page.clock.fastForward(15_000);
    await expect(rows(page)).toHaveCount(3);
    await expect(drawer(page)).toHaveCount(0);
  });

  test("a device newer than the loaded list opens too", async ({ page }) => {
    inventory = [SWITCH, PRINTER, LATE];
    await choose(page, LATE.hostname);
    await expectOpen(page, LATE.hostname);
  });
});
