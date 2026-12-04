import { expect, type Page } from "@playwright/test";
import { login } from "./fixtures";
import { installGatewayMock, type GatewayMock, type MockOptions } from "./gateway-mock";

/** Install the gateway mock, log in and open a gateway page. */
export async function openGateway(page: Page, path: string, opts: MockOptions = {}): Promise<GatewayMock> {
  const mock = await installGatewayMock(page, opts);
  // Local runs without a Controller (PANOPTIKON_E2E_MOCK_AUTH=1) have no real login.
  if (process.env.PANOPTIKON_E2E_MOCK_AUTH !== "1") await login(page);
  await page.goto(path);
  return mock;
}

export function banner(page: Page) {
  return page.getByTestId("gateway-tx-banner");
}

/** After a Save: the pending banner with countdown, Confirm and the diff. */
export async function expectPending(page: Page, diffContains?: string) {
  const b = banner(page);
  await expect(b).toHaveAttribute("data-state", "pending", { timeout: 15_000 });
  await expect(b).toContainText("Change applied — confirm within");
  await expect(b).toContainText("or it will be rolled back");
  await expect(page.getByTestId("gateway-tx-countdown")).toHaveText(/^\d\d:\d\d$/);
  if (diffContains) {
    await b.getByRole("button", { name: "Show diff" }).click();
    await expect(page.getByTestId("gateway-tx-state-diff")).toContainText(diffContains);
  }
}

export async function confirmPending(page: Page) {
  const b = banner(page);
  await b.getByRole("button", { name: "Confirm" }).click();
  await expect(b).toHaveAttribute("data-state", "confirmed", { timeout: 15_000 });
  await expect(b).toContainText("Change confirmed");
}

export async function shot(page: Page, name: string) {
  // Let sheet / dialog open animations finish.
  await page.waitForTimeout(600);
  await page.screenshot({ path: `tests/screenshots/${name}.png`, fullPage: true });
}
