import { describe, expect, it } from "vitest";
import { applyOps, type StagedOp } from "@/lib/gateway/staging";
import type { DesiredState } from "@/lib/gateway/types";
import {
  forwardId,
  inSubnet,
  isIPv4,
  isIPv6,
  normalizeMac,
  parseServers,
  validatePortForward,
  validateReservation,
} from "@/lib/gateway/validate";

const lan = { address: "192.0.2.1", prefix: 24 };
const scope = {
  range_start: "192.0.2.100",
  range_end: "192.0.2.199",
  default_lease_secs: 7200,
  gateway: "192.0.2.1",
  dns_servers: ["192.0.2.1"],
  domain: "home.example",
};

describe("gateway validation", () => {
  it("parses addresses", () => {
    expect(isIPv4("192.0.2.1")).toBe(true);
    expect(isIPv4("192.0.2.256")).toBe(false);
    expect(isIPv4("192.0.2.01")).toBe(false);
    expect(isIPv6("2001:db8::1")).toBe(true);
    expect(isIPv6("2001:db8::1::2")).toBe(false);
    expect(inSubnet("192.0.2.200", lan.address, lan.prefix)).toBe(true);
    expect(inSubnet("192.0.3.1", lan.address, lan.prefix)).toBe(false);
  });

  it("normalizes MACs and forward ids", () => {
    expect(normalizeMac("02-00-00-AA-BB-CC")).toBe("02:00:00:aa:bb:cc");
    expect(forwardId({ protocol: "tcp/udp", external_port: 53 })).toBe("tcpudp-53");
  });

  it("parses domain override servers", () => {
    expect(parseServers("198.51.100.1@5353, 198.51.100.2")).toEqual({
      servers: [
        { ip: "198.51.100.1", port: 5353 },
        { ip: "198.51.100.2", port: null },
      ],
      bad: [],
    });
    expect(parseServers("198.51.100.1@0").bad).toEqual(["198.51.100.1@0"]);
  });

  it("checks reservations: subnet, uniqueness, dynamic range warning", () => {
    const existing = [{ mac: "02:00:00:00:00:10", ip: "192.0.2.10", hostname: "nas" }];
    const v = (mac: string, ip: string, orig: string | null = null) =>
      validateReservation({ mac, ip }, existing, orig, lan, scope);
    expect(v("02:00:00:00:00:11", "192.0.3.5").errors.ip).toMatch(/Outside the LAN/);
    expect(v("02:00:00:00:00:11", "192.0.2.255").errors.ip).toMatch(/broadcast/);
    expect(v("02:00:00:00:00:11", "192.0.2.10").errors.ip).toMatch(/Already reserved for nas/);
    expect(v("02:00:00:00:00:10", "192.0.2.11").errors.mac).toMatch(/already has a reservation/);
    expect(v("02:00:00:00:00:10", "192.0.2.11", "02:00:00:00:00:10").errors).toEqual({});
    const r = v("02:00:00:00:00:11", "192.0.2.150");
    expect(r.errors).toEqual({});
    expect(r.warnings.ip).toMatch(/dynamic range/);
  });

  it("checks port forwards for overlapping protocols", () => {
    const existing = [{ protocol: "tcp" as const, external_port: 443, target: "192.0.2.20", target_port: 443 }];
    const base = { protocol: "tcp/udp" as const, external_port: "443", target: "192.0.2.21", target_port: "443" };
    expect(validatePortForward(base, existing, null, lan).errors.external_port).toMatch(/already forwarded/);
    expect(validatePortForward({ ...base, protocol: "udp" }, existing, null, lan).errors).toEqual({});
    expect(validatePortForward(base, existing, "tcp-443", lan).errors).toEqual({});
    expect(validatePortForward({ ...base, target: "198.51.100.1" }, [], null, lan).warnings.target).toMatch(/Outside the LAN/);
  });
});

describe("gateway staging", () => {
  const state = {
    schema_version: 1,
    lan: { pfsense_nic: "lan0", ...lan },
    dhcp: { ...scope, reservations: [{ mac: "02:00:00:00:00:10", ip: "192.0.2.10" }] },
    dns: { host_overrides: [{ host: "nas", domain: "home.example", ips: ["192.0.2.10"] }], zones: [], domain_overrides: [], custom_options: null },
    nat: { outbound_mode: "automatic", outbound_mappings: [], port_forwards: [{ protocol: "tcp", external_port: 443, target: "192.0.2.20", target_port: 443 }], reflection: false },
  } as unknown as DesiredState;

  it("applies creates, renames and deletes by key without touching the input", () => {
    const ops: StagedOp[] = [
      { id: "1", resource: "dns_host", action: "create", value: { host: "cam", domain: "home.example", ips: ["192.0.2.33"] }, label: "cam.home.example" },
      { id: "2", resource: "reservation", action: "replace", key: "02-00-00-00-00-10", value: { mac: "02:00:00:00:00:10", ip: "192.0.2.12" }, label: "x" },
      { id: "3", resource: "port_forward", action: "delete", key: "tcp-443", label: "tcp-443" },
    ];
    const next = applyOps(state, ops);
    expect(next.dns.host_overrides.map((h) => h.host)).toEqual(["nas", "cam"]);
    expect(next.dhcp!.reservations).toEqual([{ mac: "02:00:00:00:00:10", ip: "192.0.2.12" }]);
    expect(next.nat.port_forwards).toEqual([]);
    expect(state.nat.port_forwards).toHaveLength(1);
  });

  it("refuses a create that collides with an existing key", () => {
    const op: StagedOp = { id: "1", resource: "dns_host", action: "create", value: { host: "NAS", domain: "home.example", ips: ["192.0.2.9"] }, label: "nas" };
    expect(() => applyOps(state, [op])).toThrow(/already exists/);
  });
});
