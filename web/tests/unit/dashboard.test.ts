import { describe, expect, it } from "vitest";
import {
  certSummary,
  decisions,
  ingressCounts,
  moduleStrip,
  poolUsage,
  type DashboardInputs,
  type GatewayStatus,
} from "@/lib/dashboard";
import type { CaddyOverviewHost, CaddyProxyHost, MeshHealthState } from "@/lib/types";
import { certificatesFixture } from "../../e2e/certificates-fixture";
import { gatewayStatus, MESH_STATE } from "../../e2e/dashboard-fixture";

const status = gatewayStatus({ rx: 1, tx: 1 }) as unknown as GatewayStatus;

function inputs(over: Partial<DashboardInputs> = {}): DashboardInputs {
  return {
    configuration: { ui_lab_enabled: false, capabilities: ["controller", "gateway"] },
    gateway: { state: "ok", data: status },
    reservations: { state: "ok", data: [{ mac: "02:00:00:00:00:01", ip: "192.0.2.20" }] },
    ingress: undefined,
    ingressCounts: undefined,
    certs: undefined,
    mesh: MESH_STATE as unknown as MeshHealthState,
    stats: undefined,
    agents: undefined,
    pending: null,
    ...over,
  };
}

describe("moduleStrip", () => {
  it("has one tile per registry group with a state provider", () => {
    expect(moduleStrip(inputs()).map((t) => t.group)).toEqual(["gateway", "ingress", "wifi", "network", "fleet"]);
  });

  it("reports Gateway desired / applied / observed from /status", () => {
    const gw = moduleStrip(inputs()).find((t) => t.group === "gateway")!;
    expect(gw).toMatchObject({
      tone: "ok",
      status: "in sync",
      route: "/gateway",
      desired: "generation 14 confirmed",
      applied: "generation 14 active",
      observed: "3 checks match",
    });
  });

  it("lists a group without a state provider only when one of its pages is available", () => {
    const withServices = moduleStrip(
      inputs({ configuration: { ui_lab_enabled: false, capabilities: ["controller", "gateway", "gateway:vpn"] } }),
    );
    expect(withServices.map((t) => t.group)).toEqual(["gateway", "gateway-services", "ingress", "wifi", "network", "fleet"]);
    expect(withServices[1]).toMatchObject({ route: "/gateway/vpn", status: "no state yet", tone: "off" });
    expect(withServices[1].desired).toBeUndefined();
  });

  it("shows an empty state, not data, without a Gateway API", () => {
    const gw = moduleStrip(
      inputs({ gateway: { state: "absent", code: "gateway_not_configured", message: "" }, configuration: { ui_lab_enabled: false, capabilities: ["controller"] } }),
    ).find((t) => t.group === "gateway")!;
    expect(gw.tone).toBe("off");
    expect(gw.status).toBe("not configured");
    expect(gw.route).toBeNull();
    expect(gw.empty).toMatch(/^Gateway not configured/);
    expect(gw.desired).toBeUndefined();
  });

  it("marks a pending Gateway generation and a WAN outage", () => {
    const pending = { ...status, desired: { generation: 14, etag: null }, applied: { generation: 15, ready: true }, pending_change_id: "c1" };
    expect(moduleStrip(inputs({ gateway: { state: "ok", data: pending } }))[0]).toMatchObject({
      status: "awaiting confirm",
      applied: "generation 15 pending",
    });
    const down = { ...status, wan: { ...status.wan, link_up: false } };
    expect(moduleStrip(inputs({ gateway: { state: "ok", data: down } }))[0]).toMatchObject({ tone: "bad", status: "WAN down" });
  });

  it("counts mesh nodes, wired satellites and drift", () => {
    const wifi = moduleStrip(inputs()).find((t) => t.group === "wifi")!;
    expect(wifi).toMatchObject({ tone: "warn", status: "1 drift", observed: "4/4 up · 3/3 satellites wired · 1 drift" });
  });

  it("loading sources give loading tiles", () => {
    const t = moduleStrip(inputs({ gateway: undefined, mesh: undefined }));
    expect(t.find((x) => x.group === "gateway")!.loading).toBe(true);
    expect(t.find((x) => x.group === "wifi")!.loading).toBe(true);
  });
});

describe("derivations", () => {
  it("pool usage counts only leases inside the range", () => {
    const u = poolUsage(
      { range_start: "192.0.2.100", range_end: "192.0.2.149", default_lease_secs: 0, gateway: "", dns_servers: [], domain: "" },
      [
        { ip: "192.0.2.100", mac: "a", expires: 0, online: true, reserved: false },
        { ip: "192.0.2.149", mac: "b", expires: 0, online: false, reserved: false },
        { ip: "192.0.2.20", mac: "c", expires: 0, online: true, reserved: true },
      ],
    )!;
    expect(u).toEqual({ size: 50, used: 2, online: 2, percent: 4 });
  });

  it("certificate summary: one row per name, Caddy probe first", () => {
    const c = certSummary(certificatesFixture().certificates, 14);
    expect(c.expiring).toEqual([{ domain: "nas.lan", days: 6 }]);
    expect(c.errors).toEqual(["broken.example.org"]);
    expect(c.soonest?.domain).toBe("nas.lan");
  });

  it("ingress counts follow the lane verdict", () => {
    const h = (id: string, enabled = true) => ({ id, enabled, kind: "proxy" }) as CaddyProxyHost;
    const o = (id: string, reachable: boolean, ready?: boolean) =>
      ({
        id,
        health: { reachable, latency_ms: null, error: null, checked_at: "" },
        last_check: ready === undefined ? null : { caddy_ready: ready, lane: null, upstream: { reachable, latency_ms: null, error: null, checked_at: "" } },
      }) as unknown as CaddyOverviewHost;
    const c = ingressCounts([h("a"), h("b"), h("c"), h("d"), h("e", false)], [o("a", true, true), o("b", true, false), o("d", false)]);
    expect(c).toEqual({ pass: 1, fail: 1, broken: 1, unchecked: 1, disabled: 1, total: 5 });
  });
});

describe("decisions", () => {
  it("lists what needs the owner, worst first", () => {
    const d = decisions(
      inputs({
        ingressCounts: { pass: 1, fail: 1, broken: 2, unchecked: 0, disabled: 0, total: 4 },
        certs: certSummary(certificatesFixture().certificates, 14),
        agents: [
          { id: "1", is_online: true },
          { id: "2", is_online: false },
        ] as never,
      }),
    );
    expect(d[0]).toMatchObject({ key: "ingress-broken", tone: "bad", href: "/caddy" });
    expect(d.map((x) => x.key)).toEqual(
      expect.arrayContaining(["ingress-fail", "certs-expiring", "certs-errors", "mesh-drift-192.0.2.53", "agents-offline"]),
    );
    expect(d.find((x) => x.key === "mesh-drift-192.0.2.53")!.text).toBe("Mesh node Floor 2: 5 GHz bandwidth is 80, desired 160");
  });

  it("is empty when nothing is wrong", () => {
    const clean = { ...MESH_STATE, nodes: MESH_STATE.nodes.map((n) => ({ ...n, drift: [] })) } as unknown as MeshHealthState;
    expect(decisions(inputs({ mesh: clean, agents: [] }))).toEqual([]);
  });

  it("adds WAN down and Gateway drift", () => {
    const bad = {
      ...status,
      wan: { ...status.wan, link_up: false },
      observed: { ...status.observed, matches_applied: false, drift: [{ component: "nft", code: "ruleset", message: "ruleset differs" }] },
    };
    const keys = decisions(inputs({ gateway: { state: "ok", data: bad } })).map((x) => x.key);
    expect(keys).toContain("wan-down");
    expect(keys).toContain("gw-drift-nft-ruleset");
  });
});
