import type { Page, Route } from "@playwright/test";
import { expect, test } from "../../e2e/fixtures";
import { GATEWAY_CAPABILITIES, mockGateway } from "../../e2e/gateway-mock";

async function refocus(page: Page) {
  await page.evaluate(() => {
    window.dispatchEvent(new Event("focus"));
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

/** Extend mockGateway with the DNS, DHCP and Outbound NAT read endpoints used by those pages. */
async function mockGatewayFull(page: Page) {
  const gw = await mockGateway(page);

  await page.route("**/api/v1/modules", async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    const caps = new Set<string>([
      ...(json.capabilities ?? []),
      ...GATEWAY_CAPABILITIES,
      "gateway:dns",
      "gateway:dhcp",
      "gateway:port-forwards",
    ]);
    await route.fulfill({ response, json: { ...json, capabilities: [...caps] } });
  });

  const desiredState = {
    schema_version: 1,
    source: { kind: "test" },
    system: { hostname: "gw-test", domain: "home.test" },
    wan: { pfsense_nic: "redacted", ppp_ifname: "ppp0", mtu: 1492, mss_clamp: true, pppoe: "<redacted:protected>" },
    lan: { pfsense_nic: "redacted", address: "192.168.50.1", prefix: 24 },
    firewall: { lan_to_wan_allowed: true, log_drops: false },
    dhcp: {
      range_start: "192.168.50.100",
      range_end: "192.168.50.199",
      default_lease_secs: 7200,
      max_lease_secs: 86400,
      gateway: "192.168.50.1",
      dns_servers: ["192.168.50.1"],
      domain: "home.test",
      reservations: [{ mac: "02:00:00:00:00:10", ip: "192.168.50.10", hostname: "nas", description: "NAS" }],
    },
    dns: {
      upstream_servers: ["1.1.1.1"],
      forward_tls_upstream: true,
      dnssec: true,
      register_dhcp_static_mappings: true,
      host_overrides: [{ host: "nas", domain: "home.test", ips: ["192.168.50.10"] }],
      zones: [],
      domain_overrides: [],
      custom_options: "<redacted:protected>",
    },
    nat: {
      outbound_mode: "hybrid",
      outbound_mappings: [
        { source: "192.168.50.10/32", protocol: "udp", source_port: 51820, static_port: true, description: "VPN static port" },
      ],
      port_forwards: [
        { protocol: "tcp", external_port: 443, target: "192.168.50.20", target_port: 443, description: "reverse proxy" },
      ],
      reflection: false,
    },
    ddns: [],
  };

  await page.route("**/api/v1/gateway/dns/hosts", (r) => r.fulfill({ status: 200, json: desiredState.dns.host_overrides }));
  await page.route("**/api/v1/gateway/dns/zones", (r) => r.fulfill({ status: 200, json: { zones: desiredState.dns.zones } }));
  await page.route("**/api/v1/gateway/dns/domain-overrides", (r) => r.fulfill({ status: 200, json: desiredState.dns.domain_overrides }));
  await page.route("**/api/v1/gateway/dns/settings", (r) =>
    r.fulfill({
      status: 200,
      json: {
        upstream_servers: desiredState.dns.upstream_servers,
        forward_tls_upstream: desiredState.dns.forward_tls_upstream,
        dnssec: desiredState.dns.dnssec,
        register_dhcp_static_mappings: desiredState.dns.register_dhcp_static_mappings,
      },
    }),
  );
  await page.route("**/api/v1/gateway/dhcp/scope", (r) =>
    r.fulfill({
      status: 200,
      json: {
        range_start: desiredState.dhcp.range_start,
        range_end: desiredState.dhcp.range_end,
        default_lease_secs: desiredState.dhcp.default_lease_secs,
        max_lease_secs: desiredState.dhcp.max_lease_secs,
        gateway: desiredState.dhcp.gateway,
        dns_servers: desiredState.dhcp.dns_servers,
        domain: desiredState.dhcp.domain,
      },
    }),
  );
  await page.route("**/api/v1/gateway/dhcp/reservations", (r) => r.fulfill({ status: 200, json: desiredState.dhcp.reservations }));
  await page.route("**/api/v1/gateway/dhcp/leases", (r) => r.fulfill({ status: 200, json: { leases: [] } }));
  await page.route("**/api/v1/gateway/nat/outbound", (r) =>
    r.fulfill({
      status: 200,
      json: { outbound_mode: desiredState.nat.outbound_mode, mappings: desiredState.nat.outbound_mappings },
    }),
  );

  return { gw, desiredState };
}

test.describe("Gateway dry-run ABA and refetch errors (#983)", () => {
  test("ABA dry-run conflict re-evaluates payload and requires Apply anyway for a new lease conflict", async ({ authenticatedPage: page }, info) => {
    test.setTimeout(60_000);
    const { desiredState } = await mockGatewayFull(page);

    let generation = 5;
    let abaRestored = false;
    const dryRunIfMatches: string[] = [];
    const submitDigests: string[] = [];
    const digestA = "1".repeat(64);
    const digestA2 = "2".repeat(64);

    await page.route("**/api/v1/gateway/desired-state", (route) =>
      route.fulfill({
        status: 200,
        headers: { etag: `"g${generation}-abc"`, "x-panoptikon-generation": String(generation) },
        json: desiredState,
      }),
    );

    await page.route("**/api/v1/gateway/dry-run", (route) => {
      const ifMatch = route.request().headers()["if-match"] ?? "";
      dryRunIfMatches.push(ifMatch);
      const currentEtag = `"g${generation}-abc"`;
      if (ifMatch !== currentEtag) {
        return route.fulfill({
          status: 412,
          json: { code: "etag_mismatch", message: "The desired state changed since it was read." },
        });
      }
      const confirmWarnings = abaRestored
        ? [{ code: "lease_conflict", message: "192.168.50.44 has an active lease for 02:00:00:00:00:99 (other)." }]
        : [];
      return route.fulfill({
        status: 200,
        headers: { etag: currentEtag },
        json: {
          plan_digest: abaRestored ? digestA2 : digestA,
          base_etag: currentEtag,
          valid: true,
          errors: [],
          warnings: confirmWarnings.map((w) => w.message),
          protected_fields: [],
          state_diff: "+ 192.168.50.44 02:00:00:00:00:44 printer",
          files_changed: ["etc/dnsmasq.d/panoptikon.conf"],
          rendered_diff: "--- a/etc/dnsmasq.d/panoptikon.conf\n+++ b/etc/dnsmasq.d/panoptikon.conf\n+dhcp-host=02:00:00:00:00:44,192.168.50.44,printer",
          confirm_warnings: confirmWarnings,
        },
      });
    });

    await page.route("**/api/v1/gateway/changes", (route) => {
      if (route.request().method() !== "POST") return route.continue();
      const body = route.request().postDataJSON() as { plan_digest?: string };
      submitDigests.push(body.plan_digest ?? "");
      const currentEtag = `"g${generation}-abc"`;
      const expectedDigest = abaRestored ? digestA2 : digestA;
      if (route.request().headers()["if-match"] !== currentEtag || body.plan_digest !== expectedDigest) {
        return route.fulfill({
          status: 409,
          json: { code: "plan_changed", message: "The configuration changed. Run Check again." },
        });
      }
      const now = Math.floor(Date.now() / 1000);
      return route.fulfill({
        status: 202,
        headers: { location: "/api/v1/gateway/changes/chg-aba-1", "x-panoptikon-pending": "chg-aba-1" },
        json: {
          id: "chg-aba-1",
          operation: "apply_desired_state",
          status: "pending",
          source: "api",
          actor: "admin",
          generation: generation + 1,
          base_generation: generation,
          decision_scope: "remote",
          server_time: now,
          created_at: now,
          deadline: now + 300,
          steps: [{ name: "validate", status: "succeeded" }, { name: "confirm", status: "queued" }],
          state_diff: "",
          rendered_diff: "",
          result: null,
          failure: null,
        },
      });
    });

    await page.goto("/gateway/dhcp/new/");
    await page.locator("#res-mac").fill("02:00:00:00:00:44");
    await page.locator("#res-ip").fill("192.168.50.44");
    await page.locator("#res-hostname").fill("printer");
    await page.getByRole("button", { name: "Check", exact: true }).last().click();
    await expect(page.getByTestId("check-dry-run")).toHaveAttribute("data-state", "ok");

    await page.getByTestId("apply-gateway-change").click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    const submit = dialog.getByTestId("gateway-apply-submit");
    await expect(submit).toBeEnabled();

    // ABA happens before Apply: state B confirmed and state A restored as gen 7 with an active lease on 192.168.50.44.
    generation = 7;
    abaRestored = true;

    await submit.click();
    // Apply gets 409 plan_changed, re-runs dry-run with "g7-abc", and surfaces lease_conflict requiring acknowledgment.
    await expect(dialog.getByTestId("confirm-warnings")).toContainText("192.168.50.44 has an active lease");
    await expect(submit).toBeDisabled();
    await page.screenshot({ path: info.outputPath("gateway-aba-lease-warning.png") });

    await dialog.getByTestId("apply-anyway").check();
    await expect(submit).toBeEnabled();
    await submit.click();
    await expect(page.getByTestId("change-banner")).toHaveAttribute("data-state", "pending");
    await page.screenshot({ path: info.outputPath("gateway-aba-applied.png") });

    expect(dryRunIfMatches).toEqual(['"g5-abc"', '"g7-abc"']);
    expect(submitDigests).toEqual([digestA, digestA2]);
  });

  test("refetch 503 surfaces error and disables actions on Outbound NAT, DNS Resolver and DHCP Scope", async ({ authenticatedPage: page }, info) => {
    test.setTimeout(60_000);
    const { desiredState } = await mockGatewayFull(page);

    let failDesired: string | null = null;
    await page.route("**/api/v1/gateway/desired-state", (route) => {
      if (failDesired) {
        return route.fulfill({ status: 503, json: { code: "unavailable", message: failDesired } });
      }
      return route.fulfill({
        status: 200,
        headers: { etag: '"g5-abc"', "x-panoptikon-generation": "5" },
        json: desiredState,
      });
    });

    // 1. Outbound NAT tab: Delete action disabled/hidden on focus refetch 503.
    await page.goto("/gateway/port-forwards/?tab=outbound");
    const delBtn = page.getByRole("button", { name: /^Delete row 1:/ });
    await expect(delBtn).toBeEnabled();
    failDesired = "Outbound snapshot unavailable";
    await expect(async () => {
      await refocus(page);
      await expect(page.getByRole("alert").filter({ hasText: "Outbound snapshot unavailable" })).toBeVisible({ timeout: 2_000 });
    }).toPass({ timeout: 20_000 });
    await expect(delBtn).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("gateway-outbound-refetch-error.png") });

    failDesired = null;
    await page.reload();
    await expect(delBtn).toBeEnabled();

    // 2. DNS Resolver tab: focus refetch 503 surfaces error instead of hiding it behind stale form.
    await page.goto("/gateway/dns/?tab=resolver");
    await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeVisible();
    failDesired = "Resolver snapshot unavailable";
    await expect(async () => {
      await refocus(page);
      await expect(page.getByRole("alert").filter({ hasText: "Resolver snapshot unavailable" })).toBeVisible({ timeout: 2_000 });
    }).toPass({ timeout: 20_000 });
    await expect(page.getByRole("button", { name: "Check", exact: true })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("gateway-resolver-refetch-error.png") });

    failDesired = null;
    await page.reload();
    await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeVisible();

    // 3. DHCP Scope tab: focus refetch 503 surfaces error instead of hiding it behind stale form.
    await page.goto("/gateway/dhcp/?tab=scope");
    await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeVisible();
    failDesired = "Scope snapshot unavailable";
    await expect(async () => {
      await refocus(page);
      await expect(page.getByRole("alert").filter({ hasText: "Scope snapshot unavailable" })).toBeVisible({ timeout: 2_000 });
    }).toPass({ timeout: 20_000 });
    await expect(page.getByRole("button", { name: "Check", exact: true })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("gateway-scope-refetch-error.png") });

    failDesired = null;
    await page.reload();
    await expect(page.getByRole("button", { name: "Check", exact: true }).last()).toBeVisible();
  });

  test("Firewall Logging surfaces desired-state refetch 503 and disables the toggle", async ({ authenticatedPage: page }, info) => {
    test.setTimeout(60_000);
    await mockGateway(page);

    await page.goto("/gateway/firewall/#logging");
    const toggle = page.getByTestId("log-drops-toggle");
    await expect(toggle).toBeEnabled();

    const fail = (route: Route) =>
      route.fulfill({ status: 503, json: { code: "unavailable", message: "Firewall snapshot unavailable" } });
    await page.route("**/api/v1/gateway/desired-state", fail);

    await expect(async () => {
      await refocus(page);
      await expect(page.getByTestId("firewall-logging-error")).toContainText("Firewall snapshot unavailable", { timeout: 2_000 });
    }).toPass({ timeout: 20_000 });
    await expect(toggle).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("gateway-firewall-refetch-error.png") });

    await page.unroute("**/api/v1/gateway/desired-state", fail);
    await page.reload();
    await expect(toggle).toBeEnabled();
  });

  test("expired dry-run surfaces dry_run_expired error and applies after fresh Check (#969)", async ({ authenticatedPage: page }, info) => {
    test.setTimeout(60_000);
    const { desiredState } = await mockGatewayFull(page);

    const etag = '"g5-abc"';
    const digest1 = "3".repeat(64);
    const digest2 = "4".repeat(64);
    let dryRuns = 0;
    let submits = 0;
    const submitDigests: string[] = [];
    let releaseRecheck!: () => void;
    const holdRecheck = new Promise<void>((resolve) => {
      releaseRecheck = resolve;
    });

    await page.route("**/api/v1/gateway/desired-state", (route) =>
      route.fulfill({
        status: 200,
        headers: { etag, "x-panoptikon-generation": "5" },
        json: desiredState,
      }),
    );

    await page.route("**/api/v1/gateway/dry-run", async (route) => {
      dryRuns += 1;
      if (dryRuns === 2) await holdRecheck;
      await route.fulfill({
        status: 200,
        headers: { etag },
        json: {
          plan_digest: dryRuns === 1 ? digest1 : digest2,
          base_etag: etag,
          valid: true,
          errors: [],
          warnings: [],
          protected_fields: [],
          state_diff: "+ 192.168.50.45 02:00:00:00:00:45 scanner",
          files_changed: ["etc/dnsmasq.d/panoptikon.conf"],
          rendered_diff: "+dhcp-host=02:00:00:00:00:45,192.168.50.45,scanner",
          confirm_warnings: [],
        },
      });
    });

    await page.route("**/api/v1/gateway/changes", (route) => {
      if (route.request().method() !== "POST") return route.continue();
      submits += 1;
      const body = route.request().postDataJSON() as { plan_digest?: string };
      submitDigests.push(body.plan_digest ?? "");
      if (submits === 1) {
        return route.fulfill({
          status: 409,
          json: { code: "dry_run_expired", message: "The dry-run expired. Run Check again." },
        });
      }
      const now = Math.floor(Date.now() / 1000);
      return route.fulfill({
        status: 202,
        headers: { location: "/api/v1/gateway/changes/chg-expired-recheck", "x-panoptikon-pending": "chg-expired-recheck" },
        json: {
          id: "chg-expired-recheck",
          operation: "apply_desired_state",
          status: "pending",
          source: "api",
          actor: "admin",
          generation: 6,
          base_generation: 5,
          decision_scope: "remote",
          server_time: now,
          created_at: now,
          deadline: now + 300,
          steps: [{ name: "validate", status: "succeeded" }, { name: "confirm", status: "queued" }],
          state_diff: "",
          rendered_diff: "",
          result: null,
          failure: null,
        },
      });
    });

    await page.goto("/gateway/dhcp/new/");
    await page.locator("#res-mac").fill("02:00:00:00:00:45");
    await page.locator("#res-ip").fill("192.168.50.45");
    await page.locator("#res-hostname").fill("scanner");
    await page.getByRole("button", { name: "Check", exact: true }).last().click();
    await expect(page.getByTestId("check-dry-run")).toHaveAttribute("data-state", "ok");

    await page.getByTestId("apply-gateway-change").click();
    const dialog = page.getByTestId("gateway-apply-dialog");
    const submit = dialog.getByTestId("gateway-apply-submit");
    await expect(submit).toBeEnabled();

    await submit.click();
    try {
      await expect(dialog.getByTestId("gateway-apply-error")).toContainText("The dry-run expired. Run Check again.");
      await expect(submit).toBeDisabled();
      await page.screenshot({ path: info.outputPath("gateway-dry-run-expired.png") });
    } finally {
      releaseRecheck();
    }

    await expect(submit).toBeEnabled();
    await submit.click();
    await expect(page.getByTestId("change-banner")).toHaveAttribute("data-state", "pending");
    await page.screenshot({ path: info.outputPath("gateway-dry-run-expired-reapplied.png") });
    expect(submitDigests).toEqual([digest1, digest2]);
  });
});
