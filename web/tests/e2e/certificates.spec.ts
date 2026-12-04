import { test, expect, login } from "../../e2e/fixtures";
import type { Route } from "@playwright/test";

/** Certificates from live TLS probing (#916). */

const RESPONSE = {
  probe_running: false,
  last_probe_at: new Date(Date.now() - 5 * 60_000).toISOString(),
  interval_secs: 21600,
  probe_host: "10.0.0.32",
  probe_port: 443,
  threshold_days: 14,
  certificates: [
    {
      domain: "broken.example.com", via: "dns", endpoint: "broken.example.com:443", proxy_host_id: "h3",
      issuer: null, subject: null, sans: [], not_before: null, not_after: null, serial: null,
      fingerprint_sha256: null, chain_valid: null, days_remaining: null, status: "error",
      error: "handshake failed: received fatal alert: UnrecognizedName", probed_at: new Date().toISOString(),
    },
    {
      domain: "soon.example.com", via: "caddy", endpoint: "10.0.0.32:443", proxy_host_id: "h2",
      issuer: "C=US, O=Let's Encrypt, CN=E6", subject: "CN=*.example.com", sans: ["*.example.com"],
      not_before: "2026-09-06T00:00:00Z", not_after: "2026-12-09T00:00:00Z", serial: "04:ab",
      fingerprint_sha256: "9f3a", chain_valid: true, days_remaining: 5, status: "expiring", error: null,
      probed_at: new Date().toISOString(),
    },
    {
      domain: "ok.example.com", via: "dns", endpoint: "ok.example.com:443", proxy_host_id: "h1",
      issuer: "C=US, O=Let's Encrypt, CN=E6", subject: "CN=*.example.com", sans: ["*.example.com"],
      not_before: "2026-11-01T00:00:00Z", not_after: "2027-01-30T00:00:00Z", serial: "04:cd",
      fingerprint_sha256: "aa11", chain_valid: true, days_remaining: 57, status: "ok", error: null,
      probed_at: new Date().toISOString(),
    },
  ],
};

test.describe("SSL Certificates page", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("does not reference Nginx Proxy Manager", async ({ page }) => {
    await page.goto("/certificates/");
    await page.waitForLoadState("networkidle");
    const body = await page.textContent("body");
    expect(body).not.toContain("Nginx Proxy Manager");
    await expect(page.getByRole("heading", { name: "SSL Certificates" })).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/certificates-no-npm.png", fullPage: true });
  });

  test("renders probe results with status badges", async ({ page }) => {
    await page.route("**/api/v1/caddy/certificates", (r: Route) => r.fulfill({ json: RESPONSE }));
    await page.goto("/certificates/");
    const rows = page.getByTestId("cert-row");
    await expect(rows).toHaveCount(3, { timeout: 15000 });
    await expect(rows.nth(0)).toContainText("broken.example.com");
    await expect(rows.nth(0).getByTestId("cert-status")).toHaveText("Error");
    await expect(rows.nth(1).getByTestId("cert-status")).toHaveText("Expiring in 5d");
    await expect(rows.nth(2).getByTestId("cert-status")).toHaveText("Valid");
    await expect(rows.nth(2)).toContainText("E6");
    await expect(page.getByTestId("cert-probe-status")).toContainText("target 10.0.0.32:443");
    await expect(page.getByTestId("cert-probe-status")).toContainText("every 6h");
    await page.screenshot({ path: "tests/screenshots/certificates-probe.png", fullPage: true });
  });

  test("probe now polls until the cycle finishes", async ({ page }) => {
    let running = true;
    await page.route("**/api/v1/caddy/certificates", (r: Route) =>
      r.fulfill({ json: { ...RESPONSE, probe_running: running } }),
    );
    await page.route("**/api/v1/caddy/certificates/probe", (r: Route) =>
      r.fulfill({ status: 202, json: { started: true } }),
    );
    await page.goto("/certificates/");
    await expect(page.getByRole("button", { name: "Probing…" })).toBeVisible({ timeout: 15000 });
    running = false;
    await expect(page.getByRole("button", { name: "Probe now" })).toBeEnabled({ timeout: 10000 });
    await page.getByRole("button", { name: "Probe now" }).click();
    await expect(page.getByText("Probe started")).toBeVisible();
  });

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
