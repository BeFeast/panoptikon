import { beforeEach, describe, expect, it, vi } from "vitest";
import type { GatewayEdit } from "@/lib/gateway/changes";

const { calls } = vi.hoisted(() => ({ calls: [] as { path: string; ifMatch?: string | null }[] }));

vi.mock("@/lib/gateway-ops", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/lib/gateway-ops")>();
  return {
    ...real,
    gatewayCall: vi.fn(async (path: string) => {
      calls.push({ path });
      if (path === "/desired-state") {
        return { data: { nat: { outbound_mode: "hybrid", outbound_mappings: [], port_forwards: [], reflection: false } }, etag: '"fresh"', generation: 9, pending: null };
      }
      return { data: { valid: true, errors: [], warnings: [], protected_fields: [], state_diff: "~ x", files_changed: [] }, etag: null, generation: null, pending: null };
    }),
    submitGatewayChange: vi.fn(async (_req: unknown, _title: string, ifMatch?: string | null) => {
      calls.push({ path: "/changes", ifMatch });
      return { id: "c1" };
    }),
  };
});

const { basedOn, planGatewayChange, submitPlan } = await import("@/lib/gateway/changes");

const edit: GatewayEdit = { title: "t", target: "x", fields: [], mutate: () => {} };

describe("If-Match of a planned change", () => {
  beforeEach(() => {
    calls.length = 0;
  });

  it("uses the ETag of the view the edit was made from, not the one read at Check", async () => {
    const plan = await planGatewayChange(basedOn(edit, '"view"'));
    expect(plan.etag).toBe('"view"');
    await submitPlan(plan);
    expect(calls.at(-1)).toEqual({ path: "/changes", ifMatch: '"view"' });
  });

  it("falls back to the ETag read at Check for edits without a view (new entries, settings)", async () => {
    const plan = await planGatewayChange(edit);
    expect(plan.etag).toBe('"fresh"');
  });

  it("basedOn keeps a null edit and ignores a missing ETag", () => {
    expect(basedOn(null, '"view"')).toBeNull();
    expect(basedOn(edit, null)).toBe(edit);
    expect(basedOn(edit, '"view"').baseEtag).toBe('"view"');
  });
});
