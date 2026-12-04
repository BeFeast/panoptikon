import { test, expect } from "../../e2e/fixtures";
import { banner, confirmPending, expectPending, openGateway, shot } from "../../e2e/gateway-helpers";

test.describe("Gateway DHCP", () => {
  test("Reserve this from a lease → pre-filled → confirm → reload persists", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dhcp#leases");
    await expect(page.getByRole("heading", { name: "DHCP Server", level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("dhcp-scope")).toContainText("192.0.2.100 – 192.0.2.199");

    const lease = page.getByTestId("lease-row-02:00:00:00:01:20");
    await expect(lease).toContainText("laptop");
    await expect(lease).toContainText("Online");
    await expect(page.getByTestId("lease-row-02:00:00:00:00:10")).toContainText("Reserved");
    await lease.getByRole("button", { name: "Reserve 192.0.2.120" }).click();

    const sheet = page.getByTestId("reservation-sheet");
    await expect(sheet).toContainText("Reserve this address");
    await expect(sheet.locator("#res-mac")).toHaveValue("02:00:00:00:01:20");
    await expect(sheet.locator("#res-ip")).toHaveValue("192.0.2.120");
    await expect(sheet.locator("#res-hostname")).toHaveValue("laptop");
    // The lease address is inside the dynamic pool: warning, not an error.
    await expect(sheet.getByTestId("res-ip-warning")).toContainText("Inside the dynamic range");
    await shot(page, "gateway-dhcp-reserve-prefilled");

    await sheet.locator("#res-ip").fill("192.0.2.60");
    await expect(sheet.getByTestId("res-ip-warning")).toHaveCount(0);
    await sheet.locator("#res-description").fill("Work laptop");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page, "192.0.2.60");
    expect(mock.writes().map((w) => `${w.method} ${w.path}`)).toEqual(["POST /dhcp/reservations"]);
    await confirmPending(page);

    await page.reload();
    await expect(page.getByTestId("lease-row-02:00:00:00:01:20")).toContainText("Reserved", { timeout: 15_000 });
    await page.getByRole("tab", { name: /Reservations/ }).click();
    const row = page.getByTestId("reservation-row-02:00:00:00:01:20");
    await expect(row).toContainText("192.0.2.60");
    await expect(row).toContainText("laptop");
    await expect(row).toContainText("Work laptop");
    await shot(page, "gateway-dhcp-reservation-persisted");
  });

  test("reservation validation: subnet, uniqueness", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dhcp");
    await page.getByTestId("add-reservation").click();
    const sheet = page.getByTestId("reservation-sheet");
    await sheet.locator("#res-mac").fill("02:00:00:00:00:10");
    await sheet.locator("#res-ip").fill("198.51.100.5");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expect(sheet.getByTestId("res-mac-error")).toContainText("already has a reservation");
    await expect(sheet.getByTestId("res-ip-error")).toContainText("Outside the LAN subnet 192.0.2.1/24");

    await sheet.locator("#res-mac").fill("02-00-00-00-0A-0B");
    await sheet.locator("#res-ip").fill("192.0.2.11");
    await expect(sheet.getByTestId("res-ip-error")).toContainText("Already reserved for printer");
    await expect(sheet.getByTestId("res-mac-error")).toHaveCount(0);
    await shot(page, "gateway-dhcp-validation");
    expect(mock.writes()).toHaveLength(0);
  });

  test("reservation: edit and delete", async ({ page }) => {
    await openGateway(page, "/gateway/dhcp");
    await page.getByRole("button", { name: "Edit printer" }).click();
    const sheet = page.getByTestId("reservation-sheet");
    await sheet.locator("#res-ip").fill("192.0.2.12");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:11")).toContainText("192.0.2.12", { timeout: 15_000 });

    await page.getByRole("button", { name: "Delete printer" }).click();
    await page.getByRole("button", { name: "Delete & apply" }).click();
    await expectPending(page);
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:10")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:11")).toHaveCount(0);
  });

  test("Roll back button reverts the change; edits are locked while pending", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dhcp");
    await page.getByTestId("add-reservation").click();
    const sheet = page.getByTestId("reservation-sheet");
    await sheet.locator("#res-mac").fill("02:00:00:00:0a:0c");
    await sheet.locator("#res-ip").fill("192.0.2.70");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);

    // While pending, other edit buttons are disabled with an explanation.
    await expect(page.getByTestId("add-reservation")).toBeDisabled();
    await page.getByTestId("add-reservation-locked").hover();
    await expect(page.getByRole("tooltip")).toContainText("Confirm or roll back the pending gateway change first");
    await shot(page, "gateway-dhcp-locked-while-pending");

    await banner(page).getByRole("button", { name: "Roll back" }).click();
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 15_000 });
    await expect(banner(page)).toContainText("Rolled back by admin");
    await page.reload();
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:10")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("reservation-row-02:00:00:00:0a:0c")).toHaveCount(0);
    expect(mock.writes().map((w) => w.path)).toEqual(["/dhcp/reservations", "/rollback"]);
  });

  test("not confirmed → rolled back after the deadline", async ({ page }) => {
    await openGateway(page, "/gateway/dhcp", { confirmTimeoutOverride: 4 });
    await page.getByTestId("add-reservation").click();
    const sheet = page.getByTestId("reservation-sheet");
    await sheet.locator("#res-mac").fill("02:00:00:00:0a:0d");
    await sheet.locator("#res-ip").fill("192.0.2.71");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 20_000 });
    await expect(banner(page)).toContainText("Confirm deadline expired");
    await page.reload();
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:10")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("reservation-row-02:00:00:00:0a:0d")).toHaveCount(0);
  });

  test("changing the MAC of a reservation is one desired-state change (replace never renames)", async ({ page }) => {
    const mock = await openGateway(page, "/gateway/dhcp");
    await page.getByRole("button", { name: "Edit printer" }).click();
    const sheet = page.getByTestId("reservation-sheet");
    await sheet.locator("#res-mac").fill("02:00:00:00:00:12");
    await sheet.getByRole("button", { name: "Save & apply" }).click();
    await expectPending(page);
    const writes = mock.writes();
    expect(writes.map((w) => `${w.method} ${w.path}`)).toEqual(["PUT /desired-state"]);
    expect(writes[0].ifMatch).toBeTruthy();
    await confirmPending(page);
    await page.reload();
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:12")).toContainText("192.0.2.11", { timeout: 15_000 });
    await expect(page.getByTestId("reservation-row-02:00:00:00:00:11")).toHaveCount(0);
  });
});

