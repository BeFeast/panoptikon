import { test, expect, login } from "../../e2e/fixtures";
import type { Route } from "@playwright/test";

/** NPM import (#915). The E2E job has no NPM, so the backend is mocked. */

const REPORT = {
  dry_run: true,
  npm_proxy_hosts: 5,
  npm_redirection_hosts: 1,
  npm_access_lists: 1,
  npm_streams: 0,
  npm_dead_hosts: 0,
  created: 3,
  updated: 1,
  recreated: [],
  skipped: [
    {
      npm_kind: "proxy",
      npm_id: 9,
      domain: "m.example.com",
      reason: "domain m.example.com already exists (manual)",
      existing_forward: "http://192.0.2.9:80",
    },
  ],
  needs_review: [
    {
      npm_kind: "proxy",
      npm_id: 1,
      domain: "x.example.com",
      reasons: ["advanced_config not translated: location ~ ^/api {…}"],
    },
  ],
  access_lists_created: 1,
  access_lists_updated: 0,
  coverage: [
    { feature: "proxy host (domain → scheme://host:port)", caddy: "route", hosts: 5, status: "mapped" },
    { feature: "caching_enabled", caddy: "none", hosts: 1, status: "dropped" },
    { feature: "advanced: anything else", caddy: "custom routes", hosts: 1, status: "review" },
  ],
  blockers: [],
  zones_missing: [],
};

function importedHost(needsReview: boolean) {
  return {
    id: "npm-row-1",
    domain: "x.example.com",
    forward_host: "192.0.2.1",
    forward_port: 80,
    forward_scheme: "http",
    enabled: false,
    tls_enabled: true,
    kind: "proxy",
    aliases: [],
    path_routes: [],
    force_https: true,
    hsts: false,
    hsts_subdomains: false,
    upstream_tls_insecure: false,
    upstream_sni: null,
    upstream_host_header: null,
    upstream_read_timeout_ms: 3600000,
    upstream_write_timeout_ms: 3600000,
    fallback_upstream: null,
    fallback_host_header: null,
    request_headers: {},
    request_headers_delete: [],
    extra_headers: {},
    response_headers_delete: [],
    max_body_bytes: null,
    flush_immediately: false,
    block_exploits: false,
    access_list_id: null,
    redirect_to: null,
    redirect_code: 301,
    redirect_preserve_path: true,
    custom_routes: [],
    tags: ["npm"],
    notes: null,
    source: "npm-import",
    npm_id: 1,
    npm_kind: "proxy",
    npm_advanced_config: "proxy_read_timeout 3600s; proxy_send_timeout 3600s;",
    needs_review: needsReview,
    review_reasons: needsReview ? ["advanced_config not translated"] : [],
    created_at: "2026-12-04 00:00:00",
    updated_at: "2026-12-04 00:00:00",
  };
}

async function openCaddy(page: import("@playwright/test").Page) {
  await page.goto("/caddy/");
  await expect(page.getByRole("heading", { name: "Hosts", level: 1 })).toBeVisible({ timeout: 15000 });
}

async function openImport(page: import("@playwright/test").Page) {
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Import from NPM…" }).click();
}

test.describe("Import from NPM", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    // The Controller has one pending slot, and the controller-changes specs use
    // it at the same time. Their change must not block Apply here.
    await page.route("**/api/v1/changes/pending", (route: Route) =>
      route.fulfill({ json: { change: null, server_time: new Date().toISOString() } }),
    );
  });

  test("dry run preview, then import", async ({ page }) => {
    test.slow(); // The whole flow is long for a busy runner.
    const bodies: unknown[] = [];
    let imported = false;
    let showReport = () => {};
    const reportWanted = new Promise<void>((resolve) => {
      showReport = resolve;
    });
    await page.route("**/api/v1/caddy/import-from-npm", async (route: Route) => {
      const body = route.request().postDataJSON();
      bodies.push(body);
      if (body.dry_run) {
        await reportWanted;
      } else {
        imported = true;
      }
      await route.fulfill({ json: { ...REPORT, dry_run: body.dry_run } });
    });
    await page.route("**/api/v1/caddy/proxy-hosts", async (route: Route) => {
      if (route.request().method() !== "GET") return route.fallback();
      await route.fulfill({ json: imported ? [importedHost(true)] : [] });
    });
    await openCaddy(page);

    await openImport(page);
    const dialog = page.getByTestId("npm-import-dialog");
    await expect(dialog.getByTestId("npm-import-skeleton")).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Import 0 hosts" })).toBeDisabled();
    showReport();
    await expect(dialog.getByRole("button", { name: "Import 4 hosts" })).toBeEnabled({ timeout: 10000 });
    await expect(dialog.getByTestId("npm-import-counts")).toContainText("3");
    await expect(dialog.getByTestId("npm-import-coverage")).toContainText("caching_enabled");
    await dialog.getByText("Needs review (1)").click();
    await expect(dialog.getByTestId("npm-import-review")).toContainText("x.example.com");
    await dialog.getByText("Skipped (1)").click();
    await expect(dialog.getByTestId("npm-import-skipped")).toContainText("http://192.0.2.9:80");
    await page.screenshot({ path: "tests/screenshots/caddy-npm-import-preview.png" });

    await dialog.getByRole("button", { name: "Import 4 hosts" }).click();
    await expect(page.getByText("Imported 4 hosts from NPM")).toBeVisible({ timeout: 10000 });
    const row = page.getByTestId("host-row").filter({ hasText: "x.example.com" });
    await expect(row.getByTestId("badge-source-npm")).toBeVisible();
    await expect(row.getByTestId("badge-needs-review")).toBeVisible();
    expect(bodies).toEqual([{ dry_run: true }, { dry_run: false }]);
    await page.screenshot({ path: "tests/screenshots/caddy-npm-import-done.png" });
  });

  test("NPM not configured", async ({ page }) => {
    await page.route("**/api/v1/caddy/import-from-npm", (route: Route) =>
      route.fulfill({
        status: 503,
        json: { code: "service_unavailable", message: "NPM not configured" },
      }),
    );
    await openCaddy(page);
    await openImport(page);
    await expect(page.getByText("NPM is not configured")).toBeVisible({ timeout: 10000 });
  });

  test("mark an imported host reviewed", async ({ page }) => {
    let reviewed = false;
    const applied: Record<string, unknown>[] = [];
    await page.route("**/api/v1/caddy/proxy-hosts", (route: Route) =>
      route.request().method() === "GET"
        ? route.fulfill({ json: [importedHost(!reviewed)] })
        : route.fallback(),
    );
    await page.route("**/api/v1/caddy/proxy-hosts/npm-row-1", (route: Route) =>
      route.fulfill({ json: importedHost(!reviewed) }),
    );
    await page.route("**/api/v1/caddy/test", (route: Route) =>
      route.fulfill({
        json: {
          valid: true, error: null, upstream: null, upstream_http: null, caddy_cert: null,
          lane_cert: null, lane_name: null,
          route: { generated: {}, live: null, live_error: null, diff: "+ route" },
        },
      }),
    );
    // Edits go through the shared change workflow: dry run (plan), then apply.
    await page.route("**/api/v1/ingress/changes", async (route: Route) => {
      const body = route.request().postDataJSON();
      const plan = {
        title: "Edit x.example.com", summary: "1 field", host_ids: ["npm-row-1"],
        fields: [{ host: "x.example.com", field: "needs_review", before: true, after: false }],
        diff: "", routes_changed: 0, confirm_timeout_secs: 120,
      };
      if (body.dry_run) return route.fulfill({ json: { plan, change: null } });
      applied.push(body);
      reviewed = true;
      const now = new Date().toISOString();
      await route.fulfill({
        json: {
          plan,
          change: {
            id: "chg-e2e", module: "ingress", target: "x.example.com", op: "update", title: plan.title,
            summary: plan.summary, status: "confirmed", resolved_by: "operator", result: "confirmed",
            host_ids: plan.host_ids, steps: [], fields: plan.fields, diff: "", confirm_timeout_secs: 120,
            created_at: now, deadline: null, resolved_at: now, remaining_ms: null, server_time: now,
          },
        },
      });
    });
    await openCaddy(page);
    const row = page.getByTestId("host-row").filter({ hasText: "x.example.com" });
    await expect(row.getByTestId("badge-needs-review")).toBeVisible({ timeout: 15000 });
    await row.getByRole("link", { name: "x.example.com", exact: true }).click();
    await page.getByRole("tab", { name: "Edit" }).click();
    await expect(page.getByTestId("npm-advanced-config")).toContainText("proxy_read_timeout 3600s;", { timeout: 15000 });
    await page.locator("#needs-review").click();
    await page.getByTestId("apply-open").click();
    const dialog = page.getByTestId("apply-change-dialog");
    await expect(dialog).toBeVisible({ timeout: 15000 });
    await dialog.getByRole("button", { name: "Apply", exact: true }).click();
    await expect.poll(() => applied.length).toBe(1);
    const host = applied[0].host as Record<string, unknown>;
    expect(applied[0].op).toBe("update");
    expect(host.needs_review).toBe(false);
    // The full definition is sent (update replaces), not just the edited fields.
    expect(host.tags).toEqual(["npm"]);
    expect(host.upstream_read_timeout_ms).toBe(3600000);
    expect(host.upstream_write_timeout_ms).toBe(3600000);
    await openCaddy(page);
    await expect(
      page.getByTestId("host-row").filter({ hasText: "x.example.com" }).getByTestId("badge-needs-review"),
    ).toHaveCount(0, { timeout: 15000 });
    await page.screenshot({ path: "tests/screenshots/caddy-npm-import-reviewed.png" });
  });

  test("imported host cannot be enabled while unmanaged", async ({ page }) => {
    await page.route("**/api/v1/caddy/proxy-hosts", (route: Route) =>
      route.request().method() === "GET"
        ? route.fulfill({ json: [importedHost(false)] })
        : route.fallback(),
    );
    // Enabling goes through the change workflow; the plan is refused.
    await page.route("**/api/v1/ingress/changes", (route: Route) =>
      route.fulfill({
        status: 409,
        json: {
          code: "conflict",
          message:
            "imported host cannot be enabled until Caddy is managed by Panoptikon (caddy_managed setting)",
        },
      }),
    );
    await openCaddy(page);
    const row = page.getByTestId("host-row").filter({ hasText: "x.example.com" });
    await row.getByRole("checkbox", { name: "Select x.example.com" }).check();
    await page.getByTestId("bulk-bar").getByRole("button", { name: "Enable" }).click();
    await expect(page.getByText(/cannot be enabled/)).toBeVisible({ timeout: 10000 });
    await expect(page.getByTestId("apply-change-dialog")).toHaveCount(0);
    await expect(row.getByTestId("health-cell")).toHaveAttribute("data-state", "disabled");
  });
});
