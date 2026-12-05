/**
 * Catalog writes.
 *
 * - Owner, tags, notes, name and "known" live in the Controller: a direct
 *   PATCH, no confirm window.
 * - Reservations and DNS names live on the Gateway: planned here as a
 *   desired-state edit, applied through `GatewayApplyDialog` and confirmed
 *   in the shared banner (5 min).
 */
import { apiPatch, apiPost } from "@/lib/api";
import { hostIpv4Problem, hostLabel, leaseConflictWarnings, normMac, type CatalogDevice } from "@/lib/catalog";
import { fqdnOf, planGatewayChange, readGwLeasesForReview, type GatewayPlan } from "@/lib/gateway-client";
import type { Device } from "@/lib/types";

export interface CatalogFields {
  name?: string;
  owner?: string;
  tags?: string[];
  /** Tags to add, remove and their order, applied to the stored value (keeps tags others added meanwhile). */
  tagDiff?: TagDiff;
  notes?: string;
  known?: boolean;
  location?: string;
}

function patchBody(f: CatalogFields): Record<string, unknown> {
  const body: Record<string, unknown> = {};
  if (f.name !== undefined) body.custom_name = f.name.trim();
  if (f.owner !== undefined) body.owner = f.owner.trim();
  if (f.tags !== undefined) body.tags = f.tags.join(",");
  if (f.tagDiff?.add.length) body.tags_add = f.tagDiff.add;
  if (f.tagDiff?.remove.length) body.tags_remove = f.tagDiff.remove;
  if (f.tagDiff?.order.length) body.tags_order = f.tagDiff.order;
  if (f.notes !== undefined) body.notes = f.notes.trim();
  if (f.location !== undefined) body.location = f.location.trim();
  if (f.known !== undefined) body.is_known = f.known;
  return body;
}

/** The Controller id of a catalog row, creating the Controller record from the Gateway data if needed. */
export async function ensureDevice(d: CatalogDevice): Promise<string> {
  if (d.deviceId) return d.deviceId;
  if (!d.mac) throw new Error("This entry has no MAC address. Add it as a device first.");
  const created = await apiPost<Device>("/api/v1/devices", {
    mac: d.mac,
    hostname: d.names.lease ?? d.names.reservation ?? undefined,
    ip: d.ip ?? undefined,
  });
  return created.id;
}

export async function saveCatalogFields(d: CatalogDevice, fields: CatalogFields): Promise<string> {
  const id = await ensureDevice(d);
  await patchCatalogFields(id, fields);
  return id;
}

export async function patchCatalogFields(id: string, fields: CatalogFields): Promise<void> {
  await apiPatch<void>(`/api/v1/devices/${encodeURIComponent(id)}`, patchBody(fields));
}

export async function addCatalogTag(id: string, tag: string): Promise<void> {
  await apiPost<void>(`/api/v1/devices/${encodeURIComponent(id)}/tags`, { tag });
}

export interface TagDiff {
  add: string[];
  remove: string[];
  /** The full edited list when anything changed (a reorder included), so the order is kept. */
  order: string[];
}

/** The tags added, removed and reordered relative to what the form started from. */
export function tagDiff(before: string[], after: string[]): TagDiff {
  const changed = before.join(",") !== after.join(",");
  return {
    add: after.filter((t) => !before.includes(t)),
    remove: before.filter((t) => !after.includes(t)),
    order: changed ? after : [],
  };
}

export interface NewDevice {
  name: string;
  mac: string;
  ip: string;
  owner: string;
  tags: string[];
  notes: string;
}

/** Create a Controller record (known) for a device added by hand. */
export async function createCatalogDevice(n: NewDevice): Promise<string> {
  const created = await apiPost<Device>("/api/v1/devices", {
    mac: normMac(n.mac),
    name: n.name.trim() || undefined,
    custom_name: n.name.trim() || undefined,
    hostname: hostLabel(n.name) || undefined,
    ip: n.ip.trim() || undefined,
    owner: n.owner.trim() || undefined,
    tags: n.tags.join(",") || undefined,
    notes: n.notes.trim() || undefined,
  });
  await apiPatch<void>(`/api/v1/devices/${encodeURIComponent(created.id)}`, { is_known: true });
  return created.id;
}

export interface NetworkRequest {
  /** DHCP reservation MAC → IP with this hostname. */
  reserve?: { mac: string; ip: string; hostname: string };
  /** DNS host override `label.domain` → ip. `domain` empty = the Gateway's system domain. */
  dns?: { label: string; domain: string; ip: string; mac: string | null };
  /** Catalog key(s) and a display name for the banner. */
  key: string;
  deviceName: string;
}

/** Plan a reservation and/or DNS name as one Gateway generation. */
export async function planNetworkChange(req: NetworkRequest): Promise<GatewayPlan> {
  const fields: GatewayPlan["meta"]["fields"] = [];
  let fqdn = "";
  // A DNS address reserved for another MAC in the desired state (that client may be offline, so no lease shows it).
  const reservedFor: string[] = [];
  const plan = await planGatewayChange(
    { title: "", summary: "", target: req.deviceName, fields, keys: [req.key] },
    (state) => {
      // The LAN network and broadcast addresses are known only from the desired state.
      for (const ip of [req.reserve?.ip, req.dns?.ip]) {
        const problem = ip ? hostIpv4Problem(ip, state.lan) : null;
        if (problem) throw new Error(problem);
      }
      if (req.reserve) {
        if (!state.dhcp) throw new Error("DHCP is not enabled on the Gateway.");
        const mac = normMac(req.reserve.mac)!;
        const clash = state.dhcp.reservations.find((r) => normMac(r.mac) === mac || r.ip === req.reserve!.ip);
        if (clash) {
          throw new Error(
            normMac(clash.mac) === mac
              ? `${mac} already has a reservation (${clash.ip}).`
              : `${clash.ip} is already reserved for ${clash.hostname ?? clash.mac}.`,
          );
        }
        state.dhcp.reservations.push({
          mac,
          ip: req.reserve.ip,
          hostname: req.reserve.hostname || null,
          description: "device catalog",
          default_lease_secs: null,
          max_lease_secs: null,
        });
        fields.push({ host: req.deviceName, field: "DHCP reservation", before: null, after: `${mac} → ${req.reserve.ip}` });
        if (req.reserve.hostname) fields.push({ host: req.deviceName, field: "DHCP hostname", before: null, after: req.reserve.hostname });
      }
      if (req.dns) {
        const domain = req.dns.domain.trim().replace(/^\.+|\.+$/g, "") || state.system?.domain || "";
        if (!domain) throw new Error("No DNS domain: enter one.");
        const entry = { host: req.dns.label, domain, ips: [req.dns.ip], description: `device catalog: ${req.deviceName}`, aliases: [] };
        fqdn = fqdnOf(entry);
        if (state.dns.host_overrides.some((h) => fqdnOf(h) === fqdn)) throw new Error(`${fqdn} already exists.`);
        state.dns.host_overrides.push(entry);
        const owner = normMac(req.dns.mac);
        for (const r of state.dhcp?.reservations ?? []) {
          if (r.ip === req.dns.ip && normMac(r.mac) !== owner) {
            reservedFor.push(`${r.ip} is reserved for MAC ${normMac(r.mac) ?? r.mac}${r.hostname ? ` (${r.hostname})` : ""}.`);
          }
        }
        fields.push({ host: req.deviceName, field: "DNS host override", before: null, after: `${fqdn} A ${req.dns.ip}` });
      }
    },
  );
  const parts = [req.reserve && `Reserve ${req.reserve.ip}`, req.dns && `DNS name ${fqdn}`].filter(Boolean) as string[];
  plan.meta.title = `${parts.join(" + ")} for ${req.deviceName}`;
  plan.meta.summary = [req.reserve && "DHCP reservation (dnsmasq)", req.dns && "host override (unbound)"].filter(Boolean).join(" + ");
  const addresses = [...new Set([req.reserve?.ip, req.dns?.ip].filter((ip): ip is string => !!ip))];
  const mac = normMac(req.reserve?.mac ?? req.dns?.mac);
  const leases = await readGwLeasesForReview();
  const warnings = [...reservedFor, ...(leases ? leaseConflictWarnings(leases, addresses, mac) : [])];
  return { ...plan, leaseReview: { addresses, mac, warnings, reservedFor, leasesUnreadable: !leases } };
}
