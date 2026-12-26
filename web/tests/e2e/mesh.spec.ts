import { test, expect, loginViaApi } from "../../e2e/fixtures";
import type { Page } from "@playwright/test";

/**
 * Mesh client map (/mesh) and the Mesh tab of /topology. The E2E server has no
 * Xiaomi router, so both answers are mocked. The names on the topology map are
 * in mesh-topology-names.spec.ts.
 */

// ── Mock data ────────────────────────────────────────────────

const MOCK_TOPOLOGY = {
  nodes: [
    {
      ip: "192.0.2.1",
      mac: "02:00:00:00:00:01",
      name: "Main Router",
      model: "AX9000",
      hardware: "RD15",
      is_main: true,
      online_devices: 8,
      backhaul_type: "main",
      parent_mac: "",
      signal: 0,
      is_online: true,
    },
    {
      ip: "192.0.2.2",
      mac: "02:00:00:00:00:02",
      name: "Living Room",
      model: "AX3000",
      hardware: "RD03",
      is_main: false,
      online_devices: 3,
      backhaul_type: "wired",
      parent_mac: "02:00:00:00:00:01",
      signal: 0,
      is_online: true,
    },
    {
      ip: "192.0.2.3",
      mac: "02:00:00:00:00:03",
      name: "Bedroom",
      model: "AX3000",
      hardware: "RD03",
      is_main: false,
      online_devices: 2,
      backhaul_type: "wifi",
      parent_mac: "02:00:00:00:00:01",
      signal: 1,
      is_online: true,
    },
  ],
  main_ip: "192.0.2.1",
  total_devices: 13,
};

const MOCK_EMPTY_TOPOLOGY = {
  nodes: [],
  main_ip: "192.0.2.1",
  total_devices: 0,
};

/**
 * Mock data reproducing #474: all nodes have unique IPs but MAC is used as
 * fallback identifier. Before the fix, empty MACs caused ReactFlow to
 * deduplicate all nodes into a single card.
 */
const MOCK_TOPOLOGY_4_NODES = {
  nodes: [
    {
      ip: "192.0.2.1",
      mac: "192.0.2.1",
      name: "OK Home",
      model: "",
      hardware: "RD15",
      is_main: true,
      online_devices: 8,
      backhaul_type: "main",
      parent_mac: "",
      signal: 0,
      is_online: true,
    },
    {
      ip: "192.0.2.52",
      mac: "192.0.2.52",
      name: "Basement",
      model: "",
      hardware: "",
      is_main: false,
      online_devices: 5,
      backhaul_type: "wired",
      parent_mac: "192.0.2.1",
      signal: 0,
      is_online: true,
    },
    {
      ip: "192.0.2.54",
      mac: "192.0.2.54",
      name: "Network Enclosure",
      model: "",
      hardware: "",
      is_main: false,
      online_devices: 4,
      backhaul_type: "wired",
      parent_mac: "192.0.2.1",
      signal: 0,
      is_online: true,
    },
    {
      ip: "192.0.2.53",
      mac: "192.0.2.53",
      name: "Floor 2",
      model: "",
      hardware: "",
      is_main: false,
      online_devices: 8,
      backhaul_type: "wifi",
      parent_mac: "192.0.2.1",
      signal: 1,
      is_online: true,
    },
  ],
  main_ip: "192.0.2.1",
  total_devices: 25,
};

// ── Helpers ──────────────────────────────────────────────────

/** Intercept the mesh topology API and return mock data. */
async function mockMeshTopology(page: Page, data: unknown) {
  await page.route("**/api/v1/mesh/topology", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(data),
    }),
  );
}

const mapNode = (page: Page, name: string) => page.locator(".react-flow__node").filter({ hasText: name });

test.describe("Mesh Page", () => {
  test.beforeEach(({ page }) => loginViaApi(page));

  test("an unreachable router is explained, can be retried and leads to its settings", async ({ page }) => {
    let reachable = false;
    await page.route("**/api/v1/mesh/topology", (route) =>
      reachable
        ? route.fulfill({ json: MOCK_TOPOLOGY })
        : route.fulfill({ status: 503, json: { message: "Xiaomi mesh router is not reachable." } }),
    );
    await page.goto("/mesh/");
    const failed = page.getByRole("heading", { name: "Mesh Topology Unavailable" });
    await expect(failed).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: "tests/screenshots/mesh-unavailable.png" });

    await page.getByRole("main").getByRole("link", { name: "Settings" }).click();
    await expect(page).toHaveURL(/\/settings\/xiaomi-mesh\/?$/);
    await expect(page.getByRole("heading", { name: "Xiaomi Mesh", level: 1 })).toBeVisible({ timeout: 15_000 });

    await page.goto("/mesh/");
    await expect(failed).toBeVisible({ timeout: 15_000 });
    reachable = true;
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(mapNode(page, "Main Router")).toBeVisible({ timeout: 15_000 });
    await expect(failed).toHaveCount(0);
  });

  test("a mesh without nodes counts zero", async ({ page }) => {
    await mockMeshTopology(page, MOCK_EMPTY_TOPOLOGY);
    await page.goto("/mesh/");
    await expect(page.getByText("0 nodes", { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("0 devices", { exact: true })).toBeVisible();
    await expect(page.locator(".react-flow__node")).toHaveCount(0);
  });

  test("nodes are counted, drawn and opened", async ({ page }) => {
    await mockMeshTopology(page, MOCK_TOPOLOGY);
    await page.goto("/mesh/");
    await expect(page.getByText("3 nodes", { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("3 online", { exact: true })).toBeVisible();
    await expect(page.getByText("13 devices", { exact: true })).toBeVisible();
    for (const name of ["Main Router", "Living Room", "Bedroom"]) await expect(mapNode(page, name)).toBeVisible();
    await page.screenshot({ path: "tests/screenshots/mesh-with-nodes.png" });

    await mapNode(page, "Living Room").click();
    const details = page.getByRole("dialog", { name: "Living Room" });
    for (const text of ["192.0.2.2", "02:00:00:00:00:02", "Satellite", "Wired"]) {
      await expect(details.getByText(text, { exact: true })).toBeVisible();
    }
    await page.screenshot({ path: "tests/screenshots/mesh-node-detail.png" });
    await details.getByRole("button", { name: "Close" }).click();
    await expect(details).toHaveCount(0);
  });

  test("nodes known only by their address stay separate (#474)", async ({ page }) => {
    await mockMeshTopology(page, MOCK_TOPOLOGY_4_NODES);
    await page.goto("/mesh/");
    await expect(page.getByText("4 nodes", { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("25 devices", { exact: true })).toBeVisible();
    for (const name of ["OK Home", "Basement", "Network Enclosure", "Floor 2"]) {
      await expect(mapNode(page, name)).toBeVisible();
    }
    await page.screenshot({ path: "tests/screenshots/mesh-4-nodes-ip-fallback.png" });
  });
});

// ── Xiaomi Mesh Topology Page (/xiaomi) ─────────────────────
//
// The /xiaomi page displays mesh nodes from the /api/v1/xiaomi/topology
// endpoint. The BE3600 (RD15) sends satellite routers in `leafs` with
// `link_type` and `onlines`. The backend normalizes these into `nodes`.

/** Mock data simulating BE3600 response after backend normalization. */
const MOCK_XIAOMI_TOPOLOGY_BE3600 = {
  nodes: [
    {
      mac: null,
      name: "OK Home",
      locale: null,
      ip: "192.0.2.1",
      online: 8,
      hardware: "RD15",
      model: null,
    },
    {
      mac: null,
      name: "Basement",
      locale: null,
      ip: "192.0.2.52",
      online: 5,
      hardware: null,
      model: null,
    },
    {
      mac: null,
      name: "Network Enclosure",
      locale: null,
      ip: "192.0.2.54",
      online: 4,
      hardware: null,
      model: null,
    },
    {
      mac: null,
      name: "Floor 2",
      locale: null,
      ip: "192.0.2.53",
      online: 8,
      hardware: null,
      model: null,
    },
  ],
  leafs: [],
};

async function mockXiaomiTopology(page: Page, data: unknown) {
  await page.route("**/api/v1/xiaomi/topology", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(data),
    }),
  );
}

/**
 * Mock /api/v1/settings to return xiaomi_mesh_enabled: true so the router page
 * shows the tabbed view (System + Mesh Topology) instead of "Not Configured".
 * Proxies the real response and patches the single field.
 */
async function mockXiaomiEnabled(page: Page) {
  await page.route("**/api/v1/settings", async (route) => {
    try {
      const response = await route.fetch();
      const json = await response.json();
      json.xiaomi_mesh_enabled = true;
      await route.fulfill({ response, json });
    } catch {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ xiaomi_mesh_enabled: true }),
      });
    }
  });
}

test.describe("Mesh tab of the topology page", () => {
  const openMeshTab = async (page: Page, topology: unknown) => {
    await loginViaApi(page);
    await mockXiaomiEnabled(page);
    await mockXiaomiTopology(page, topology);
    await page.goto("/topology/");
    await page.getByTestId("topology-tab-mesh").click({ timeout: 15_000 });
    return page.getByTestId("xiaomi-mesh-topology");
  };

  test("satellites count as nodes, with their devices (#473)", async ({ page }) => {
    const mesh = await openMeshTab(page, MOCK_XIAOMI_TOPOLOGY_BE3600);
    await expect(mesh.getByText("Mesh Nodes", { exact: true }).locator("..")).toContainText("4", { timeout: 15_000 });
    await expect(mesh.getByText("Online Devices", { exact: true }).locator("..")).toContainText("25");
    for (const address of ["192.0.2.1", "192.0.2.52", "192.0.2.53", "192.0.2.54"]) {
      await expect(mesh.getByText(address, { exact: true }).first()).toBeVisible();
    }
    await page.screenshot({ path: "tests/screenshots/xiaomi-be3600-mesh-nodes.png", fullPage: true });
  });

  test("a mesh without nodes says so", async ({ page }) => {
    const mesh = await openMeshTab(page, { nodes: [], leafs: [] });
    await expect(mesh.getByText(/No mesh nodes found/)).toBeVisible({ timeout: 15_000 });
    await expect(mesh.getByTestId("mesh-topology-svg")).toHaveCount(0);
  });
});
