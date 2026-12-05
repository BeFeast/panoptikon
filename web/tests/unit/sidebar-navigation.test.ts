import { describe, expect, it } from "vitest";
import {
  getNavigation,
  isModuleActive,
  moduleAvailability,
  moduleForPath,
} from "@/modules/registry";

const defaults = { ui_lab_enabled: false, capabilities: ["controller"] };

describe("sidebar navigation model", () => {
  it("exposes Settings exactly once at the end of navigation", () => {
    const groups = getNavigation(defaults);
    const allItems = groups.flatMap((group) => group.items);

    expect(allItems.filter((item) => item.title === "Settings")).toHaveLength(1);
    expect(allItems.filter((item) => item.route === "/settings")).toHaveLength(1);
    expect(groups.at(-1)?.key).toBe("settings");
  });

  it("marks Settings active for nested settings routes", () => {
    const settingsItem = moduleForPath("/settings")!;

    expect(isModuleActive("/settings", settingsItem)).toBe(true);
    expect(isModuleActive("/settings/router", settingsItem)).toBe(true);
    expect(isModuleActive("/dashboard", settingsItem)).toBe(false);
  });

  it("matches a nested Lab route before its current parent", () => {
    const entry = moduleForPath("/settings/router/")!;

    expect(entry.id).toBe("mikrotik-settings");
    expect(moduleAvailability(entry, defaults)).toBe("lab-disabled");
    expect(moduleAvailability(entry, { ...defaults, ui_lab_enabled: true })).toBe("available");
  });

  it("shows only Gateway pages whose capabilities are advertised", () => {
    const configuration = { ...defaults, capabilities: ["controller", "gateway", "gateway:dns"] };
    const gateway = getNavigation(configuration).find(({ key }) => key === "gateway");

    expect(gateway?.items.map(({ route }) => route)).toEqual(["/gateway", "/gateway/dns"]);
  });

  it("lists the operator pages in the Gateway group and hides Gateway services until advertised", () => {
    const configuration = {
      ...defaults,
      capabilities: ["controller", "gateway", "gateway:firewall", "gateway:ddns", "gateway:diagnostics", "gateway:logs", "gateway:history"],
    };
    const groups = getNavigation(configuration);
    const gateway = groups.find(({ key }) => key === "gateway");

    expect(gateway?.items.map(({ title }) => title)).toEqual(["Gateway", "Firewall", "DDNS", "Diagnostics", "Logs", "History"]);
    expect(groups.some(({ key }) => key === "gateway-services")).toBe(false);

    const withVpn = getNavigation({ ...configuration, capabilities: [...configuration.capabilities, "gateway:vpn"] });
    const services = withVpn.find(({ key }) => key === "gateway-services");
    expect(services?.label).toBe("Gateway services");
    expect(services?.items.map(({ route }) => route)).toEqual(["/gateway/vpn"]);
  });

  it("keeps Overview active only on /gateway itself", () => {
    const overview = moduleForPath("/gateway")!;
    expect(isModuleActive("/gateway/history", overview)).toBe(false);
    expect(moduleForPath("/gateway/history/")?.id).toBe("gateway-history");
  });
});
