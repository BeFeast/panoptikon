import { describe, expect, it } from "vitest";
import {
  buildCatalog,
  buildServices,
  catalogConflicts,
  filterCatalog,
  hostLabel,
  isMac,
  normMac,
  splitTags,
} from "@/lib/catalog";
import type { CaddyProxyHost, Device } from "@/lib/types";
import { PRINTER, gatewayData, ingressHosts } from "../../e2e/catalog-fixture";

const DEV = { mac: "02:00:5e:00:00:0a", ip: "192.0.2.10" };

function device(over: Partial<Device> = {}): Device {
  return {
    id: "dev-1",
    mac: DEV.mac.toUpperCase(),
    name: "nas",
    hostname: "nas",
    vendor: null,
    icon: "device",
    notes: null,
    is_known: false,
    is_favorite: false,
    first_seen_at: "2026-11-01T00:00:00Z",
    last_seen_at: "2026-12-01T00:00:00Z",
    is_online: false,
    ips: [DEV.ip],
    ...over,
  };
}

function catalog(over: Partial<Device> = {}) {
  const gw = gatewayData(DEV);
  return buildCatalog({
    devices: [device(over)],
    leases: gw.leases,
    reservations: gw.reservations,
    hosts: gw.hosts,
    forwards: gw.forwards as never,
    ingress: ingressHosts(DEV) as unknown as CaddyProxyHost[],
    mesh: [{ mac: null, ip: "192.0.2.77", name: "tablet", signal: -50, band: "5G" }],
  });
}

describe("catalog merge", () => {
  it("merges Controller and Gateway rows by MAC and IP", () => {
    const list = catalog();
    expect(list.map((d) => d.name)).toEqual(["nas", PRINTER.reserved, "tablet"]);
    const nas = list[0];
    expect(nas.key).toBe("dev-1");
    expect(nas.mac).toBe(DEV.mac);
    expect(nas.sources).toEqual(["lease", "dns", "scan"]);
    expect(nas.online).toBe(true); // lease with ARP, although the scanner says offline
    expect(nas.dns).toEqual(["catalog-nas.home.test"]);
    expect(nas.forwards).toHaveLength(1);
    expect(nas.ingress.map((h) => h.id)).toEqual(["cat-ing-1", "cat-ing-2"]);

    const printer = list[1];
    expect(printer.key).toBe(`mac:${PRINTER.mac}`);
    expect(printer.deviceId).toBeNull();
    expect(printer.sources).toEqual(["res", "lease"]);
    expect(catalogConflicts(printer)[0]).toContain(PRINTER.client);
    expect(list[2].key).toBe("ip:192.0.2.77");
    expect(list[2].sources).toEqual(["mesh"]);
  });

  it("filters by quick filter, owner, tag, source and text", () => {
    const list = catalog({ owner: "Alex", tags: "Server, media,server" });
    expect(list[0].tags).toEqual(["server", "media"]);
    expect(filterCatalog(list, { filter: "noowner" }).map((d) => d.name)).toEqual([PRINTER.reserved, "tablet"]);
    expect(filterCatalog(list, { filter: "conflict" }).map((d) => d.name)).toEqual([PRINTER.reserved]);
    expect(filterCatalog(list, { owner: "Alex" }).map((d) => d.name)).toEqual(["nas"]);
    expect(filterCatalog(list, { owner: "-" })).toHaveLength(2);
    expect(filterCatalog(list, { tag: "media" })).toHaveLength(1);
    expect(filterCatalog(list, { source: "res" }).map((d) => d.name)).toEqual([PRINTER.reserved]);
    expect(filterCatalog(list, { q: "home.test" }).map((d) => d.name)).toEqual(["nas"]);
    const stale = filterCatalog(catalog({ last_seen_at: "2026-11-01T00:00:00Z" }), { filter: "stale" }, Date.parse("2026-12-05T00:00:00Z"));
    expect(stale).toHaveLength(0); // online through the lease
  });

  it("derives services by exposure", () => {
    const list = catalog({ mdns_services: "_ipp._tcp" });
    const gw = gatewayData(DEV);
    const svc = buildServices(list, gw.forwards as never, ingressHosts(DEV) as unknown as CaddyProxyHost[]);
    expect(svc.map((x) => [x.name, x.exposure])).toEqual([
      ["Catalog web", "public-forward"],
      ["photos.example.com", "public-ingress"],
      ["media.home.test", "lan"],
      ["Printer (IPP)", "lan"],
    ]);
    expect(svc.every((x) => x.deviceKey === "dev-1")).toBe(true);
  });

  it("normalizes names and addresses", () => {
    expect(normMac("02-00-5E-00-00-0A")).toBe("02:00:5e:00:00:0a");
    expect(isMac("02005e00000a")).toBe(true);
    expect(isMac("02:00:5e")).toBe(false);
    expect(hostLabel("Living Room TV.local")).toBe("living-room-tv");
    expect(splitTags(" a, B ,,a")).toEqual(["a", "b"]);
  });
});
