import { describe, expect, it } from "vitest";
import { breadcrumbForPath } from "@/modules/registry";

describe("top-bar breadcrumbs from the module registry", () => {
  it("shows section › page for Ingress pages", () => {
    expect(breadcrumbForPath("/caddy")).toEqual(["Ingress", "Hosts"]);
    expect(breadcrumbForPath("/caddy/")).toEqual(["Ingress", "Hosts"]);
    expect(breadcrumbForPath("/certificates")).toEqual(["Ingress", "Certificates"]);
    expect(breadcrumbForPath("/caddy/access-lists")).toEqual(["Ingress", "Access lists"]);
    expect(breadcrumbForPath("/ingress/access-logs")).toEqual(["Ingress", "Access logs"]);
    expect(breadcrumbForPath("/ingress/cutover")).toEqual(["Ingress", "Cutover"]);
  });

  it("keeps hidden registry pages by their own title", () => {
    expect(breadcrumbForPath("/caddy/new")).toEqual(["Ingress", "Add host"]);
    expect(breadcrumbForPath("/caddy/host")).toEqual(["Ingress", "Host"]);
    expect(breadcrumbForPath("/router/xiaomi")).toEqual(["Wi-Fi", "Xiaomi"]);
    expect(breadcrumbForPath("/settings/tailscale")).toEqual(["Lab", "Tailscale"]);
  });

  it("does not repeat a section that equals the page title", () => {
    expect(breadcrumbForPath("/settings")).toEqual(["Settings"]);
    expect(breadcrumbForPath("/settings/email")).toEqual(["Settings", "Email"]);
    expect(breadcrumbForPath("/gateway")).toEqual(["Gateway"]);
    expect(breadcrumbForPath("/gateway/dns")).toEqual(["Gateway", "DNS"]);
    expect(breadcrumbForPath("/dashboard")).toEqual(["Overview", "Dashboard"]);
  });

  it("falls back to readable segments outside the registry", () => {
    expect(breadcrumbForPath("/unknown-page")).toEqual(["Unknown page"]);
  });
});
