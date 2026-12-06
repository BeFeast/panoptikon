import { test, expect } from "../../e2e/fixtures";

test("saves overlapping Gateway server pins and rejects a malformed replacement", async ({ authenticatedPage: page }, testInfo) => {
  const pins = [
    `sha256/${Buffer.alloc(32, 1).toString("base64")}`,
    `sha256/${Buffer.alloc(32, 2).toString("base64")}`,
  ].join("\n");

  await page.goto("/settings/");
  await page.getByRole("link", { name: /Gateway API/ }).click();
  const field = page.getByLabel("Gateway server SPKI pins");
  const save = page.getByRole("button", { name: "Save", exact: true });
  const original = await field.inputValue();

  try {
    await field.fill(pins);
    await save.click();
    await expect(page.getByRole("status").filter({ hasText: "Gateway API settings saved." })).toHaveText("Gateway API settings saved.");
    await page.reload();
    await expect(field).toHaveValue(pins);
    await page.screenshot({ path: testInfo.outputPath("gateway-settings-pins.png") });

    await field.fill(`${pins}\nsha256/invalid`);
    await save.click();
    await expect(page.getByTestId("settings-section").getByRole("alert")).toContainText("Gateway server pins must use sha256/<base64>");
    await page.screenshot({ path: testInfo.outputPath("gateway-settings-invalid-pins.png") });
    await page.reload();
    await expect(field).toHaveValue(pins);

    await field.fill("");
    await save.click();
    await expect(page.getByRole("status").filter({ hasText: "Gateway API settings saved." })).toHaveText("Gateway API settings saved.");
    await page.reload();
    await expect(field).toHaveValue("");
  } finally {
    await page.request.patch("/api/v1/settings", { data: { gateway_api_server_pins: original } });
  }
});

test("surfaces a Gateway server SPKI pin mismatch clearly on the dashboard", async ({ authenticatedPage: page }, testInfo) => {
  const mismatchMessage =
    "The Gateway server certificate key does not match any configured SPKI pin. Check Settings → Gateway API.";

  await page.route("**/api/v1/gateway/status", (route) =>
    route.fulfill({
      status: 502,
      contentType: "application/json",
      body: JSON.stringify({
        code: "gateway_server_pin_mismatch",
        error: "gateway_server_pin_mismatch",
        message: mismatchMessage,
        details: [],
        source: "controller",
        retryable: true,
      }),
    }),
  );

  await page.goto("/dashboard/");
  await expect(page.getByText("pin mismatch").first()).toBeVisible();
  await expect(page.getByText(/does not match configured SPKI pins|does not match any configured SPKI pin/).first()).toBeVisible();
  await page.screenshot({ path: testInfo.outputPath("gateway-pin-mismatch-dashboard.png") });
});
