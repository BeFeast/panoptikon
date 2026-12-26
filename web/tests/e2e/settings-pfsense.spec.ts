import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

test.describe("pfSense Settings — save / reload roundtrip", () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
    const [settings] = await Promise.all([
      page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/settings" && r.request().method() === "GET"),
      page.goto("/settings/pfsense/", { waitUntil: "domcontentloaded" }),
    ]);
    expect(settings.ok()).toBeTruthy();
    const values = await settings.json();
    await expect(page.locator("#pf-host")).toHaveValue(values.pfsense_host ?? "");
    await expect(page.locator("#pf-enabled")).toHaveAttribute(
      "aria-checked",
      String(values.pfsense_enabled),
    );
  });

  test("form renders with expected fields", async ({ page }) => {
    await expect(page.locator("#pf-enabled")).toBeVisible();
    await expect(page.locator("#pf-host")).toBeVisible();
    await expect(page.locator("#pf-port")).toBeVisible();
    await expect(page.locator("#pf-username")).toBeVisible();

    await expect(page.locator("#pf-host")).toHaveAttribute("placeholder", /^[\d.]+$/);

    await page.screenshot({
      path: "tests/screenshots/settings-pfsense-form.png",
    });
  });

  test("save and reload persists host, port, username and password", async ({
    page,
  }) => {
    const testHost = "192.0.2.30";
    const testPort = "2222";
    const testUser = "e2e-pfsense";

    await page.locator("#pf-host").fill(testHost);
    await page.locator("#pf-port").fill(testPort);
    await page.locator("#pf-username").fill(testUser);
    await page.locator("#pf-password").fill("e2e-secret-123");

    await page.getByRole("button", { name: "Save" }).click();
    await expect(
      page.getByText("pfSense settings saved."),
    ).toBeVisible({ timeout: 10000 });

    await page.reload();
    await expect(page.locator("#pf-host")).toBeVisible({ timeout: 15000 });

    await expect(page.locator("#pf-host")).toHaveValue(testHost);
    await expect(page.locator("#pf-port")).toHaveValue(testPort);
    await expect(page.locator("#pf-username")).toHaveValue(testUser);

    // Secret fields show "(saved)" badge instead of actual value
    await expect(
      page.locator('label[for="pf-password"]'),
    ).toContainText("(saved)");

    await page.screenshot({
      path: "tests/screenshots/settings-pfsense-persisted.png",
    });
  });

  test("toggle enabled persists after reload", async ({ page }) => {
    const toggle = page.locator("#pf-enabled");
    const before = await toggle.getAttribute("aria-checked");
    const expected = before === "true" ? "false" : "true";

    await toggle.click();
    await page.getByRole("button", { name: "Save" }).click();
    await expect(
      page.getByText("pfSense settings saved."),
    ).toBeVisible({ timeout: 10000 });

    await page.reload();
    await expect(toggle).toBeVisible({ timeout: 15000 });
    await expect(toggle).toHaveAttribute("aria-checked", expected);

    await page.screenshot({
      path: "tests/screenshots/settings-pfsense-toggle.png",
    });
  });

  test("Test Connection sends the unsaved values and reports a failure", async ({ page }) => {
    // Mocked: the server would contact the router.
    const bodies: unknown[] = [];
    await page.route("**/api/v1/pfsense/test-connection", (route) => {
      bodies.push(route.request().postDataJSON());
      return route.fulfill({ json: { configured: true, reachable: false, hostname: null, version: null } });
    });
    const toggle = page.locator("#pf-enabled");
    const enabled = String(await toggle.getAttribute("aria-checked"));
    await page.locator("#pf-host").fill("192.0.2.32");
    await page.locator("#pf-username").fill("admin");
    await page.locator("#pf-password").fill("unsaved-pass");
    await page.getByRole("button", { name: "Test Connection" }).click();

    await expect(
      page.getByText("pfSense configured but unreachable. Check host, port, and credentials."),
    ).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-checked", enabled);
    expect(bodies).toHaveLength(1);
    expect(bodies[0]).toMatchObject({ host: "192.0.2.32", username: "admin", password: "unsaved-pass" });
  });

  test("successful connection test auto-enables the integration toggle", async ({
    page,
  }) => {
    // Ensure toggle starts OFF
    const toggle = page.locator("#pf-enabled");
    if ((await toggle.getAttribute("aria-checked")) === "true") {
      await toggle.click();
      await page.getByRole("button", { name: "Save" }).click();
      await expect(
        page.getByText("pfSense settings saved."),
      ).toBeVisible({ timeout: 10000 });
      await page.reload();
      await expect(toggle).toBeVisible({ timeout: 15000 });
    }
    await expect(toggle).toHaveAttribute("aria-checked", "false");

    // Mock the test-connection API to return a successful response
    await page.route("**/api/v1/pfsense/test-connection", (route) =>
      route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          configured: true,
          reachable: true,
          hostname: "pfSense-test",
          version: "2.8.1-RELEASE",
        }),
      }),
    );

    await page.locator("#pf-host").fill("192.0.2.31");
    await page.locator("#pf-username").fill("admin");

    await page.getByRole("button", { name: "Test Connection" }).click();
    await expect(page.getByText(/Connected!/)).toBeVisible({ timeout: 10000 });

    // Toggle should be auto-enabled after successful connection
    await expect(toggle).toHaveAttribute("aria-checked", "true");

    // Save button should be enabled (dirty state from toggle change)
    await expect(
      page.getByRole("button", { name: "Save" }),
    ).toBeEnabled();

    await page.screenshot({
      path: "tests/screenshots/settings-pfsense-auto-enable.png",
    });
  });
});
