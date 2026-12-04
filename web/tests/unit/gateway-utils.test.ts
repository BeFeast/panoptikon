import { describe, expect, it } from "vitest";
import {
  appendSample,
  chainGroup,
  collapseDiff,
  diffLines,
  nftRuleText,
  parseRuleset,
  stableJson,
  wanHealth,
  type WanSample,
} from "@/lib/gateway-utils";
import type { GatewayStatus } from "@/lib/gateway";
import { RULESET } from "../../e2e/gateway-mock";

function status(time: number, rx: number, tx: number, monitorState = "up"): GatewayStatus {
  return {
    hostname: "gw",
    version: "0.1.0",
    time,
    uptime_secs: 100,
    wan: {
      ifname: "ppp0",
      unit_state: "active",
      link_up: true,
      rx_bytes: rx,
      tx_bytes: tx,
      monitor: { state: monitorState, loss_percent: 0, rtt_avg_ms: 9 },
    },
    services: [],
    system: {},
    generation: { current: 1, etag: '"x"' },
  };
}

describe("parseRuleset", () => {
  const view = parseRuleset(RULESET, "ppp0");

  it("lists every WAN DNAT as an exposed port", () => {
    expect(view.exposed).toEqual([
      { protocol: "tcp", port: "443", target: "10.99.0.30", targetPort: "443", comment: "HTTPS to ingress" },
      { protocol: "tcp", port: "2222", target: "10.99.0.10", targetPort: "22", comment: "SSH to NAS" },
      { protocol: "tcp/udp", port: "3478", target: "10.99.0.40", targetPort: "3478", comment: "STUN/TURN" },
      { protocol: "udp", port: "51820", target: "10.99.0.10", targetPort: "51820", comment: "WireGuard to NAS" },
    ]);
  });

  it("groups chains by hook", () => {
    const groups = view.chains.map((c) => [c.chain.name, chainGroup(c.chain), c.rules.length]);
    expect(groups).toEqual([
      ["input", "wan-input", 4],
      ["forward", "forward", 4],
      ["prerouting", "nat", 4],
      ["postrouting", "nat", 1],
    ]);
    expect(view.chains[0].chain.policy).toBe("drop");
  });

  it("renders rules as nft-like text with verdict and counters", () => {
    const wanDrop = view.chains[0].rules[3];
    expect(wanDrop.text).toBe('iifname ppp0 log prefix "pgw-drop " drop');
    expect(wanDrop.verdict).toBe("drop");
    expect(wanDrop.packets).toBe(1834);
    expect(view.chains[0].rules[1].text).toBe("iifname ens19 udp dport { 53, 67, 123 } accept");
    expect(view.chains[1].rules[1].text).toContain("ip saddr { 10.0.0.0/8, 192.168.0.0/16 } drop");
    expect(view.chains[3].rules[0].text).toBe("oifname ppp0 masquerade random");
  });

  it("ignores DNATs that do not come from the WAN", () => {
    const lanOnly = {
      nftables: [
        {
          rule: {
            family: "ip",
            table: "nat",
            chain: "prerouting",
            expr: [
              { match: { op: "==", left: { meta: { key: "iifname" } }, right: "ens19" } },
              { dnat: { addr: "10.99.0.5", port: 80 } },
            ],
          },
        },
      ],
    };
    expect(parseRuleset(lanOnly, "ppp0").exposed).toEqual([]);
  });

  it("tolerates an empty or missing ruleset", () => {
    expect(parseRuleset(undefined, "ppp0")).toEqual({ chains: [], exposed: [] });
    expect(nftRuleText([{ unknown_expr: { a: 1 } }]).text).toBe('unknown_expr {"a":1}');
  });
});

describe("appendSample", () => {
  it("computes byte rates from counter deltas", () => {
    let h: WanSample[] = [];
    h = appendSample(h, status(100, 1000, 500));
    expect(h[0].rxRate).toBeNull();
    h = appendSample(h, status(105, 6000, 1000));
    expect(h[1].rxRate).toBe(1000);
    expect(h[1].txRate).toBe(100);
  });

  it("skips duplicate snapshots and counter resets", () => {
    let h: WanSample[] = [];
    h = appendSample(h, status(100, 5000, 500));
    h = appendSample(h, status(100, 9000, 900));
    expect(h).toHaveLength(1);
    h = appendSample(h, status(105, 10, 10));
    expect(h[1].rxRate).toBeNull();
  });
});

describe("wanHealth", () => {
  it("is down when the PPP unit or link is down, else follows the monitor", () => {
    expect(wanHealth(status(1, 0, 0).wan)).toBe("up");
    expect(wanHealth(status(1, 0, 0, "degraded").wan)).toBe("degraded");
    expect(wanHealth({ ...status(1, 0, 0).wan, link_up: false })).toBe("down");
    expect(wanHealth({ ...status(1, 0, 0).wan, unit_state: "activating" })).toBe("down");
    expect(wanHealth({ ...status(1, 0, 0).wan, monitor: null })).toBe("unknown");
  });
});

describe("diff", () => {
  it("diffs lines and folds unchanged runs", () => {
    const before = stableJson({ a: 1, list: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], z: "old" });
    const after = stableJson({ z: "new", list: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], a: 1 });
    const lines = diffLines(before, after);
    expect(lines.filter((l) => l.kind === "-").map((l) => l.text.trim())).toEqual(['"z": "old"']);
    expect(lines.filter((l) => l.kind === "+").map((l) => l.text.trim())).toEqual(['"z": "new"']);
    const hunks = collapseDiff(lines, 2);
    expect(hunks[0]).toEqual({ kind: "skip", count: expect.any(Number) });
    expect(hunks.at(-1)?.kind).toBe("lines");
  });

  it("keeps everything for a first generation", () => {
    const lines = diffLines("", "{\n}");
    expect(lines.map((l) => l.kind)).toEqual(["+", "+"]);
  });
});

describe("redaction", () => {
  it("drops the redacted alert command from states and summaries", async () => {
    const { withoutRedacted, hideRedactedLines, gatewayErrorMessage, GatewayError } = await import("@/lib/gateway");
    const state = { host: { wan_monitor: { alert_command: "<redacted>", consecutive: 3 } }, wan: { mtu: 1492 } };
    expect(withoutRedacted(state)).toEqual({ host: { wan_monitor: { consecutive: 3 } }, wan: { mtu: 1492 } });
    expect(state.host.wan_monitor.alert_command).toBe("<redacted>");
    expect(hideRedactedLines("host.wan_monitor.alert_command: <redacted>\nwan.mtu: 1492 -> 1480")).toBe(
      "wan.mtu: 1492 -> 1480",
    );
    expect(gatewayErrorMessage(new GatewayError(502, "store_write_failed", "raw"))).toContain("already rolled it back");
    expect(gatewayErrorMessage(new GatewayError(409, "local_transaction", "raw"))).toContain("CLI on the gateway");
  });
});
