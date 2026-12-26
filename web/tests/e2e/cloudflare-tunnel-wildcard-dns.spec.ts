import { test, expect, loginViaApi } from "../../e2e/fixtures";

const TUNNEL = "tunnel.cfargotunnel.com";
const COVERED = "The wildcard record *.example.com covers app.example.com with a proxied CNAME";

const dns = (status: string, message: string, target: string, wildcard?: string) => ({
  configured: status === "configured",
  status,
  message,
  zone_name: "example.com",
  record_type: "CNAME",
  proxied: true,
  target,
  wildcard,
});

const ROUTES = [
  { hostname: "app.example.com", dns: dns("configured", `${COVERED} to ${TUNNEL}.`, TUNNEL, "*.example.com") },
  { hostname: "own.example.com", dns: dns("configured", "own.example.com has a proxied CNAME.", TUNNEL) },
  {
    hostname: "app.dev.example.com",
    dns: dns("conflict", "Covered by a CNAME to 'other.example.net'.", "other.example.net", "*.dev.example.com"),
  },
].map((route) => ({ ...route, service: "http://192.0.2.10:8080", path: null }));

/** The E2E server has no tunnel, so the API is mocked. The rules are tested in the server. */
test("the tunnel page says which wildcard record covers a host", async ({ page }) => {
  await loginViaApi(page);
  await page.route("**/api/v1/cloudflare-tunnel/status", (route) =>
    route.fulfill({
      json: {
        configured: true,
        connected: true,
        tunnel_id: "tunnel",
        tunnel_name: "e2e tunnel",
        created_at: "2026-01-01T00:00:00Z",
        connections: [],
      },
    }),
  );
  await page.route("**/api/v1/cloudflare-tunnel/routes", (route) => route.fulfill({ json: { routes: ROUTES } }));
  await page.goto("/cloudflare-tunnel/");

  const row = (hostname: string) =>
    page.getByRole("row").filter({ has: page.getByRole("link", { name: hostname, exact: true }) });
  await expect(row("app.example.com")).toContainText("DNS ready", { timeout: 15_000 });
  await expect(row("app.example.com").getByText("by wildcard *.example.com", { exact: true })).toBeVisible();
  await expect(row("app.dev.example.com")).toContainText("DNS conflict");
  await expect(row("app.dev.example.com").getByText("by wildcard *.dev.example.com", { exact: true })).toBeVisible();
  await expect(row("own.example.com")).toContainText("DNS ready");
  await expect(row("own.example.com")).not.toContainText("wildcard");

  await row("app.example.com").getByText("DNS ready").hover();
  await expect(page.getByRole("tooltip")).toContainText(COVERED);
  await page.screenshot({ path: "tests/screenshots/cloudflare-tunnel-wildcard-dns.png" });
});
