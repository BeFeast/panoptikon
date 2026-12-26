import { test, expect, login, loginViaApi } from '../../e2e/fixtures';

test.describe('Empty states', () => {
  test.beforeEach(async ({ page }) => {
    await loginViaApi(page);
  });

  test('Agents page without agents offers to add one', async ({ page }) => {
    await page.route('**/api/v1/agents', (route) => route.fulfill({ json: [] }));
    await page.goto('/agents/');
    await expect(page.getByText('No agents connected')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(/Install a lightweight agent/)).toBeVisible();
    await expect(page.getByRole('table')).toHaveCount(0);
    await page.screenshot({ path: 'tests/screenshots/agents-empty-state.png', fullPage: true });

    // The page header has the first button of this name.
    await page.getByRole('button', { name: 'Add Agent' }).last().click();
    await expect(page.getByRole('dialog', { name: 'Add New Agent' })).toBeVisible();
  });

  test('SSH Hosts page without hosts offers to add one', async ({ page }) => {
    await page.route('**/api/v1/ssh-targets', (route) => route.fulfill({ json: [] }));
    await page.goto('/ssh-hosts/');
    await expect(page.getByText('No SSH hosts configured')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(/Connect to remote hosts via SSH/)).toBeVisible();
    await expect(page.getByRole('table')).toHaveCount(0);
    await page.screenshot({ path: 'tests/screenshots/ssh-hosts-empty-state.png', fullPage: true });

    await page.getByRole('button', { name: 'Add SSH Host' }).last().click();
    await expect(page.getByRole('dialog', { name: 'Add SSH Host' })).toBeVisible();
  });

  test('a failed load is not shown as empty and can be retried', async ({ page }) => {
    let failing = true;
    await page.route('**/api/v1/ssh-targets', (route) =>
      failing ? route.fulfill({ status: 500, json: { message: 'e2e failure' } }) : route.fulfill({ json: [] }),
    );
    await page.goto('/ssh-hosts/');
    await expect(page.getByText('Something went wrong')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText('No SSH hosts configured')).toHaveCount(0);
    await page.screenshot({ path: 'tests/screenshots/ssh-hosts-error-state.png', fullPage: true });

    failing = false;
    await page.getByRole('button', { name: 'Try again' }).click();
    await expect(page.getByText('No SSH hosts configured')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText('Something went wrong')).toHaveCount(0);
  });
});

// Skipped since #779: returns early when there are alerts. Needs fixed data (#1067).
test.describe.skip('Empty states — alerts', () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test('Alerts page shows celebratory empty state when no alerts', async ({ page }) => {
    await page.goto('/alerts/');
    await expect(page.getByRole('heading', { name: 'Alerts', level: 1 })).toBeVisible({ timeout: 15000 });

    const emptyState = page.getByText('All clear!');
    const alertsList = page.locator('[class*="space-y-2"]').filter({ has: page.locator('[class*="border-slate-800"]') });

    await Promise.race([
      emptyState.waitFor({ state: 'visible', timeout: 10000 }).catch(() => {}),
      alertsList.first().waitFor({ state: 'visible', timeout: 10000 }).catch(() => {}),
    ]);

    if (await emptyState.isVisible()) {
      await expect(page.getByText('No alerts right now')).toBeVisible();
      await expect(page.getByRole('link', { name: 'Configure Alert Rules' })).toBeVisible();
      await page.screenshot({ path: 'tests/screenshots/alerts-empty-state.png', fullPage: true });
    }
  });
});
