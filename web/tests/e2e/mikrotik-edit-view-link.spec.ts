import { labTest as test, expect, loginViaApi } from "../../e2e/fixtures";

/** The overview and the editing view of MikroTik link to each other (#1090). No router is contacted. */
test("the editing view is reached from the overview and back, also after a reload", async ({ page }) => {
  const requests: string[] = [];
  await loginViaApi(page);
  await page.route("**/api/v1/settings", (route) => route.fulfill({ json: { mikrotik_enabled: true } }));
  await page.route("**/api/v1/mikrotik/**", (route) => {
    requests.push(route.request().method());
    return route.request().url().endsWith("/status")
      ? route.fulfill({
          json: {
            configured: true, reachable: true, version: "7.25.3", uptime: "1d", cpu_load: "5", total_memory: "268435456",
            free_memory: "134217728", board_name: "test", architecture: "arm64", platform: "MikroTik",
          },
        })
      : route.fulfill({ status: 503, json: { code: "service_unavailable", message: "not mocked" } });
  });
  const overview = page.getByTestId("router-page");
  // Only the editing view has this tab.
  const policyRouting = page.getByTestId("router-tab-policy-routing");
  const edit = page.getByRole("link", { name: "Edit router settings" });
  const back = page.getByRole("link", { name: "Back to overview" });

  await page.goto("/router/mikrotik/");
  await expect(overview).toBeVisible({ timeout: 20_000 });
  await expect(back).toHaveCount(0);
  await page.screenshot({ path: "tests/screenshots/mikrotik-overview-edit-link.png" });

  await edit.click();
  await expect(policyRouting).toBeVisible();
  await page.reload();
  await expect(policyRouting).toBeVisible({ timeout: 20_000 });
  await expect(overview).toHaveCount(0);
  await expect(edit).toHaveCount(0);
  await page.screenshot({ path: "tests/screenshots/mikrotik-edit-view-back-link.png" });

  await back.click();
  await expect(overview).toBeVisible();
  await page.reload();
  await expect(overview).toBeVisible({ timeout: 20_000 });
  await expect(policyRouting).toHaveCount(0);

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(edit).toBeInViewport({ ratio: 1 });
  expect(requests.filter((method) => method !== "GET")).toEqual([]);
});
