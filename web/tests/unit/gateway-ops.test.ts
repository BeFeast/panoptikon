import { describe, expect, it, vi } from "vitest";
import { canonicalJson, gatewayCall, toChange, unifiedDiff, type GatewayChange } from "@/lib/gateway-ops";
import { parseRuleset, wanExposure } from "@/lib/nft";
import { rulesetFor } from "../../e2e/gateway-mock";

const state = {
  firewall: { lan_to_wan_allowed: true, log_drops: true },
  nat: {
    port_forwards: [
      { protocol: "tcp", external_port: 443, target: "192.168.50.20", target_port: 443, description: "proxy" },
      { protocol: "udp", external_port: 51820, target: "192.168.50.30", target_port: 51820 },
    ],
  },
};

describe("nft ruleset view", () => {
  const parsed = parseRuleset(rulesetFor(state).ruleset);

  it("groups rules into chains with policy, verdict and counters", () => {
    const input = parsed.chains.find((c) => c.name === "input")!;
    expect(input.policy).toBe("drop");
    expect(input.hook).toBe("input");
    expect(input.rules[0]).toMatchObject({ text: "ct state established,related", verdict: "accept", packets: 81234, comment: "replies" });
    expect(input.rules.map((r) => r.text)).toContain('iifname ppp0 limit rate 10/second burst 20 packets log prefix "pgw-drop "');
    const pre = parsed.chains.find((c) => c.name === "prerouting")!;
    expect(pre.rules[0].text).toBe("iifname ppp0 tcp dport 443 dnat to 192.168.50.20:443");
    const post = parsed.chains.find((c) => c.name === "postrouting")!;
    expect(post.rules[0].text).toBe("oifname ppp0 ip saddr 192.168.50.0/24 masquerade random");
  });

  it("derives WAN exposure from DNAT rules and WAN input accepts", () => {
    const e = wanExposure(parsed, "ppp0");
    expect(e.forwards).toEqual([
      expect.objectContaining({ protocol: "tcp", port: "443", target: "192.168.50.20:443", comment: "proxy" }),
      expect.objectContaining({ protocol: "udp", port: "51820", target: "192.168.50.30:51820" }),
    ]);
    expect(e.inputAccepts).toHaveLength(0);
    expect(e.inputPolicy).toBe("drop");
    expect(wanExposure(parsed, "eth9").forwards).toHaveLength(0);
  });
});

describe("desired-state diff", () => {
  it("sorts keys so equal states do not differ", () => {
    expect(unifiedDiff(canonicalJson({ b: 1, a: [1, 2] }), canonicalJson({ a: [1, 2], b: 1 }))).toBe("");
  });

  it("marks added and removed lines with context", () => {
    const a = canonicalJson({ list: Array.from({ length: 20 }, (_, i) => i) });
    const b = canonicalJson({ list: Array.from({ length: 20 }, (_, i) => (i === 10 ? 99 : i)) });
    const d = unifiedDiff(a, b, "g1", "g2").split("\n");
    expect(d.slice(0, 2)).toEqual(["--- g1", "+++ g2"]);
    expect(d).toContain("-    10,");
    expect(d).toContain("+    99,");
    expect(d.filter((l) => l.startsWith(" ")).length).toBeLessThanOrEqual(6);
  });
});

describe("Gateway change → banner change", () => {
  const base: GatewayChange = {
    id: "chg-1", operation: "apply_desired_state", status: "pending", source: "api", actor: "admin",
    generation: 6, base_generation: 5, decision_scope: "remote", server_time: 1000, created_at: 990, deadline: 1290,
    steps: [{ name: "arm_rollback", status: "succeeded", duration_ms: 3 }, { name: "confirm", status: "queued" }],
    failure: null,
  };

  it("maps an open decision window to a pending change with a countdown", () => {
    const c = toChange(base);
    expect(c).toMatchObject({ module: "gateway", status: "pending", target: "generation 5 → 6", confirm_timeout_secs: 300, remaining_ms: 290_000 });
    expect(c.deadline).toBe(new Date(1290_000).toISOString());
    expect(c.steps.map((s) => [s.label, s.state])).toEqual([["Arm rollback", "ok"], ["Confirm", "active"]]);
  });

  it("shows applying without a deadline and terminal states as outcomes", () => {
    expect(toChange({ ...base, status: "applying" })).toMatchObject({ status: "pending", deadline: null, remaining_ms: null });
    expect(toChange({ ...base, status: "rolled_back", deadline: null })).toMatchObject({ status: "rolled_back", resolved_by: "timer" });
    expect(toChange({ ...base, status: "failed", failure: { code: "verify_failed", message: "unbound did not start" } })).toMatchObject({
      status: "failed",
      result: "unbound did not start",
    });
    expect(toChange({ ...base, operation: "update_ddns", status: "confirmed", generation: null, decision_scope: "none", deadline: null }).target).toBe(
      "direct command, no new generation",
    );
  });
});

describe("Gateway helper backpressure", () => {
  const busy = () => Response.json(
    { code: "helper_busy", message: "Retry the read shortly.", retryable: true },
    { status: 503, headers: { "Retry-After": "1" } },
  );

  it("retries a throttled read once and returns the successful response", async () => {
    vi.useFakeTimers();
    const fetcher = vi.fn().mockResolvedValueOnce(busy()).mockResolvedValueOnce(Response.json({ count: 7 }));
    vi.stubGlobal("fetch", fetcher);
    try {
      const result = gatewayCall<{ count: number }>("/conntrack");
      const assertion = expect(result).resolves.toMatchObject({ data: { count: 7 } });
      await vi.advanceTimersByTimeAsync(999);
      expect(fetcher).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      await assertion;
      expect(fetcher).toHaveBeenCalledTimes(2);
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it("does not automatically retry change submissions", async () => {
    const fetcher = vi.fn().mockResolvedValueOnce(busy());
    vi.stubGlobal("fetch", fetcher);
    try {
      await expect(gatewayCall("/changes", { method: "POST" })).rejects.toMatchObject({ status: 503, code: "helper_busy" });
      expect(fetcher).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
