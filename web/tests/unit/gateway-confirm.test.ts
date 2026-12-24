import { describe, expect, it, vi } from "vitest";
import { anchorRemaining, nextAnchor, statusLabel, type Change } from "@/lib/changes";
import { rollbackGatewayChange, toChange, type GatewayChange } from "@/lib/gateway-ops";
import { affectedFromDiff, affectedText, confirmGate } from "@/lib/gateway/confirm";

const base: GatewayChange = {
  id: "chg-1", operation: "apply_desired_state", status: "pending", source: "api", actor: "admin",
  generation: 6, base_generation: 5, decision_scope: "remote", server_time: 1000, created_at: 990, deadline: 1290,
  steps: [{ name: "verify", status: "succeeded" }, { name: "confirm", status: "queued" }],
  failure: null,
};
const change = (extra: Partial<GatewayChange> = {}) => toChange({ ...base, ...extra });

describe("affected resources", () => {
  it("names concrete resources from a Gateway state diff", () => {
    const affected = affectedFromDiff(
      [
        "+ nat.port_forwards[tcp 443].target: 192.0.2.10",
        "+ nat.port_forwards[tcp 443].target_port: 443",
        "- dhcp.reservations: []",
        "~ dhcp.reservations[02:00:00:00:00:01].hostname: nas -> nas2",
        "~ dhcp.range_end: 192.0.2.99 -> 192.0.2.120",
        "~ firewall.log_drops: false -> true",
        "+ dns.host_overrides[nas.home.test].host: nas",
      ].join("\n"),
    );
    expect(affected.map((a) => [a.label, a.items])).toEqual([
      ["NAT", ["TCP 443 on WAN"]],
      ["DHCP", ["Reservation 02:00:00:00:00:01", "range end"]],
      ["Firewall", ["log drops"]],
      ["DNS", ["Host override nas.home.test"]],
    ]);
    expect(affectedText(affected.slice(0, 1))).toBe("NAT (TCP 443 on WAN)");
  });

  it("prefers the reported list and keeps the worst disruption", () => {
    const info = change({
      state_diff: "+ dns.host_overrides[nas.home.test].host: nas",
      affected: [
        "dns.resolver",
        { resource: "firewall.nat", disruption: "sessions", summary: "TCP 443 on WAN" },
        { resource: "wan.pppoe", disruption: "link" },
        { resource: "wan.pppoe", disruption: "none" },
      ],
    }).gateway!;
    expect(info.affected).toEqual([
      { surface: "dns", label: "DNS", items: ["Host override nas.home.test"], disruption: null },
      { surface: "nat", label: "NAT", items: ["TCP 443 on WAN"], disruption: "sessions" },
      { surface: "wan", label: "WAN", items: [], disruption: "link" },
    ]);
  });
});

describe("confirm gate", () => {
  it("does not block a Gateway v1.1 change that reports none of the new fields", () => {
    const gate = confirmGate(change(), 200_000);
    expect(gate).toMatchObject({ canConfirm: true, missing: [], reach: { state: "unreported" } });
    expect(change().gateway).toMatchObject({ managementTouched: null, externalEffects: null, requiredEvidence: null });
  });

  it("waits for the apply and for the device after the deadline", () => {
    expect(confirmGate(change({ status: "applying" }), null)).toMatchObject({ canConfirm: false, reach: null });
    expect(confirmGate(change({ phase: "applying" }), 100_000).canConfirm).toBe(false);
    expect(confirmGate(change({ phase: "reverting" }), 100_000).missing).toEqual(["The device is reverting this change"]);
    expect(confirmGate(change(), 0).canConfirm).toBe(false);
  });

  it("requires reported path evidence to be verified, and fails closed on unknown states", () => {
    const at = (state: string) => confirmGate(change({ path_evidence: { state } }), 100_000);
    expect(at("verified")).toMatchObject({ canConfirm: true, reach: { state: "verified" } });
    expect(at("reconnecting")).toMatchObject({ canConfirm: false, reach: { state: "reconnecting" } });
    expect(at("console_required")).toMatchObject({ canConfirm: false, reach: { state: "console" } });
    expect(at("insufficient")).toMatchObject({ canConfirm: false, reach: { state: "second_path" } });
    expect(at("something_new").canConfirm).toBe(false);
    expect(confirmGate(change({ management_touched: true }), 100_000).canConfirm).toBe(false);
    expect(confirmGate(change({ management_touched: false }), 100_000).canConfirm).toBe(true);
  });

  it("blocks without contact and without a required approval", () => {
    expect(confirmGate(change(), 100_000, true)).toMatchObject({ canConfirm: false, reach: { state: "lost" } });
    const required_evidence = ["operator_signed", "local"];
    expect(confirmGate(change({ required_evidence }), 100_000).missing).toEqual([
      "Approval: signed operator approval or confirm on the device console",
    ]);
    expect(confirmGate(change({ required_evidence, approval: { status: "accepted" } }), 100_000).canConfirm).toBe(true);
    expect(confirmGate(change({ required_evidence: ["operator"] }), 100_000).canConfirm).toBe(true);
  });

  it("never offers a remote Confirm for a v1.1 local recovery", () => {
    // The exact shape of `local_change` in gateway/src/changes.rs.
    const local = toChange({
      id: "local-6", operation: "local_recovery", status: "pending", source: "local_recovery",
      generation: 6, base_generation: 5, decision_scope: "local", server_time: 1000, created_at: 990, deadline: 1290,
      steps: [], failure: null, state_diff: "", rendered_diff: "",
    });
    expect(local.gateway?.localOnly).toBe(true);
    const gate = confirmGate(local, 200_000);
    expect(gate).toMatchObject({ canConfirm: false, missing: ["A decision on the device's local console"], reach: { state: "console" } });
    expect(gate.reach?.text).toContain("local console");
    const approved = change({ decision_scope: "local", path_evidence: { state: "verified" }, approval: { status: "accepted" } });
    expect(confirmGate(approved, 200_000).canConfirm).toBe(false);
    expect(confirmGate(local, 200_000, true).reach?.state).toBe("lost");
    expect(change().gateway?.localOnly).toBe(false);
  });

  it("keeps the rules of other modules, including a failed restore", () => {
    const mesh = { ...change(), module: "mesh", gateway: undefined } as Change;
    expect(confirmGate(mesh, 100_000)).toEqual({ canConfirm: true, missing: [], reach: null });
    expect(confirmGate(mesh, 0).canConfirm).toBe(false);
    expect(confirmGate({ ...mesh, restore_state: "restore_failed" }, 0).canConfirm).toBe(true);
  });
});

describe("countdown", () => {
  it("counts from remaining_ms on the monotonic clock and absorbs server rounding", () => {
    const a = nextAnchor(null, change({ remaining_ms: 90_000 }), 5_000)!;
    expect(anchorRemaining(a, 15_000)).toBe(80_000);
    // One-second rounding up: the local count stays.
    expect(nextAnchor(a, change({ remaining_ms: 80_700 }), 15_000)!.remainingMs).toBe(80_000);
    // Less time than counted, or a real extension: the device decides.
    expect(nextAnchor(a, change({ remaining_ms: 40_000 }), 15_000)!.remainingMs).toBe(40_000);
    expect(nextAnchor(a, change({ remaining_ms: 85_000 }), 15_000)!.remainingMs).toBe(85_000);
    expect(nextAnchor(a, change({ id: "chg-2", remaining_ms: 80_700 }), 15_000)!.remainingMs).toBe(80_700);
    expect(anchorRemaining(a, 500_000)).toBe(0);
  });

  it("opens a window from remaining_ms alone and closes it when the change ends", () => {
    const c = change({ deadline: null, remaining_ms: 42_000 });
    expect(c.deadline).not.toBeNull();
    expect(nextAnchor(null, c, 0)!.remainingMs).toBe(42_000);
    expect(nextAnchor(null, change({ status: "confirmed" }), 0)).toBeNull();
  });

  it("does not call a change applied without contact or after the window", () => {
    const label = (contactLost: boolean, remainingMs: number | null, c = change()) => statusLabel(c, { contactLost, remainingMs });
    expect(label(false, 100_000)).toBe("applied, awaiting confirm");
    expect(label(true, 100_000)).toBe("no contact, outcome unknown");
    expect(label(true, 0)).toBe("no contact, outcome unknown");
    expect(label(false, 0)).toBe("waiting for the device");
    expect(label(true, null, change({ status: "applying" }))).toBe("no contact, outcome unknown");
    expect(label(false, null, change({ status: "confirmed" }))).toBe("confirmed");
    expect(label(false, 0, { ...change(), module: "mesh" })).toBe("applied, awaiting confirm");
  });

  it("maps the device's revert reason", () => {
    const by = (reason?: string) => change({ status: "rolled_back", deadline: null, reason }).resolved_by;
    expect([by("requested"), by("reboot"), by("apply_error"), by("deadline"), by()]).toEqual([
      "operator", "restart", "apply_failed", "timer", "timer",
    ]);
  });

  it("prefers the device's reason and falls back only to an acknowledged rollback", async () => {
    const by = (id: string, reason?: string) => change({ id, status: "rolled_back", deadline: null, reason }).resolved_by;
    const fetcher = vi.fn();
    vi.stubGlobal("fetch", fetcher);
    try {
      // Lost and refused requests did not end the change.
      fetcher.mockRejectedValueOnce(new TypeError("network"));
      await expect(rollbackGatewayChange("chg-lost")).rejects.toThrow();
      expect(by("chg-lost")).toBe("timer");
      fetcher.mockResolvedValueOnce(Response.json({ code: "transaction_decided", message: "decided" }, { status: 409 }));
      await expect(rollbackGatewayChange("chg-refused")).rejects.toMatchObject({ status: 409 });
      expect(by("chg-refused")).toBe("timer");

      fetcher.mockResolvedValueOnce(Response.json({ ...base, id: "chg-ack", status: "rolled_back", deadline: null }, { status: 202 }));
      expect((await rollbackGatewayChange("chg-ack")).resolved_by).toBe("operator");
      expect([by("chg-ack"), by("chg-ack", "reboot"), by("chg-ack", "deadline"), by("chg-ack", "apply_error")]).toEqual([
        "operator", "restart", "timer", "apply_failed",
      ]);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
