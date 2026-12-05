/**
 * Edits of the Gateway desired state, one per change (one generation).
 * Each builder returns a `GatewayEdit`: title, per-field diff and a
 * `mutate` that applies the edit to a fresh copy of the desired state,
 * refusing when the entry changed since the page read it.
 */
import type { FieldChange } from "@/lib/changes";
import type { GatewayEdit } from "./changes";
import type {
  DesiredState,
  DhcpScope,
  DnsSettings,
  DnsZone,
  DomainOverride,
  HostOverride,
  OutboundMapping,
  PortForward,
  Reservation,
} from "./types";
import { forwardId, hostFqdn, normalizeMac } from "./validate";

// Resource responses and the desired document can serialize the same entry
// with different property order (and omit empty optionals).
function canonical(value: unknown): string {
  return JSON.stringify(value, (_, item: unknown) => {
    if (item === null || typeof item !== "object" || Array.isArray(item)) return item;
    return Object.fromEntries(
      Object.entries(item)
        .filter(([, v]) => v !== null && v !== undefined && !(Array.isArray(v) && v.length === 0) && v !== false)
        .sort(([a], [b]) => a.localeCompare(b)),
    );
  });
}

function item(x: unknown): string {
  if (typeof x !== "object" || x === null) return String(x);
  const o = x as Record<string, unknown>;
  if (typeof o.ip === "string") return o.port ? `${o.ip}:${o.port}` : o.ip; // DNS server
  if (typeof o.domain === "string") return hostFqdn({ host: String(o.host ?? ""), domain: o.domain }); // alias
  return JSON.stringify(o);
}

/** A field value as the diff shows it: lists joined, empty as "—". */
function display(v: unknown): unknown {
  if (Array.isArray(v)) return v.length === 0 ? null : v.map(item).join(", ");
  return v === "" ? null : v;
}

/** Field-by-field diff of one entry (create: before = null). */
export function diffFields(host: string, before: object | null, after: object | null, order?: string[]): FieldChange[] {
  const b = (before ?? {}) as Record<string, unknown>;
  const a = (after ?? {}) as Record<string, unknown>;
  const keys = order ?? [...new Set([...Object.keys(a), ...Object.keys(b)])];
  const out: FieldChange[] = [];
  for (const k of keys) {
    if (k === "from_overlay") continue;
    const bv = display(b[k]);
    const av = display(a[k]);
    if (canonical(bv ?? null) === canonical(av ?? null)) continue;
    if (!before && (av === null || av === undefined || av === false)) continue;
    out.push({ host, field: k, before: before ? (bv ?? null) : null, after: after ? (av ?? null) : null });
  }
  return out;
}

type Action = "create" | "replace" | "delete";

interface ListEdit<T> {
  action: Action;
  title: string;
  label: string;
  get: (s: DesiredState) => T[];
  set: (s: DesiredState, list: T[]) => void;
  keyOf: (item: T) => string;
  original?: T;
  value?: T;
  order?: string[];
  /**
   * Position of `original` in the list, for lists that may hold identical
   * entries (outbound mappings). The entry at that position must still be
   * `original`; never looked up by content.
   */
  index?: number;
  /** Existing repeated keys can be edited in place without creating another copy. */
  allowRepeatedKey?: boolean;
}

function listEdit<T extends object>(e: ListEdit<T>): GatewayEdit {
  const key = (item: T) => e.keyOf(item).toLowerCase();
  const target = e.keyOf((e.value ?? e.original)!);
  return {
    title: e.title,
    target,
    summary: `${e.label} ${target}`,
    fields: diffFields(target, e.action === "create" ? null : e.original!, e.action === "delete" ? null : e.value!, e.order),
    mutate: (state) => {
      const list = [...e.get(state)];
      const index = !e.original ? -1 : e.index !== undefined ? e.index : list.findIndex((item) => key(item) === key(e.original!));
      if (e.action !== "create" && (index === -1 || canonical(list[index]) !== canonical(e.original))) {
        throw new Error(`${e.label} ${e.keyOf(e.original!)} changed on the Gateway since this page read it. Reload and try again.`);
      }
      if (e.action === "delete") {
        list.splice(index, 1);
      } else {
        const newKey = key(e.value!);
        const keepsRepeatedKey = e.allowRepeatedKey && e.action === "replace" && key(e.original!) === newKey;
        if (!keepsRepeatedKey && list.some((item, i) => i !== index && key(item) === newKey)) {
          throw new Error(`${e.label} ${e.keyOf(e.value!)} already exists.`);
        }
        if (e.action === "create") list.push(e.value!);
        else list[index] = e.value!;
      }
      e.set(state, list);
    },
  };
}

const verb = { create: "added", replace: "changed", delete: "removed" } as const;

// ─── DNS ───────────────────────────────────────────────

export function hostOverrideEdit(action: Action, original?: HostOverride, value?: HostOverride): GatewayEdit {
  const v = value ?? original!;
  return listEdit<HostOverride>({
    action,
    original,
    value,
    label: "Host override",
    title: `Host override ${verb[action]}: ${hostFqdn(v)}${action !== "delete" && value ? ` → ${value.ips.join(", ")}` : ""}`,
    get: (s) => s.dns.host_overrides,
    set: (s, list) => (s.dns.host_overrides = list),
    keyOf: hostFqdn,
    order: ["host", "domain", "ips", "aliases", "description"],
  });
}

const ZONE_LABEL: Record<DnsZone["kind"], string> = {
  redirect: "Redirect zone",
  carve_out: "Carve-out",
  single_name: "Single name",
};

export function zoneEdit(action: Action, original?: DnsZone, value?: DnsZone): GatewayEdit {
  const v = value ?? original!;
  return listEdit<DnsZone>({
    action,
    original,
    value,
    label: ZONE_LABEL[v.kind],
    title: `${ZONE_LABEL[v.kind]} ${verb[action]}: ${v.name}${action !== "delete" && v.ips.length ? ` → ${v.ips.join(", ")}` : ""}`,
    get: (s) => s.dns.zones ?? [],
    set: (s, list) => (s.dns.zones = list),
    keyOf: (z) => z.name,
    order: ["name", "kind", "ips", "description"],
  });
}

export function domainOverrideEdit(action: Action, original?: DomainOverride, value?: DomainOverride): GatewayEdit {
  const v = value ?? original!;
  return listEdit<DomainOverride>({
    action,
    original,
    value,
    label: "Domain override",
    title: `Domain override ${verb[action]}: ${v.domain}`,
    get: (s) => s.dns.domain_overrides ?? [],
    set: (s, list) => (s.dns.domain_overrides = list),
    keyOf: (d) => d.domain,
    order: ["domain", "servers", "description"],
  });
}

export const DNS_SETTING_KEYS: (keyof DnsSettings)[] = [
  "upstream_servers",
  "forward_tls_upstream",
  "dnssec",
  "harden_dnssec_stripped",
  "rebind_protection",
  "hide_identity",
  "hide_version",
  "forwarding",
  "register_dhcp",
  "register_dhcp_static",
  "register_system_host",
];

const pickDns = (s: DnsSettings) => Object.fromEntries(DNS_SETTING_KEYS.map((k) => [k, s[k]]));

/** Same resolver settings (the keys the Resolver tab edits). */
export function sameDnsSettings(a: DnsSettings, b: DnsSettings): boolean {
  return canonical(pickDns(a)) === canonical(pickDns(b));
}

/**
 * `original` is the baseline the form was opened with, not the latest
 * fetch: the stale check then refuses a change confirmed meanwhile instead
 * of silently reverting it.
 */
export function dnsSettingsEdit(original: DnsSettings, value: DnsSettings): GatewayEdit {
  const pick = pickDns;
  return {
    title: "Resolver settings changed",
    target: "Resolver",
    summary: "Unbound resolver settings",
    fields: diffFields("Resolver", pick(original), pick(value), DNS_SETTING_KEYS),
    mutate: (state) => {
      if (canonical(pick(state.dns)) !== canonical(pick(original))) {
        throw new Error("Resolver settings changed on the Gateway since this page read them. Reload and try again.");
      }
      Object.assign(state.dns, pick(value));
    },
  };
}

// ─── DHCP ──────────────────────────────────────────────

function reservations(s: DesiredState): Reservation[] {
  if (!s.dhcp) throw new Error("DHCP is disabled on the Gateway.");
  return s.dhcp.reservations;
}

export function reservationEdit(action: Action, original?: Reservation, value?: Reservation): GatewayEdit {
  const v = value ?? original!;
  return listEdit<Reservation>({
    action,
    original,
    value,
    label: "DHCP reservation",
    title: `DHCP reservation ${verb[action]}: ${normalizeMac(v.mac)}${action !== "delete" ? ` → ${v.ip}` : ""}`,
    get: reservations,
    set: (s, list) => (s.dhcp!.reservations = list),
    keyOf: (r) => normalizeMac(r.mac),
    order: ["mac", "ip", "hostname", "description", "default_lease_secs", "max_lease_secs"],
  });
}

export const SCOPE_KEYS: (keyof DhcpScope)[] = ["range_start", "range_end", "default_lease_secs", "max_lease_secs", "gateway", "dns_servers", "domain"];

const pickScope = (s: DhcpScope) => Object.fromEntries(SCOPE_KEYS.map((k) => [k, s[k] ?? null]));

/** Same DHCP pool and options. */
export function sameScope(a: DhcpScope, b: DhcpScope): boolean {
  return canonical(pickScope(a)) === canonical(pickScope(b));
}

/** `original` is the form's baseline (see `dnsSettingsEdit`). */
export function scopeEdit(original: DhcpScope, value: DhcpScope): GatewayEdit {
  const pick = pickScope;
  return {
    title: `DHCP scope changed: ${value.range_start}–${value.range_end}`,
    target: "DHCP scope",
    summary: "DHCP pool and options",
    fields: diffFields("Scope", pick(original), pick(value), SCOPE_KEYS),
    mutate: (state) => {
      if (!state.dhcp) throw new Error("DHCP is disabled on the Gateway.");
      if (canonical(pick(state.dhcp)) !== canonical(pick(original))) {
        throw new Error("The DHCP scope changed on the Gateway since this page read it. Reload and try again.");
      }
      Object.assign(state.dhcp, value);
    },
  };
}

// ─── NAT ───────────────────────────────────────────────

export function forwardEdit(action: Action, original?: PortForward, value?: PortForward): GatewayEdit {
  const v = value ?? original!;
  const proto = v.protocol === "tcp/udp" ? "TCP+UDP" : v.protocol.toUpperCase();
  return listEdit<PortForward>({
    action,
    original,
    value,
    label: "Port forward",
    title: `Port forward ${verb[action]}: ${proto} ${v.external_port} → ${v.target}:${v.target_port}`,
    get: (s) => s.nat.port_forwards,
    set: (s, list) => (s.nat.port_forwards = list),
    keyOf: forwardId,
    order: ["protocol", "external_port", "target", "target_port", "filter", "description"],
  });
}

export function outboundId(m: Pick<OutboundMapping, "source" | "protocol" | "source_port">): string {
  return `${m.source}${m.protocol ? `/${m.protocol}` : ""}${m.source_port ? `:${m.source_port}` : ""}`;
}

/**
 * Outbound mappings may repeat (imported rule order), so an existing row is
 * addressed by its position: `index` with the row's content as `original`,
 * checked against the desired state at plan time.
 */
export function outboundEdit(action: Action, original?: OutboundMapping, value?: OutboundMapping, index?: number): GatewayEdit {
  if (action !== "create" && index === undefined) throw new Error("An outbound mapping is changed by its position.");
  const v = value ?? original!;
  const edit = listEdit<OutboundMapping>({
    action,
    original,
    value,
    index,
    allowRepeatedKey: true,
    label: "Outbound mapping",
    title: `Static-port mapping ${verb[action]}: ${outboundId(v)}`,
    get: (s) => s.nat.outbound_mappings,
    set: (s, list) => (s.nat.outbound_mappings = list),
    keyOf: outboundId,
    order: ["source", "protocol", "source_port", "static_port", "description"],
  });
  return {
    ...edit,
    mutate: (state) => {
      edit.mutate(state);
      // Mappings only take effect in hybrid mode.
      if (state.nat.outbound_mappings.length > 0) state.nat.outbound_mode = "hybrid";
    },
  };
}

// ─── Restore one entry as it was in an earlier generation ───

type EditFn<T> = (action: Action, original?: T, value?: T) => GatewayEdit;

/**
 * The change that puts an entry back as it was in an earlier generation
 * (create, replace or delete), or null when it is unchanged. Restoring is a
 * new change through the banner: a new generation with the confirm window.
 */
export function restoreEdit<T extends object>(fn: EditFn<T>, version: T | null, current: T | null, generation: number): GatewayEdit | null {
  if (canonical(version) === canonical(current)) return null;
  const edit = !version ? fn("delete", current!) : !current ? fn("create", undefined, version) : fn("replace", current, version);
  return { ...edit, title: `Restore from generation ${generation}: ${edit.title}`, summary: `${edit.summary} as in generation ${generation}` };
}
