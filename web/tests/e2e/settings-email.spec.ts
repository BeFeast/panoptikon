import { test, expect, login } from "../../e2e/fixtures";

test.describe("Settings — Email Notifications (SMTP)", () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test("email settings page loads with heading", async ({ page }) => {
    await page.goto("/settings/email");
    await expect(
      page.getByRole("heading", { name: "Email Notifications", level: 1 }),
    ).toBeVisible({ timeout: 15000 });
    await page.screenshot({
      path: "tests/screenshots/settings-email-page.png",
      fullPage: true,
    });
  });

  test("SMTP settings save and reload roundtrip", async ({ page }) => {
    const cleared = {
      smtp_host: "", smtp_port: 587, smtp_username: "", smtp_password: "",
      smtp_from_email: "", smtp_to_email: "", smtp_tls_enabled: true,
    };
    expect((await page.request.patch("/api/v1/settings", { data: cleared })).ok()).toBeTruthy();
    const values = {
      "#smtp-host": "smtp.example.test",
      "#smtp-port": "2525",
      "#smtp-username": "e2euser",
      "#smtp-from": "from@example.test",
      "#smtp-to": "to@example.test",
    };
    const tls = page.getByLabel("TLS / STARTTLS");
    const passwordLabel = page.locator('label[for="smtp-password"]');

    try {
      await page.goto("/settings/email");
      await expect(page.locator("#smtp-host")).toHaveValue("", { timeout: 15000 });
      await expect(passwordLabel).not.toContainText("(set)");
      for (const [field, value] of Object.entries(values)) await page.locator(field).fill(value);
      await page.locator("#smtp-password").fill("e2epass");
      await tls.uncheck();
      await page.getByRole("button", { name: "Save", exact: true }).click();
      await expect(page.getByText("SMTP settings saved.")).toBeVisible({ timeout: 15000 });

      await page.reload();
      await expect(page.locator("#smtp-host")).toHaveValue(values["#smtp-host"], { timeout: 15000 });
      for (const [field, value] of Object.entries(values)) await expect(page.locator(field)).toHaveValue(value);
      await expect(tls).not.toBeChecked();
      // The server never returns the password.
      await expect(passwordLabel).toContainText("(set)");
      await expect(page.locator("#smtp-password")).toHaveValue("");
      await page.screenshot({ path: "tests/screenshots/settings-email-loaded.png", fullPage: true });
    } finally {
      await page.request.patch("/api/v1/settings", { data: cleared });
    }
  });

  test("SMTP settings are included in settings API response", async ({
    page,
  }) => {
    const res = await page.request.get("/api/v1/settings");
    expect(res.ok()).toBeTruthy();
    const data = await res.json();

    // SMTP fields should exist (even if null by default)
    expect("smtp_host" in data).toBeTruthy();
    expect("smtp_port" in data).toBeTruthy();
    expect("smtp_password_set" in data).toBeTruthy();
    expect("smtp_tls_enabled" in data).toBeTruthy();
  });
});
