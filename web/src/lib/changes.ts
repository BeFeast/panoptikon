/**
 * Change workflow shared by every module (Ingress now; DNS / Gateway next).
 *
 * A change is applied immediately and stays `pending` until Confirm. The
 * server rolls it back when it is not confirmed before `deadline`
 * (Ingress: 2 min) or when the controller restarts. One pending change at a
 * time across all modules.
 *
 * Server API:
 *   GET  /api/v1/changes?module=&host_id=&limit=   feed, newest first
 *   GET  /api/v1/changes/pending                   { change | null, server_time }
 *   GET  /api/v1/changes/{id}
 *   POST /api/v1/changes/{id}/confirm
 *   POST /api/v1/changes/{id}/rollback
 *   POST /api/v1/ingress/changes                   plan (dry_run) or apply
 *   GET  /api/v1/ingress/state                     desired / applied / observed
 */
import { apiGet, apiPost } from "./api";
import type { GatewayConfirmInfo } from "./gateway/confirm";

export type ChangeStatus = "pending" | "confirmed" | "rolled_back" | "failed";
export type ChangeStepState = "ok" | "warn" | "failed" | "skipped" | "active";
export type ChangeResolvedBy = "operator" | "timer" | "restart" | "apply_failed";

export interface ChangeStep {
  key: string;
  label: string;
  state: ChangeStepState;
  detail?: string;
}

/** One field of one host (or other object) the change modifies. */
export interface FieldChange {
  host: string;
  field: string;
  before: unknown;
  after: unknown;
}

export interface Change {
  id: string;
  module: string;
  target: string;
  op: string;
  title: string;
  summary: string;
  status: ChangeStatus;
  resolved_by: ChangeResolvedBy | null;
  result: string;
  host_ids: string[];
  steps: ChangeStep[];
  fields: FieldChange[];
  /** Unified diff of the target config (Caddy JSON for Ingress). */
  diff: string;
  confirm_timeout_secs: number;
  created_at: string;
  deadline: string | null;
  resolved_at: string | null;
  /** Milliseconds to the deadline when the server answered (pending only). */
  remaining_ms: number | null;
  server_time: string;
  /** `restore_failed` while a failed automatic restore waits for its retry. */
  restore_state?: "restore_failed" | null;
  /** Why the last restore attempt failed. */
  restore_error?: string | null;
  restore_attempts?: number;
  /** When the server retries the restore. */
  next_restore_at?: string | null;
  /** Gateway changes only: what a confirm affects and still needs. */
  gateway?: GatewayConfirmInfo;
}

/** The device's `remaining_ms` pinned to the browser's monotonic clock. */
export interface CountdownAnchor {
  id: string;
  remainingMs: number;
  /** `performance.now()` when the answer arrived. */
  at: number;
}

/**
 * Re-anchor the countdown on each answer of the server. The browser's wall
 * clock is never read. A server clock with one-second resolution reports up
 * to a second too much, so a rise of at most one second is rounding and the
 * local count stays.
 */
export function nextAnchor(prev: CountdownAnchor | null, change: Change | null, at: number): CountdownAnchor | null {
  if (!change || change.status !== "pending" || !change.deadline) return null;
  const reported = Math.max(0, change.remaining_ms ?? Date.parse(change.deadline) - Date.parse(change.server_time));
  if (!Number.isFinite(reported)) return null;
  const local = prev?.id === change.id ? anchorRemaining(prev, at) : null;
  const keep = local !== null && reported > local && reported - local <= 1000;
  return { id: change.id, remainingMs: keep ? local : reported, at };
}

export function anchorRemaining(anchor: CountdownAnchor, now: number): number {
  return Math.max(0, anchor.remainingMs - Math.max(0, now - anchor.at));
}

/** The automatic restore failed and is retried; the change stays pending. */
export function restoreFailed(c: Pick<Change, "status" | "restore_state"> | null | undefined): boolean {
  return c?.status === "pending" && c.restore_state === "restore_failed";
}

/** A step other than "awaiting confirm" is still running (Confirm waits). */
export function stillApplying(c: Pick<Change, "steps"> | null | undefined): boolean {
  return !!c?.steps.some((s) => s.state === "active" && s.key !== "confirm");
}

export interface PendingResponse {
  change: Change | null;
  server_time: string;
}

/** Body of a host create/update: the `/caddy/proxy-hosts` request shape. */
export type IngressHostInput = Record<string, unknown> & {
  domain: string;
  forward_host?: string;
  forward_port?: number;
  forward_scheme?: string;
};

export interface IngressAccessListUser {
  username: string;
  password: string;
}

/** Body for access-list create/update (same shape as `/api/v1/caddy/access-lists`). */
export type IngressAccessListInput = {
  name: string;
  allow_cidrs: string[];
  deny_cidrs: string[];
  users: IngressAccessListUser[];
  satisfy_any: boolean;
};

export type IngressOp =
  | { op: "create"; host: IngressHostInput }
  | { op: "update"; id: string; host: IngressHostInput }
  | { op: "delete"; ids: string[] }
  | { op: "toggle"; ids: string[]; enabled: boolean }
  | { op: "access_list_create"; access_list: IngressAccessListInput }
  | { op: "access_list_update"; id: string; access_list: IngressAccessListInput }
  | { op: "access_list_delete"; ids: string[] };

export type IngressChangeRequest = IngressOp & {
  dry_run?: boolean;
  /** Automation/tests only (5..600 s); the UI uses the module default. */
  confirm_timeout_secs?: number;
};

export interface ChangePlan {
  title: string;
  summary: string;
  host_ids: string[];
  fields: FieldChange[];
  diff: string;
  routes_changed: number;
  confirm_timeout_secs: number;
}

export interface IngressChangeResponse {
  plan: ChangePlan;
  change: Change | null;
}

export interface IngressState {
  status: "in_sync" | "awaiting_confirm" | "drift" | "unmanaged" | "unreachable";
  desired: { hosts: number; enabled_hosts: number; routes: number; needs_review: number; source: string };
  applied: {
    managed: boolean;
    last_sync_ok: boolean | null;
    last_sync_at: string | null;
    last_sync_error: string | null;
    route_count: number | null;
  };
  observed: {
    reachable: boolean;
    unchanged: boolean | null;
    added_hosts: string[];
    removed_hosts: string[];
    changed_hosts: string[];
    error: string | null;
  };
  pending: Change | null;
}

/** Owner decision 2026-12-04: Ingress 2 min, DNS and Gateway 5 min. */
export const CONFIRM_WINDOW_SECS: Record<string, number> = {
  ingress: 120,
  dns: 300,
  gateway: 300,
  mesh: 300,
};

export const MODULE_LABELS: Record<string, string> = {
  ingress: "Ingress",
  cutover: "LAN cutover",
  gateway: "Gateway",
  dns: "DNS",
  mesh: "Wi-Fi mesh",
};

export function fetchPendingChange(): Promise<PendingResponse> {
  return apiGet<PendingResponse>("/api/v1/changes/pending", { timeoutMs: 10_000 });
}

export function fetchChanges(params: { module?: string; hostId?: string; limit?: number } = {}): Promise<Change[]> {
  const q = new URLSearchParams();
  if (params.module) q.set("module", params.module);
  if (params.hostId) q.set("host_id", params.hostId);
  if (params.limit) q.set("limit", String(params.limit));
  const qs = q.toString();
  return apiGet<Change[]>(`/api/v1/changes${qs ? `?${qs}` : ""}`);
}

export function fetchChange(id: string): Promise<Change> {
  return apiGet<Change>(`/api/v1/changes/${encodeURIComponent(id)}`);
}

export function confirmChange(id: string): Promise<Change> {
  return apiPost<Change>(`/api/v1/changes/${encodeURIComponent(id)}/confirm`);
}

export function rollbackChange(id: string): Promise<Change> {
  return apiPost<Change>(`/api/v1/changes/${encodeURIComponent(id)}/rollback`);
}

/** Dry run: per-field diff and Caddy JSON diff; nothing is written. */
export function planIngressChange(op: IngressOp): Promise<ChangePlan> {
  return apiPost<IngressChangeResponse>("/api/v1/ingress/changes", { ...op, dry_run: true }).then(
    (r) => r.plan,
  );
}

/** Apply: the change is live and pending until Confirm. Prefer
 *  `useChange().apply()`, which also starts tracking it in the banner. */
export function submitIngressChange(req: IngressChangeRequest): Promise<IngressChangeResponse> {
  return apiPost<IngressChangeResponse>("/api/v1/ingress/changes", { ...req, dry_run: false });
}

export function fetchIngressState(): Promise<IngressState> {
  return apiGet<IngressState>("/api/v1/ingress/state", { timeoutMs: 20_000 });
}

/** Human label of a field name (`forward_port` → "Upstream port"). */
export const FIELD_LABELS: Record<string, string> = {
  domain: "Domain",
  aliases: "Aliases",
  forward_scheme: "Upstream scheme",
  forward_host: "Upstream host",
  forward_port: "Upstream port",
  enabled: "Enabled",
  host: "Host",
  tls_enabled: "TLS",
  kind: "Kind",
  force_https: "HTTP → HTTPS",
  hsts: "HSTS",
  hsts_subdomains: "HSTS subdomains",
  block_exploits: "Block exploits",
  access_list_id: "Access",
  upstream_tls_insecure: "Skip upstream TLS verification",
  upstream_sni: "Upstream SNI",
  upstream_host_header: "Upstream Host",
  upstream_read_timeout_ms: "Upstream read timeout, ms",
  upstream_write_timeout_ms: "Upstream write timeout, ms",
  max_body_bytes: "Max body, bytes",
  redirect_to: "Redirect to",
  redirect_code: "Redirect code",
  path_routes: "Path routes",
  request_headers: "Request headers",
  extra_headers: "Response headers",
  notes: "Notes",
  tags: "Tags",
  needs_review: "Needs review",
  // Gateway
  name: "Name",
  ips: "Address",
  description: "Description",
  servers: "DNS servers",
  mac: "MAC",
  ip: "IP",
  hostname: "Hostname",
  protocol: "Protocol",
  external_port: "WAN port",
  target: "Target",
  target_port: "Target port",
  filter: "Filter",
  source: "Source",
  source_port: "Source port",
  static_port: "Static port",
  range_start: "Pool start",
  range_end: "Pool end",
  default_lease_secs: "Lease time, s",
  max_lease_secs: "Max lease time, s",
  dns_servers: "DNS servers",
  gateway: "Router",
  upstream_servers: "Upstream servers",
  forward_tls_upstream: "DNS over TLS",
  dnssec: "DNSSEC",
  harden_dnssec_stripped: "Harden DNSSEC stripped",
  rebind_protection: "Rebind protection",
  hide_identity: "Hide identity",
  hide_version: "Hide version",
  forwarding: "Forwarding",
  register_dhcp: "Register DHCP leases",
  register_dhcp_static: "Register DHCP reservations",
  register_system_host: "Register the Gateway name",
};

export function fieldLabel(field: string): string {
  return FIELD_LABELS[field] ?? field.replace(/_/g, " ");
}

export function formatFieldValue(v: unknown): string {
  if (v === null || v === undefined) return "—";
  if (typeof v === "boolean") return v ? "yes" : "no";
  if (typeof v === "string") return v;
  if (typeof v === "number") return String(v);
  return JSON.stringify(v);
}

/** What this tab knows about a pending change right now. */
export interface PendingView {
  contactLost: boolean;
  remainingMs: number | null;
}

/**
 * A pending Gateway change whose real state this tab cannot tell: no contact
 * (`unknown`), or the window closed and the device has not reported yet
 * (`waiting`). Neither may read as applied or failed (ADR #836 §9.5).
 */
export function pendingDoubt(
  c: Pick<Change, "status"> & { module?: string; restore_state?: string | null },
  view: PendingView | undefined,
): "unknown" | "waiting" | null {
  if (!view || c.module !== "gateway" || c.status !== "pending" || c.restore_state === "restore_failed") return null;
  if (view.contactLost) return "unknown";
  return view.remainingMs === 0 ? "waiting" : null;
}

export function statusLabel(
  c: Pick<Change, "status" | "resolved_by"> & { deadline?: string | null; module?: string; restore_state?: string | null },
  view?: PendingView,
): string {
  const doubt = pendingDoubt(c, view);
  if (doubt) return doubt === "unknown" ? "no contact, outcome unknown" : "waiting for the device";
  switch (c.status) {
    case "pending":
      if (c.restore_state === "restore_failed") return "restore failed, retrying";
      // A Gateway change without a decision window is still validating,
      // applying, restoring or running a direct command.
      return c.module === "gateway" && !c.deadline ? "in progress" : "applied, awaiting confirm";
    case "confirmed":
      return "confirmed";
    case "failed":
      return "failed";
    case "rolled_back":
      return c.resolved_by === "operator" ? "rolled back manually" : "rolled back automatically";
  }
}
