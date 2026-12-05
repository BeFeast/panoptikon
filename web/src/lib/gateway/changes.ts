/**
 * Gateway adapter of the shared change workflow.
 *
 * A Gateway write is one `apply_desired_state` change on the Gateway API
 * (through the Controller proxy): read the desired state and its ETag,
 * edit a copy, dry-run it, then POST /changes with If-Match and an
 * Idempotency-Key. The Gateway arms its own rollback timer, so an
 * unconfirmed change is restored even if the browser goes away.
 *
 * `toChange` maps a Gateway change onto the shared `Change`, so the one
 * ChangeBanner shows it with countdown, steps, Confirm and Roll back.
 * The Gateway does not store titles or field diffs; the tab that submits a
 * change remembers them in sessionStorage by change id.
 */
import { ApiError } from "@/lib/api";
import { CONFIRM_WINDOW_SECS, type Change, type ChangePlan, type ChangeStep, type FieldChange } from "@/lib/changes";
import { changePath, gatewayRequest, gwPaths, newRequestKey } from "./api";
import type { DesiredState, GatewayChange, GatewayChangeList, GatewayDryRun } from "./types";

export interface GatewayChangeMeta {
  title: string;
  target: string;
  summary: string;
  fields: FieldChange[];
  confirm_timeout_secs: number;
  rollback_requested?: boolean;
}

const META_KEY = "panoptikon.gateway.change-meta";
const memoryMeta = new Map<string, GatewayChangeMeta>();

function readMeta(): Record<string, GatewayChangeMeta> {
  try {
    return JSON.parse(sessionStorage.getItem(META_KEY) ?? "{}") as Record<string, GatewayChangeMeta>;
  } catch {
    return Object.fromEntries(memoryMeta);
  }
}

function metaOf(id: string): GatewayChangeMeta | undefined {
  return memoryMeta.get(id) ?? readMeta()[id];
}

export function rememberChange(id: string, meta: GatewayChangeMeta) {
  memoryMeta.set(id, meta);
  try {
    // Keep the last few entries; older changes fall back to generic labels.
    const all = Object.entries({ ...readMeta(), [id]: meta }).slice(-20);
    sessionStorage.setItem(META_KEY, JSON.stringify(Object.fromEntries(all)));
  } catch {
    // Storage disabled: the in-memory copy covers this tab.
  }
}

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
    // ignore
  }
  return CONFIRM_WINDOW_SECS.gateway;
}

export function isActiveGatewayChange(change: Pick<GatewayChange, "status">) {
  return change.status === "validating" || change.status === "applying" || change.status === "pending";
}

const STEP_LABELS: Record<string, string> = {
  validate: "Validate",
  render: "Render",
  arm_rollback: "Arm rollback",
  activate: "Activate",
  reload: "Reload services",
  verify: "Verify",
  confirm: "Confirm",
  restore: "Restore",
};

function stepState(status: GatewayChange["steps"][number]["status"]): ChangeStep["state"] {
  switch (status) {
    case "succeeded":
      return "ok";
    case "failed":
      return "failed";
    case "skipped":
      return "skipped";
    default:
      return "active";
  }
}

const iso = (epochSecs: number) => new Date(epochSecs * 1000).toISOString();

function resultText(g: GatewayChange, meta?: GatewayChangeMeta): string {
  switch (g.status) {
    case "confirmed":
      return g.decision_scope === "none" || g.generation === null
        ? "No configuration change: nothing to confirm."
        : `Generation ${g.generation} confirmed.`;
    case "rolled_back":
      return `${meta?.rollback_requested ? "Rolled back on request" : "Not confirmed in time"}: the Gateway restored ${
        g.base_generation ? `generation ${g.base_generation}` : "the previous generation"
      }.`;
    case "failed":
      return [g.failure?.message, ...(g.failure?.details ?? [])].filter(Boolean).join(" ") || "The Gateway could not apply the change.";
    default:
      return "";
  }
}

/** A Gateway change in the shape of the shared workflow. */
export function toChange(g: GatewayChange): Change {
  const meta = metaOf(g.id);
  const active = isActiveGatewayChange(g);
  const restoring = g.steps.some((s) => s.name === "restore" && (s.status === "running" || s.status === "queued"));
  const created = g.created_at ?? g.server_time;
  const window = meta?.confirm_timeout_secs
    ?? (g.deadline !== null && g.created_at ? Math.max(1, g.deadline - g.created_at) : CONFIRM_WINDOW_SECS.gateway);
  const steps: ChangeStep[] = g.steps.map((s) => ({
    key: s.name,
    label: STEP_LABELS[s.name] ?? s.name.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase()),
    state: stepState(s.status),
    detail: s.duration_ms != null ? `${s.duration_ms} ms` : undefined,
  }));
  if (g.status === "pending" && !restoring) {
    steps.push({ key: "awaiting", label: "Awaiting confirm", state: "active" });
  }
  const remote = g.decision_scope === "remote";
  return {
    id: g.id,
    source: "gateway",
    module: "gateway",
    target: g.generation ? `generation ${g.generation}` : "Gateway",
    op: g.operation ?? "apply_desired_state",
    title: meta?.title ?? (g.source === "local_recovery" ? "Local recovery change" : "Gateway change"),
    summary: meta?.summary ?? "",
    status: active ? "pending" : (g.status as Exclude<GatewayChange["status"], "validating" | "applying" | "pending">),
    resolved_by: g.status === "confirmed"
      ? "operator"
      : g.status === "rolled_back"
        ? meta?.rollback_requested ? "operator" : "timer"
        : g.status === "failed" ? "apply_failed" : null,
    result: active
      ? g.decision_scope === "local"
        ? "Decide this recovery change on the Gateway console."
        : restoring ? "Rolling back…" : ""
      : resultText(g, meta),
    host_ids: [],
    steps,
    fields: meta?.fields ?? [],
    diff: g.rendered_diff || g.state_diff || "",
    diff_label: g.rendered_diff ? "Rendered config" : "Desired state",
    confirm_timeout_secs: window,
    created_at: iso(created),
    deadline: g.deadline !== null ? iso(g.deadline) : null,
    resolved_at: active ? null : iso(g.server_time),
    remaining_ms: g.deadline !== null ? Math.max(0, (g.deadline - g.server_time) * 1000) : null,
    server_time: iso(g.server_time),
    can_confirm: remote && g.status === "pending" && g.deadline !== null && !restoring && !meta?.rollback_requested,
    can_rollback: remote && g.status === "pending" && !restoring && !meta?.rollback_requested,
  };
}

/** The change awaiting a decision on the Gateway, if any. */
export async function fetchGatewayPending(): Promise<Change | null> {
  const { data, pending } = await gatewayRequest<GatewayChangeList>(`${gwPaths.changes}?limit=1`);
  const latest = data.changes[0];
  // A receipt may exist before the Gateway has armed rollback (no header yet).
  const id = pending ?? (latest && isActiveGatewayChange(latest) ? latest.id : null);
  if (!id) return null;
  if (latest?.id === id) return toChange(latest);
  return toChange((await gatewayRequest<GatewayChange>(changePath(id))).data);
}

/** Read a change; null when the Gateway no longer knows it (local recovery receipt). */
export async function fetchGatewayChange(id: string): Promise<Change | null> {
  try {
    return toChange((await gatewayRequest<GatewayChange>(changePath(id))).data);
  } catch (e) {
    if (e instanceof ApiError && e.status === 404 && e.body.source === "gateway") return null;
    throw e;
  }
}

// One key per (change, decision): a retried click replays the same decision.
const decisionKeys = new Map<string, string>();

async function decide(id: string, decision: "confirm" | "rollback"): Promise<Change> {
  const action = `${id}/${decision}`;
  const key = decisionKeys.get(action) ?? newRequestKey();
  decisionKeys.set(action, key);
  if (decision === "rollback") {
    const meta = metaOf(id);
    rememberChange(id, { ...(meta ?? { title: "Gateway change", target: "Gateway", summary: "", fields: [], confirm_timeout_secs: CONFIRM_WINDOW_SECS.gateway }), rollback_requested: true });
  }
  const { data } = await gatewayRequest<GatewayChange>(`${changePath(id)}/${decision}`, {
    method: "POST",
    headers: { "Idempotency-Key": key },
  });
  return toChange(data);
}

export const confirmGatewayChange = (id: string) => decide(id, "confirm");
/** 202: the Gateway restores in the background; poll until terminal. */
export const rollbackGatewayChange = (id: string) => decide(id, "rollback");

// ─── Plan (dry run) and submit ─────────────────────────

export interface GatewayPlan {
  plan: ChangePlan;
  preview: GatewayDryRun;
  /** ETag of the desired state the edit was made on (If-Match). */
  etag: string;
  generation: number | null;
  state: DesiredState;
  /** Idempotency-Key, fixed for this reviewed payload. */
  key: string;
  meta: GatewayChangeMeta;
}

export interface GatewayEdit {
  title: string;
  target: string;
  summary?: string;
  fields: FieldChange[];
  /** Edit the copy of the desired state; throw an Error to refuse. */
  mutate: (state: DesiredState) => void;
}

/** Read the desired state, apply the edit to a copy and dry-run it on the Gateway. */
export async function planGatewayChange(edit: GatewayEdit): Promise<GatewayPlan> {
  const { data, headers, pending, generation } = await gatewayRequest<DesiredState>(gwPaths.desiredState);
  if (pending) throw new Error("Another Gateway change is awaiting a decision. Confirm or roll it back first.");
  const etag = headers.get("etag");
  if (!etag) throw new Error("The Gateway did not return a desired state ETag.");
  const state = structuredClone(data);
  edit.mutate(state);
  const { data: preview } = await gatewayRequest<GatewayDryRun>(gwPaths.dryRun, {
    method: "POST",
    body: JSON.stringify(state),
  });
  const window = gatewayConfirmWindow();
  const meta: GatewayChangeMeta = {
    title: edit.title,
    target: edit.target,
    summary: edit.summary ?? edit.target,
    fields: edit.fields,
    confirm_timeout_secs: window,
  };
  return {
    plan: {
      title: edit.title,
      summary: meta.summary,
      host_ids: [],
      fields: edit.fields,
      diff: preview.rendered_diff || preview.state_diff,
      routes_changed: preview.files_changed.length,
      confirm_timeout_secs: window,
    },
    preview,
    etag,
    generation,
    state,
    key: newRequestKey(),
    meta,
  };
}

/** Apply a reviewed plan. The returned change is pending until Confirm. */
export async function submitGatewayChange(p: GatewayPlan): Promise<Change> {
  const { data } = await gatewayRequest<GatewayChange>(gwPaths.changes, {
    method: "POST",
    headers: { "If-Match": p.etag, "Idempotency-Key": p.key },
    body: JSON.stringify({ operation: "apply_desired_state", state: p.state, confirm_timeout_seconds: p.meta.confirm_timeout_secs }),
  });
  rememberChange(data.id, p.meta);
  return toChange(data);
}

/** Can the plan be applied as is? (valid, no protected paths, something changes) */
export function planBlocker(p: GatewayPlan | null): string | null {
  if (!p) return "Press Check first.";
  if (!p.preview.valid) return p.preview.errors[0] ?? "The Gateway refused this configuration.";
  if (p.preview.protected_fields.length) return `Protected field: ${p.preview.protected_fields.join(", ")}`;
  if (!p.preview.state_diff.trim()) return "No changes.";
  return null;
}
