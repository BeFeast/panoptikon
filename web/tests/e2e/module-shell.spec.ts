import { test, expect } from "../../e2e/fixtures";

test("current navigation, Lab settings round trip, and guarded routes", async ({ authenticatedPage: page }, testInfo) => {
  test.setTimeout(90_000);
  const nav = page.getByRole("navigation", { name: "Main navigation" });
  const labLink = nav.getByRole("link", { name: "MikroTik", exact: true });
  const settingsRoute = "/settings/advanced/";
  const settings = await page.request.get("/api/v1/settings");
  expect(settings.ok()).toBeTruthy();
  expect((await settings.json()).ui_lab_enabled).toBe(false);

  await page.goto("/dashboard/");
  await expect(page.getByText("Gateway not configured")).toBeVisible();
  for (const [name, route] of [
    ["Dashboard", "/dashboard"],
    ["Devices", "/network/devices"],
    ["Services", "/network/services"],
    ["Scanner", "/devices"],
    ["Mesh", "/wifi"],
    ["Mesh topology", "/wifi/topology"],
    ["Mesh health", "/mesh/health"],
    ["NPM", "/npm"],
  ]) {
    await expect(nav.getByRole("link", { name, exact: true })).toHaveAttribute("href", new RegExp(`${route}/?$`));
  }
  for (const name of ["MikroTik", "pfSense", "QoS", "NAT", "VPN status", "DDNS", "Traffic", "DNS logs", "Gateway", "DNS", "DHCP", "Port forwards"]) {
    await expect(nav.getByRole("link", { name, exact: true })).toHaveCount(0);
  }
  await page.screenshot({ path: testInfo.outputPath("current-navigation.png") });

  await nav.getByRole("link", { name: "NPM", exact: true }).click();
  await expect(page).toHaveURL(/\/npm\/?$/);
  await expect(page.getByText("NPM is not configured.", { exact: true })).toBeVisible();

  let pfsenseRequests = 0;
  await page.route("**/api/v1/pfsense/**", async (route) => {
    pfsenseRequests += 1;
    await route.abort();
  });
  await page.goto("/router/pfsense/");
  await expect(page.getByText("Lab is disabled", { exact: true })).toBeVisible();
  expect(pfsenseRequests).toBe(0);
  await page.screenshot({ path: testInfo.outputPath("lab-disabled.png") });
  await page.getByRole("link", { name: "Open Lab settings" }).click();
  await expect(page).toHaveURL(/\/settings\/advanced\/?$/);

  const toggle = page.getByRole("switch", { name: "Enable Lab" });
  await expect(toggle).not.toBeChecked();
  try {
    await toggle.click();
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(nav.getByText("Lab", { exact: true })).toBeVisible();
    await expect(labLink).toBeVisible();
    await expect(nav.getByRole("link", { name: "DDNS", exact: true })).toHaveAttribute("href", /\/ddns\/?$/);

    await page.reload();
    await expect(toggle).toBeChecked();
    await expect(labLink).toBeVisible();
    await nav.getByRole("link", { name: "DDNS", exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath("lab-enabled-after-reload.png") });

    // The settings page lists every Lab page, also those without a menu entry.
    await page.goto("/settings/");
    await expect(page.getByRole("link", { name: /DNS blocklists/ })).toBeVisible();
    await expect(page.getByText(/config backup/i)).toHaveCount(0);
    await page.screenshot({ path: testInfo.outputPath("settings-lab-tiles.png"), fullPage: true });

    await page.goto("/ddns/");
    await expect(page.getByRole("heading", { name: "Dynamic DNS", exact: true })).toBeVisible();
    await page.goto(settingsRoute);
    await toggle.click();
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(labLink).toHaveCount(0);
    await page.reload();
    await expect(toggle).not.toBeChecked();
  } finally {
    const reset = await page.request.patch("/api/v1/settings", { data: { ui_lab_enabled: false } });
    expect(reset.ok()).toBeTruthy();
  }
});

test("unknown and removed API routes return the Controller JSON error", async ({ authenticatedPage: page }) => {
  for (const path of ["does-not-exist", "config-backups", "config-backups/current"]) {
    const response = await page.request.get(`/api/v1/${path}`);
    expect(response.status(), path).toBe(404);
    expect(response.headers()["content-type"]).toContain("application/json");
    expect(await response.json()).toEqual({ code: "not_found", message: "Resource not found" });
  }
});
