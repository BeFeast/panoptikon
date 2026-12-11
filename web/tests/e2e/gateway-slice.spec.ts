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
import { expect, test, type Page, type Route, type TestInfo } from "@playwright/test";
import { login } from "../../e2e/fixtures";

const gatewayUrl = process.env.GATEWAY_E2E_URL;
const gatewayDir = process.env.GATEWAY_E2E_DIR;
const WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
const GATEWAY_APPLY_TIMEOUT = 60_000;

test.skip(!gatewayUrl || !gatewayDir, "Run with scripts/test-gateway-ui.sh and the Gateway API fixture.");

test.beforeEach(async ({ page }, info) => {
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
  await clearGatewayFixture(page, info, "before test");
  await page.evaluate((k) => localStorage.removeItem(k), WINDOW_KEY);
  await page.reload();
});

test.afterEach(async ({ page }, info) => {
  if (info.status === info.expectedStatus) return;
  await clearGatewayFixture(page, info, "after failed test");
});

const GATEWAY_TERMINAL_STATUS = /^(rolled_back|confirmed|failed)$/;

async function clearGatewayFixture(page: Page, info: TestInfo, phase: string) {
  const response = await page.request.get("/api/v1/gateway/changes?limit=10");
  await expect(response).toBeOK();
  const { changes, pending_change_id: pendingId } = await response.json() as {
    changes: { id: string; status: string }[];
    pending_change_id: string | null;
  };
  // A write can outlive the Playwright page that submitted it. The pending
  // header only reports changes that have reached the confirmation window.
  const change = pendingId
    ? { id: pendingId, status: "pending" }
    : changes.find(({ status }) => !GATEWAY_TERMINAL_STATUS.test(status));
  if (!change) return;

  info.setTimeout(info.timeout + 2 * GATEWAY_APPLY_TIMEOUT);
  let status = change.status;
  if (status !== "pending") {
    console.log(`[Gateway fixture] ${phase}: waiting for ${change.id} (${status}) in "${info.title}"`);
    await expect.poll(async () => {
      status = await changeStatus(page, change.id);
      return status;
    }, {
      timeout: GATEWAY_APPLY_TIMEOUT,
    }).toMatch(/^(pending|rolled_back|confirmed|failed)$/);
  }
  if (status !== "pending") return;

  console.log(`[Gateway fixture] ${phase}: rolling back ${change.id} in "${info.title}"`);
  const rollback = await page.request.post(`/api/v1/gateway/changes/${encodeURIComponent(change.id)}/rollback`, {
    headers: { "Idempotency-Key": randomUUID(), "Content-Type": "application/json" },
  });
  // A conflict can mean the deadline already took ownership of the rollback.
  await expect.poll(() => changeStatus(page, change.id), {
    message: `Gateway change ${change.id} did not settle after cleanup (rollback HTTP ${rollback.status()})`,
    timeout: GATEWAY_APPLY_TIMEOUT,
  }).toMatch(GATEWAY_TERMINAL_STATUS);
}

const banner = (page: Page) => page.getByTestId("change-banner");
const changeBanner = (page: Page, id: string) => banner(page).and(page.locator(`[data-change-id="${id}"]`));
const STALE_VIEW = "The list changed on the Gateway since this page loaded. Reload and try again.";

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

/** Check (dry run), apply, and return the accepted Gateway change ID. */
async function checkAndApply(page: Page, expectDiff?: string, { waitForPending = true } = {}): Promise<string> {
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("ready-callout")).toBeVisible({ timeout: 30_000 });
  if (expectDiff) await expect(page.getByTestId("gateway-diff")).toContainText(expectDiff);
  await page.getByTestId("apply-gateway-change").click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  await expect(dialog).toContainText("5-minute confirm window");
  return applyGatewayDialog(page, waitForPending);
}

async function applyGatewayDialog(page: Page, waitForPending = true): Promise<string> {
  const [response] = await Promise.all([
    page.waitForResponse((r) => r.url().endsWith("/api/v1/gateway/changes") && r.request().method() === "POST",
      { timeout: GATEWAY_APPLY_TIMEOUT }),
    page.getByTestId("gateway-apply-submit").click(),
  ]);
  expect(response.ok(), await response.text()).toBeTruthy();
  const { id } = await response.json() as { id: string };
  await expect(page.getByTestId("gateway-apply-dialog")).toBeHidden();
  if (waitForPending) {
    await expect(changeBanner(page, id)).toHaveAttribute("data-state", "pending", { timeout: GATEWAY_APPLY_TIMEOUT });
  }
  return id;
}

type RawState = Record<string, any>;

/**
 * Another operator's change, straight through the Controller API: read the
 * desired state, edit it, submit with If-Match, wait for the confirm window
 * and confirm. Used to move the Gateway under an open form.
 */
async function concurrentChange(page: Page, edit: (state: RawState) => void) {
  await decide(page, await submitChange(page, edit), "confirm");
}

/** Submit another operator's change; returns its id once it awaits a decision. */
async function submitChange(page: Page, edit: (state: RawState) => void): Promise<string> {
  const read = await page.request.get("/api/v1/gateway/desired-state");
  expect(read.ok(), await read.text()).toBeTruthy();
  const state = (await read.json()) as RawState;
  edit(state);
  const etag = read.headers()["etag"];
  const dry = await page.request.post("/api/v1/gateway/dry-run", {
    headers: { "If-Match": etag, "Content-Type": "application/json" },
    data: state,
  });
  expect(dry.ok(), await dry.text()).toBeTruthy();
  const { plan_digest } = (await dry.json()) as { plan_digest: string };
  const submit = await page.request.post("/api/v1/gateway/changes", {
    headers: { "Idempotency-Key": randomUUID(), "If-Match": etag, "Content-Type": "application/json" },
    data: { operation: "apply_desired_state", state, plan_digest, confirm_timeout_seconds: 300 },
  });
  expect(submit.ok(), await submit.text()).toBeTruthy();
  const id = ((await submit.json()) as { id: string }).id;
  await expect.poll(async () => changeStatus(page, id), { timeout: 30_000 }).toBe("pending");
  return id;
}

async function changeStatus(page: Page, id: string): Promise<string> {
  const response = await page.request.get(`/api/v1/gateway/changes/${encodeURIComponent(id)}`);
  return response.ok() ? ((await response.json()) as { status: string }).status : `HTTP ${response.status()}`;
}

/** Confirm or roll back a pending change and wait until it is decided. */
async function decide(page: Page, id: string, verb: "confirm" | "rollback") {
  const done = verb === "confirm" ? "confirmed" : "rolled_back";
  await expect
    .poll(
      async () => {
        const status = await changeStatus(page, id);
        if (status === "pending") {
          await page.request.post(`/api/v1/gateway/changes/${encodeURIComponent(id)}/${verb}`, {
            headers: { "Idempotency-Key": randomUUID(), "Content-Type": "application/json" },
          });
        }
        return status;
      },
      { timeout: 30_000, intervals: [500, 1000] },
    )
    .toBe(done);
}

/** Dry run of an edited desired state on the Gateway (nothing is applied). */
async function dryRun(
  page: Page,
  edit: (state: RawState) => void,
): Promise<{ valid: boolean; errors: string[]; confirm_warnings: { code: string; message: string }[] }> {
  const read = await page.request.get("/api/v1/gateway/desired-state");
  const state = (await read.json()) as RawState;
  edit(state);
  const r = await page.request.post("/api/v1/gateway/dry-run", { data: state, headers: { "Content-Type": "application/json", "If-Match": read.headers()["etag"] } });
  expect(r.ok(), await r.text()).toBeTruthy();
  return r.json();
}

/** SWR refetches on window focus; the change banner refetches on its own poll. */
async function refocus(page: Page) {
  await page.evaluate(() => {
    window.dispatchEvent(new Event("focus"));
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

/** The form shows the stale state: Check and Apply are blocked, nothing is planned. */
async function expectStale(page: Page) {
  await expect(async () => {
    await refocus(page);
    await expect(page.getByTestId("stale-note")).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 30_000 });
  await expect(page.getByTestId("apply-hint")).toContainText("Changed on the Gateway");
  await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeDisabled();
  await expect(page.getByTestId("apply-gateway-change")).toBeDisabled();
}

/**
 * Check, open the Apply dialog and expect dry-run warnings that need an
 * acknowledgement: Apply stays disabled until "Apply anyway" is ticked.
 * Closes the dialog without applying.
 */
async function expectAckRequired(page: Page, info: TestInfo, text: string, shot: string) {
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("check-dry-run")).toHaveAttribute("data-state", "warn", { timeout: 30_000 });
  await expect(page.getByTestId("check-dry-run")).toContainText(text);
  const openApply = page.getByTestId("apply-gateway-change");
  await openApply.click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  await expect(dialog.getByTestId("confirm-warnings")).toContainText(text);
  const submit = dialog.getByTestId("gateway-apply-submit");
  const acknowledgment = dialog.getByTestId("apply-anyway");
  await expect(submit).toBeDisabled();
  await acknowledgment.check();
  await expect(submit).toBeEnabled();
  await shoot(page, info, shot);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();

  await openApply.click();
  await expect(dialog.getByTestId("confirm-warnings")).toContainText(text);
  await expect(acknowledgment).not.toBeChecked();
  await expect(submit).toBeDisabled();
  await shoot(page, info, `${shot}-reopened`);
  await acknowledgment.check();
  await expect(submit).toBeEnabled();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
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
  await applyGatewayDialog(page);
  await confirm(page);
  await expect(page).toHaveURL(listUrl);
}

test("Gateway overview: status hostname skips the rendered /etc/hostname generator comment (#1019)", async ({ page }, info) => {
  const status = await page.request.get("/api/v1/gateway/status");
  await expect(status).toBeOK();
  const { hostname } = (await status.json()) as { hostname: string };
  expect(hostname).toBe("gw");
  expect(hostname).not.toContain("#");

  await page.goto("/gateway/");
  await expect(page.getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
  await expect(page.getByText(/gw · .*WAN on/)).toBeVisible();
  await expect(page.getByText("# generated by panoptikon-gw")).toHaveCount(0);
  await shoot(page, info, "gateway-overview-hostname");
});

test("Gateway DNS: add, edit and delete a host override; split horizon carve-out from the redirect warning", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/dashboard/");
  // The Gateway group of the menu appears once /api/v1/modules reports the capabilities.
  await page.getByLabel("Main navigation").getByRole("link", { name: "DNS", exact: true }).click();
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

  // Another client's active lease on the address: a warning in the form and
  // the dry run; Apply asks to acknowledge it and never blocks.
  await page.goto("/gateway/dhcp/new/");
  await page.locator("#res-mac").fill("02:00:00:00:00:77");
  await page.locator("#res-ip").fill("10.99.0.155");
  await expect(page.getByTestId("res-ip-warning")).toContainText("10.99.0.155 is leased to e2e-phone");
  await expect(page.getByTestId("check-conflict")).toHaveCount(0); // local checks show after Check
  await expectAckRequired(page, info, "10.99.0.155 is leased to another client (02:00:00:00:00:55)", "dhcp-lease-conflict");
  await expect(page.getByTestId("check-conflict")).toHaveAttribute("data-state", "warn");
  const leased = await dryRun(page, (s) =>
    s.dhcp.reservations.push({ mac: "02:00:00:00:00:77", ip: "10.99.0.155", hostname: null, description: null, default_lease_secs: null, max_lease_secs: null }),
  );
  expect(leased.valid).toBe(true);
  expect(leased.confirm_warnings.map((w) => w.code)).toEqual(["lease_conflict"]);
  await page.goto("/gateway/dhcp/");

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
  // #1018: while its change is pending the list already holds the new entry;
  // the form must not report its own submission as a duplicate.
  await expect(async () => {
    const fetched = page.waitForResponse((r) => r.url().endsWith("/api/v1/gateway/dhcp/reservations"), { timeout: 3_000 });
    await refocus(page);
    const rows = (await (await fetched).json()) as { mac: string }[];
    expect(rows.some((r) => r.mac === "02:00:00:00:00:55")).toBe(true);
  }).toPass({ timeout: 30_000 });
  await page.waitForTimeout(500);
  await expect(page.getByTestId("apply-hint")).toContainText("Applied. Confirm in the banner");
  await expect(page.getByTestId("res-mac-error")).toHaveCount(0);
  await expect(page.getByTestId("res-ip-error")).toHaveCount(0);
  await shoot(page, info, "dhcp-own-change-pending");
  await confirm(page);
  await expect(page).toHaveURL(/\/gateway\/dhcp\/reservation\/\?mac=02%3A00%3A00%3A00%3A00%3A55/);
  await page.reload();
  await expect(page.getByTestId("reservation-settings")).toContainText("Slice reservation");
  await shoot(page, info, "dhcp-reservation");

  // No Confirm: the Gateway restores the previous generation at the configured deadline.
  const confirmSeconds = 30;
  await page.evaluate(([key, seconds]) => localStorage.setItem(key, String(seconds)), [WINDOW_KEY, confirmSeconds] as const);
  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#res-hostname").fill("slice-expiring");
  const expiringId = await checkAndApply(page, "slice-expiring", { waitForPending: false });
  await page.getByRole("tab", { name: "Overview" }).click();
  // Overview shows the confirmed entry (one snapshot with Edit and Delete), not the pending value.
  await expect(page.getByTestId("reservation-settings")).not.toContainText("slice-expiring");
  const reservationUrl = page.url();

  // #1020: the banner keeps naming the change on another page, after a full load.
  const expiringTitle = changeBanner(page, expiringId).getByTestId("change-title");
  await expect(expiringTitle).toHaveText("DHCP reservation changed: 02:00:00:00:00:55 → 10.99.0.44");
  await page.goto("/gateway/dhcp/");
  await expect(expiringTitle).toHaveText("DHCP reservation changed: 02:00:00:00:00:55 → 10.99.0.44", { timeout: 15_000 });
  // A browser that did not submit it names it from the Gateway's state diff.
  const submissions = await page.evaluate(() => {
    const v = localStorage.getItem("panoptikon.gateway.submissions");
    localStorage.removeItem("panoptikon.gateway.submissions");
    return v;
  });
  expect(submissions).toContain(expiringId);
  await page.reload();
  await expect(expiringTitle).toHaveText("DHCP reservation changed: 02:00:00:00:00:55", { timeout: 15_000 });
  await page.evaluate((v) => localStorage.setItem("panoptikon.gateway.submissions", v!), submissions);
  await page.reload();
  await expect(expiringTitle).toHaveText("DHCP reservation changed: 02:00:00:00:00:55 → 10.99.0.44", { timeout: 15_000 });

  await expect.poll(() => changeStatus(page, expiringId), {
    timeout: confirmSeconds * 1_000 + GATEWAY_APPLY_TIMEOUT,
  }).toBe("rolled_back");
  await expect(changeBanner(page, expiringId)).toContainText("rolled back automatically", { timeout: 15_000 });
  await expect(expiringTitle).toHaveText("DHCP reservation changed: 02:00:00:00:00:55 → 10.99.0.44");
  await expect(changeBanner(page, expiringId).getByTestId("change-result")).toContainText("restored generation");
  await shoot(page, info, "dhcp-auto-rollback-names-change");
  await page.goto(reservationUrl);
  await expect(page.getByTestId("reservation-settings")).not.toContainText("slice-expiring");
  await shoot(page, info, "dhcp-after-auto-rollback");
  await page.reload();
  await expect(page.getByTestId("reservation-settings")).not.toContainText("slice-expiring");
  await page.evaluate((k) => localStorage.removeItem(k), WINDOW_KEY);

  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#res-description").fill("Unapplied reservation draft");
  await page.getByRole("button", { name: "Delete…" }).click();
  // The banner mounts only when POST /changes answers (5-10 s on CI); wait
  // for that response and this change's banner, as every other Apply does.
  await applyGatewayDialog(page);
  await expect(async () => {
    const fetched = page.waitForResponse((r) => r.url().endsWith("/api/v1/gateway/dhcp/reservations"), { timeout: 3_000 });
    await refocus(page);
    const rows = (await (await fetched).json()) as { mac: string }[];
    expect(rows.some((r) => r.mac === "02:00:00:00:00:55")).toBe(false);
  }).toPass({ timeout: 30_000 });
  await expect(page.locator("#res-description")).toHaveValue("Unapplied reservation draft");
  await expect(page.getByTestId("entry-missing")).toHaveCount(0);
  await shoot(page, info, "dhcp-pending-delete-keeps-draft");
  await confirm(page);
  await expect(page).toHaveURL(/\/gateway\/dhcp\/\?tab=reservations/);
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
  await page.getByRole("radio", { name: "UDP", exact: true }).click();
  await page.locator("#pf-wan-port").fill("55123");
  await page.locator("#pf-target").fill("10.99.0.44");
  await page.locator("#pf-target-port").fill("55000");
  await page.locator("#pf-description").fill("Slice forward");
  await expect(page.getByTestId("what-changes")).toContainText("55123");
  await checkAndApply(page, "55123");
  await shoot(page, info, "port-forward-pending");
  await confirm(page);
  await expect(page).toHaveURL(/\/gateway\/port-forwards\/rule\/\?id=udp-55123/);
  await page.reload();
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.44:55000");

  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#pf-target-port").fill("55001");
  const editId = await checkAndApply(page, "55001");
  await expect.poll(() => changeStatus(page, editId), { timeout: GATEWAY_APPLY_TIMEOUT }).toBe("pending");
  const [rollback] = await Promise.all([
    page.waitForResponse((r) => r.url().endsWith(`/api/v1/gateway/changes/${editId}/rollback`) && r.request().method() === "POST"),
    changeBanner(page, editId).getByRole("button", { name: "Roll back", exact: true }).click(),
  ]);
  expect(rollback.ok(), await rollback.text()).toBeTruthy();
  await expect.poll(() => changeStatus(page, editId), { timeout: GATEWAY_APPLY_TIMEOUT }).toBe("rolled_back");
  await expect(changeBanner(page, editId)).toContainText("rolled back manually", { timeout: 15_000 });
  await page.reload();
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.44:55000");

  await deleteEntry(page, /\/gateway\/port-forwards\/$/);
  await page.reload();
  await expect(page.getByTestId("forward-row-tcp-443")).toBeVisible();
  await expect(page.getByTestId("forward-row-udp-55123")).toHaveCount(0);

  // Outbound shadowing is a warning: covered only by static-port mappings
  // keeps the static port (no warning); earlier mappings without static
  // port take it away (warning, Apply asks to acknowledge it).
  await page.goto("/gateway/port-forwards/new/?type=outbound");
  await page.locator("#ob-source").fill("10.99.0.150");
  await page.locator("#ob-port").fill("3074");
  await expect(page.getByTestId("ob-source-warning")).toHaveCount(0);
  const shadowed = await dryRun(page, (s) => {
    s.nat.outbound_mappings.push({ source: "10.99.0.32/27", protocol: null, static_port: false, description: "broad" });
    s.nat.outbound_mappings.push({ source: "10.99.0.44/32", protocol: "udp", source_port: 51820, static_port: true, description: "shadowed" });
  });
  expect(shadowed.valid).toBe(true);
  expect(shadowed.confirm_warnings.map((w) => w.message).join(" ")).toContain(
    "outbound mapping 10.99.0.44/32 udp:51820: earlier mappings without static port (10.99.0.32/27)",
  );

  // Separate TCP and UDP rules together cover a TCP+UDP mapping.
  const split = (m: RawState) => m.description === "split e2e";
  await concurrentChange(page, (s) => {
    s.nat.outbound_mode = "hybrid";
    s.nat.outbound_mappings.push({ source: "10.99.0.32/27", protocol: "tcp", static_port: false, description: "split e2e" });
    s.nat.outbound_mappings.push({ source: "10.99.0.32/27", protocol: "udp", static_port: false, description: "split e2e" });
  });
  await page.goto("/gateway/port-forwards/new/?type=outbound");
  await page.locator("#ob-source").fill("10.99.0.44");
  await page.getByRole("radio", { name: "TCP + UDP" }).click();
  await expect(page.getByTestId("ob-source-warning")).toContainText("Earlier mappings without static port (10.99.0.32/27/tcp, 10.99.0.32/27/udp)");
  await expectAckRequired(page, info, "outbound mapping 10.99.0.44/32 tcp/udp: earlier mappings without static port (10.99.0.32/27 tcp, 10.99.0.32/27 udp)", "outbound-split-shadowed");
  await concurrentChange(page, (s) => (s.nat.outbound_mappings = s.nat.outbound_mappings.filter((m: RawState) => !split(m))));

  // Outbound NAT: a static-port mapping.
  await page.goto("/gateway/port-forwards/new/?type=outbound");
  await page.locator("#ob-source").fill("10.99.0.44");
  await page.locator("#ob-port").fill("51820");
  await page.locator("#ob-description").fill("Slice static port");
  await checkAndApply(page, "51820");
  await confirm(page);
  await expect(page).toHaveURL(/tab=outbound/);
  await page.reload();
  const mapping = page.locator('[data-mapping="10.99.0.44/32/udp:51820"]');
  await expect(mapping).toContainText("static");
  await shoot(page, info, "outbound-nat");
  await mapping.getByRole("button", { name: /^Delete / }).click();
  await page.getByTestId("gateway-apply-submit").click();
  await confirm(page);
  await page.reload();
  await expect(mapping).toHaveCount(0);
});

test("Gateway DNS forms explain why IPv6 addresses with zone IDs are rejected", async ({ page }, info) => {
  await page.goto("/gateway/dns/new/");
  await page.locator("#dns-name").fill("scoped.example.test");
  await page.locator("#dns-address").fill("fe80::1%eth0");
  for (const kind of ["Host override", "Redirect zone", "Carve-out", "Single name", "Domain override"]) {
    await page.getByRole("radio", { name: kind, exact: true }).click();
    await expect(page.getByTestId("dns-address-error")).toContainText("IPv6 zone IDs are not supported");
    await expect(page.getByTestId("apply-gateway-change")).toBeDisabled();
  }
  await shoot(page, info, "dns-record-zone-id");
  await page.getByRole("radio", { name: "Host override", exact: true }).click();
  await page.locator("#dns-address").fill("fe80::1");
  await expect(page.getByTestId("dns-address-error")).toHaveCount(0);
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("check-address")).toHaveAttribute("data-state", "ok");

  await page.goto("/gateway/dns/?tab=resolver");
  await page.locator("#upstream-servers").fill("1.1.1.1, fe80::1%eth0");
  await expect(page.getByTestId("upstream-servers-error")).toContainText("IPv6 zone IDs are not supported");
  await expect(page.getByTestId("apply-gateway-change")).toBeDisabled();
  await shoot(page, info, "dns-upstream-zone-id");
});

test("Gateway resolver settings: a concurrent change is never reverted; Apply, Confirm, reload", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/gateway/dns/?tab=resolver");
  const upstream = page.locator("#upstream-servers");
  const dnssec = page.locator("#dns-dnssec");
  await expect(upstream).toHaveValue("1.1.1.1, 1.0.0.1");
  await expect(dnssec).toHaveAttribute("aria-checked", "true");

  // Operator A turns DNSSEC off; meanwhile operator B changes the upstream servers.
  await dnssec.click();
  await expect(dnssec).toHaveAttribute("aria-checked", "false");
  await concurrentChange(page, (s) => (s.dns.upstream_servers = ["8.8.8.8", "8.8.4.4"]));
  await expectStale(page);
  await shoot(page, info, "dns-resolver-stale");

  // Reload: B's servers, A's draft dropped; A redoes the edit on top of them.
  await page.getByTestId("stale-note").getByRole("button", { name: "Reload current values" }).click();
  await expect(page.getByTestId("stale-note")).toHaveCount(0);
  await expect(upstream).toHaveValue("8.8.8.8, 8.8.4.4");
  await expect(dnssec).toHaveAttribute("aria-checked", "true");
  await dnssec.click();
  await expect(page.getByTestId("what-changes")).not.toContainText(/upstream servers/i);
  await checkAndApply(page);
  await confirm(page);
  await expect(page.getByTestId("stale-note")).toHaveCount(0);

  // Save → reload roundtrip: both changes are there.
  await page.reload();
  await expect(upstream).toHaveValue("8.8.8.8, 8.8.4.4");
  await expect(dnssec).toHaveAttribute("aria-checked", "false");

  await concurrentChange(page, (s) => {
    s.dns.upstream_servers = ["1.1.1.1", "1.0.0.1"];
    s.dns.dnssec = true;
  });
});

test("Gateway DHCP scope: a concurrent change is never reverted; Apply, Confirm, reload", async ({ page }, info) => {
  test.setTimeout(180_000);
  await page.goto("/gateway/dhcp/?tab=scope");
  const lease = page.locator("#scope-lease");
  const maxLease = page.locator("#scope-max-lease");
  await expect(lease).toHaveValue("7200");
  await expect(maxLease).toHaveValue("86400");

  await lease.fill("3600");
  await concurrentChange(page, (s) => (s.dhcp.max_lease_secs = 43200));
  await expectStale(page);
  await shoot(page, info, "dhcp-scope-stale");

  await page.getByTestId("stale-note").getByRole("button", { name: "Reload current values" }).click();
  await expect(maxLease).toHaveValue("43200");
  await expect(lease).toHaveValue("7200");
  await lease.fill("3600");
  await expect(page.getByTestId("what-changes")).not.toContainText(/max lease/i);
  await checkAndApply(page);
  await confirm(page);

  await page.reload();
  await expect(lease).toHaveValue("3600");
  await expect(maxLease).toHaveValue("43200");

  await concurrentChange(page, (s) => {
    s.dhcp.default_lease_secs = 7200;
    s.dhcp.max_lease_secs = 86400;
  });
});

test("Gateway resolver settings: a foreign pending value fetched before the banner knows of it, then rolled back, keeps the draft", async ({ page }, info) => {
  test.setTimeout(120_000);
  await page.goto("/gateway/dns/?tab=resolver");
  const dnssec = page.locator("#dns-dnssec");
  await expect(dnssec).toHaveAttribute("aria-checked", "true");
  await dnssec.click();
  await expect(dnssec).toHaveAttribute("aria-checked", "false");

  // The change banner does not learn about the pending change yet.
  const hidePending = (route: Route) =>
    route.request().method() === "GET"
      ? route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ changes: [], pending_change_id: null }) })
      : route.continue();
  await page.route("**/api/v1/gateway/changes?*", hidePending);

  // Another operator applies the same value and does not confirm it; a
  // focus refetch serves that pending value to the page.
  const id = await submitChange(page, (s) => (s.dns.dnssec = false));
  await expect(async () => {
    const fetched = page.waitForResponse((r) => r.url().includes("/api/v1/gateway/dns/settings"), { timeout: 3_000 });
    await refocus(page);
    expect(((await (await fetched).json()) as { dnssec: boolean }).dnssec).toBe(false);
  }).toPass({ timeout: 30_000 });
  await refocus(page);
  await page.waitForTimeout(1_000);

  await decide(page, id, "rollback");
  await page.unroute("**/api/v1/gateway/changes?*", hidePending);
  await expect(async () => {
    const fetched = page.waitForResponse((r) => r.url().includes("/api/v1/gateway/dns/settings"), { timeout: 3_000 });
    await refocus(page);
    expect(((await (await fetched).json()) as { dnssec: boolean }).dnssec).toBe(true);
  }).toPass({ timeout: 30_000 });
  await page.waitForTimeout(1_000);

  // The draft is still a change against the confirmed value.
  await expect(page.getByTestId("stale-note")).toHaveCount(0);
  await expect(dnssec).toHaveAttribute("aria-checked", "false");
  await expect(page.getByTestId("what-changes")).toContainText(/dnssec/i);
  await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeEnabled();
  await shoot(page, info, "dns-resolver-after-foreign-rollback");
});

const outboundOf = async (page: Page) =>
  ((await (await page.request.get("/api/v1/gateway/desired-state")).json()) as RawState).nat.outbound_mappings as RawState[];

test("Gateway outbound NAT: rows are positions; deleting a duplicate removes that row", async ({ page }, info) => {
  test.setTimeout(150_000);
  const A = { source: "10.99.0.44/32", protocol: "udp", source_port: 51820, static_port: true, description: "dup e2e" };
  const B = { source: "10.99.0.32/27", protocol: null, static_port: false, description: "dup e2e broad" };
  const base = (await outboundOf(page)).length;
  await concurrentChange(page, (s) => {
    s.nat.outbound_mode = "hybrid";
    s.nat.outbound_mappings.push({ ...A }, { ...B }, { ...A });
  });
  await page.goto("/gateway/port-forwards/?tab=outbound");
  const row = (n: number) => page.getByTestId(`outbound-row-${n}`);
  await expect(row(base + 3)).toHaveAttribute("data-mapping", "10.99.0.44/32/udp:51820");
  await shoot(page, info, "outbound-duplicates");

  // Row 3 of [static A, random B, copy of A]: that row goes, A and B stay in order.
  await row(base + 3).getByRole("button", { name: /^Delete row / }).click();
  await page.getByTestId("gateway-apply-submit").click();
  await confirm(page);
  let left = (await outboundOf(page)).slice(base);
  expect(left.map((m) => m.description)).toEqual(["dup e2e", "dup e2e broad"]);

  // After a reload, row 2 (B) goes.
  await page.reload();
  await row(base + 2).getByRole("button", { name: /^Delete row / }).click();
  await page.getByTestId("gateway-apply-submit").click();
  await confirm(page);
  left = (await outboundOf(page)).slice(base);
  expect(left.map((m) => m.description)).toEqual(["dup e2e"]);
  await concurrentChange(page, (s) => (s.nat.outbound_mappings = s.nat.outbound_mappings.slice(0, base)));
});

test("Gateway Apply: a retry of the same plan sends the same Idempotency-Key", async ({ page }) => {
  test.setTimeout(120_000);
  await page.goto("/gateway/port-forwards/new/");
  await page.getByRole("radio", { name: "UDP", exact: true }).click();
  await page.locator("#pf-wan-port").fill("55124");
  await page.locator("#pf-target").fill("10.99.0.44");
  await page.locator("#pf-target-port").fill("55000");
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await expect(page.getByTestId("ready-callout")).toBeVisible({ timeout: 30_000 });

  // The first POST /changes fails before it reaches the Gateway; the retry goes through.
  const keys: string[] = [];
  await page.route("**/api/v1/gateway/changes", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    keys.push(route.request().headers()["idempotency-key"] ?? "");
    if (keys.length === 1) {
      return route.fulfill({ status: 503, contentType: "application/json", body: JSON.stringify({ code: "unavailable", message: "Gateway briefly unavailable" }) });
    }
    return route.continue();
  });
  await page.getByTestId("apply-gateway-change").click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  await dialog.getByTestId("gateway-apply-submit").click();
  await expect(dialog).toContainText("Gateway briefly unavailable");
  await dialog.getByTestId("gateway-apply-submit").click();
  await expect(dialog).toBeHidden({ timeout: 30_000 });
  await expect(banner(page)).toHaveAttribute("data-state", "pending");
  expect(keys).toHaveLength(2);
  expect(keys[0]).toMatch(/^ui-/);
  expect(keys[1]).toBe(keys[0]);
  await page.unroute("**/api/v1/gateway/changes");
  await banner(page).getByRole("button", { name: "Roll back", exact: true }).click();
  await expect(banner(page)).toHaveAttribute("data-state", "rolled_back", { timeout: 30_000 });
});

test("Gateway reservation: a foreign pending change of the entry does not reset the Edit draft", async ({ page }, info) => {
  test.setTimeout(120_000);
  await page.goto("/gateway/dhcp/reservation/?mac=aa:bb:cc:00:00:01");
  await page.getByRole("tab", { name: "Edit" }).click();
  await page.locator("#res-description").fill("draft e2e");

  // The banner does not learn of the pending change; a focus refetch serves it.
  const hidePending = (route: Route) =>
    route.request().method() === "GET"
      ? route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ changes: [], pending_change_id: null }) })
      : route.continue();
  await page.route("**/api/v1/gateway/changes?*", hidePending);
  const id = await submitChange(page, (s) => (s.dhcp.reservations.find((r: RawState) => r.mac === "aa:bb:cc:00:00:01").description = "foreign pending"));
  await expect(async () => {
    const fetched = page.waitForResponse((r) => r.url().includes("/api/v1/gateway/dhcp/reservations"), { timeout: 3_000 });
    await refocus(page);
    expect(JSON.stringify(await (await fetched).json())).toContain("foreign pending");
  }).toPass({ timeout: 30_000 });
  await page.waitForTimeout(1_000);
  await expect(page.locator("#res-description")).toHaveValue("draft e2e");
  await shoot(page, info, "dhcp-reservation-draft-kept");

  await decide(page, id, "rollback");
  await page.unroute("**/api/v1/gateway/changes?*", hidePending);
  await refocus(page);
  await page.waitForTimeout(1_000);
  await expect(page.locator("#res-description")).toHaveValue("draft e2e");
});

test("Gateway outbound NAT: a Delete from a stale list is refused and never removes the last copy", async ({ page }, info) => {
  test.setTimeout(120_000);
  const A = { source: "10.99.0.44/32", protocol: "udp", source_port: 51820, static_port: true, description: "stale e2e" };
  const B = { source: "10.99.0.32/27", protocol: null, static_port: false, description: "stale e2e broad" };
  const base = (await outboundOf(page)).length;
  await concurrentChange(page, (s) => {
    s.nat.outbound_mode = "hybrid";
    s.nat.outbound_mappings.push({ ...A }, { ...A }, { ...B });
  });

  // Operator 2 opens the list [A, A, B]; the banner does not refresh it.
  const hidePending = (route: Route) =>
    route.request().method() === "GET"
      ? route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ changes: [], pending_change_id: null }) })
      : route.continue();
  await page.route("**/api/v1/gateway/changes?*", hidePending);
  await page.goto("/gateway/port-forwards/?tab=outbound");
  const row = (n: number) => page.getByTestId(`outbound-row-${n}`);
  await expect(row(base + 3)).toHaveAttribute("data-mapping", "10.99.0.32/27");

  // Operator 1 deletes row 1 of the three: the Gateway now has [A, B].
  await concurrentChange(page, (s) => s.nat.outbound_mappings.splice(base, 1));

  // Operator 2 deletes row 1 in the stale view: refused at Check, nothing is submitted.
  await row(base + 1).getByRole("button", { name: /^Delete row / }).click();
  await expect(page.getByRole("alert").filter({ hasText: STALE_VIEW })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByTestId("gateway-apply-dialog")).toHaveCount(0);
  await shoot(page, info, "outbound-stale-delete");
  const left = (await outboundOf(page)).slice(base);
  expect(left.map((m) => m.description)).toEqual(["stale e2e", "stale e2e broad"]);

  await page.unroute("**/api/v1/gateway/changes?*", hidePending);
  await concurrentChange(page, (s) => (s.nat.outbound_mappings = s.nat.outbound_mappings.slice(0, base)));
});

test("Gateway entry page: no Delete, Edit or Restore until its snapshot loads, none after it fails", async ({ page }) => {
  test.setTimeout(60_000);
  // Loading: the snapshot does not answer yet.
  let release: () => void = () => {};
  const held = new Promise<void>((r) => (release = r));
  const hold = async (route: Route) => {
    await held;
    await route.continue();
  };
  await page.route("**/api/v1/gateway/desired-state", hold);
  await page.goto("/gateway/port-forwards/rule/?id=tcp-443");
  await page.waitForTimeout(1_500);
  await expect(page.getByRole("button", { name: "Delete…" })).toHaveCount(0);
  await expect(page.getByRole("tab", { name: "History" })).toHaveCount(0);
  release();
  await expect(page.getByRole("button", { name: "Delete…" })).toBeEnabled({ timeout: 15_000 });
  await page.unroute("**/api/v1/gateway/desired-state", hold);

  // Failed: the error, and still no actions.
  const fail = (route: Route) => route.fulfill({ status: 503, contentType: "application/json", body: JSON.stringify({ code: "unavailable", message: "Snapshot unavailable" }) });
  await page.route("**/api/v1/gateway/desired-state", fail);
  await page.reload();
  await expect(page.getByText("Snapshot unavailable")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("button", { name: "Delete…" })).toHaveCount(0);
  await expect(page.getByRole("tab", { name: "History" })).toHaveCount(0);
  await expect(page.getByRole("tab", { name: "Edit" })).toHaveCount(0);
  await page.unroute("**/api/v1/gateway/desired-state", fail);
});

test("Gateway entry page: Overview and Delete read the same snapshot; a changed rule is refused", async ({ page }, info) => {
  test.setTimeout(90_000);
  const hidePending = (route: Route) =>
    route.request().method() === "GET"
      ? route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ changes: [], pending_change_id: null }) })
      : route.continue();
  await page.route("**/api/v1/gateway/changes?*", hidePending);
  await page.goto("/gateway/port-forwards/rule/?id=tcp-443");
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.30:443");

  // Another operator points the rule elsewhere after the page loaded.
  await concurrentChange(page, (s) => (s.nat.port_forwards.find((f: RawState) => f.protocol === "tcp" && f.external_port === 443).target = "10.99.0.31"));
  // The page still shows what it would delete; Delete refuses instead of removing the moved rule.
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.30:443");
  await page.getByRole("button", { name: "Delete…" }).click();
  await expect(page.getByRole("alert").filter({ hasText: STALE_VIEW })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByTestId("gateway-apply-dialog")).toHaveCount(0);
  await shoot(page, info, "forward-stale-delete");
  const kept = ((await (await page.request.get("/api/v1/gateway/desired-state")).json()) as RawState).nat.port_forwards.find(
    (f: RawState) => f.protocol === "tcp" && f.external_port === 443,
  );
  expect(kept.target).toBe("10.99.0.31");

  // A reload shows the new snapshot, consistently.
  await page.unroute("**/api/v1/gateway/changes?*", hidePending);
  await page.reload();
  await expect(page.getByTestId("forward-settings")).toContainText("10.99.0.31:443");
  await concurrentChange(page, (s) => (s.nat.port_forwards.find((f: RawState) => f.protocol === "tcp" && f.external_port === 443).target = "10.99.0.30"));
});

test("Gateway Check runs again after the Gateway refuses a changed plan", async ({ page }, info) => {
  test.setTimeout(90_000);
  const digests: string[] = [];
  const keys: string[] = [];
  let resumeCheck!: () => void;
  const holdRecheck = new Promise<void>((resolve) => { resumeCheck = resolve; });
  await page.route("**/api/v1/gateway/dry-run", async (route) => {
    const response = await route.fetch();
    expect(route.request().headers()["if-match"]).toBeTruthy();
    expect(response.ok(), await response.text()).toBeTruthy();
    digests.push((await response.json()).plan_digest);
    if (digests.length === 2) await holdRecheck;
    await route.fulfill({ response });
  });
  await page.route("**/api/v1/gateway/changes", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    const body = route.request().postDataJSON();
    expect(body.plan_digest).toMatch(/^[a-f0-9]{64}$/);
    expect(body.plan_digest).toBe(digests.at(-1));
    keys.push(route.request().headers()["idempotency-key"]);
    if (keys.length === 1) {
      // Exercise a real Gateway 409 through the Controller proxy.
      const response = await route.fetch({ postData: { ...body, plan_digest: "0".repeat(64) } });
      expect(response.status()).toBe(409);
      expect((await response.json()).code).toBe("plan_changed");
      return route.fulfill({ response });
    }
    return route.continue();
  });

  await page.goto("/gateway/dns/new/");
  await page.locator("#dns-name").fill("plan-recheck.example.test");
  await page.locator("#dns-address").fill("10.99.0.64");
  await page.getByRole("button", { name: "Check", exact: true }).last().click();
  await page.getByTestId("apply-gateway-change").click();
  const dialog = page.getByTestId("gateway-apply-dialog");
  const apply = dialog.getByTestId("gateway-apply-submit");
  await apply.click();
  const error = dialog.getByTestId("gateway-apply-error");
  try {
    await expect(error).toContainText("The configuration changed. Run Check again.");
    await expect(apply).toBeDisabled();
    await page.screenshot({ path: info.outputPath("plan-changed-rechecking.png") });
  } finally {
    resumeCheck();
  }
  await expect.poll(() => digests.length).toBe(2);
  await expect(apply).toBeEnabled();
  await expect(error).toHaveCount(0);

  const submitted = page.waitForResponse((response) =>
    response.url().endsWith("/api/v1/gateway/changes") && response.request().method() === "POST" && response.status() === 202,
  );
  await apply.click();
  const change = await (await submitted).json();
  await expect(banner(page)).toHaveAttribute("data-state", "pending");
  expect(keys[1]).not.toBe(keys[0]);
  await decide(page, change.id, "rollback");
});

test("Gateway entry blocks actions after a failed focus refetch and recovers on reload", async ({ page }, info) => {
  test.setTimeout(60_000);
  await page.goto("/gateway/port-forwards/rule/?id=tcp-443");
  await expect(page.getByTestId("forward-settings")).toBeVisible();
  const del = page.getByRole("button", { name: "Delete…" });
  const edit = page.getByRole("tab", { name: "Edit" });
  const history = page.getByRole("tab", { name: "History" });
  await expect(del).toBeEnabled();
  await expect(edit).toBeEnabled();
  await expect(history).toBeEnabled();

  const path = "**/api/v1/gateway/desired-state";
  const fail = (route: Route) => route.fulfill({
    status: 503,
    json: { code: "unavailable", message: "Snapshot refetch unavailable" },
  });
  await page.route(path, fail);
  await expect(async () => {
    await refocus(page);
    await expect(page.getByRole("alert").filter({ hasText: "Snapshot refetch unavailable" })).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 20_000 });
  await expect(del).toHaveCount(0);
  await expect(edit).toHaveCount(0);
  await expect(history).toHaveCount(0);
  await page.screenshot({ path: info.outputPath("gateway-snapshot-refetch-error.png") });

  await page.unroute(path, fail);
  await page.reload();
  await expect(del).toBeEnabled();
  await expect(edit).toBeEnabled();
  await expect(history).toBeEnabled();
  await expect(page.getByText("Snapshot refetch unavailable")).toHaveCount(0);
});
