import type { Locator, Page } from "@playwright/test";
import { test, expect, login } from "../../e2e/fixtures";

const HOST = "app.example.com";
const PATH = "^/api/(v1|v2)?x=1&y#z%2F+$";

interface Route {
  hostname: string;
  service: string;
  path: string | null;
}

interface Write {
  method: string;
  hostname: string;
  path: string | null;
  service: string | null;
  body: unknown;
}

/** A tunnel with two routes of one host. Writes change the route they name. */
async function mockTunnel(page: Page): Promise<Write[]> {
  const writes: Write[] = [];
  let routes: Route[] = [
    { hostname: HOST, service: "http://192.0.2.1:8001", path: PATH },
    { hostname: HOST, service: "http://192.0.2.2:8002", path: null },
  ];

  await page.route("**/api/v1/cloudflare-tunnel/status", (route) =>
    route.fulfill({
      json: {
        configured: true,
        connected: true,
        tunnel_id: "tunnel",
        tunnel_name: "example",
        created_at: "2026-01-01T00:00:00Z",
        connections: [],
      },
    }),
  );
  await page.route(/\/api\/v1\/cloudflare-tunnel\/routes(\/|$)/, async (route) => {
    const request = route.request();
    if (request.method() === "GET") {
      await route.fulfill({ json: { routes } });
      return;
    }
    const url = new URL(request.url());
    const write: Write = {
      method: request.method(),
      hostname: decodeURIComponent(url.pathname.split("/").pop() ?? ""),
      path: url.searchParams.get("path"),
      service: url.searchParams.get("service"),
      body: request.postDataJSON(),
    };
    writes.push(write);
    const chosen = (item: Route) =>
      item.hostname === write.hostname && (item.path ?? "") === write.path;
    routes =
      write.method === "DELETE"
        ? routes.filter((item) => !chosen(item))
        : routes.map((item) =>
            chosen(item) ? { ...item, ...(write.body as Partial<Route>) } : item,
          );
    await route.fulfill({ json: { success: true, message: "Done" } });
  });
  return writes;
}

async function openRoutes(page: Page) {
  await login(page);
  await page.goto("/cloudflare-tunnel/");
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(2, { timeout: 15000 });
  return rows;
}

/** The actions of a row: Edit, then Remove. */
const editButton = (row: Locator) => row.getByRole("button").first();
const removeButton = (row: Locator) => row.getByRole("button").last();

test.describe("Cloudflare Tunnel: two routes of one host", () => {
  test("editing the second route changes that route and not the first", async ({
    page,
  }) => {
    const writes = await mockTunnel(page);
    const rows = await openRoutes(page);

    await editButton(rows.nth(1)).click();
    await expect(page.locator("#edit-path")).toHaveValue("");
    await page.locator("#edit-service").fill("http://192.0.2.9:9000");
    await page.getByRole("button", { name: "Save Changes" }).click();

    await expect(rows.nth(1)).toContainText("http://192.0.2.9:9000");
    await expect(rows.nth(0)).toContainText("http://192.0.2.1:8001");
    await expect(rows.nth(0)).toContainText(PATH);
    expect(writes).toEqual([
      {
        method: "PUT",
        hostname: HOST,
        path: "",
        service: "http://192.0.2.2:8002",
        body: { hostname: HOST, service: "http://192.0.2.9:9000" },
      },
    ]);

    await page.reload();
    await expect(rows).toHaveCount(2, { timeout: 15000 });
    await expect(rows.nth(1)).toContainText("http://192.0.2.9:9000");
    await expect(rows.nth(0)).toContainText("http://192.0.2.1:8001");
    await page.screenshot({
      path: "tests/screenshots/cloudflare-tunnel-same-host-edited.png",
    });
  });

  test("removing the route with a path leaves the other one", async ({
    page,
  }) => {
    const writes = await mockTunnel(page);
    const rows = await openRoutes(page);

    await removeButton(rows.nth(0)).click();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog).toContainText(`${HOST} with path ${PATH}?`);
    await page.screenshot({
      path: "tests/screenshots/cloudflare-tunnel-same-host-remove.png",
    });
    await dialog.getByRole("button", { name: "Remove" }).click();

    await expect(rows).toHaveCount(1);
    await expect(dialog).not.toBeVisible();
    await expect(rows.first()).toContainText("http://192.0.2.2:8002");
    expect(writes).toEqual([
      {
        method: "DELETE",
        hostname: HOST,
        path: PATH,
        service: "http://192.0.2.1:8001",
        body: null,
      },
    ]);
  });
});
