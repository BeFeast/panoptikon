/**
 * Gateway data for the device catalog, through the Controller proxy
 * (`/api/v1/gateway/*`, transport in `@/lib/gateway-ops`).
 *
 * Reads: DHCP leases and reservations, DNS host overrides, port forwards.
 * Writes: `planGatewayChange` reads the confirmed desired state (strong
 * ETag), applies an edit to a copy and dry-runs it; `GatewayApplyDialog`
 * then submits it with `submitGatewayChange` (If-Match + Idempotency-Key)
 * and the shared banner tracks the 5-minute confirm.
 */
import { checkGatewayState, GatewayApiError, gatewayCall, gatewayGet, newGatewayIdempotencyKey, type DryRunResult } from "./gateway-ops";
import type { FieldChange } from "./changes";

export interface GwLease {
  ip: string;
  mac: string;
  hostname: string | null;
  client_id?: string | null;
  /** Epoch seconds; 0 = infinite. */
  expires: number;
  online: boolean;
  reserved: boolean;
}

export interface GwReservation {
  mac: string;
  ip: string;
  hostname?: string | null;
  description?: string | null;
  default_lease_secs?: number | null;
  max_lease_secs?: number | null;
  from_overlay?: boolean;
}

export interface GwHostOverride {
  host: string;
  domain: string;
  ips: string[];
  description?: string | null;
  aliases?: { host: string; domain: string; description?: string | null }[];
}

export interface GwPortForward {
  protocol: "tcp" | "udp" | "tcp/udp";
  external_port: number;
  target: string;
  target_port: number;
  description?: string | null;
}

/** Desired state, schema 1. Only the parts the catalog edits are typed. */
export interface GwDesiredState {
  system?: { hostname: string; domain: string };
  lan?: { address: string; prefix: number } & Record<string, unknown>;
  dhcp: ({ reservations: GwReservation[] } & Record<string, unknown>) | null;
  dns: { host_overrides: GwHostOverride[] } & Record<string, unknown>;
  [key: string]: unknown;
}

export type GwDryRun = DryRunResult;

/** The Gateway is not set up or not reachable (the catalog shows Controller data only). */
export function isGatewayUnavailable(e: unknown): boolean {
  return (
    e instanceof GatewayApiError &&
    (e.status === 502 || e.status === 503 || e.status === 504 || e.code.startsWith("gateway_"))
  );
}

export const fetchGwLeases = () => gatewayGet<{ leases: GwLease[] }>("/dhcp/leases").then((r) => {
  // An empty body is "unknown", not "no leases": callers must not read it as a clean check.
  if (!Array.isArray(r?.leases)) throw new GatewayApiError(502, "leases_unreadable", "The Gateway returned no lease list.");
  return r.leases;
});

/** Leases for a conflict check; null when they could not be read (the check is then skipped, with a warning). */
export async function readGwLeasesForReview(): Promise<GwLease[] | null> {
  try {
    return await fetchGwLeases();
  } catch {
    return null;
  }
}
export const fetchGwReservations = () => gatewayGet<GwReservation[]>("/dhcp/reservations").then((r) => r ?? []);
export const fetchGwHosts = () => gatewayGet<GwHostOverride[]>("/dns/hosts").then((r) => r ?? []);
export const fetchGwForwards = () => gatewayGet<GwPortForward[]>("/nat/forwards").then((r) => r ?? []);

export function fqdnOf(h: Pick<GwHostOverride, "host" | "domain">): string {
  return h.host ? `${h.host}.${h.domain}` : h.domain;
}

/** What the operator is asked to apply: shown in the Apply dialog and the banner. */
export interface GatewayChangeMeta {
  title: string;
  summary: string;
  target: string;
  fields: FieldChange[];
  /** Device keys (catalog ids) the change is about. */
  keys: string[];
}

export interface GatewayLeaseReview {
  addresses: string[];
  mac: string | null;
  warnings: string[];
  /** Conflicts with DHCP reservations of the planned desired state; they stay while leases are re-read. */
  reservedFor?: string[];
  /** The lease list could not be read, so conflicts are unknown. A UI warning only, never a block. */
  leasesUnreadable?: boolean;
}

export interface GatewayPlan {
  idempotencyKey: string;
  leaseReview?: GatewayLeaseReview;
  recheck?: () => Promise<GatewayPlan>;
  meta: GatewayChangeMeta;
  etag: string;
  state: GwDesiredState;
  dryRun: GwDryRun;
}

/** Read the confirmed state, apply `edit` to a copy and dry-run it. */
export async function planGatewayChange(
  meta: GatewayChangeMeta,
  edit: (state: GwDesiredState) => void,
): Promise<GatewayPlan> {
  const { data, etag } = await gatewayCall<GwDesiredState>("/desired-state");
  if (!etag) throw new GatewayApiError(500, "no_etag", "The Gateway did not return an ETag for the desired state.");
  const state = structuredClone(data);
  edit(state);
  const dryRun = await checkGatewayState(state, etag);
  return { meta, etag, state, dryRun, idempotencyKey: newGatewayIdempotencyKey() };
}
