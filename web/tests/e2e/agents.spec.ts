import { test, expect, login } from '../../e2e/fixtures';

test.describe('Agents page', () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
    await page.goto('/agents/');
  });

  test('Agent creation flow', async ({ page }) => {
    const agentName = `e2e-agent-${Date.now()}`;
    
    await page.getByRole('button', { name: 'Add Agent', exact: true }).first().click();
    await expect(page.locator('[role="dialog"]')).toBeVisible({ timeout: 3000 });
    
    // Fill agent name
    const nameInput = page.getByPlaceholder(/docker-lxc/);
    await nameInput.fill(agentName);
    
    // Click Generate API Key
    await page.getByRole('button', { name: 'Generate API Key' }).click();
    
    // Should show "Agent Created" title and API key
    await expect(page.getByRole('heading', { name: 'Agent Created' })).toBeVisible({ timeout: 10000 });
    await expect(page.locator('[role="dialog"]').getByText('API Key')).toBeVisible();
    await expect(page.getByText(/Save this key/)).toBeVisible();
    
    // Should show install command tabs
    await expect(page.getByText('Linux x86_64')).toBeVisible();
    await expect(page.getByText('Linux ARM64')).toBeVisible();
    await expect(page.getByText('macOS ARM')).toBeVisible();
    
    await page.screenshot({ path: 'tests/screenshots/agents-dialog-created.png' });
    
    // Close dialog
    await page.getByRole('button', { name: 'Done' }).click();
    await expect(page.locator('[role="dialog"]')).not.toBeVisible({ timeout: 3000 });
    
    // The agent should now appear in the table
    await expect(page.getByText(agentName)).toBeVisible({ timeout: 10000 });
    await page.screenshot({ path: 'tests/screenshots/agents-after-create.png', fullPage: true });
  });

  test('Dialog fits within viewport', async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.getByRole('button', { name: 'Add Agent', exact: true }).first().click();
    await expect(page.locator('[role="dialog"]')).toBeVisible({ timeout: 3000 });
    
    await page.screenshot({ path: 'tests/screenshots/agents-dialog-viewport.png' });
    
    // Check dialog doesn't overflow viewport
    const dialog = page.locator('[role="dialog"]');
    const box = await dialog.boundingBox();
    expect(box).toBeTruthy();
    if (box) {
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.y).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(1280);
      expect(box.y + box.height).toBeLessThanOrEqual(800);
    }
  });

  test('Dialog fits on mobile viewport', async ({ page }) => {
    await page.setViewportSize({ width: 375, height: 667 });
    await page.goto('/agents/');
    await expect(page.getByRole('heading', { name: 'Agents', level: 1 })).toBeVisible({ timeout: 15000 });
    
    await page.getByRole('button', { name: 'Add Agent', exact: true }).first().click();
    await expect(page.locator('[role="dialog"]')).toBeVisible({ timeout: 3000 });
    
    // Fill name and create to test the larger dialog state
    const nameInput = page.getByPlaceholder(/docker-lxc/);
    await nameInput.fill('mobile-test');
    await page.getByRole('button', { name: 'Generate API Key' }).click();
    await expect(page.getByRole('heading', { name: 'Agent Created' })).toBeVisible({ timeout: 10000 });
    
    await page.screenshot({ path: 'tests/screenshots/agents-dialog-mobile.png', fullPage: true });
    
    // Check dialog doesn't overflow
    const dialog = page.locator('[role="dialog"]');
    const box = await dialog.boundingBox();
    expect(box).toBeTruthy();
    if (box) {
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(375 + 1); // Allow 1px tolerance
    }
  });

  test('Enter creates an agent; only a confirmed deletion removes it', async ({ page }) => {
    const agentName = `e2e-agent-delete-${Date.now()}`;
    await page.getByRole('button', { name: 'Add Agent', exact: true }).first().click();
    await page.getByPlaceholder(/docker-lxc/).fill(agentName);
    await page.keyboard.press('Enter');
    await expect(page.getByRole('heading', { name: 'Agent Created' })).toBeVisible({ timeout: 10_000 });
    await expect(page.getByRole('dialog').getByText(/^pnk_/)).toBeVisible();
    await page.getByRole('button', { name: 'Done' }).click();

    const row = page.getByRole('row').filter({ hasText: agentName });
    const confirm = page.getByRole('alertdialog');
    await row.getByTitle('Delete agent').click();
    await expect(confirm).toContainText(agentName);
    await page.keyboard.press('Escape');
    await expect(confirm).toHaveCount(0);
    await expect(row).toBeVisible();

    await row.getByTitle('Delete agent').click();
    await confirm.getByRole('button', { name: 'Delete' }).click();
    await expect(row).toHaveCount(0);
    await page.reload();
    await expect(page.getByRole('heading', { name: 'Agents', level: 1 })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole('button', { name: 'Add Agent', exact: true }).first()).toBeVisible();
    const agents: { name: string }[] = await (await page.request.get('/api/v1/agents')).json();
    expect(agents.map((a) => a.name)).not.toContain(agentName);
  });
});
