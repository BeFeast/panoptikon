/** Labels and routes shared by the Gateway screens. */
import type { DnsZone, PortForward } from "./types";
import { forwardId, normalizeMac } from "./validate";

export const KIND_LABEL: Record<DnsZone["kind"], string> = {
  redirect: "Redirect zone",
  carve_out: "Carve-out",
  single_name: "Single name",
};

export const KIND_TONE = { redirect: "violet", carve_out: "mute", single_name: "info" } as const;

export const KIND_HELP: Record<DnsZone["kind"], string> = {
  redirect: "The zone and every name below it answer the zone address in the LAN (a whole domain to an ingress proxy).",
  carve_out: "A hole in a redirect zone: this name resolves on its own (its address when given, the public answer otherwise).",
  single_name: "Only this exact name answers the address; other names below it resolve normally.",
};

export const recordHref = (kind: "host" | "zone" | "domain", name: string) =>
  `/gateway/dns/record/?kind=${kind}&name=${encodeURIComponent(name)}`;

export const reservationHref = (mac: string) => `/gateway/dhcp/reservation/?mac=${encodeURIComponent(normalizeMac(mac))}`;

export const forwardHref = (f: Pick<PortForward, "protocol" | "external_port">) =>
  `/gateway/port-forwards/rule/?id=${encodeURIComponent(forwardId(f))}`;

export const protocolLabel = (p: PortForward["protocol"] | null | undefined) =>
  !p ? "any" : p === "tcp/udp" ? "TCP+UDP" : p.toUpperCase();

/** Time left on a lease (epoch seconds; 0 = infinite). */
export function leaseLeft(expires: number): string {
  if (expires === 0) return "infinite";
  const s = Math.round(expires - Date.now() / 1000);
  if (s <= 0) return "expired";
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h ? `${h}h ${m}m` : `${m}m ${s % 60}s`;
}
