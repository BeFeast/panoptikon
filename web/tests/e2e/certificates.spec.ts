import { test, expect, login } from "../../e2e/fixtures";
import { certificatesFixture, NPM_CERTIFICATES } from "../../e2e/certificates-fixture";
import type { Page, Route } from "@playwright/test";

/** Certificates module: live TLS probe grouped by certificate (#916). */

async function mockProbe(page: Page, running: () => boolean = () => false) {
  await page.route("**/api/v1/caddy/certificates", (r: Route) =>
    r.fulfill({ json: certificatesFixture({ probe_running: running() }) }),
  );
  await page.route("**/api/v1/npm/certificates", (r: Route) => r.fulfill({ json: NPM_CERTIFICATES }));
}

async function openPage(page: Page) {
  await page.goto("/certificates/");
  await expect(page.getByTestId("cert-group")).toHaveCount(5, { timeout: 15000 });
}

test.describe("Certificates page", () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 1000 });
    await login(page);
  });

  test("groups the probe by certificate with issuer, served-by and expiry", async ({ page }) => {
    await mockProbe(page);
    await openPage(page);
    await expect(page.getByRole("heading", { name: "Certificates", exact: true })).toBeVisible();
    const body = await page.textContent("body");
    expect(body).not.toContain("Nginx Proxy Manager");

    const groups = page.getByTestId("cert-group");
    // Failed handshakes first, then by days left.
    await expect(groups.nth(0).getByTestId("cert-subject")).toHaveText("No certificate");
    await expect(groups.nth(0).getByTestId("cert-error-count")).toHaveText("1 err");
    await expect(groups.nth(1).getByTestId("cert-subject")).toHaveText("nas.lan");
    await expect(groups.nth(1).getByTestId("cert-issuer")).toHaveText("Caddy internal CA");
    await expect(groups.nth(1).getByTestId("cert-days")).toHaveText("6d");
    await expect(groups.nth(2).getByTestId("cert-subject")).toHaveText("grafana.example.com");
    await expect(groups.nth(2).getByTestId("cert-served-by")).toHaveText("NPM");
    await expect(groups.nth(3).getByTestId("cert-subject")).toHaveText("*.example.com");
    await expect(groups.nth(3).getByTestId("cert-issuer")).toHaveText("Let's Encrypt · ACME DNS-01");
    await expect(groups.nth(3).getByTestId("cert-served-by")).toHaveText("Caddy");
    await expect(groups.nth(3)).toContainText("2");
    await expect(groups.nth(4).getByTestId("cert-served-by")).toHaveText("Not Caddy");

    // The failed probe group is open by default and shows the handshake error.
    await expect(page.getByTestId("cert-host-error")).toContainText("UnrecognizedName");
    await expect(page.getByTestId("cert-probe-status")).toContainText("every 6h");
    await expect(page.getByTestId("cert-alerts-state")).toHaveText("on · < 14 d");
    await expect(page.getByTestId("cert-npm")).toContainText("grafana.example.com");
    await expect(page.getByTestId("cert-kpis")).toContainText("Not on Caddy yet");

    await page.getByRole("button", { name: "Expand *.example.com" }).click();
    await expect(page.getByTestId("cert-host-link").filter({ hasText: "app.example.com" })).toHaveCount(2);
    await page.screenshot({ path: "tests/screenshots/certificates-module-dark.png", fullPage: true });
  });

  test("filters: expiring, errors, private TLD, not on Caddy and name lookup", async ({ page }) => {
    await mockProbe(page);
    await openPage(page);
    const subjects = page.getByTestId("cert-subject");

    await page.getByTestId("cert-filter-expiring").click();
    await expect(subjects).toHaveText(["nas.lan", "grafana.example.com"]);
    await page.getByTestId("cert-filter-errors").click();
    await expect(subjects).toHaveText(["No certificate"]);
    await page.getByTestId("cert-filter-private").click();
    await expect(subjects).toHaveText(["nas.lan"]);
    await page.getByTestId("cert-filter-not-caddy").click();
    await expect(subjects).toHaveText(["grafana.example.com", "legacy.example.net"]);
    await page.getByTestId("cert-filter-all").click();
    await expect(subjects).toHaveCount(5);

    await page.getByTestId("cert-search").fill("new.example.com");
    await expect(page.getByTestId("cert-cover")).toContainText("*.example.com");
    await expect(page.getByTestId("cert-cover")).toContainText("Served by Caddy");
    await expect(subjects).toHaveText(["*.example.com"]);
    await page.getByTestId("cert-search").fill("printer.lan");
    await expect(page.getByTestId("cert-cover")).toContainText("Private TLD");
    await page.screenshot({ path: "tests/screenshots/certificates-module-filters.png", fullPage: true });
  });

  test("re-probe now starts a cycle and polls until it finishes", async ({ page }) => {
    let running = false;
    let probes = 0;
    await mockProbe(page, () => running);
    await page.route("**/api/v1/caddy/certificates/probe", (r: Route) => {
      probes += 1;
      running = true;
      return r.fulfill({ status: 202, json: { started: true } });
    });
    await openPage(page);
    await page.getByRole("button", { name: "Re-probe now" }).click();
    await expect(page.getByText("Probe started")).toBeVisible();
    await expect(page.getByRole("button", { name: "Probing…" })).toBeDisabled();
    expect(probes).toBe(1);
    running = false;
    await expect(page.getByRole("button", { name: "Re-probe now" })).toBeEnabled({ timeout: 10000 });
  });

  test("each host links to its host page", async ({ page }) => {
    await mockProbe(page);
    await openPage(page);
    await page.getByRole("button", { name: "Expand *.example.com" }).click();
    await page.getByTestId("cert-host-link").filter({ hasText: "grafana.example.com" }).first().click();
    await expect(page).toHaveURL(/\/caddy\/host\/\?id=h2$/);
  });

  test("expiry alert settings save and reload roundtrip", async ({ page }) => {
    await mockProbe(page);
    await openPage(page);
    await expect(page.locator("#cert-alert-threshold")).toBeVisible({ timeout: 15000 });
    await page.locator("#cert-alert-threshold").fill("21");
    await page.locator("#cert-alert-interval").fill("3600");
    await page.getByTestId("cert-alerts").getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Expiry alert settings saved")).toBeVisible({ timeout: 10000 });
    await page.reload();
    await expect(page.locator("#cert-alert-threshold")).toHaveValue("21", { timeout: 15000 });
    await expect(page.locator("#cert-alert-interval")).toHaveValue("3600");
    await page.locator("#cert-alert-threshold").fill("");
    await page.locator("#cert-alert-interval").fill("");
    await page.getByTestId("cert-alerts").getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Expiry alert settings saved").first()).toBeVisible({ timeout: 10000 });
  });

  test("light theme", async ({ page }) => {
    await mockProbe(page);
    await openPage(page);
    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveClass(/\blight\b/);
    await page.getByRole("button", { name: "Expand *.example.com" }).click();
    // Module tokens switch with the shell: white cards, dark text.
    const kpi = page.getByTestId("cert-kpis").locator(":scope > div").first();
    await expect(kpi).toHaveCSS("background-color", "rgb(255, 255, 255)");
    await expect(page.getByRole("heading", { name: "Certificates", exact: true })).toHaveCSS("color", "rgb(10, 22, 48)");
    await page.screenshot({ path: "tests/screenshots/certificates-module-light.png", fullPage: true });
  });

  test("empty probe shows the empty state", async ({ page }) => {
    await page.route("**/api/v1/caddy/certificates", (r: Route) =>
      r.fulfill({ json: certificatesFixture({ certificates: [] }) }),
    );
    await page.goto("/certificates/");
    await expect(page.getByTestId("cert-empty")).toContainText("No TLS hosts probed yet", { timeout: 15000 });
  });

  // Probe settings on the Caddy page (same backend keys).
  test("probe settings save and reload roundtrip", async ({ page }) => {
    await page.goto("/caddy/");
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#cert-expiry-threshold")).toBeVisible({ timeout: 15000 });
    await page.locator("#cert-probe-host").fill("10.0.0.32");
    await page.locator("#cert-probe-interval").fill("3600");
    await page.locator("#cert-expiry-threshold").fill("21");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Caddy settings saved")).toBeVisible({ timeout: 10000 });
    await page.reload();
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#cert-probe-host")).toHaveValue("10.0.0.32", { timeout: 15000 });
    await expect(page.locator("#cert-probe-interval")).toHaveValue("3600");
    await expect(page.locator("#cert-expiry-threshold")).toHaveValue("21");
    await page.screenshot({ path: "tests/screenshots/certificates-probe-settings.png" });
    await page.locator("#cert-probe-host").fill("");
    await page.locator("#cert-probe-interval").fill("");
    await page.locator("#cert-expiry-threshold").fill("");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Caddy settings saved").first()).toBeVisible({ timeout: 10000 });
  });

  test("invalid probe interval is rejected", async ({ page }) => {
    await page.goto("/caddy/");
    await page.getByRole("tab", { name: "Settings" }).click();
    await expect(page.locator("#cert-probe-interval")).toBeVisible({ timeout: 15000 });
    await page.locator("#cert-probe-interval").fill("60");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText(/at least 300/)).toBeVisible({ timeout: 10000 });
  });
});
