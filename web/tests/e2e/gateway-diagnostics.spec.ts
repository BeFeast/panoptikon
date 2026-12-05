import { test, expect } from "../../e2e/fixtures";
import { mockGateway, screenshotThemes } from "../../e2e/gateway-mock";

test.describe("Gateway diagnostics", () => {
  test("ping, traceroute, DNS lookup, ARP and conntrack run on the Gateway", async ({ authenticatedPage: page }) => {
    test.setTimeout(60_000);
    const gw = await mockGateway(page);
    await page.goto("/gateway/diagnostics/");
    await expect(page.getByRole("heading", { name: "Diagnostics", level: 1 })).toBeVisible();

    await page.getByTestId("diag-host").fill("192.0.2.53");
    await page.getByTestId("diag-count").selectOption("10");
    await page.getByTestId("diag-run").click();
    await expect(page.getByTestId("diag-output")).toContainText("10 packets transmitted, 10 received");
    expect(gw.requests.find((r) => r.path === "/diag/ping")?.body).toEqual({ host: "192.0.2.53", count: 10 });
    await screenshotThemes(page, "gateway-diagnostics-ping");

    await page.getByTestId("tab-trace").click();
    await page.getByTestId("diag-run").click();
    await expect(page.getByTestId("diag-output")).toContainText("198.51.100.9");

    await page.getByTestId("tab-dns").click();
    await page.getByTestId("diag-name").fill("www.example.com");
    await page.getByTestId("diag-run").click();
    await expect(page.getByTestId("dns-answer")).toContainText("NOERROR");
    await expect(page.getByTestId("dns-record")).toContainText("192.0.2.80");
    await page.getByTestId("diag-name").fill("nothing.invalid");
    await page.getByTestId("diag-run").click();
    await expect(page.getByTestId("dns-answer")).toContainText("NXDOMAIN");

    await page.getByTestId("tab-arp").click();
    await expect(page.getByTestId("arp-entry")).toHaveCount(4);
    await page.getByTestId("arp-filter").fill("ens19");
    await expect(page.getByTestId("arp-entry")).toHaveCount(3);
    await expect(page.getByTestId("arp-entry").last()).toContainText("incomplete");

    await page.getByTestId("tab-conntrack").click();
    await expect(page.getByTestId("ct-count")).toContainText("1,843");
    await expect(page.getByTestId("ct-states")).toContainText("ESTABLISHED");
    await expect(page.getByTestId("ct-sources")).toContainText("192.168.50.10");
    await screenshotThemes(page, "gateway-diagnostics-conntrack");
  });

  test("probes are off for the read-only role, reads still work", async ({ authenticatedPage: page }) => {
    await mockGateway(page, { canWrite: false });
    await page.goto("/gateway/diagnostics/");
    await expect(page.getByTestId("diag-readonly")).toBeVisible();
    await expect(page.getByTestId("diag-run")).toBeDisabled();
    await page.getByTestId("tab-arp").click();
    await expect(page.getByTestId("arp-entry")).toHaveCount(4);
  });
});
