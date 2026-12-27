/**
 * Gateway operator pages (Overview, Firewall, DDNS, Diagnostics, Logs,
 * History): types of the Gateway API v1.2 (`gateway/api/openapi.yaml`) and
 * calls through the Controller proxy `/api/v1/gateway/*`. The browser never
 * talks to the Gateway itself.
 *
 * Changes go through the shared change workflow (`@/components/changes`):
 * `submitGatewayChange` posts `POST /changes` with If-Match and an
 * Idempotency-Key, and `toChange` maps the Gateway change resource onto the
 * shared `Change` shape the banner renders.
 */
import type { Change, ChangeStep, FieldChange } from "./changes";
import type { Approval } from "./gateway/approval";
import { confirmInfo, escapeUntrustedText, type GatewayConfirmFields } from "./gateway/confirm";

const PREFIX = "/api/v1/gateway";

// ─── Contract types (only what the pages read) ─────────────────────────

export interface GatewayCapabilities {
  contract_version: string;
  modules: {
    id: string;
    operations: string[];
    limits: { confirm_timeout_default_seconds?: number; [k: string]: unknown };
  }[];
}

export interface GatewayAccess {
  can_write: boolean;
  role?: string | null;
  actor?: string | null;
}

export interface WanMonitor {
  state?: "up" | "degraded" | "down" | "unknown";
  since?: number;
  checked_at?: number;
  interface?: string;
  monitor_ip?: string;
  secondary_ip?: string;
  loss_percent?: number;
  rtt_avg_ms?: number;
  failed_targets?: string;
  previous_state?: string;
  pending_state?: string;
  pending_count?: number;
  consecutive?: number;
}

export interface GatewayStatus {
  hostname: string;
  version: string;
  server_time: number;
  uptime_secs: number;
  wan: {
    ifname: string;
    unit_state: string;
    link_up: boolean;
    ipv4?: string | null;
    peer?: string | null;
    mtu?: number | null;
    connected_since?: number | null;
    rx_bytes?: number | null;
    tx_bytes?: number | null;
    monitor?: WanMonitor | null;
  };
  services: { name: string; active_state: string }[];
  system: {
    load?: number[];
    cpu_count?: number;
    cpu_percent?: number | null;
    mem_total_bytes?: number;
    mem_available_bytes?: number;
    disk_total_bytes?: number;
    disk_available_bytes?: number;
  };
  desired: { generation: number | null; etag: string | null };
  applied: { generation: number | null; ready: boolean };
  observed: {
    generation: number | null;
    checked_at: number | null;
    matches_applied: boolean | null;
    checks?: string[];
    drift: { component: string; code: string; message: string }[];
  };
  pending_change_id: string | null;
  stale_since: number | null;
}

export type GatewayChangeStatus = "validating" | "applying" | "pending" | "confirmed" | "rolled_back" | "failed";

export interface GatewayErrorBody {
  code?: string;
  error?: string;
  message?: string;
  retryable?: boolean;
}

export interface CommandResult {
  command: string[];
  exit_code: number | null;
  timed_out: boolean;
  output: string;
}

export interface GatewayChange extends GatewayConfirmFields {
  id: string;
  operation: string;
  status: GatewayChangeStatus;
  source: "api" | "local_recovery";
  actor?: string | null;
  generation: number | null;
  base_generation: number | null;
  decision_scope: "remote" | "local" | "none";
  server_time: number;
  created_at: number;
  deadline: number | null;
  steps: { name: string; status: "queued" | "running" | "succeeded" | "failed" | "skipped"; duration_ms?: number | null }[];
  rendered_diff?: string;
  result?: CommandResult | null;
  failure: GatewayErrorBody | null;
}

export interface GatewayChangeList {
  changes: GatewayChange[];
  pending_change_id: string | null;
  next?: string;
}

export interface Generation {
  generation: number;
  status: "pending" | "confirmed" | "rolled_back" | "failed" | "unknown";
  change_id: string | null;
  created_at?: number | null;
  restored_from?: number | null;
  etag: string | null;
  has_desired_state: boolean;
  summary?: string;
}

/** Desired state document; the pages only read and diff it. */
export type DesiredState = Record<string, unknown> & {
  firewall?: { lan_to_wan_allowed: boolean; log_drops?: boolean };
};

export interface DryRunResult {
  plan_digest?: string;
  base_etag?: string;
  valid: boolean;
  errors: string[];
  warnings: string[];
  protected_fields: string[];
  state_diff: string;
  files_changed: string[];
  rendered_diff?: string;
  /** Shown before Apply; the operator acknowledges them ("Apply anyway"). They never block. */
  confirm_warnings?: { code: string; message: string }[];
}

export interface DdnsStatus {
  wan_ipv4: string | null;
  records: { name: string; provider: string; proxied: boolean; ttl: number; resolved?: string | null; in_sync?: boolean | null }[];
  runs: {
    unit: string;
    active_state?: string | null;
    result?: string | null;
    exit_status?: number | null;
    last_start?: string | null;
    last_exit?: string | null;
  }[];
}

export interface LogLine {
  time_us: number;
  unit?: string | null;
  priority?: number | null;
  message: string;
}

export interface ArpEntry {
  ip: string;
  mac: string;
  device: string;
  complete: boolean;
}

export interface Conntrack {
  count: number;
  max: number;
  by_protocol?: Record<string, number>;
  by_state?: Record<string, number>;
  top_sources?: { ip: string; connections: number }[];
  top_destinations?: { ip: string; connections: number }[];
}

export interface DnsAnswer {
  server: string;
  name: string;
  type: string;
  rcode: string;
  authoritative?: boolean;
  truncated?: boolean;
  answers: { name: string; type: string; ttl: number; data: string }[];
  elapsed_ms: number;
}

export interface PortForward {
  protocol: string;
  external_port: number;
  target: string;
  target_port: number;
  description?: string | null;
}

/** `GET /firewall/ruleset`: libnftables JSON (`nft -j list ruleset`). */
export interface Ruleset {
  ruleset: { nftables?: Record<string, unknown>[] };
}

/** Units of `GET /logs` (contract enum). */
export const LOG_UNITS = [
  "ppp@wan",
  "dnsmasq",
  "unbound",
  "nftables",
  "chrony",
  "systemd-resolved",
  "panoptikon-gw-api",
  "panoptikon-gw-wan-monitor",
  "panoptikon-gw-ddns",
  "panoptikon-gw-ddns-force",
  "panoptikon-gw-apply",
  "firewall",
] as const;
export type LogUnit = (typeof LOG_UNITS)[number];

/** Services `restart_service` accepts (contract enum). */
export const RESTARTABLE_SERVICES = ["ppp@wan", "unbound", "dnsmasq", "chrony", "systemd-resolved"] as const;

// ─── Transport ─────────────────────────────────────────────────────────

export class GatewayApiError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
  ) {
    super(message);
  }
}

export interface GatewayResponse<T> {
  data: T;
  etag: string | null;
  generation: number | null;
  pending: string | null;
}

export function newGatewayIdempotencyKey(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) return `ui-${crypto.randomUUID()}`;
  return `ui-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

export async function gatewayCall<T>(
  path: string,
  init: { method?: "GET" | "POST"; body?: unknown; ifMatch?: string | null; timeoutMs?: number; idempotencyKey?: string } = {},
): Promise<GatewayResponse<T>> {
  const method = init.method ?? "GET";
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), init.timeoutMs ?? (method === "POST" ? 95_000 : 15_000));
  const headers: Record<string, string> = { Accept: "application/json" };
  if (method === "POST") {
    // Originless write clients must send the JSON media type, even without a body.
    headers["Content-Type"] = "application/json";
    if (path === "/changes" || path.startsWith("/changes/")) headers["Idempotency-Key"] = init.idempotencyKey ?? newGatewayIdempotencyKey();
  }
  if (init.ifMatch) headers["If-Match"] = init.ifMatch;
  try {
    for (let attempt = 0; ; attempt += 1) {
      const res = await fetch(`${PREFIX}${path}`, {
        method,
        credentials: "include",
        cache: "no-store",
        signal: controller.signal,
        headers,
        body: method === "POST" ? JSON.stringify(init.body ?? {}) : undefined,
      });
      const body: unknown = await res.json().catch(() => null);
      if (!res.ok) {
        const e = (body ?? {}) as GatewayErrorBody;
        const code = e.code ?? e.error ?? `http_${res.status}`;
        const delay = Number(res.headers.get("retry-after") ?? 1) * 1000;
        if (attempt === 0 && method === "GET" && res.status === 503 && code === "helper_busy" &&
            e.retryable === true && delay > 0 && delay <= 1000) {
          await new Promise<void>((resolve) => setTimeout(resolve, delay));
          continue;
        }
        throw new GatewayApiError(res.status, code, escapeUntrustedText(String(e.message ?? res.statusText)));
      }
      const gen = res.headers.get("x-panoptikon-generation");
      return {
        data: body as T,
        etag: res.headers.get("etag"),
        generation: gen ? Number(gen) : null,
        pending: res.headers.get("x-panoptikon-pending"),
      };
    }
  } catch (e) {
    if (e instanceof DOMException && e.name === "AbortError") {
      throw new GatewayApiError(504, "timeout", "The Gateway did not answer in time.");
    }
    throw e;
  } finally {
    clearTimeout(timer);
  }
}

/** SWR fetcher: the body only. */
export async function gatewayGet<T>(path: string): Promise<T> {
  return (await gatewayCall<T>(path)).data;
}

/** A 412 on a change: the state moved since the page read it. */
export const STALE_VIEW_TEXT = "The list changed on the Gateway since this page loaded. Reload and try again.";

export const PLAN_CHANGED_TEXT = "The configuration changed. Run Check again.";
export const DRY_RUN_EXPIRED_TEXT = "The dry-run expired. Run Check again.";
export const DRY_RUN_REQUIRED_TEXT = "Run Check before applying this change.";

export function isPlanChanged(e: unknown): boolean {
  return (
    e instanceof GatewayApiError &&
    e.status === 409 &&
    (e.code === "plan_changed" || e.code === "dry_run_expired")
  );
}

export function gatewayErrorText(e: unknown): string {
  if (e instanceof GatewayApiError) {
    if (e.status === 409 && e.code === "dry_run_expired") return DRY_RUN_EXPIRED_TEXT;
    if (e.code === "dry_run_required") return DRY_RUN_REQUIRED_TEXT;
    if (e.status === 409 && e.code === "plan_changed") return PLAN_CHANGED_TEXT;
    if (e.code === "gateway_not_configured") return "The Gateway API is not configured on this Controller.";
    if (e.code === "gateway_unreachable") return "The Controller cannot reach the Gateway.";
    if (e.code === "etag_mismatch") return STALE_VIEW_TEXT;
    return e.message;
  }
  return e instanceof Error ? e.message : String(e);
}

/** The operations the Gateway advertises (empty when discovery failed). */
export function operationsOf(caps: GatewayCapabilities | null | undefined): Set<string> {
  return new Set(caps?.modules.find((m) => m.id === "gateway")?.operations ?? []);
}

// ─── Changes ───────────────────────────────────────────────────────────

/** Owner decision 2026-12-04: Gateway changes get a 5-minute confirm window. */
export const GATEWAY_CONFIRM_SECS = 300;

/**
 * Titles and field diffs the UI gave its own submissions (the Gateway stores
 * neither). Kept in memory and in localStorage, so the banner still names the
 * change after a full page load or in another tab of this browser.
 */
const SUBMISSIONS_KEY = "panoptikon.gateway.submissions";
const SUBMISSIONS_MAX = 30;
interface Submission {
  title: string;
  fields?: FieldChange[];
}
const submissions = new Map<string, Submission>();

function storedSubmissions(): Record<string, Submission> {
  try {
    const raw = typeof localStorage === "undefined" ? null : localStorage.getItem(SUBMISSIONS_KEY);
    const v = raw ? JSON.parse(raw) : null;
    return v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, Submission>) : {};
  } catch {
    return {};
  }
}

function rememberSubmission(id: string, sub: Submission) {
  submissions.set(id, sub);
  try {
    if (typeof localStorage === "undefined") return;
    const all = { ...storedSubmissions(), [id]: sub };
    const ids = Object.keys(all);
    for (const old of ids.slice(0, Math.max(0, ids.length - SUBMISSIONS_MAX))) delete all[old];
    localStorage.setItem(SUBMISSIONS_KEY, JSON.stringify(all));
  } catch {
    // Storage full or blocked: the in-memory copy still serves this page.
  }
}

function submissionOf(id: string): Submission | null {
  const mem = submissions.get(id);
  if (mem) return mem;
  const stored = storedSubmissions()[id];
  if (!stored || typeof stored.title !== "string") return null;
  submissions.set(id, stored);
  return stored;
}

/** Lists the Gateway's `state_diff` keys by identity (other lists are positional). */
const DIFF_SECTIONS: Record<string, string> = {
  "dns.host_overrides": "Host override",
  "dhcp.reservations": "DHCP reservation",
  "nat.port_forwards": "Port forward",
};

/**
 * Name a configuration change from the Gateway's `state_diff` when this
 * browser did not submit it (another browser, cleared storage):
 * `+ dns.host_overrides[noconfirm.lab.test].host: noconfirm` -> "Host
 * override added: noconfirm.lab.test". Null when the diff touches more than
 * one entry, or anything outside those lists.
 */
export function summarizeStateDiff(diff: string | null | undefined): string | null {
  if (!diff) return null;
  const entries = new Map<string, { label: string; key: string; signs: Set<string> }>();
  for (const line of diff.split("\n")) {
    if (!/^[+~-] /.test(line)) continue;
    const m = /^([+~-]) ([a-z_]+\.[a-z_]+)\[([^\]]+)\]/.exec(line);
    if (!m) {
      // `- dhcp.reservations: []` when the first entry of a list is added.
      const empty = /^[+-] ([a-z_]+\.[a-z_]+): \[\]$/.exec(line);
      if (empty && DIFF_SECTIONS[empty[1]]) continue;
      return null;
    }
    const [, sign, section, key] = m;
    const label = DIFF_SECTIONS[section];
    if (!label) return null;
    const id = `${section}[${key}]`;
    const e = entries.get(id) ?? { label, key, signs: new Set<string>() };
    e.signs.add(sign);
    entries.set(id, e);
  }
  if (entries.size !== 1) return null;
  const [{ label, key, signs }] = Array.from(entries.values());
  const verb = signs.size === 1 && signs.has("+") ? "added" : signs.size === 1 && signs.has("-") ? "removed" : "changed";
  return `${label} ${verb}: ${escapeUntrustedText(key)}`;
}

/** Changes whose rollback request from this tab the Gateway accepted. */
const rolledBackByOperator = new Set<string>();

export type GatewayChangeRequest =
  | { operation: "apply_desired_state"; state: DesiredState; plan_digest?: string; confirm_timeout_seconds?: number }
  | { operation: "restore_generation"; generation: number; confirm_timeout_seconds?: number }
  | { operation: "restart_service"; service: string }
  | { operation: "update_ddns" };

export const LEGACY_PLAN_NOTE = "Gateway is older — plan binding off";

/** Check this payload against an explicitly named confirmed revision. */
export async function checkGatewayState(state: DesiredState, etag: string): Promise<DryRunResult> {
  const { data } = await gatewayCall<DryRunResult>("/dry-run", { method: "POST", body: state, ifMatch: etag });
  const { plan_digest, ...preview } = data;
  if (!plan_digest) return preview;

  const { contract_version } = await gatewayGet<GatewayCapabilities>("/capabilities");
  const [major, minor] = contract_version.split(".").map(Number);
  if (major === 1 && minor >= 2) {
    if (!/^[a-f0-9]{64}$/.test(plan_digest)) {
      throw new Error("The Gateway returned an invalid plan digest.");
    }
    return data;
  }
  return preview;
}

/**
 * Submit a change. Configuration changes need the strong ETag of the
 * confirmed desired state they were based on (`GET /desired-state`).
 */
export async function submitGatewayChange(
  req: GatewayChangeRequest,
  title: string,
  ifMatch?: string | null,
  idempotencyKey?: string,
  fields?: FieldChange[],
): Promise<Change> {
  const body =
    req.operation === "apply_desired_state" || req.operation === "restore_generation"
      ? { confirm_timeout_seconds: GATEWAY_CONFIRM_SECS, ...req }
      : req;
  const res = await gatewayCall<GatewayChange>("/changes", { method: "POST", body, ifMatch, idempotencyKey });
  rememberSubmission(res.data.id, fields?.length ? { title, fields } : { title });
  return toChange(res.data);
}

export async function fetchGatewayChange(id: string): Promise<Change> {
  return toChange((await gatewayCall<GatewayChange>(`/changes/${encodeURIComponent(id)}`, { timeoutMs: 8_000 })).data);
}

/** The change awaiting a decision (or still applying), mapped; null when none. */
export async function fetchGatewayPending(): Promise<Change | null> {
  const { data } = await gatewayCall<GatewayChangeList>("/changes?limit=5", { timeoutMs: 8_000 });
  const live = data.changes.find((c) => c.id === data.pending_change_id) ?? null;
  if (live) return toChange(live);
  if (data.pending_change_id) return fetchGatewayChange(data.pending_change_id);
  return null;
}

/** The Gateway API v1 takes no fields here, so `approval` is sent only if there is one. */
export async function confirmGatewayChange(id: string, approval?: Approval | null): Promise<Change> {
  const body = approval ? { approval } : undefined;
  return toChange((await gatewayCall<GatewayChange>(`/changes/${encodeURIComponent(id)}/confirm`, { method: "POST", body })).data);
}

export async function rollbackGatewayChange(id: string): Promise<Change> {
  const { data } = await gatewayCall<GatewayChange>(`/changes/${encodeURIComponent(id)}/rollback`, { method: "POST" });
  // Only an accepted request counts: a refused or lost one did not end the change.
  rolledBackByOperator.add(id);
  return toChange(data);
}

const STEP_LABELS: Record<string, string> = {
  validate: "Validate",
  render: "Render",
  arm_rollback: "Arm rollback",
  activate: "Activate",
  reload: "Reload",
  verify: "Verify",
  confirm: "Confirm",
  restore: "Restore",
  run: "Run",
};

const STEP_STATE: Record<GatewayChange["steps"][number]["status"], ChangeStep["state"]> = {
  queued: "active",
  running: "active",
  succeeded: "ok",
  failed: "failed",
  skipped: "skipped",
};

function defaultTitle(c: GatewayChange, stateDiff: string | null | undefined): string {
  switch (c.operation) {
    case "apply_desired_state":
      return summarizeStateDiff(stateDiff) ?? "Gateway configuration change";
    case "restore_generation":
      return "Restore an earlier generation";
    case "restart_service":
      return "Restart a Gateway service";
    case "update_ddns":
      return "Force DDNS update";
    case "local_recovery":
      return "Local recovery on the Gateway";
    default:
      return escapeUntrustedText(c.operation.replace(/_/g, " "));
  }
}

/**
 * Who or what ended the change. The device's `reason` always wins; a Gateway
 * that sends none falls back to the rollback this tab got accepted.
 */
function resolvedBy(c: GatewayChange): Change["resolved_by"] {
  if (c.status === "confirmed") return "operator";
  if (c.status === "failed") return "apply_failed";
  if (c.status !== "rolled_back") return null;
  if (!c.reason) return rolledBackByOperator.has(c.id) ? "operator" : "timer";
  if (c.reason === "requested") return "operator";
  if (c.reason === "reboot") return "restart";
  return c.reason === "apply_error" ? "apply_failed" : "timer";
}

const iso = (secs: number) => new Date(secs * 1000).toISOString();

/** Gateway change resource → the shared `Change` the banner renders. */
export function toChange(c: GatewayChange): Change {
  const terminal = c.status === "confirmed" || c.status === "rolled_back" || c.status === "failed";
  const status: Change["status"] = terminal ? (c.status as Change["status"]) : "pending";
  const window = c.deadline && c.created_at ? Math.max(1, c.deadline - c.created_at) : GATEWAY_CONFIRM_SECS;
  const target =
    c.generation !== null
      ? `generation ${c.base_generation ?? "?"} → ${c.generation}`
      : c.decision_scope === "none"
        ? "direct command, no new generation"
        : `generation ${c.base_generation ?? "?"}`;
  const sub = submissionOf(c.id);
  // A direct command opens no decision window.
  const gateway = c.decision_scope === "none" ? undefined : confirmInfo(c);
  // With a plan of the device, its text is the only one that names the change.
  const planned = gateway?.stateDiff?.fromPlan ? gateway.stateDiff : null;
  const remainingMs =
    c.status !== "pending" ? null : c.remaining_ms ?? (c.deadline ? Math.max(0, (c.deadline - c.server_time) * 1000) : null);
  let result = "";
  if (c.failure) result = c.failure.message ?? c.failure.code ?? "failed";
  else if (c.status === "confirmed")
    result = c.generation !== null ? `generation ${c.generation} confirmed` : c.result ? c.result.output.trim().split("\n").slice(-1)[0] ?? "done" : "done";
  else if (c.status === "rolled_back") result = `the Gateway restored generation ${c.base_generation ?? "?"}`;
  return {
    id: c.id,
    module: "gateway",
    target,
    op: c.operation,
    title: escapeUntrustedText(sub?.title ?? defaultTitle(c, planned ? planned.text : c.state_diff)),
    summary: target,
    status,
    resolved_by: resolvedBy(c),
    result: escapeUntrustedText(result),
    host_ids: [],
    steps: c.steps.map((s) => ({
      key: s.name,
      label: STEP_LABELS[s.name] ?? escapeUntrustedText(s.name.replace(/_/g, " ")),
      state: STEP_STATE[s.status] ?? "active",
      detail: s.duration_ms != null ? `${s.duration_ms} ms` : undefined,
    })),
    fields: sub?.fields ?? [],
    diff: planned ? planned.text ?? "" : c.rendered_diff || c.state_diff || "",
    confirm_timeout_secs: window,
    created_at: iso(c.created_at),
    // Only an open decision window has a deadline; validating, applying or a
    // running direct command shows no countdown and no Confirm.
    deadline: remainingMs === null ? null : iso(c.deadline ?? c.server_time + remainingMs / 1000),
    resolved_at: null,
    remaining_ms: remainingMs,
    server_time: iso(c.server_time),
    gateway,
  };
}

// ─── Formatting ────────────────────────────────────────────────────────

export function fmtBytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "—";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${u[i]}`;
}

export function fmtDuration(secs: number | null | undefined): string {
  if (secs == null || secs < 0) return "—";
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m ${Math.floor(secs % 60)}s`;
}

export function fmtEpoch(secs: number | null | undefined): string {
  if (!secs) return "—";
  return new Date(secs * 1000).toLocaleString("en-GB", {
    day: "2-digit",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function fmtRate(bitsPerSec: number | null | undefined): string {
  if (bitsPerSec == null || !Number.isFinite(bitsPerSec)) return "—";
  if (bitsPerSec >= 1e9) return `${(bitsPerSec / 1e9).toFixed(2)} Gbit/s`;
  if (bitsPerSec >= 1e6) return `${(bitsPerSec / 1e6).toFixed(1)} Mbit/s`;
  if (bitsPerSec >= 1e3) return `${(bitsPerSec / 1e3).toFixed(0)} kbit/s`;
  return `${Math.round(bitsPerSec)} bit/s`;
}

// ─── Desired-state diff (History) ──────────────────────────────────────

/** Pretty JSON with object keys sorted, so two states diff line by line. */
export function canonicalJson(v: unknown): string {
  const sort = (x: unknown): unknown => {
    if (Array.isArray(x)) return x.map(sort);
    if (x && typeof x === "object") {
      return Object.fromEntries(
        Object.keys(x as Record<string, unknown>)
          .sort()
          .map((k) => [k, sort((x as Record<string, unknown>)[k])]),
      );
    }
    return x;
  };
  return JSON.stringify(sort(v), null, 2);
}

/**
 * Unified line diff (LCS) with `context` lines around each change; the
 * output feeds `ChangeJsonDiff`. Empty when both texts are equal.
 */
export function unifiedDiff(a: string, b: string, labelA = "a", labelB = "b", context = 3): string {
  const x = a.split("\n");
  const y = b.split("\n");
  // Trim the common head and tail so the LCS table stays small.
  let head = 0;
  while (head < x.length && head < y.length && x[head] === y[head]) head++;
  let tail = 0;
  while (tail < x.length - head && tail < y.length - head && x[x.length - 1 - tail] === y[y.length - 1 - tail]) tail++;
  const xs = x.slice(head, x.length - tail);
  const ys = y.slice(head, y.length - tail);
  if (xs.length === 0 && ys.length === 0) return "";
  const n = xs.length;
  const m = ys.length;
  const ops: { t: " " | "-" | "+"; s: string }[] = [];
  if (n * m > 4_000_000) {
    xs.forEach((s) => ops.push({ t: "-", s }));
    ys.forEach((s) => ops.push({ t: "+", s }));
  } else {
    const dp = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--) dp[i][j] = xs[i] === ys[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (xs[i] === ys[j]) {
        ops.push({ t: " ", s: xs[i] });
        i++;
        j++;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) ops.push({ t: "-", s: xs[i++] });
      else ops.push({ t: "+", s: ys[j++] });
    }
    while (i < n) ops.push({ t: "-", s: xs[i++] });
    while (j < m) ops.push({ t: "+", s: ys[j++] });
  }
  const all = [
    ...x.slice(Math.max(0, head - context), head).map((s) => ({ t: " " as const, s })),
    ...ops,
    ...x.slice(x.length - tail, x.length - tail + context).map((s) => ({ t: " " as const, s })),
  ];
  // Collapse long unchanged runs inside the changed region.
  const out: string[] = [`--- ${labelA}`, `+++ ${labelB}`, `@@ from line ${Math.max(1, head - context + 1)} @@`];
  let run: string[] = [];
  let seen = false;
  const flush = (last: boolean) => {
    if (!seen) out.push(...run.slice(-context));
    else if (last) out.push(...run.slice(0, context));
    else if (run.length > context * 2 + 1) out.push(...run.slice(0, context), "@@ … @@", ...run.slice(-context));
    else out.push(...run);
    run = [];
  };
  for (const op of all) {
    if (op.t === " ") run.push(` ${op.s}`);
    else {
      flush(false);
      seen = true;
      out.push(`${op.t}${op.s}`);
    }
  }
  flush(true);
  return out.join("\n");
}
