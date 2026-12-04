/**
 * Client for the Gateway management API through the Controller proxy.
 *
 * Every path here is a gateway contract path (`gateway/api/openapi.yaml`)
 * prefixed with `/api/v1/gateway`. The Controller forwards method, path,
 * query, body and the `If-Match` header to the gateway, returns the gateway
 * status code, body and the `ETag` / `X-Panoptikon-Generation` headers, and
 * sets `X-Panoptikon-Actor` to the signed-in user itself.
 */

import type {
  ApplyResult,
  DesiredState,
  DhcpScope,
  DnsSettings,
  DnsZone,
  DnsZonesResponse,
  DomainOverride,
  GatewayAccess,
  GatewayError,
  GatewayStatus,
  HostOverride,
  Lease,
  OutboundNat,
  PortForward,
  Reservation,
  TransactionList,
  TransactionOutcome,
} from "./types";

export const GATEWAY_API = "/api/v1/gateway";
const pendingListeners = new Set<(id: string) => void>();

export function subscribeToGatewayPending(listener: (id: string) => void): () => void {
  pendingListeners.add(listener);
  return () => { pendingListeners.delete(listener); };
}

/** The header names a change. Only /transactions supplies decision details. */
export function observeGatewayPending(headers: Headers) {
  const id = headers.get("X-Panoptikon-Pending");
  if (id) pendingListeners.forEach((listener) => listener(id));
}

export class GatewayApiError extends Error {
  status: number;
  code: string;
  details: string[];

  constructor(status: number, body: Partial<GatewayError> | null, fallback: string) {
    super(body?.message || fallback);
    this.name = "GatewayApiError";
    this.status = status;
    this.code = body?.error || (status === 0 ? "network" : `http_${status}`);
    this.details = Array.isArray(body?.details) ? body!.details! : [];
  }
}

export interface GatewayResponse<T> {
  status: number;
  data: T;
  etag: string | null;
  /** Server clock (HTTP `Date`) in epoch seconds, when the response carried one. */
  serverTime: number | null;
}

const TIMEOUT_MS = 30_000;

export async function gwRequest<T>(
  path: string,
  init: { method?: string; body?: unknown; ifMatch?: string | null; query?: Record<string, string | number | undefined> } = {},
): Promise<GatewayResponse<T>> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  const qs = init.query
    ? Object.entries(init.query)
        .filter(([, v]) => v !== undefined)
        .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`)
        .join("&")
    : "";
  const url = `${GATEWAY_API}${path}${qs ? (path.includes("?") ? "&" : "?") + qs : ""}`;
  const headers: Record<string, string> = { Accept: "application/json" };
  if (init.method && init.method !== "GET") headers["Content-Type"] = "application/json";
  if (init.ifMatch) headers["If-Match"] = init.ifMatch;

  let res: Response;
  try {
    res = await fetch(url, {
      method: init.method ?? "GET",
      credentials: "include",
      cache: "no-store",
      headers,
      body: init.body !== undefined ? JSON.stringify(init.body) : undefined,
      signal: controller.signal,
    });
  } catch (e) {
    throw new GatewayApiError(0, null, e instanceof Error ? `Gateway unreachable: ${e.message}` : "Gateway unreachable");
  } finally {
    clearTimeout(timer);
  }

  if (res.ok) observeGatewayPending(res.headers);

  if (res.status === 401) {
    if (typeof window !== "undefined" && !window.location.pathname.startsWith("/login")) {
      window.location.href = "/login";
    }
    throw new GatewayApiError(401, { error: "unauthorized", message: "Session expired" }, "Unauthorized");
  }

  let body: unknown = null;
  const text = await res.text();
  if (text) {
    try {
      body = JSON.parse(text);
    } catch {
      body = null;
    }
  }
  if (!res.ok) {
    throw new GatewayApiError(res.status, body as GatewayError | null, `Gateway API error ${res.status}`);
  }
  const date = res.headers.get("Date");
  const parsed = date ? Date.parse(date) : NaN;
  return {
    status: res.status,
    data: body as T,
    etag: res.headers.get("ETag"),
    serverTime: Number.isFinite(parsed) ? Math.floor(parsed / 1000) : null,
  };
}

/** SWR fetcher for read endpoints: key = contract path (e.g. `/dns/hosts`). */
export async function gwFetcher<T>(path: string): Promise<T> {
  return (await gwRequest<T>(path)).data;
}

// ─── Reads ─────────────────────────────────────────────

export const gwPaths = {
  status: "/status",
  transactions: "/transactions?limit=20",
  desiredState: "/desired-state",
  dnsHosts: "/dns/hosts",
  dnsZones: "/dns/zones",
  domainOverrides: "/dns/domain-overrides",
  dnsSettings: "/dns/settings",
  dhcpScope: "/dhcp/scope",
  dhcpReservations: "/dhcp/reservations",
  dhcpLeases: "/dhcp/leases",
  natForwards: "/nat/forwards",
  natOutbound: "/nat/outbound",
} as const;

export type { DnsSettings, DnsZonesResponse, DhcpScope, Lease, OutboundNat, GatewayStatus };

export async function fetchAccess(): Promise<GatewayAccess> {
  return (await gwRequest<GatewayAccess>("/access")).data;
}

export async function fetchTransactions(): Promise<GatewayResponse<TransactionList>> {
  return gwRequest<TransactionList>(gwPaths.transactions);
}

export async function fetchDesiredState(): Promise<GatewayResponse<DesiredState>> {
  return gwRequest<DesiredState>(gwPaths.desiredState);
}

// ─── Transactions ──────────────────────────────────────

/** Keep the pending transaction the operator reviewed (`DecisionRequest`). */
export async function confirmTransaction(transactionId: string): Promise<TransactionOutcome> {
  return (await gwRequest<TransactionOutcome>("/confirm", { method: "POST", body: { transaction_id: transactionId } })).data;
}

/** Roll back the pending transaction the operator reviewed (`DecisionRequest`). */
export async function rollbackTransaction(transactionId: string): Promise<TransactionOutcome> {
  return (await gwRequest<TransactionOutcome>("/rollback", { method: "POST", body: { transaction_id: transactionId } })).data;
}

export async function putDesiredState(
  state: DesiredState,
  etag: string,
  confirmTimeout: number,
): Promise<ApplyResult> {
  return (
    await gwRequest<ApplyResult>(gwPaths.desiredState, {
      method: "PUT",
      body: state,
      ifMatch: etag,
      query: { confirm_timeout: confirmTimeout },
    })
  ).data;
}

// ─── Fine-grained writes ───────────────────────────────

export type WriteAction = "create" | "replace" | "delete";

export interface ResourceWrite {
  resource: GatewayResource;
  action: WriteAction;
  /** Key of the existing item (replace/delete). */
  key?: string;
  value?: unknown;
}

export type GatewayResource = "dns_host" | "dns_zone" | "domain_override" | "reservation" | "port_forward";

const RESOURCE_PATH: Record<GatewayResource, string> = {
  dns_host: "/dns/hosts",
  dns_zone: "/dns/zones",
  domain_override: "/dns/domain-overrides",
  reservation: "/dhcp/reservations",
  port_forward: "/nat/forwards",
};

export function resourcePath(resource: GatewayResource): string {
  return RESOURCE_PATH[resource];
}

export async function writeResource(w: ResourceWrite, confirmTimeout: number): Promise<ApplyResult> {
  const base = RESOURCE_PATH[w.resource];
  const query = { confirm_timeout: confirmTimeout };
  if (w.action === "create") {
    return (await gwRequest<ApplyResult>(base, { method: "POST", body: w.value, query })).data;
  }
  const path = `${base}/${encodeURIComponent(w.key ?? "")}`;
  if (w.action === "replace") {
    return (await gwRequest<ApplyResult>(path, { method: "PUT", body: w.value, query })).data;
  }
  return (await gwRequest<ApplyResult>(path, { method: "DELETE", query })).data;
}

// Re-exported item types for page modules.
export type { HostOverride, DnsZone, DomainOverride, Reservation, PortForward };
