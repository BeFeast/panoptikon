/**
 * Gateway API client: every call goes through the Controller proxy
 * `/api/v1/gateway/*` (mTLS to the gateway, see server/src/api/gateway.rs).
 */
import { ApiError, apiRequest, type ApiErrorBody } from "@/lib/api";

const prefix = "/api/v1/gateway";
export const PENDING_HEADER = "x-panoptikon-pending";
export const GENERATION_HEADER = "x-panoptikon-generation";

export const gwPaths = {
  access: "/access",
  desiredState: "/desired-state",
  dryRun: "/dry-run",
  changes: "/changes",
  generations: "/generations",
  dnsHosts: "/dns/hosts",
  dnsZones: "/dns/zones",
  dnsDomainOverrides: "/dns/domain-overrides",
  dnsSettings: "/dns/settings",
  dhcpScope: "/dhcp/scope",
  dhcpReservations: "/dhcp/reservations",
  dhcpLeases: "/dhcp/leases",
  natForwards: "/nat/forwards",
  natOutbound: "/nat/outbound",
};

export function changePath(id: string) {
  return `${gwPaths.changes}/${encodeURIComponent(id)}`;
}

/** SWR key of a gateway path (also the Controller URL). */
export const gatewayKey = (path: string) => `${prefix}${path}`;

export interface GatewayResponse<T> {
  data: T;
  headers: Headers;
  /** Change awaiting a decision on the gateway (X-Panoptikon-Pending). */
  pending: string | null;
  /** Generation the response represents (X-Panoptikon-Generation). */
  generation: number | null;
}

export async function gatewayRequest<T>(path: string, options?: RequestInit): Promise<GatewayResponse<T>> {
  const response = await apiRequest<T>(gatewayKey(path), {
    ...options,
    cache: "no-store",
    timeoutMs: options?.method === "POST" ? 95_000 : 15_000,
    requireJson: true,
  });
  const gen = Number(response.headers.get(GENERATION_HEADER));
  return {
    ...response,
    pending: response.headers.get(PENDING_HEADER),
    generation: Number.isFinite(gen) && gen > 0 ? gen : null,
  };
}

export async function gwFetcher<T>(path: string): Promise<T> {
  return (await gatewayRequest<T>(path)).data;
}

export function newRequestKey() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function describeError(error: unknown): ApiErrorBody {
  return error instanceof ApiError
    ? error.body
    : { code: "request_failed", message: error instanceof Error ? error.message : String(error), details: [] };
}

export function errorMessage(error: unknown): string {
  const body = describeError(error);
  return [body.message, ...body.details].filter(Boolean).join(" ");
}
