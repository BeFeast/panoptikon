/**
 * Plan and submit edits of the Gateway desired state (DNS, DHCP, port
 * forwards). Transport and the mapping onto the shared change workflow are
 * `@/lib/gateway-ops`; this module adds the edit → dry run → apply steps.
 *
 * One edit = one `apply_desired_state` change: read the desired state and
 * its ETag, edit a copy, dry-run it on the Gateway, then submit with
 * If-Match. The change appears in the global banner with the 5-minute
 * confirm window; the Gateway rolls it back by itself unless confirmed.
 */
import type { Change, FieldChange } from "@/lib/changes";
import {
  GATEWAY_CONFIRM_SECS,
  gatewayCall,
  newGatewayIdempotencyKey,
  submitGatewayChange,
  type DesiredState as RawDesiredState,
  type DryRunResult,
} from "@/lib/gateway-ops";
import { gwPaths } from "./labels";
import type { DesiredState } from "./types";

/**
 * Automation hook shared with Ingress: a confirm window (seconds) read from
 * localStorage so E2E can cover auto-rollback without waiting five minutes.
 * Unset in normal use.
 */
const E2E_WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
export function gatewayConfirmWindow(): number {
  try {
    const n = Number(localStorage.getItem(E2E_WINDOW_KEY));
    if (Number.isFinite(n) && n > 0) return n;
  } catch {
    // storage disabled
  }
  return GATEWAY_CONFIRM_SECS;
}

export interface GatewayEdit {
  title: string;
  /** The entry the edit touches (FQDN, MAC, `tcp-443`, …). */
  target: string;
  summary?: string;
  fields: FieldChange[];
  /** Edit the copy of the desired state; throw an Error to refuse. */
  mutate: (state: DesiredState) => void;
  /**
   * ETag of the snapshot the operator was looking at (a list or entry
   * view). The plan submits with it as If-Match, so the Gateway refuses
   * (412) when the state changed since the view loaded. Without it the
   * ETag read at Check time is used (new entries, settings forms).
   */
  baseEtag?: string | null;
}

/** The edit, planned on the ETag of the view it was made from. */
export function basedOn<E extends GatewayEdit | null>(edit: E, etag: string | null | undefined): E {
  return edit && etag ? { ...edit, baseEtag: etag } : edit;
}

export interface GatewayPlan {
  edit: GatewayEdit;
  preview: DryRunResult;
  /** If-Match: the edit's `baseEtag` when it has one, else the ETag read for the plan. */
  etag: string;
  generation: number | null;
  state: DesiredState;
  confirmSecs: number;
  /**
   * One Idempotency-Key per planned change, made with the plan: a retry of
   * the same plan (network error, a second click) cannot apply it twice.
   */
  idempotencyKey: string;
}

/** Read the desired state, apply the edit to a copy and dry-run it on the Gateway. */
export async function planGatewayChange(edit: GatewayEdit): Promise<GatewayPlan> {
  const res = await gatewayCall<DesiredState>(gwPaths.desiredState);
  if (res.pending) throw new Error("Another Gateway change is awaiting a decision. Confirm or roll it back first.");
  if (!res.etag) throw new Error("The Gateway did not return a desired state ETag.");
  const state = structuredClone(res.data);
  edit.mutate(state);
  const { data: preview } = await gatewayCall<DryRunResult>(gwPaths.dryRun, { method: "POST", body: state });
  return { edit, preview, etag: edit.baseEtag ?? res.etag, generation: res.generation, state, confirmSecs: gatewayConfirmWindow(), idempotencyKey: newGatewayIdempotencyKey() };
}

/** Apply a reviewed plan; the returned change is pending until Confirm. */
export function submitPlan(p: GatewayPlan): Promise<Change> {
  return submitGatewayChange(
    { operation: "apply_desired_state", state: p.state as unknown as RawDesiredState, confirm_timeout_seconds: p.confirmSecs },
    p.edit.title,
    p.etag,
    p.idempotencyKey,
    p.edit.fields,
  );
}

/** Why the plan cannot be applied as is, or null. */
export function planBlocker(p: GatewayPlan | null): string | null {
  if (!p) return "Press Check first.";
  if (!p.preview.valid) return p.preview.errors[0] ?? "The Gateway refused this configuration.";
  if (p.preview.protected_fields.length) return `Protected field: ${p.preview.protected_fields.join(", ")}`;
  if (!p.preview.state_diff.trim()) return "No changes.";
  return null;
}
