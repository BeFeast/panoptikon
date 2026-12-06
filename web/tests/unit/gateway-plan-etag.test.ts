import { beforeEach, describe, expect, it, vi } from "vitest";
import type { GatewayEdit } from "@/lib/gateway/changes";
import { outboundEdit } from "@/lib/gateway/edits";
import type { DesiredState, OutboundMapping } from "@/lib/gateway/types";

const A: OutboundMapping = { source: "10.99.0.44/32", protocol: "udp", source_port: 51820, static_port: true, description: "A" };
const B: OutboundMapping = { source: "10.99.0.32/27", protocol: null, static_port: false, description: "B" };
const stateWith = (mappings: OutboundMapping[]) =>
  ({ nat: { outbound_mode: "hybrid", outbound_mappings: mappings, port_forwards: [], reflection: false } }) as unknown as DesiredState;

// What `GET /desired-state` answers at Check time, and what the client sent.
const { fresh, calls } = vi.hoisted(() => ({
  fresh: { state: null as unknown, etag: '"fresh"' },
  calls: [] as { path: string; ifMatch?: string | null; body?: unknown }[],
}));

vi.mock("@/lib/gateway-ops", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/lib/gateway-ops")>();
  return {
    ...real,
    gatewayCall: vi.fn(async (path: string) => {
      calls.push({ path });
      return { data: structuredClone(fresh.state), etag: fresh.etag, generation: 9, pending: null };
    }),
    checkGatewayState: vi.fn(async (state: DesiredState, ifMatch: string) => {
      calls.push({ path: "/dry-run", ifMatch, body: state });
      return { valid: true, errors: [], warnings: [], protected_fields: [], state_diff: "~ x", files_changed: [], plan_digest: "a".repeat(64) };
    }),
    submitGatewayChange: vi.fn(async (body: unknown, _title: string, ifMatch?: string | null) => {
      calls.push({ path: "/changes", ifMatch, body });
      return { id: "c1" };
    }),
  };
});

const { basedOn, planGatewayChange, submitPlan } = await import("@/lib/gateway/changes");
const { STALE_VIEW_TEXT } = await import("@/lib/gateway-ops");

const noop: GatewayEdit = { title: "t", target: "x", fields: [], mutate: () => {} };

describe("a change made from a view is planned only from the view's snapshot", () => {
  beforeEach(() => {
    calls.length = 0;
    fresh.state = stateWith([A, B]);
    fresh.etag = '"fresh"';
  });

  it("is refused at Check when the Gateway moved since the view loaded", async () => {
    const view = { state: stateWith([A, A, B]), etag: '"view"' };
    await expect(planGatewayChange(basedOn(outboundEdit("delete", A, undefined, 0), view))).rejects.toThrow(STALE_VIEW_TEXT);
    expect(calls.map((c) => c.path)).toEqual(["/desired-state"]); // no dry run, nothing submitted
  });

  it("submits the dry-run payload, digest and ETag built from the displayed snapshot", async () => {
    // Deliberately disagreeing fixtures make it observable which state was used.
    const view = { state: stateWith([A, A, B]), etag: '"view"' };
    fresh.etag = '"view"';
    const plan = await planGatewayChange(basedOn(outboundEdit("delete", A, undefined, 0), view));
    expect(plan.state.nat.outbound_mappings.map((m) => m.description)).toEqual(["A", "B"]);
    expect(plan.etag).toBe('"view"');
    expect(calls.at(-1)).toEqual({ path: "/dry-run", ifMatch: '"view"', body: plan.state });
    await submitPlan(plan);
    expect(calls.at(-1)).toMatchObject({
      path: "/changes",
      ifMatch: '"view"',
      body: { operation: "apply_desired_state", state: plan.state, plan_digest: "a".repeat(64) },
    });
  });

  it("without a view (new entries, settings) uses the fresh read and its ETag", async () => {
    const plan = await planGatewayChange(noop);
    expect(plan.etag).toBe('"fresh"');
  });

  it("basedOn throws without a loaded snapshot instead of falling back to the Check ETag", () => {
    expect(() => basedOn(noop, undefined)).toThrow(/snapshot/);
    expect(() => basedOn(noop, { state: stateWith([]), etag: null })).toThrow(/snapshot/);
    expect(basedOn(null, undefined)).toBeNull();
  });
});
