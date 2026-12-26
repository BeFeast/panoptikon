import { test, expect, loginViaApi } from "../../e2e/fixtures";
import type { Page } from "@playwright/test";

/** Every edit on this page saves itself. The bandwidth rule raises no alert here: nothing reports traffic. */
const RULE = "bandwidth_threshold";

async function removeRule(page: Page) {
  const rules: { id: string; rule_type: string }[] = await (await page.request.get("/api/v1/alert-rules")).json();
  for (const rule of rules.filter((r) => r.rule_type === RULE)) {
    await page.request.delete(`/api/v1/alert-rules/${rule.id}`);
  }
}

test("an alert rule keeps its threshold and channels after a reload", async ({ page }) => {
  await loginViaApi(page);
  await removeRule(page);
  // Waits for the answer: the page shows no message when an edit is saved.
  const saved = async (edit: () => Promise<void>) => {
    const answer = page.waitForResponse((r) => r.request().method() === "PUT" && r.url().includes("/api/v1/alert-rules/"));
    await edit();
    expect((await answer).ok()).toBeTruthy();
  };

  try {
    await page.goto("/settings/alert-rules/");
    const add = page.getByRole("button", { name: "Bandwidth Threshold" });
    await add.click({ timeout: 15_000 });
    await expect(page.getByText("Bandwidth Threshold rule created.")).toBeVisible({ timeout: 15_000 });
    await expect(add).toHaveCount(0);

    const threshold = page.getByRole("spinbutton");
    const telegram = page.getByRole("switch", { name: "Telegram webhook" });
    await expect(threshold).toHaveValue("100");
    const before = await telegram.getAttribute("aria-checked");
    const after = before === "true" ? "false" : "true";

    await threshold.fill("250");
    await saved(() => threshold.blur());
    await saved(() => telegram.click());
    await expect(telegram).toHaveAttribute("aria-checked", after);

    await page.reload();
    await expect(threshold).toHaveValue("250", { timeout: 15_000 });
    await expect(telegram).toHaveAttribute("aria-checked", after);
    await page.screenshot({ path: "tests/screenshots/settings-alert-rules-persisted.png" });
  } finally {
    await removeRule(page);
  }
});
