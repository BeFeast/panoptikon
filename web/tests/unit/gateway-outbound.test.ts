import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { outboundEdit } from "@/lib/gateway/edits";
import type { DesiredState, OutboundMapping } from "@/lib/gateway/types";
import { outboundShadowWarnings } from "@/lib/gateway/validate";

// Shared with the Gateway check (check::tests::outbound_shadowing_vectors).
const vectors = JSON.parse(readFileSync(path.resolve(__dirname, "../../../gateway/tests/fixtures/outbound-shadowing.json"), "utf8")) as {
  mappings: Record<string, OutboundMapping>;
  cases: { name: string; before: string[]; after: string[]; warn: [number, number[]][] }[];
};

describe("outbound shadowing (shared vectors)", () => {
  for (const c of vectors.cases) {
    it(c.name, () => {
      const list = (names: string[]) => names.map((n) => vectors.mappings[n]);
      expect(outboundShadowWarnings(list(c.before), list(c.after))).toEqual(c.warn);
    });
  }
});

const A: OutboundMapping = { source: "10.99.0.44/32", protocol: "udp", source_port: 51820, static_port: true, description: "game" };
const B: OutboundMapping = { source: "10.99.0.32/27", protocol: null, static_port: false, description: "broad" };

const stateWith = (mappings: OutboundMapping[]) => ({ nat: { outbound_mode: "hybrid", outbound_mappings: mappings, port_forwards: [], reflection: false } }) as unknown as DesiredState;

describe("outbound delete by position", () => {
  it("removes row 3 of [static A, random B, copy of static A]", () => {
    const copy = { ...A };
    const state = stateWith([A, B, copy]);
    outboundEdit("delete", copy, undefined, 2).mutate(state);
    expect(state.nat.outbound_mappings).toHaveLength(2);
    expect(state.nat.outbound_mappings[0]).toBe(A);
    expect(state.nat.outbound_mappings[1]).toBe(B);
  });

  it("removes row 2 when the copies differ in description, against a freshly read state", () => {
    const rows = [A, B, { ...A, description: "copy" }];
    // A reload: the edit is planned against a new copy of the desired state.
    const state = stateWith(structuredClone(rows));
    outboundEdit("delete", rows[1], undefined, 1).mutate(state);
    expect(state.nat.outbound_mappings.map((m) => m.description)).toEqual(["game", "copy"]);
  });

  it("refuses when the row at that position changed", () => {
    const state = stateWith([B, A]);
    expect(() => outboundEdit("delete", A, undefined, 0).mutate(state)).toThrow(/changed on the Gateway/);
  });

  it("needs a position for an existing row", () => {
    expect(() => outboundEdit("delete", A)).toThrow(/position/);
  });
});

describe("outbound replace by position", () => {
  it("rejects changing the match to another row's match", () => {
    const state = stateWith([A, B]);
    expect(() => outboundEdit("replace", B, { ...A, description: "different" }, 1).mutate(state)).toThrow(/already exists/);
    expect(state.nat.outbound_mappings).toEqual([A, B]);
  });

  it("can edit an existing repeat without changing its match", () => {
    const copy = { ...A };
    const updated = { ...copy, description: "updated" };
    const state = stateWith([A, B, copy]);
    outboundEdit("replace", copy, updated, 2).mutate(state);
    expect(state.nat.outbound_mappings).toEqual([A, B, updated]);
  });

  it("can change the match to an unused one", () => {
    const updated = { ...A, source_port: 500 };
    const state = stateWith([A, B]);
    outboundEdit("replace", A, updated, 0).mutate(state);
    expect(state.nat.outbound_mappings).toEqual([updated, B]);
  });
});
