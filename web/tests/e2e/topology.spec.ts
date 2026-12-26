import { test, expect, login } from '../../e2e/fixtures';
import type { Page } from '@playwright/test';

/**
 * E2E coverage for the literal port of /topology.
 *
 * Source: panopticon/project/topology.jsx (Mesh direction). The page is a
 * single SVG mesh graph + side detail panel. We mock the topology API so the
 * tests stay deterministic regardless of the local router availability.
 */

const MOCK_GRAPH = {
  router: {
    router_type: 'mikrotik',
    is_online: true,
    wan_ip: '1.2.3.4',
    hostname: 'rb5009-e2e',
    version: '7.x',
  },
  devices: [
    {
      id: 'dev-aaa',
      mac: 'AA:BB:CC:DD:EE:01',
      name: 'desktop-01',
      hostname: 'desktop.local',
      vendor: 'Dell',
      is_online: true,
      ips: ['192.168.1.10'],
      custom_name: null,
      custom_type: null,
      custom_vendor: null,
      device_type: 'computer',
      device_model: null,
      device_brand: null,
      mdns_services: 'ssh,http',
      icon: 'computer',
      first_seen_at: new Date(Date.now() - 86400000).toISOString(),
      last_seen_at: new Date().toISOString(),
      os_family: null,
      os_version: null,
      location: null,
      owner: null,
      tags: 'pinned,core',
      rx_bps: 200_000,
      tx_bps: 350_000,
    },
    {
      id: 'dev-bbb',
      mac: 'AA:BB:CC:DD:EE:02',
      name: 'phone-01',
      hostname: null,
      vendor: 'Apple',
      is_online: false,
      ips: ['192.168.2.20'],
      custom_name: null,
      custom_type: null,
      custom_vendor: null,
      device_type: 'mobile',
      device_model: null,
      device_brand: null,
      mdns_services: null,
      icon: 'mobile',
      first_seen_at: new Date(Date.now() - 86400000).toISOString(),
      last_seen_at: new Date(Date.now() - 3600000).toISOString(),
      os_family: null,
      os_version: null,
      location: null,
      owner: null,
      tags: null,
      rx_bps: 0,
      tx_bps: 0,
    },
    {
      id: 'dev-ccc',
      mac: 'AA:BB:CC:DD:EE:03',
      name: 'nas-01',
      hostname: 'nas',
      vendor: 'Synology',
      is_online: true,
      ips: ['192.168.1.12'],
      custom_name: null,
      custom_type: null,
      custom_vendor: null,
      device_type: 'nas',
      device_model: null,
      device_brand: null,
      mdns_services: 'smb,nfs',
      icon: 'nas',
      first_seen_at: new Date(Date.now() - 86400000).toISOString(),
      last_seen_at: new Date().toISOString(),
      os_family: null,
      os_version: null,
      location: null,
      owner: null,
      tags: 'backup-target',
      rx_bps: 100_000_000,
      tx_bps: 132_000_000,
    },
  ],
  positions: [],
};

async function mockTopologyGraph(page: Page, router: object = MOCK_GRAPH.router) {
  await page.route('**/api/v1/topology/graph', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ ...MOCK_GRAPH, router }),
    }),
  );
}

async function mockTopologyPositions(page: Page) {
  await page.route('**/api/v1/topology/positions', (route) => {
    if (route.request().method() === 'GET') {
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([]),
      });
    }
    return route.fulfill({ status: 204 });
  });
}

test.describe('Topology — literal port of topology.jsx', () => {
  test.beforeEach(async ({ page }) => {
    await mockTopologyGraph(page);
    await mockTopologyPositions(page);
    await login(page);
    await page.goto('/topology');
  });

  test('renders the mesh graph card + side panel', async ({ page }) => {
    const root = page.getByTestId('topology-root');
    await expect(root).toBeVisible({ timeout: 10_000 });

    // Heading is the design-source `t-display` "Topology" string.
    await expect(page.getByRole('heading', { name: 'Topology' })).toBeVisible();

    // Graph SVG canvas + side panel are both visible at first paint.
    await expect(page.getByTestId('topology-canvas').locator('svg').first()).toBeVisible({
      timeout: 10_000,
    });
    await expect(page.getByTestId('topology-side-panel')).toBeVisible();

    await page.screenshot({
      path: 'tests/screenshots/topology-mesh-graph.png',
      fullPage: true,
    });
  });

  test('the side panel opens the selected device', async ({ page }) => {
    const panel = page.getByTestId('topology-side-panel');
    await expect(panel.getByRole('heading', { name: 'desktop-01' })).toBeVisible({ timeout: 15_000 });
    await page.getByTestId('topology-canvas').getByText('nas-01', { exact: true }).click();
    await expect(panel.getByRole('heading', { name: 'nas-01' })).toBeVisible();
    await expect(panel.getByRole('button')).toHaveText(['Open device', 'Filter alerts']);
    await page.route('**/api/v1/devices', (route) => route.fulfill({
      json: MOCK_GRAPH.devices.map((d) => ({ ...d, is_known: true, is_favorite: false, notes: null })),
    }));
    await panel.getByRole('button', { name: 'Open device' }).click();
    await expect(page.getByTestId('device-drawer').getByRole('heading', { name: 'nas', level: 1 })).toBeVisible({ timeout: 15_000 });
  });

  test('Filter alerts shows only the alerts of the device, until all are shown again', async ({ page }) => {
    const alert = {
      id: '0b000001-0000-4000-8000-000000000000', type: 'device_offline', device_id: 'dev-ccc', agent_id: null,
      message: 'nas-01 went offline', details: null, is_read: false, severity: 'WARNING',
      acknowledged_at: null, acknowledged_by: null, created_at: new Date().toISOString(),
    };
    const all = [alert, { ...alert, id: '0b000002-0000-4000-8000-000000000000', type: 'new_device', device_id: 'dev-aaa' }];
    // As the server does it: the parameter is `device_id`.
    await page.route('**/api/v1/alerts?*', (route) => {
      const id = new URL(route.request().url()).searchParams.get('device_id');
      return route.fulfill({ json: id ? all.filter((a) => a.device_id === id) : all });
    });
    await page.route('**/api/v1/devices/dev-ccc', (route) => route.fulfill({ json: MOCK_GRAPH.devices[2] }));

    await page.getByTestId('topology-canvas').getByText('nas-01', { exact: true }).click({ timeout: 15_000 });
    await page.getByRole('button', { name: 'Filter alerts' }).click();
    const rows = page.getByTestId('alert-row');
    const filter = page.getByTestId('alerts-device-filter');
    await expect(filter).toContainText('Only alerts of nas', { timeout: 15_000 });
    await expect(rows).toHaveCount(1);
    await expect(rows).toContainText('device · offline');
    // These act on the alerts of every device.
    await expect(page.getByTestId('alerts-clear-all')).toHaveCount(0);
    await expect(page.getByTestId('alerts-mark-all-read')).toHaveCount(0);
    await page.screenshot({ path: 'tests/screenshots/alerts-one-device.png', fullPage: true });

    await page.getByRole('tab', { name: 'Open' }).click();
    await expect(page).toHaveURL(/device=dev-ccc&filter=open$/);
    await page.reload();
    await expect(rows).toHaveCount(1, { timeout: 15_000 });
    await filter.getByRole('button', { name: 'Show all devices' }).click();
    await expect(rows).toHaveCount(2);
    await expect(filter).toHaveCount(0);
    await expect(page).toHaveURL(/\/alerts\/?\?filter=open$/);
    await expect(page.getByTestId('alerts-clear-all')).toBeVisible();
  });

  test('Reset layout is there only for saved positions, and deletes them', async ({ page }) => {
    const reset = page.getByRole('button', { name: 'Reset layout' });
    await expect(page.getByTestId('topology-side-panel')).toBeVisible({ timeout: 15_000 });
    await expect(reset).toHaveCount(0);

    let positions = [{ node_id: 'router', x: 100, y: 100, pinned: true }];
    await page.route('**/api/v1/topology/graph', (route) => route.fulfill({ json: { ...MOCK_GRAPH, positions } }));
    await page.route('**/api/v1/topology/positions', (route) => {
      if (route.request().method() === 'DELETE') positions = [];
      return route.fulfill({ status: 204 });
    });
    await page.reload();
    await reset.click({ timeout: 15_000 });
    await expect(reset).toHaveCount(0);
    expect(positions).toEqual([]);
  });

  test('with Lab off the router is the default gateway of its own subnet', async ({ page }) => {
    const router = { router_type: 'gateway', is_online: true, wan_ip: null, hostname: 'home-gateway', version: null, gateway_ip: '192.168.1.1' };
    await mockTopologyGraph(page, router);
    await page.reload();
    const canvas = page.getByTestId('topology-canvas');
    const panel = page.getByTestId('topology-side-panel');
    await expect(canvas.getByText('home-gateway', { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(panel).toContainText('uplink · default gateway 192.168.1.1');
    await expect(panel).toContainText(/WAN→home-gateway→192\.168\.1\.0\/24→/);
    await expect(page.getByTestId('topology-root')).not.toContainText(/mikrotik|rb5009/i);
    await page.screenshot({ path: 'tests/screenshots/topology-default-gateway.png', fullPage: true });

    // Nothing names the router of the other subnet.
    await canvas.getByText('phone-01', { exact: true }).click();
    await expect(panel.getByRole('heading', { name: 'phone-01' })).toBeVisible();
    await expect(panel).toContainText('uplink · not known');
    await expect(panel).not.toContainText('home-gateway');
  });

  test('with Lab off and no source for the router there is no invented name or path', async ({ page }) => {
    const router = { router_type: 'none', is_online: false, wan_ip: null, hostname: null, version: null };
    await mockTopologyGraph(page, router);
    await page.reload();
    const panel = page.getByTestId('topology-side-panel');
    await expect(page.getByTestId('topology-canvas').getByText('router not known')).toBeVisible({ timeout: 15_000 });
    await expect(panel).toContainText('uplink · not known');
    await expect(panel).not.toContainText('WAN');
    await page.screenshot({ path: 'tests/screenshots/topology-router-not-known.png', fullPage: true });
  });

  test('with Lab on the MikroTik is the router of every subnet', async ({ page }) => {
    const panel = page.getByTestId('topology-side-panel');
    await expect(panel).toContainText('uplink · mikrotik', { timeout: 15_000 });
    await expect(panel).toContainText(/WAN→rb5009-e2e→192\.168\.1\.0\/24→/);
    await page.getByTestId('topology-canvas').getByText('phone-01', { exact: true }).click();
    await expect(panel).toContainText(/WAN→rb5009-e2e→192\.168\.2\.0\/24→/);
  });
});
