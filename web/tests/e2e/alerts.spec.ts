import { test, expect, login } from '../../e2e/fixtures';

test.describe('Alerts page', () => {
  test.beforeEach(async ({ page }) => {
    await login(page);
  });

  test('no duplicate agent_offline alerts within cooldown window', async ({ page }) => {
    // Navigate to alerts page.
    await page.goto('/alerts/');
    await page.waitForURL('**/alerts**', { timeout: 15000 });
    await expect(page.locator('h1, [role="heading"]').filter({ hasText: /Alerts/i })).toBeVisible({ timeout: 30000 });

    // Fetch all agent_offline alerts via the API.
    const resp = await page.request.get('/api/v1/alerts?limit=200&type=agent_offline');
    expect(resp.ok()).toBeTruthy();
    const alerts: Array<{
      agent_id: string | null;
      type: string;
      message: string;
      created_at: string;
    }> = await resp.json();

    // Group agent_offline alerts by agent_id and check that no two alerts
    // for the same agent were created within the 10-minute cooldown window.
    const byAgent = new Map<string, string[]>();
    for (const a of alerts) {
      if (a.agent_id) {
        const times = byAgent.get(a.agent_id) ?? [];
        times.push(a.created_at);
        byAgent.set(a.agent_id, times);
      }
    }

    for (const [agentId, times] of byAgent) {
      const sorted = times.map(t => new Date(t).getTime()).sort((a, b) => a - b);
      for (let i = 1; i < sorted.length; i++) {
        const gap = sorted[i] - sorted[i - 1];
        expect(gap).toBeGreaterThanOrEqual(600_000); // 10 minutes in ms
      }
    }

    // Also check the UI: there is no per-type filter chip in the renewed
    // alerts layout (U6), so verify no two alert-row testids contain the
    // exact same text (which would indicate a UI duplicate).
    const rowTexts = await page.getByTestId('alert-row').allTextContents();
    for (let i = 1; i < rowTexts.length; i++) {
      if (rowTexts[i] === rowTexts[i - 1]) {
        expect(rowTexts[i]).not.toBe(rowTexts[i - 1]);
      }
    }

    await page.screenshot({ path: 'tests/screenshots/alerts-no-duplicates.png', fullPage: true });
  });

  test('Investigate opens the device or the agent of the alert', async ({ page }) => {
    const now = new Date().toISOString();
    const alert = {
      type: 'agent_offline', device_id: null, agent_id: null, details: null, is_read: false,
      severity: 'WARNING', acknowledged_at: null, acknowledged_by: null, created_at: now,
    };
    const device = {
      id: 'e2e-alert-device', mac: '02:00:00:00:02:01', hostname: 'alert-device', name: null, vendor: null,
      icon: 'device', notes: null, is_favorite: false, is_known: true, is_online: false, ips: ['192.0.2.41'],
      first_seen_at: now, last_seen_at: now,
    };
    const agent = {
      id: 'e2e-alert-agent', name: 'alert-agent', hostname: null, os_name: null, os_version: null,
      platform: null, version: null, is_online: false, last_report_at: null, created_at: now,
    };
    await page.route('**/api/v1/alerts?*', (route) => route.fulfill({ json: [
      { ...alert, id: 'e2e-alert-1', type: 'device_offline', device_id: device.id, message: 'gone' },
      { ...alert, id: 'e2e-alert-2', agent_id: agent.id, message: 'gone' },
    ] }));
    await page.route('**/api/v1/devices', (route) => route.fulfill({ json: [device] }));
    await page.route(`**/api/v1/agents/${agent.id}`, (route) => route.fulfill({ json: agent }));
    await page.route(`**/api/v1/agents/${agent.id}/reports*`, (route) => route.fulfill({ json: [] }));

    for (const [title, name] of [['device · offline', 'alert-device'], ['agent · offline', 'alert-agent']]) {
      await page.goto('/alerts/');
      await page.getByTestId('alert-row').filter({ hasText: title }).click({ timeout: 15000 });
      await page.getByRole('link', { name: 'Investigate' }).click();
      await expect(page.getByRole('heading', { name, level: 1, exact: true })).toBeVisible({ timeout: 15000 });
      await page.screenshot({ path: `tests/screenshots/alerts-investigate-${name}.png` });
    }
  });

  test('agent offline alert shows agent name not raw UUID', async ({ page }) => {
    const agentName = `e2e-alert-agent-${Date.now()}`;

    // Create an agent via the UI to get a real agent in the DB.
    await page.goto('/agents/');
    await expect(page.getByRole('heading', { name: 'Agents', level: 1 })).toBeVisible({ timeout: 15000 });

    await page.getByRole('button', { name: 'Add Agent', exact: true }).first().click();
    await expect(page.locator('[role="dialog"]')).toBeVisible({ timeout: 3000 });

    const nameInput = page.getByPlaceholder(/docker-lxc/);
    await nameInput.fill(agentName);
    await page.getByRole('button', { name: 'Generate API Key' }).click();
    await expect(page.getByRole('heading', { name: 'Agent Created' })).toBeVisible({ timeout: 10000 });

    await page.getByRole('button', { name: 'Done' }).click();
    await expect(page.locator('[role="dialog"]')).not.toBeVisible({ timeout: 3000 });

    // Verify the agent appears in the agents table — grab its row for the ID.
    await expect(page.getByText(agentName)).toBeVisible({ timeout: 10000 });

    // Navigate to alerts page and verify it loads.
    await page.goto('/alerts/');
    await page.waitForURL('**/alerts**', { timeout: 15000 });
    await expect(page.locator('h1, [role="heading"]').filter({ hasText: /Alerts/i })).toBeVisible({ timeout: 30000 });

    // Check that no alert messages contain a raw UUID pattern (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx).
    // This verifies the fix: agent_offline alerts should use agent name, not UUID.
    const uuidPattern = /Agent [0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i;
    const alertMessages = await page.locator('text=/Agent .* disconnected/').all();
    for (const msg of alertMessages) {
      const text = await msg.textContent();
      expect(text).not.toMatch(uuidPattern);
    }

    await page.screenshot({ path: 'tests/screenshots/alerts-no-uuid.png', fullPage: true });
  });
});
