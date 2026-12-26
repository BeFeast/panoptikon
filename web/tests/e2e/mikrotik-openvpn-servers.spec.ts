import type { Page } from "@playwright/test";
import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** OpenVPN servers in the editing view of MikroTik (#1089). Every router request is mocked. */

type Json = Record<string, unknown>;

const STATUS = {
  configured: true, reachable: true, version: "7.25.3", uptime: "1d", cpu_load: "5", total_memory: "268435456",
  free_memory: "134217728", board_name: "test", architecture: "arm64", platform: "MikroTik",
};

const server = (id: string | null, name: string | null, rest: Json = {}): Json => ({
  id, name, enabled: true, port: 1194, mode: "ip", protocol: "udp", certificate: "vpn-cert", auth: "sha256",
  cipher: "aes256-gcm", default_profile: "default", ...rest,
});

async function open(page: Page, servers: Json[], editable = true, failure?: string) {
  const writes: { path: string; body: Json }[] = [];
  await page.route("**/api/v1/settings", (route) => route.fulfill({ json: { mikrotik_enabled: true } }));
  await page.route("**/api/v1/mikrotik/**", (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/status")) return route.fulfill({ json: STATUS });
    return route.fulfill(path.endsWith("/wireguard")
      ? { json: { interfaces: [] } }
      : { status: 404, json: { message: "not mocked" } });
  });
  await page.route("**/api/v1/openvpn/servers**", (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: { available: true, editable, servers } });
    const path = decodeURIComponent(new URL(route.request().url()).pathname.split("/openvpn/")[1]);
    const body = route.request().postDataJSON() as Json;
    writes.push({ path, body });
    if (failure) return route.fulfill({ status: 502, json: { code: "bad_gateway", message: failure } });
    Object.assign(servers.find((s) => path.endsWith(`/${s.id}`)) ?? {}, body);
    return route.fulfill({ status: 204 });
  });
  await page.goto("/router/mikrotik/?legacy=1");
  await page.getByTestId("router-tab-vpn").click({ timeout: 20_000 });
  return writes;
}

const row = (page: Page, name: string) => page.getByRole("row").filter({ hasText: name });

test.describe("MikroTik OpenVPN servers", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test("every server is listed, and one is changed by its ID", async ({ page }) => {
    const writes = await open(page, [
      server("*1", "office"),
      server("*2", "lab", { enabled: false, port: 1195, protocol: "tcp" }),
    ]);
    for (const text of ["enabled", "1194", "udp", "vpn-cert"]) await expect(row(page, "office")).toContainText(text);
    for (const text of ["disabled", "1195", "tcp"]) await expect(row(page, "lab")).toContainText(text);

    await page.getByRole("button", { name: "Edit OpenVPN server lab" }).click();
    const dialog = page.getByRole("dialog", { name: "Edit OpenVPN Server" });
    await dialog.getByLabel("Port").fill("1196");
    await dialog.getByLabel("Enabled").click();
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("OpenVPN server lab updated.")).toBeVisible();
    await expect(dialog).toHaveCount(0);
    for (const text of ["enabled", "1196"]) await expect(row(page, "lab")).toContainText(text);
    await expect(row(page, "office")).toContainText("1194");
    await page.screenshot({ path: "tests/screenshots/mikrotik-openvpn-servers.png" });
    expect(writes).toEqual([{ path: "servers/*2", body: { enabled: true, port: 1196 } }]);
  });

  test("a wrong port is refused, and an error of the router is shown", async ({ page }) => {
    const writes = await open(page, [server("*1", "office")], true, "input does not match any value of certificate");
    await page.getByRole("button", { name: "Edit OpenVPN server office" }).click();
    const dialog = page.getByRole("dialog", { name: "Edit OpenVPN Server" });
    await dialog.getByLabel("Port").fill("70000");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("Port must be a number between 1 and 65535.")).toBeVisible();
    expect(writes).toEqual([]);

    await dialog.getByLabel("Port").fill("1194");
    await dialog.getByLabel("Certificate").fill("missing");
    await dialog.getByRole("button", { name: "Update" }).click();
    await expect(page.getByText("input does not match any value of certificate")).toBeVisible();
    await expect(dialog).toBeVisible();
    // The refused port was never sent, so it is not part of this request.
    expect(writes).toEqual([{ path: "servers/*1", body: { certificate: "missing" } }]);
  });

  test("the single server of an older version is shown read-only", async ({ page }) => {
    await open(page, [server(null, null)], false);
    await expect(row(page, "vpn-cert")).toContainText("1194");
    await expect(page.getByText("changing it is not supported on this version")).toBeVisible();
    await expect(page.getByRole("button", { name: /Edit OpenVPN server/ })).toHaveCount(0);
    await page.screenshot({ path: "tests/screenshots/mikrotik-openvpn-read-only.png" });
  });

  test("a router without a server says so", async ({ page }) => {
    await open(page, []);
    await expect(page.getByText("No OpenVPN servers on this router.")).toBeVisible();
  });
});
