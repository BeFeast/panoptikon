/**
 * Staged edits (pfSense "Apply changes" style): several edits are kept in
 * the browser and sent at once as one `PUT /desired-state` with `If-Match`.
 *
 * Ops are semantic (upsert/delete by key), so they are applied to the
 * freshest desired state at Apply time.
 */

import type { GatewayResource } from "./api";
import type { DesiredState, DnsZone, DomainOverride, HostOverride, PortForward, Reservation } from "./types";
import { forwardId, hostFqdn, normalizeMac } from "./validate";

export interface StagedOp {
  id: string;
  resource: GatewayResource;
  action: "create" | "replace" | "delete";
  /** Existing item key for replace/delete. */
  key?: string;
  value?: unknown;
  label: string;
}

export const RESOURCE_LABEL: Record<GatewayResource, string> = {
  dns_host: "Host override",
  dns_zone: "DNS zone",
  domain_override: "Domain override",
  reservation: "DHCP reservation",
  port_forward: "Port forward",
};

type Keyed<T> = { list: T[]; key: (item: T) => string };

function upsert<T>(k: Keyed<T>, op: StagedOp): T[] {
  const value = op.value as T;
  const newKey = k.key(value).toLowerCase();
  const oldKey = op.key?.toLowerCase();
  const rest = k.list.filter((item) => {
    const ik = k.key(item).toLowerCase();
    return ik !== newKey && ik !== oldKey;
  });
  return [...rest, value];
}

function remove<T>(k: Keyed<T>, key: string): T[] {
  const lk = key.toLowerCase();
  return k.list.filter((item) => k.key(item).toLowerCase() !== lk);
}

function applyTo<T>(list: T[], key: (item: T) => string, op: StagedOp): T[] {
  const k = { list, key };
  if (op.action === "delete") return remove(k, op.key ?? "");
  if (op.action === "create" && list.some((i) => key(i).toLowerCase() === key(op.value as T).toLowerCase())) {
    throw new Error(`${RESOURCE_LABEL[op.resource]} ${key(op.value as T)} already exists`);
  }
  return upsert(k, op);
}

export function applyOps(state: DesiredState, ops: StagedOp[]): DesiredState {
  const next: DesiredState = structuredClone(state);
  for (const op of ops) {
    switch (op.resource) {
      case "dns_host":
        next.dns.host_overrides = applyTo<HostOverride>(next.dns.host_overrides, hostFqdn, op);
        break;
      case "dns_zone":
        next.dns.zones = applyTo<DnsZone>(next.dns.zones ?? [], (z) => z.name, op);
        break;
      case "domain_override":
        next.dns.domain_overrides = applyTo<DomainOverride>(next.dns.domain_overrides ?? [], (d) => d.domain, op);
        break;
      case "reservation":
        if (!next.dhcp) throw new Error("DHCP is not enabled on the gateway");
        next.dhcp.reservations = applyTo<Reservation>(next.dhcp.reservations, (r) => normalizeMac(r.mac), {
          ...op,
          key: op.key ? normalizeMac(op.key) : op.key,
        });
        break;
      case "port_forward":
        next.nat.port_forwards = applyTo<PortForward>(next.nat.port_forwards, forwardId, op);
        break;
    }
  }
  return next;
}

export function newOpId(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}
