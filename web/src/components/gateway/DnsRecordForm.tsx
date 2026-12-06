"use client";

/**
 * One form for every DNS kind: host override, redirect zone, carve-out,
 * single name and domain override. Used by "Add DNS record" and by the
 * Edit tab of a record. A host override inside a redirect zone never
 * answers: the form warns and offers to turn it into a carve-out with the
 * same address in one click.
 */

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { Info } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useChange } from "@/components/changes";
import { useGateway } from "./GatewayUi";
import { Field, GatewayChangeForm, Segmented, type LocalCheck } from "./GatewayChangeForm";
import { domainOverrideEdit, hostOverrideEdit, zoneEdit } from "@/lib/gateway/edits";
import { basedOn, type DesiredSnapshot } from "@/lib/gateway/changes";
import { KIND_HELP, gwPaths, recordHref } from "@/lib/gateway/labels";
import type { DesiredState, DnsZone, DomainOverride, HostAlias, HostOverride, Reservation } from "@/lib/gateway/types";
import {
  coveringCarveOut,
  dnsZoneIdError,
  hostFqdn,
  inSubnet,
  inZone,
  isDomainName,
  isIPv4,
  isIPv6,
  redirectParent,
  splitList,
  validateDomainOverride,
} from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

export type DnsKind = "host" | DnsZone["kind"] | "domain";

export const DNS_KIND_LABEL: Record<DnsKind, string> = {
  host: "Host override",
  redirect: "Redirect zone",
  carve_out: "Carve-out",
  single_name: "Single name",
  domain: "Domain override",
};

const KIND_HINT: Record<DnsKind, string> = {
  host: "One name answers with its own address. Aliases answer the same address.",
  domain: "Queries for this domain and below go to other DNS servers (e.g. a VPN resolver).",
  ...KIND_HELP,
};

export type DnsOriginal =
  | { kind: "host"; entry: HostOverride }
  | { kind: "zone"; entry: DnsZone }
  | { kind: "domain"; entry: DomainOverride };

interface Draft {
  kind: DnsKind;
  name: string;
  address: string;
  aliases: string;
  description: string;
}

function draftOf(o: DnsOriginal | null, kind: DnsKind): Draft {
  if (!o) return { kind, name: "", address: "", aliases: "", description: "" };
  if (o.kind === "host") {
    return {
      kind: "host",
      name: hostFqdn(o.entry),
      address: o.entry.ips.join(", "),
      aliases: (o.entry.aliases ?? []).map(hostFqdn).join(", "),
      description: o.entry.description ?? "",
    };
  }
  if (o.kind === "zone") return { kind: o.entry.kind, name: o.entry.name, address: o.entry.ips.join(", "), aliases: "", description: o.entry.description ?? "" };
  return {
    kind: "domain",
    name: o.entry.domain,
    address: o.entry.servers.map((s) => (s.port ? `${s.ip}:${s.port}` : s.ip)).join(", "),
    aliases: "",
    description: o.entry.description ?? "",
  };
}

const norm = (s: string) => s.trim().toLowerCase().replace(/\.$/, "");

/** Split an FQDN into host + domain, keeping the original split when the name is unchanged. */
function splitName(fqdn: string, keep?: { host: string; domain: string }): { host: string; domain: string } {
  if (keep && norm(hostFqdn(keep)) === norm(fqdn)) return { host: keep.host, domain: keep.domain };
  const n = norm(fqdn);
  const dot = n.indexOf(".");
  return dot === -1 ? { host: "", domain: n } : { host: n.slice(0, dot), domain: n.slice(dot + 1) };
}

export function DnsRecordForm({
  original,
  initialKind = "host",
  prefill,
  view,
}: {
  original: DnsOriginal | null;
  /** The snapshot `original` was read from (see `basedOn`). */
  view?: DesiredSnapshot | null;
  initialKind?: DnsKind;
  /** New record: start from these values (Clone). */
  prefill?: Partial<Pick<Draft, "address" | "aliases" | "description">>;
}) {
  const router = useRouter();
  const mode = original ? "edit" : "new";
  const [d, setD] = useState<Draft>(() => ({ ...draftOf(original, initialKind), ...(original ? {} : prefill) }));
  const set = <K extends keyof Draft>(k: K, v: Draft[K]) => setD((x) => ({ ...x, [k]: v }));
  const { data: modules } = useModuleConfiguration();
  const hosts = useGateway<HostOverride[]>(gwPaths.dnsHosts).data ?? [];
  const zones = useGateway<{ zones: DnsZone[] }>(gwPaths.dnsZones).data?.zones ?? [];
  const domains = useGateway<DomainOverride[]>(gwPaths.dnsDomainOverrides).data ?? [];
  const desired = useGateway<DesiredState>(gwPaths.desiredState).data;
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];
  const lan = desired?.lan ?? null;

  const kind = d.kind;
  const isZone = kind === "redirect" || kind === "carve_out" || kind === "single_name";
  const name = norm(d.name);
  const addresses = splitList(d.address);
  const aliases = splitList(d.aliases).map(norm);
  const originalName = original ? norm(original.kind === "host" ? hostFqdn(original.entry) : original.kind === "zone" ? original.entry.name : original.entry.domain) : null;

  // ─── Checks ───
  const nameOk = !!name && isDomainName(name);
  const others = {
    host: hosts.map(hostFqdn).map(norm).filter((n) => n !== (original?.kind === "host" ? originalName : null)),
    zone: zones.map((z) => norm(z.name)).filter((n) => n !== (original?.kind === "zone" ? originalName : null)),
    domain: domains.map((x) => norm(x.domain)).filter((n) => n !== (original?.kind === "domain" ? originalName : null)),
  };
  const bucket = kind === "host" ? others.host : isZone ? others.zone : others.domain;
  const duplicate = nameOk && bucket.includes(name);
  const aliasDup = kind === "host" ? aliases.filter((a) => others.host.includes(a) || a === name) : [];
  const parent = nameOk ? redirectParent(name, zones.filter((z) => norm(z.name) !== originalName || original?.kind !== "zone"), isZone) : null;
  const carve = nameOk ? coveringCarveOut(name, zones) : null;
  const shadowed = kind === "host" && parent && !(carve && carve.name.length > parent.name.length);
  const zoneIdError = dnsZoneIdError(addresses);
  const invalidAddresses = addresses.filter((a) => !isIPv4(a) && !(kind === "host" && isIPv6(a)));
  const addressError = zoneIdError ?? (kind === "domain"
    ? validateDomainOverride(name, addresses, [], null).servers
    : invalidAddresses.length ? `Invalid: ${invalidAddresses.join(", ")}` : undefined);
  const needAddr = kind !== "carve_out";
  const outsideLan = lan && kind !== "domain" ? addresses.filter((a) => isIPv4(a) && !inSubnet(a, lan.address, lan.prefix)) : [];
  const known = addresses.map((a) => reservations.find((r) => r.ip === a)).filter(Boolean) as Reservation[];
  const below = kind === "redirect" && nameOk ? hosts.filter((h) => inZone(hostFqdn(h), name) && norm(hostFqdn(h)) !== name) : [];

  const checks: LocalCheck[] = [
    { key: "name", title: "Name", state: !name ? "idle" : nameOk ? "ok" : "bad", detail: !name ? "Enter a name." : nameOk ? `${name}: valid DNS name` : "Not a valid DNS name." },
    {
      key: "duplicate",
      title: "Duplicate",
      state: duplicate || aliasDup.length ? "bad" : nameOk ? "ok" : "idle",
      detail: duplicate ? `A ${DNS_KIND_LABEL[kind].toLowerCase()} for ${name} already exists.` : aliasDup.length ? `Already in use: ${aliasDup.join(", ")}` : "name is free",
    },
  ];
  if (shadowed) {
    checks.push({
      key: "shadowed",
      title: `Shadowed by redirect zone ${parent!.name}`,
      state: "warn",
      detail: `Every name under ${parent!.name} answers ${parent!.ips.join(", ")}. This override never answers unless it is a carve-out with its own address.`,
    });
  }
  if (kind === "carve_out") {
    checks.push(
      parent
        ? { key: "parent", title: "Parent redirect", state: "ok", detail: `${parent.name} → ${parent.ips.join(", ")}; this name answers ${addresses.length ? addresses.join(", ") : "with the public record"} instead.` }
        : { key: "parent", title: "Parent redirect", state: "warn", detail: "No redirect zone above this name: a carve-out changes nothing." },
    );
  }
  if (kind === "redirect" && nameOk) {
    checks.push(
      below.length
        ? { key: "below", title: "Names below", state: "warn", detail: `${below.length} host override${below.length === 1 ? "" : "s"} under ${name} stop answering on their own: ${below.slice(0, 4).map(hostFqdn).join(", ")}` }
        : { key: "below", title: "Names below", state: "ok", detail: `No host override below ${name}.` },
    );
  }
  checks.push({
    key: "address",
    title: kind === "domain" ? "DNS servers" : "Address",
    state: addressError || (needAddr && !addresses.length) ? "bad" : outsideLan.length ? "warn" : addresses.length ? "ok" : "idle",
    detail: addressError ?? (needAddr && !addresses.length
        ? `At least one ${kind === "domain" ? "server" : "address"} is required.`
        : outsideLan.length
          ? `${outsideLan.join(", ")} is outside the LAN ${lan!.address}/${lan!.prefix}.`
          : addresses.length
            ? lan && kind !== "domain" ? `${addresses.join(", ")} in ${lan.address}/${lan.prefix}` : addresses.join(", ")
            : "Empty: the public record answers."),
  });
  if (known.length) {
    checks.push({ key: "target", title: "Target known", state: "ok", detail: known.map((r) => `${r.ip} = ${r.hostname || r.mac} (DHCP reservation)`).join("; ") });
  }

  const local = checks.find((c) => c.state === "bad");
  const incomplete = !name ? "Enter a name." : local ? `${local.title}: ${local.detail}` : null;
  const unchanged = mode === "edit" && JSON.stringify(d) === JSON.stringify(draftOf(original, initialKind));

  // ─── Edit ───
  const edit = (() => {
    if (incomplete || unchanged) return null;
    const description = d.description.trim() || null;
    if (kind === "host") {
      const keep = original?.kind === "host" ? original.entry : undefined;
      const aliasEntries: HostAlias[] = aliases.map((a) => {
        const prev = keep?.aliases?.find((x) => norm(hostFqdn(x)) === a);
        return { ...splitName(a, prev), description: prev?.description ?? null };
      });
      const value: HostOverride = { ...splitName(name, keep), ips: addresses, description, aliases: aliasEntries };
      return hostOverrideEdit(keep ? "replace" : "create", keep, value);
    }
    if (isZone) {
      const keep = original?.kind === "zone" ? original.entry : undefined;
      return zoneEdit(keep ? "replace" : "create", keep, { name, kind, ips: addresses, description });
    }
    const keep = original?.kind === "domain" ? original.entry : undefined;
    const servers = addresses.map((s) => {
      const [ip, port] = s.split(":");
      return { ip, port: port ? Number(port) : null };
    });
    return domainOverrideEdit(keep ? "replace" : "create", keep, { domain: name, servers, description });
  })();

  // After Confirm, open the record (new) or follow a rename (edit).
  const { outcome } = useChange();
  const [own, setOwn] = useState<string | null>(null);
  useEffect(() => {
    if (!own || outcome?.id !== own || outcome.status !== "confirmed") return;
    const k = kind === "host" ? "host" : isZone ? "zone" : "domain";
    if (mode === "new" || name !== originalName) router.push(recordHref(k, name));
  }, [own, outcome, kind, isZone, mode, name, originalName, router]);

  const kinds: DnsKind[] =
    mode === "new" ? ["host", "redirect", "carve_out", "single_name", "domain"] : isZone ? ["redirect", "carve_out", "single_name"] : [kind];

  return (
    <GatewayChangeForm
      formTitle={mode === "new" ? "New record" : `Edit ${DNS_KIND_LABEL[kind].toLowerCase()}`}
      formHint="one form for every DNS kind"
      checks={checks}
      edit={original ? basedOn(edit, view) : edit}
      incomplete={unchanged ? "No changes." : incomplete}
      diffHint="Unbound"
      emptyDiff={mode === "new" ? "Enter a name." : "Change a field to see the diff."}
      onApplied={setOwn}
    >
      <div className="space-y-1.5">
        <span className="text-xs text-mesh-text-dim">Kind</span>
        <div>
          <Segmented label="Kind" value={kind} onChange={(k) => set("kind", k)} options={kinds.map((k) => ({ value: k, label: DNS_KIND_LABEL[k] }))} />
        </div>
        <p className="text-[11px] text-mesh-text-mute">{KIND_HINT[kind]}</p>
      </div>

      <Field id="dns-name" label={kind === "domain" ? "Domain" : isZone ? "Zone name" : "Name"} help={kind === "host" ? "Full name, e.g. app.home.arpa." : undefined}>
        <Input id="dns-name" className="font-mono" autoComplete="off" spellCheck={false} value={d.name} onChange={(e) => set("name", e.target.value)} placeholder={kind === "domain" ? "corp.example" : "app.home.arpa"} />
      </Field>

      {shadowed && (
        <div data-testid="redirect-warning" className="rounded-md border border-status-warning/50 bg-status-warning/10 p-3 text-sm text-mesh-text">
          <div className="flex gap-2.5">
            <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0" />
            <div className="min-w-0">
              <p>
                <b className="font-mono">{name}</b> is inside redirect zone <b className="font-mono">{parent!.name}</b> → {parent!.ips.join(", ")}. A host override there never answers.
              </p>
              {mode === "new" && (
                <Button size="sm" variant="outline" className="mt-2" onClick={() => set("kind", "carve_out")}>
                  Make it a carve-out with this address
                </Button>
              )}
            </div>
          </div>
        </div>
      )}

      <Field
        id="dns-address"
        label={kind === "domain" ? "DNS servers" : kind === "carve_out" ? "Address (optional)" : "Address"}
        error={zoneIdError}
        help={
          kind === "domain"
            ? "Comma separated, ip or ip:port."
            : kind === "carve_out"
              ? "Empty = the public record answers."
              : `Several addresses: comma separated.${lan ? ` LAN ${lan.address}/${lan.prefix}.` : ""}`
        }
      >
        <Input id="dns-address" className="font-mono" autoComplete="off" spellCheck={false} value={d.address} onChange={(e) => set("address", e.target.value)} placeholder={kind === "domain" ? "100.100.100.100" : lan?.address ?? ""} />
      </Field>

      {kind === "host" && (
        <Field id="dns-aliases" label="Aliases" help="Optional, comma separated full names.">
          <Input id="dns-aliases" className="font-mono" autoComplete="off" spellCheck={false} value={d.aliases} onChange={(e) => set("aliases", e.target.value)} placeholder="optional, comma separated" />
        </Field>
      )}

      <Field id="dns-description" label="Description">
        <Input id="dns-description" value={d.description} onChange={(e) => set("description", e.target.value)} placeholder="what it is, who asked" />
      </Field>
    </GatewayChangeForm>
  );
}
