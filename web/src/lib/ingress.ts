/**
 * Ingress API pieces beyond the host CRUD:
 *   GET  /api/v1/caddy/access-logs?host=&status=&client=&since=&until=&limit=
 *   GET  /api/v1/caddy/access-lists/check?ip=
 *   GET  /api/v1/ingress/cutover               read-only LAN cutover plan
 *   POST /api/v1/ingress/cutover/simulate      dry-run change (never touches DNS)
 */
import { apiGet, apiPost } from "./api";
import type { Change } from "./changes";
import type { CaddyAccessLine } from "./types";

export type StatusClass = "2xx" | "3xx" | "4xx" | "5xx";

export interface AccessLogQuery {
  host?: string;
  status?: StatusClass;
  client?: string;
  /** Unix seconds. */
  since?: number;
  until?: number;
  limit?: number;
}

export interface AccessLogEntry extends CaddyAccessLine {
  /** Proxy host that owns the name; null when no host serves it. */
  host_id: string | null;
}

export interface ClassCounts {
  all: number;
  s2xx: number;
  s3xx: number;
  s4xx: number;
  s5xx: number;
}

export interface AccessLogs {
  listening: boolean;
  target: string | null;
  received_total: number;
  lines: AccessLogEntry[];
  counts: ClassCounts;
  hosts: { id: string; domain: string }[];
}

export function fetchAccessLogs(q: AccessLogQuery): Promise<AccessLogs> {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) {
    if (v !== undefined && v !== null && v !== "") p.set(k, String(v));
  }
  const qs = p.toString();
  return apiGet<AccessLogs>(`/api/v1/caddy/access-logs${qs ? `?${qs}` : ""}`);
}

export type AclVerdict = "allow" | "deny" | "auth";

export interface AclCheck {
  ip: string;
  lists: {
    id: string;
    name: string;
    verdict: AclVerdict;
    reason: string;
    hosts: { id: string; domain: string; enabled: boolean }[];
  }[];
  open_hosts: number;
}

export function checkAccessListIp(ip: string): Promise<AclCheck> {
  return apiGet<AclCheck>(`/api/v1/caddy/access-lists/check?ip=${encodeURIComponent(ip.trim())}`);
}

export type CutoverVerdict = "pass" | "fail" | "broken" | "disabled" | "unchecked";

export interface CutoverPlan {
  caddy_ip: string | null;
  npm_ip: string | null;
  counts: {
    ready: number;
    fail: number;
    broken: number;
    unchecked: number;
    disabled: number;
    npm_only: number;
    npm_disabled: number;
    moving_names: number;
  };
  hosts: { id: string; domain: string; names: string[]; verdict: CutoverVerdict; detail: string | null }[];
  stays_on_npm: {
    name: string;
    host_id: string | null;
    reason: "lane_fail" | "unchecked" | "no_caddy_route" | "dns_record";
    detail: string;
  }[];
  readiness: { key: string; state: "ok" | "warn" | "blocked" | "manual"; label: string; detail: string }[];
  steps: { key: string; label: string; detail: string }[];
  rollback: { key: string; label: string; detail: string }[];
  ttl_note: string;
  dns_diff: string;
  npm_error: string | null;
  manual_only: boolean;
}

export function fetchCutoverPlan(): Promise<CutoverPlan> {
  return apiGet<CutoverPlan>("/api/v1/ingress/cutover", { timeoutMs: 30_000 });
}

export function simulateCutover(): Promise<Change> {
  return apiPost<Change>("/api/v1/ingress/cutover/simulate", {});
}
