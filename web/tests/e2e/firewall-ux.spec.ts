import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";
import { MIKROTIK_STATUS, field, mockRouter, openRouterTab, rowWith } from "../../e2e/router-view-mock";
import type { Page } from "@playwright/test";

/** Counters, schedules, search and order of the MikroTik filter rules. */

const rule = (id: string, comment: string, extra: object = {}) => ({
  id, chain: "forward", action: "accept", protocol: "tcp", src_address: null, dst_address: null, src_port: null,
  dst_port: null, in_interface: null, out_interface: null, comment, disabled: false, bytes: null, packets: null,
  time: null, ...extra,
});

async function open(page: Page) {
  const rules = [
    rule("*1", "office hours", { time: "08:00:00-17:00:00,mon,tue", packets: "15300", bytes: "5242880" }),
    rule("*2", "dns", { protocol: "udp", dst_port: "53", src_address: "192.0.2.0/24" }),
    rule("*3", "drop the rest", { action: "drop", protocol: null }),
  ];
  const router = await mockRouter(page, "mikrotik", {
    status: MIKROTIK_STATUS, firewall: { filter_rules: rules, nat_rules: [], address_lists: [] },
  }, ({ path, body }) => {
    if (path !== "firewall/filter/move") return;
    // RouterOS puts the rule before `destination`, or at the end without one.
    const [moved] = rules.splice(rules.findIndex((r) => r.id === body?.id), 1);
    const at = rules.findIndex((r) => r.id === body?.destination);
    rules.splice(at < 0 ? rules.length : at, 0, moved);
  });
  await openRouterTab(page, "mikrotik", "Firewall");
  await expect(rowWith(page, "drop the rest")).toBeVisible();
  return router;
}

const filterTable = (page: Page) => page.getByRole("table").filter({ has: page.getByRole("columnheader", { name: "Schedule" }) });
const expectOrder = (page: Page, comments: string[]) =>
  expect(filterTable(page).locator("tbody tr")).toContainText(comments);

/** Drags a rule by its handle onto the place of another rule. */
async function drag(page: Page, from: string, onto: string, ontoId: string) {
  const handle = rowWith(page, from).getByTitle("Drag to reorder");
  // Near the edge of the window the page scrolls during the drag, and another rule
  // comes below the pointer. In the middle it stays where it is.
  await handle.evaluate((element) => element.scrollIntoView({ block: "center", behavior: "instant" }));
  const start = (await handle.boundingBox())!;
  const end = (await rowWith(page, onto).getByTitle("Drag to reorder").boundingBox())!;
  const middle = (box: typeof start) => [box.x + box.width / 2, box.y + box.height / 2] as const;
  await page.mouse.move(...middle(start));
  await page.mouse.down();
  await page.mouse.move(...middle(end), { steps: 10 });
  // The page announces the rule below the pointer to screen readers.
  await expect(page.getByText(`was moved over droppable area ${ontoId}.`)).toBeAttached();
  await page.mouse.up();
}

test.describe("MikroTik filter rules", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("counters and schedule are shown, and a schedule can be set", async ({ page }) => {
    const router = await open(page);
    const row = rowWith(page, "office hours");
    await expect(row).toContainText("15.3K pkts");
    await expect(row).toContainText("5.0 MB");
    await expect(row).toContainText("08:00:00-17:00:00");
    // No counter is not the same as zero.
    await expect(rowWith(page, "dns")).toContainText("— pkts");

    await rowWith(page, "dns").getByRole("button").nth(2).click();
    const dialog = page.getByRole("dialog", { name: "Edit Filter Rule" });
    await field(dialog, "Schedule (Time-based)").fill("20:00:00-23:00:00,sat,sun");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(dialog).toHaveCount(0);
    expect(router.writes).toEqual([{
      method: "PATCH", path: "firewall/filter/*2",
      body: expect.objectContaining({ time: "20:00:00-23:00:00,sat,sun" }),
    }]);
  });

  test("the search looks at action, address, port and comment", async ({ page }) => {
    await open(page);
    const search = page.getByPlaceholder("Search rules…");
    for (const [query, comment] of [["drop", "drop the rest"], ["192.0.2", "dns"], ["53", "dns"], ["OFFICE", "office hours"]]) {
      await search.fill(query);
      await expectOrder(page, [comment]);
    }
    await search.fill("no such rule");
    await expect(filterTable(page).locator("tbody tr")).toHaveCount(0);
    await search.fill("");
    await expectOrder(page, ["office hours", "dns", "drop the rest"]);
  });

  test("a rule can be dragged down, to the end and up", async ({ page }) => {
    const router = await open(page);
    await drag(page, "office hours", "dns", "*2");
    await expectOrder(page, ["dns", "office hours", "drop the rest"]);
    await drag(page, "dns", "drop the rest", "*3");
    await expectOrder(page, ["office hours", "drop the rest", "dns"]);
    await drag(page, "dns", "office hours", "*1");
    await expectOrder(page, ["dns", "office hours", "drop the rest"]);
    expect(router.writes.map((w) => w.body)).toEqual([
      { id: "*1", destination: "*3" },
      { id: "*2", destination: null },
      { id: "*2", destination: "*1" },
    ]);
  });
});
