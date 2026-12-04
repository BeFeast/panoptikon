import type { DesiredState, DnsZone, HostOverride, PortForward, Reservation } from "./types";
import { forwardId, hostFqdn, normalizeMac } from "./validate";

export type GatewayResource = "dns_host" | "dns_zone" | "reservation" | "port_forward";

export interface StagedOp {
  id: string;
  resource: GatewayResource;
  action: "create" | "replace" | "delete";
  key?: string;
  original?: unknown;
  value?: unknown;
  label: string;
}

export const RESOURCE_LABEL: Record<GatewayResource, string> = {
  dns_host: "Host override",
  dns_zone: "DNS zone",
  reservation: "DHCP reservation",
  port_forward: "Port forward",
};

// Resource responses and the desired document can serialize the same entry
// with different property order. Arrays retain their order for this check.
function orderedJson(value: unknown) {
  return JSON.stringify(value, (_, item: unknown) => {
    if (item === null || typeof item !== "object" || Array.isArray(item)) return item;
    return Object.fromEntries(Object.entries(item).sort(([left], [right]) => left.localeCompare(right)));
  });
}

function applyTo<T>(list: T[], keyOf: (item: T) => string, op: StagedOp): T[] {
  const value = op.value as T;
  const key = (item: T) => keyOf(item).toLowerCase();
  const oldKey = op.key?.toLowerCase();
  const index = list.findIndex((item) => key(item) === oldKey);
  if (op.action !== "create" && (index === -1 || orderedJson(list[index]) !== orderedJson(op.original))) {
    throw new Error(`${op.label} changed since it was opened. Discard that edit and reload the entry.`);
  }
  if (op.action === "delete") return list.filter((_, i) => i !== index);
  if (list.some((item, i) => i !== index && key(item) === key(value))) {
    throw new Error(`${RESOURCE_LABEL[op.resource]} ${keyOf(value)} already exists.`);
  }
  if (op.action === "create") return [...list, value];
  return list.map((item, i) => i === index ? value : item);
}

export function applyOps(state: DesiredState, ops: StagedOp[]): DesiredState {
  const next = structuredClone(state);
  for (const op of ops) {
    switch (op.resource) {
      case "dns_host":
        next.dns.host_overrides = applyTo<HostOverride>(next.dns.host_overrides, hostFqdn, op);
        break;
      case "dns_zone":
        next.dns.zones = applyTo<DnsZone>(next.dns.zones ?? [], (zone) => zone.name, op);
        break;
      case "reservation":
        if (!next.dhcp) throw new Error("DHCP is disabled on the Gateway.");
        next.dhcp.reservations = applyTo<Reservation>(next.dhcp.reservations, (reservation) => normalizeMac(reservation.mac), op);
        break;
      case "port_forward":
        next.nat.port_forwards = applyTo<PortForward>(next.nat.port_forwards, forwardId, op);
        break;
    }
  }
  return next;
}
