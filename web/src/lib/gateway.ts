/**
 * Panoptikon Gateway client.
 *
 * The web UI never talks to the gateway directly: every call goes to the
 * Controller proxy under `/api/v1/gateway/...`, which forwards it over mTLS
 * to `panoptikon-gw serve` with the same path, query, body and the
 * `If-Match` / `ETag` / `X-Panoptikon-Generation` headers. Types mirror
 * `gateway/api/openapi.yaml`.
 */

const API_BASE = process.env.NEXT_PUBLIC_API_URL || "";
export const GATEWAY_BASE = `${API_BASE}/api/v1/gateway`;
const DEFAULT_TIMEOUT_MS = 20_000;

// ─── Types (openapi.yaml components/schemas) ─────────────────────────────

export interface GatewayErrorBody {
  error: string;
  message: string;
  details?: string[];
}

export class GatewayError extends Error {
  status: number;
  code: string;
  details: string[];
  constructor(status: number, code: string, message: string, details: string[] = []) {
    super(message);
    this.name = "GatewayError";
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

export interface PendingTransaction {
  id: string;
  generation: number;
  created: number;
  deadline: number;
  by: string;
  actor?: string | null;
  source: "api" | "cli" | "restore";
}

export interface ApplyResult {
  status: "pending" | "no_change" | "unchanged";
  generation: number;
  etag: string;
  transaction?: PendingTransaction | null;
  state_diff: string;
  files_changed: string[];
  rendered_diff?: string;
  warnings: string[];
}

export interface TransactionOutcome {
  transaction_id: string;
  generation: number;
  status: "confirmed" | "rolled_back";
  message?: string;
}

export interface GenerationRecord {
  generation: number;
  created: number;
  by: string;
  actor?: string | null;
  source: "api" | "cli" | "restore";
  restored_from?: number | null;
  transaction_id?: string | null;
  deadline?: number | null;
  status: "pending" | "confirmed" | "no_change" | "rolled_back" | "failed";
  current: boolean;
  etag?: string;
  summary?: string;
}

export interface TransactionList {
  current_generation: number | null;
  etag?: string | null;
  pending?: PendingTransaction | null;
  generations: GenerationRecord[];
}

/** Content of `/var/lib/panoptikon-gw/wan-monitor.json` (see `WanMonitor`). */
export interface WanMonitor {
  state?: "up" | "degraded" | "down" | "unknown" | string;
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
  time: number;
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
  generation: { current?: number | null; etag?: string | null };
  pending?: PendingTransaction | null;
}

export interface UnitRun {
  unit: string;
  active_state?: string | null;
  result?: string | null;
  exit_status?: number | null;
  last_start?: string | null;
  last_exit?: string | null;
}

export interface DdnsRecordStatus {
  name: string;
  provider: string;
  proxied: boolean;
  ttl: number;
  resolved?: string | null;
  in_sync?: boolean | null;
}

export interface DdnsStatus {
  wan_ipv4: string | null;
  records: DdnsRecordStatus[];
  runs: UnitRun[];
}

export interface CommandResult {
  command: string[];
  exit_code: number | null;
  timed_out: boolean;
  output: string;
}

export interface LogLine {
  time_us: number;
  unit?: string | null;
  priority?: number | null;
  message: string;
}

export interface LogsResponse {
  unit: string;
  lines: LogLine[];
}

export interface ArpEntry {
  ip: string;
  mac: string;
  device: string;
  complete: boolean;
}

export interface Talker {
  ip: string;
  connections: number;
}

export interface Conntrack {
  count: number;
  max: number;
  by_protocol?: Record<string, number>;
  by_state?: Record<string, number>;
  top_sources?: Talker[];
  top_destinations?: Talker[];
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
  protocol: "tcp" | "udp" | "tcp/udp";
  external_port: number;
  target: string;
  target_port: number;
  description?: string | null;
}

/** `nft -j list ruleset` output (libnftables JSON). */
export interface NftRuleset {
  nftables: Record<string, unknown>[];
}

/** Desired state is shown and exported as opaque JSON by these pages. */
export type DesiredState = Record<string, unknown>;

// ─── Constants from the contract ─────────────────────────────────────────

/** `GET /logs` `unit` enum. */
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

/** `POST /services/{name}/restart` `name` enum. */
export const RESTARTABLE_SERVICES = [
  "unbound",
  "dnsmasq",
  "chrony",
  "ppp@wan",
  "systemd-resolved",
] as const;
export type RestartableService = (typeof RESTARTABLE_SERVICES)[number];

export const DNS_TYPES = ["A", "AAAA", "CNAME", "MX", "NS", "PTR", "SOA", "TXT"] as const;

// ─── Transport ───────────────────────────────────────────────────────────

interface GatewayRequestInit {
  method?: string;
  body?: unknown;
  headers?: Record<string, string>;
  timeoutMs?: number;
}

export interface GatewayResponse<T> {
  status: number;
  data: T;
  etag: string | null;
}

export async function gatewayRequest<T>(
  path: string,
  init: GatewayRequestInit = {},
): Promise<GatewayResponse<T>> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), init.timeoutMs ?? DEFAULT_TIMEOUT_MS);
  try {
    const res = await fetch(`${GATEWAY_BASE}${path}`, {
      method: init.method ?? "GET",
      credentials: "include",
      cache: "no-store",
      signal: controller.signal,
      headers: {
        ...(init.body !== undefined ? { "Content-Type": "application/json" } : {}),
        ...(init.headers ?? {}),
      },
      body: init.body !== undefined ? JSON.stringify(init.body) : undefined,
    });
    if (res.status === 401) {
      if (typeof window !== "undefined" && !window.location.pathname.startsWith("/login")) {
        window.location.href = "/login";
      }
      throw new GatewayError(401, "unauthorized", "Unauthorized");
    }
    const text = await res.text();
    let json: unknown = null;
    if (text) {
      try {
        json = JSON.parse(text);
      } catch {
        json = null;
      }
    }
    if (!res.ok) {
      const body = (json ?? {}) as Partial<GatewayErrorBody>;
      throw new GatewayError(
        res.status,
        body.error ?? `http_${res.status}`,
        body.message ?? (res.statusText || `Gateway request failed (${res.status})`),
        Array.isArray(body.details) ? body.details : [],
      );
    }
    return { status: res.status, data: json as T, etag: res.headers.get("etag") };
  } catch (e) {
    if (e instanceof DOMException && e.name === "AbortError") {
      throw new GatewayError(504, "timeout", "The gateway did not answer in time");
    }
    throw e;
  } finally {
    clearTimeout(timer);
  }
}

async function get<T>(path: string, timeoutMs?: number): Promise<T> {
  return (await gatewayRequest<T>(path, { timeoutMs })).data;
}

async function post<T>(path: string, body?: unknown, headers?: Record<string, string>, timeoutMs?: number) {
  return gatewayRequest<T>(path, { method: "POST", body, headers, timeoutMs });
}

/**
 * Operator-facing text for gateway error codes whose raw message would not
 * say what happened or what to do next.
 */
const ERROR_TEXT: Record<string, string> = {
  local_transaction:
    "This change was started with the CLI on the gateway; confirm or roll it back there (panoptikon-gw confirm / rollback).",
  transaction_mismatch: "Another change is pending now; review it before deciding.",
  transaction_decided: "This change was already confirmed or rolled back.",
  no_pending_transaction: "No change is pending any more (decided or rolled back at its deadline).",
  store_write_failed:
    "The gateway could not record the change and has already rolled it back; nothing changed.",
  transaction_pending: "Another change waits for confirmation; keep or roll it back first.",
  etag_mismatch: "The configuration changed meanwhile; reload and check it before retrying.",
  gateway_not_configured: "The gateway API is not configured in Panoptikon settings.",
  gateway_unreachable: "The Controller cannot reach the gateway API.",
};

/** Human readable message of any error thrown by this module. */
export function gatewayErrorMessage(e: unknown): string {
  if (e instanceof GatewayError) {
    const friendly = ERROR_TEXT[e.code];
    if (friendly) return friendly;
    const details = e.details.length ? ` (${e.details.join("; ")})` : "";
    return `${e.message}${details}`;
  }
  return e instanceof Error ? e.message : String(e);
}

export function isGatewayError(e: unknown, code: string): e is GatewayError {
  return e instanceof GatewayError && e.code === code;
}

/**
 * The WAN monitor alert command comes back as `<redacted>` in every state,
 * generation and diff; the UI never shows it (export keeps it, so a
 * re-applied export keeps the stored value).
 */
export const REDACTED = "<redacted>";

export function withoutRedacted<T>(state: T): T {
  const copy = JSON.parse(JSON.stringify(state ?? null));
  const wm = copy?.host?.wan_monitor;
  if (wm && typeof wm === "object" && "alert_command" in wm) delete wm.alert_command;
  return copy;
}

/** Drop diff/summary lines that mention the redacted alert command. */
export function hideRedactedLines(text: string | null | undefined): string {
  if (!text) return "";
  return text
    .split("\n")
    .filter((l) => !l.includes("alert_command") && !l.includes(REDACTED))
    .join("\n");
}

// ─── Endpoints ───────────────────────────────────────────────────────────

export const fetchGatewayStatus = () => get<GatewayStatus>("/status");
export const fetchGatewayDdns = () => get<DdnsStatus>("/ddns");
export const forceGatewayDdnsUpdate = async () =>
  (await post<CommandResult>("/ddns/update", undefined, undefined, 60_000)).data;

export const fetchGatewayRuleset = () => get<{ ruleset: NftRuleset }>("/firewall/ruleset");
export const fetchGatewayPortForwards = () => get<PortForward[]>("/nat/forwards");

export const fetchGatewayTransactions = (limit = 100) =>
  get<TransactionList>(`/transactions?limit=${limit}`);
export const fetchGatewayGeneration = (generation: number) =>
  get<{ generation: GenerationRecord; state: DesiredState }>(`/generations/${generation}`);
export const fetchGatewayDesiredState = () => gatewayRequest<DesiredState>("/desired-state");

export async function restoreGatewayGeneration(
  generation: number,
  etag: string,
  confirmTimeout = 300,
): Promise<GatewayResponse<ApplyResult>> {
  return post<ApplyResult>(
    `/generations/${generation}/restore?confirm_timeout=${confirmTimeout}`,
    undefined,
    { "If-Match": etag },
    60_000,
  );
}

/** Keep the pending transaction the operator reviewed (`PendingTransaction.id`). */
export const confirmGatewayTransaction = async (transactionId: string) =>
  (await post<TransactionOutcome>("/confirm", { transaction_id: transactionId }, undefined, 30_000)).data;
/** Roll back the pending transaction the operator reviewed. */
export const rollbackGatewayTransaction = async (transactionId: string) =>
  (await post<TransactionOutcome>("/rollback", { transaction_id: transactionId }, undefined, 60_000)).data;

export function fetchGatewayLogs(unit: LogUnit, lines: number, since?: string) {
  const q = new URLSearchParams({ unit, lines: String(lines) });
  if (since) q.set("since", since);
  return get<LogsResponse>(`/logs?${q.toString()}`);
}

export const fetchGatewayArp = () => get<{ entries: ArpEntry[] }>("/arp");
export const fetchGatewayConntrack = (top = 10) => get<Conntrack>(`/conntrack?top=${top}`);

export const runGatewayPing = async (host: string, count: number) =>
  (await post<CommandResult>("/diag/ping", { host, count }, undefined, 30_000)).data;
export const runGatewayTraceroute = async (host: string, maxHops: number) =>
  (await post<CommandResult>("/diag/traceroute", { host, max_hops: maxHops }, undefined, 75_000)).data;
export const runGatewayDnsLookup = async (name: string, type: string, server: string) =>
  (await post<DnsAnswer>("/diag/dns", { name, type, server: server || "local" }, undefined, 15_000)).data;

export const restartGatewayService = async (name: RestartableService) =>
  (await post<CommandResult>(`/services/${encodeURIComponent(name)}/restart`, undefined, undefined, 60_000)).data;
