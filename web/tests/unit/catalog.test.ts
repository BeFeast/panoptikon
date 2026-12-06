import { describe, expect, it } from "vitest";
import {
  buildCatalog,
  buildServices,
  catalogEdits,
  catalogConflicts,
  filterCatalog,
  hostIpv4Problem,
  hostLabel,
  isMac,
  networkAddressChoices,
  normMac,
  scannerFreshMs,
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

  it("merges stored MAC aliases and marks ambiguous IPs without linking services", () => {
    const gw = gatewayData(DEV);
    const list = buildCatalog({
      devices: [
        device({ id: "legacy", mac: "02-00-5E-00-00-0A" }),
        device({ mac: DEV.mac }),
        device({ id: "other", mac: PRINTER.mac }),
      ],
      hosts: gw.hosts,
      forwards: gw.forwards as never,
    });

    expect(list).toHaveLength(2);
    expect(list.find((d) => d.mac === DEV.mac)).toMatchObject({ key: "dev-1", deviceIds: ["dev-1", "legacy"] });
    for (const d of list) {
      expect(d.ipConflicts).toEqual([DEV.ip]);
      expect(catalogConflicts(d)).toContain(`IP address ${DEV.ip} is reported for multiple devices.`);
      expect(d.dns).toEqual([]);
      expect(d.forwards).toEqual([]);
    }
    expect(buildServices(list, gw.forwards as never, [])[0].deviceKey).toBeNull();
  });

  it("chooses only active lease addresses and recently observed scanner IPs", () => {
    const now = Date.parse("2026-12-05T00:00:00Z");
    const staleIp = "192.0.2.20";
    const expiredIp = "192.0.2.30";
    const liveIp = "192.0.2.40";
    const lease = gatewayData(DEV).leases[0];
    const [d] = buildCatalog({
      devices: [device({
        ips: [DEV.ip, staleIp],
        last_seen_at: new Date(now).toISOString(),
        ip_seen_at: { [DEV.ip]: new Date(now).toISOString(), [staleIp]: "2026-12-04T23:40:00Z" },
      })],
      leases: [
        { ...lease, ip: expiredIp, expires: now / 1000 },
        { ...lease, ip: liveIp, expires: now / 1000 + 5 },
      ],
    }, now);
    expect(networkAddressChoices(d, now)).toEqual([DEV.ip, liveIp]);
    expect(networkAddressChoices(d, now + 6000)).toEqual([DEV.ip]);
  });

  it("keeps scanner IPs current for three scan intervals, at least 15 minutes", () => {
    expect(scannerFreshMs()).toBe(15 * 60_000);
    expect(scannerFreshMs(60)).toBe(15 * 60_000);
    expect(scannerFreshMs(3600)).toBe(3 * 3600_000);
    const now = Date.parse("2026-12-05T00:00:00Z");
    const seen = new Date(now - 40 * 60_000).toISOString();
    const [d] = buildCatalog({ devices: [device({ last_seen_at: seen, ip_seen_at: { [DEV.ip]: seen } })], scanIntervalSeconds: 3600 }, now);
    expect(networkAddressChoices(d, now)).toEqual([]);
    expect(networkAddressChoices(d, now, scannerFreshMs(3600))).toEqual([DEV.ip]);
    expect(d.staleIps).toEqual([]);
  });

  it("lets a current lease or reservation win over a stale scanner IP", () => {
    const now = Date.parse("2026-12-05T00:00:00Z");
    const gw = gatewayData(DEV);
    const holder = "02:00:5e:00:00:0b";
    const old = device({ last_seen_at: "2026-12-01T00:00:00Z" });
    const list = buildCatalog({
      devices: [old],
      leases: [{ ...gw.leases[0], mac: holder, hostname: "new-holder" }],
      hosts: gw.hosts,
      forwards: gw.forwards as never,
    }, now);
    const nas = list.find((d) => d.key === "dev-1")!;
    const lessee = list.find((d) => d.mac === holder)!;
    for (const d of [nas, lessee]) {
      expect(d.ipConflicts).toEqual([]);
      expect(catalogConflicts(d)).toEqual([]);
    }
    expect(nas.staleIps).toEqual([DEV.ip]);
    expect(nas.dns).toEqual([]);
    expect(nas.forwards).toEqual([]);
    expect(lessee.dns).toEqual(["catalog-nas.home.test"]);
    expect(lessee.forwards).toHaveLength(1);
    expect(buildServices(list, gw.forwards as never, [])[0].deviceKey).toBe(lessee.key);

    // A reservation for another MAC wins the same way.
    const reserved = buildCatalog({ devices: [old], reservations: [{ ...gw.reservations[0], ip: DEV.ip }] }, now);
    expect(reserved.flatMap((d) => d.ipConflicts)).toEqual([]);

    // A fresh scan still conflicts with a lease held by another MAC.
    const fresh = new Date(now).toISOString();
    const both = buildCatalog({
      devices: [device({ last_seen_at: fresh, ip_seen_at: { [DEV.ip]: fresh } })],
      leases: [{ ...gw.leases[0], mac: holder }],
    }, now);
    expect(both.map((d) => d.ipConflicts)).toEqual([[DEV.ip], [DEV.ip]]);

    // An offline device alone on its last address keeps it (and its DNS name).
    const [alone] = buildCatalog({ devices: [old], hosts: gw.hosts }, now);
    expect(alone.staleIps).toEqual([]);
    expect(alone.dns).toEqual(["catalog-nas.home.test"]);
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

  it("accepts only host IPv4 addresses", () => {
    const lan = { address: "192.0.2.1", prefix: 24 };
    for (const ok of ["192.0.2.10", "198.51.100.50", "203.0.113.254"]) expect(hostIpv4Problem(ok, lan)).toBeNull();
    expect(hostIpv4Problem("192.0.2.0")).toBeNull(); // the LAN is unknown here
    expect(hostIpv4Problem("192.0.2.0", lan)).toContain("LAN network address");
    expect(hostIpv4Problem("192.0.2.255", lan)).toContain("LAN broadcast address");
    expect(hostIpv4Problem("198.51.100.255", lan)).toBeNull(); // outside the LAN
    expect(hostIpv4Problem("127.0.0.1")).toContain("loopback");
    expect(hostIpv4Problem("224.0.0.1")).toContain("multicast");
    expect(hostIpv4Problem("239.255.255.250")).toContain("multicast");
    expect(hostIpv4Problem("255.255.255.255")).toContain("broadcast");
    expect(hostIpv4Problem("240.0.0.1")).toContain("reserved");
    expect(hostIpv4Problem("0.0.0.0")).toContain("0.0.0.0/8");
    expect(hostIpv4Problem("169.254.10.1")).toContain("link-local");
    expect(hostIpv4Problem("192.0.2")).toBe("Enter an IPv4 address.");
  });

  it("sends only changed catalog fields, compared trimmed, tags as a diff", () => {
    const initial = { name: "nas", owner: " Alex ", notes: "rack 2", known: true, tags: "server, media" };
    // Surrounding spaces in the stored owner are not a change.
    expect(catalogEdits(initial, { ...initial, owner: "Alex" })).toEqual({});
    expect(catalogEdits(initial, { ...initial, notes: "rack 2 " })).toEqual({});
    // A notes-only save carries notes only.
    expect(catalogEdits(initial, { ...initial, notes: "rack 3" })).toEqual({ notes: "rack 3" });
    expect(catalogEdits(initial, { ...initial, owner: "Sam", known: false })).toEqual({ owner: "Sam", known: false });
    expect(catalogEdits(initial, { ...initial, tags: "media, server, iot" })).toEqual({
      tagDiff: { add: ["iot"], remove: [], order: ["media", "server", "iot"] },
    });
    expect(catalogEdits(initial, { ...initial, tags: "Server,media" })).toEqual({});
  });

  it("normalizes names and addresses", () => {
    expect(normMac("02-00-5E-00-00-0A")).toBe("02:00:5e:00:00:0a");
    expect(isMac("02005e00000a")).toBe(true);
    expect(isMac("02:00:5e")).toBe(false);
    expect(hostLabel("Living Room TV.local")).toBe("living-room-tv");
    expect(splitTags(" a, B ,,a")).toEqual(["a", "b"]);
  });
});
