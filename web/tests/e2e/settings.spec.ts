import type { Page } from "@playwright/test";
import { labTest as test, expect, login } from "../../e2e/fixtures";
import { holdLoad, failLoad, enabledSave, SKELETON, LOAD_ERROR } from "../../e2e/stored-settings";

const DEFAULT_MIKROTIK_URL = "http://10.10.0.125";
const DEFAULT_XIAOMI_IP = "10.10.0.199";

async function seedSettings(page: Page) {
  const res = await page.request.patch("/api/v1/settings", {
    data: {
      mikrotik_enabled: false,
      mikrotik_url: DEFAULT_MIKROTIK_URL,
      mikrotik_user: "",
      mikrotik_password: "e2e-mikrotik-pass",
      xiaomi_mesh_enabled: false,
      xiaomi_mesh_ip: DEFAULT_XIAOMI_IP,
      xiaomi_mesh_password: "e2e-xiaomi-pass",
      xiaomi_mesh_poll_interval: 30,
    },
  });

  expect(res.ok()).toBeTruthy();
}

test.describe("Settings save/load — MikroTik and Xiaomi", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await seedSettings(page);
  });

  test("MikroTik settings save/load", async ({ page }) => {
    await page.goto("/settings/router");
    await expect(
      page.getByRole("heading", { name: "Router Settings", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    const enableSwitch = page.locator("#mt-enabled");
    const urlInput = page.locator("#mt-url");
    const userInput = page.locator("#mt-user");

    await expect(urlInput).toHaveValue(DEFAULT_MIKROTIK_URL);
    await expect(enableSwitch).toHaveAttribute("aria-checked", "false");

    await enableSwitch.click();
    await expect(enableSwitch).toHaveAttribute("aria-checked", "true");
    await urlInput.fill(DEFAULT_MIKROTIK_URL);
    await userInput.fill("admin");

    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("MikroTik settings saved.")).toBeVisible({
      timeout: 10000,
    });

    await page.reload();

    await expect(enableSwitch).toHaveAttribute("aria-checked", "true");
    await expect(urlInput).toHaveValue(DEFAULT_MIKROTIK_URL);
    await expect(userInput).toHaveValue("admin");
  });

  test("Xiaomi settings save default IP", async ({ page }) => {
    await page.goto("/settings/xiaomi-mesh");
    await expect(
      page.getByRole("heading", { name: "Xiaomi Mesh", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    const enableSwitch = page.locator("#xiaomi-enabled");
    const ipInput = page.locator("#xiaomi-ip");

    await ipInput.fill(DEFAULT_XIAOMI_IP);
    await enableSwitch.click();

    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Xiaomi Mesh settings saved.")).toBeVisible({
      timeout: 10000,
    });

    await page.reload();

    await expect(enableSwitch).toHaveAttribute("aria-checked", "true");
    await expect(ipInput).toHaveValue(DEFAULT_XIAOMI_IP);
    expect(await ipInput.inputValue()).not.toBe("");
  });

  test("Xiaomi settings save non-default IP", async ({ page }) => {
    await page.goto("/settings/xiaomi-mesh");
    await expect(
      page.getByRole("heading", { name: "Xiaomi Mesh", level: 1 }),
    ).toBeVisible({ timeout: 15000 });

    const enableSwitch = page.locator("#xiaomi-enabled");
    const ipInput = page.locator("#xiaomi-ip");

    await ipInput.fill("10.10.0.1");
    await enableSwitch.click();

    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Xiaomi Mesh settings saved.")).toBeVisible({
      timeout: 10000,
    });

    await page.reload();

    await expect(ipInput).toHaveValue("10.10.0.1");
  });

  test("MikroTik Test Connection works without saving first", async ({ page }) => {
    const presetRes = await page.request.patch("/api/v1/settings", {
      data: {
        mikrotik_url: "http://10.10.0.250",
        mikrotik_user: "saved-user",
        mikrotik_password: "saved-pass",
        mikrotik_enabled: false,
      },
    });
    expect(presetRes.ok()).toBeTruthy();

    await page.goto("/settings/router");

    // The form opens with the persisted settings; edit them without saving.
    await expect(page.locator("#mt-url")).toHaveValue("http://10.10.0.250");
    await expect(page.locator("#mt-user")).toHaveValue("saved-user");
    await page.locator("#mt-url").fill(DEFAULT_MIKROTIK_URL);
    await page.locator("#mt-user").fill("admin");
    await page.locator("#mt-password").fill("unsaved-pass");

    const [request, response] = await Promise.all([
      page.waitForRequest(
        (req) =>
          req.method() === "POST" &&
          req.url().includes("/api/v1/mikrotik/test-connection"),
      ),
      page.waitForResponse(
        (res) =>
          res.request().method() === "POST" &&
          res.url().includes("/api/v1/mikrotik/test-connection"),
      ),
      page.getByRole("button", { name: "Test Connection" }).click(),
    ]);

    const body = JSON.parse(request.postData() ?? "{}");
    expect(body).toMatchObject({
      url: DEFAULT_MIKROTIK_URL,
      user: "admin",
      password: "unsaved-pass",
    });

    expect(response.ok()).toBeTruthy();
    const payload = await response.json();
    expect(payload.configured).toBe(true);

    await expect(page.getByText("Save URL and API key first.")).toHaveCount(0);
  });

  const forms = [
    {
      name: "Xiaomi",
      path: "/settings/xiaomi-mesh",
      heading: "Xiaomi Mesh",
      field: "#xiaomi-ip",
      toggle: "#xiaomi-enabled",
      stored: DEFAULT_XIAOMI_IP,
      typed: "10.10.0.1",
      saved: "Xiaomi Mesh settings saved.",
    },
    {
      name: "MikroTik",
      path: "/settings/router",
      heading: "Router Settings",
      field: "#mt-url",
      toggle: "#mt-enabled",
      stored: DEFAULT_MIKROTIK_URL,
      typed: "http://10.10.0.250",
      saved: "MikroTik settings saved.",
    },
  ];

  for (const form of forms) {
    const saveAndReload = async (page: Page) => {
      await page.getByRole("button", { name: "Save" }).click();
      await expect(page.getByText(form.saved)).toBeVisible({ timeout: 10000 });
      await page.reload();
      await expect(page.locator(form.field)).toHaveValue(form.typed);
    };

    test(`${form.name} input survives a slow settings load, save and reload`, async ({ page }, testInfo) => {
      const load = await holdLoad(page, "**/api/v1/settings");
      await page.goto(form.path);
      await expect(page.getByRole("heading", { name: form.heading, level: 1 })).toBeVisible({ timeout: 15000 });

      // The operator types as soon as the field accepts input.
      const field = page.locator(form.field);
      const typed = field.fill(form.typed);
      // Soft, so that a form that opens too early also shows what it does to the input.
      await expect.soft(page.getByTestId(SKELETON)).toBeVisible();
      await expect.soft(field).toHaveCount(0);
      await expect.soft(page.locator(form.toggle)).toHaveCount(0);
      await expect.soft(enabledSave(page)).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("loading.png") });

      await load.release();
      await typed;
      await expect(page.locator(form.toggle)).toHaveAttribute("aria-checked", "false");
      await expect(field).toHaveValue(form.typed);
      await page.screenshot({ path: testInfo.outputPath("typed.png") });

      await saveAndReload(page);
      await page.screenshot({ path: testInfo.outputPath("reloaded.png") });
    });

    test(`${form.name} failed settings load is shown and can be retried`, async ({ page }, testInfo) => {
      const load = await failLoad(page, "**/api/v1/settings");
      await page.goto(form.path);
      await expect(page.getByTestId(LOAD_ERROR)).toBeVisible({ timeout: 15000 });
      await expect(page.locator(form.field)).toHaveCount(0);
      await expect(page.locator(form.toggle)).toHaveCount(0);
      await expect(enabledSave(page)).toHaveCount(0);
      await page.screenshot({ path: testInfo.outputPath("load-failed.png") });

      load.recover();
      await page.getByRole("button", { name: "Try again" }).click();
      await expect(page.locator(form.field)).toHaveValue(form.stored);
      await expect(page.getByTestId(LOAD_ERROR)).toHaveCount(0);

      await page.locator(form.field).fill(form.typed);
      await saveAndReload(page);
      await page.screenshot({ path: testInfo.outputPath("reloaded.png") });
    });
  }
});
