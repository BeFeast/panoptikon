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

test('Empty states — no alerts, with a way to the alert rules', async ({ page }) => {
  await login(page);
  await page.route('**/api/v1/alerts?*', (route) => route.fulfill({ json: [] }));
  await page.goto('/alerts/');
  await expect(page.getByText('All clear!')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTestId('alert-row')).toHaveCount(0);
  await page.getByRole('link', { name: 'Configure rules' }).click();
  await expect(page).toHaveURL(/\/settings\/alert-rules\/?$/);
});
