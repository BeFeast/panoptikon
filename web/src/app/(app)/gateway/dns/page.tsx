"use client";

import { Suspense, useMemo, useState } from "react";
import Link from "next/link";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { PageTransition } from "@/components/PageTransition";
import { useChange } from "@/components/changes";
import { GatewayHeader, GwCard, Kpi, Pill } from "@/components/gateway-ops/GatewayUi";
import { Chip, EmptyRow, ErrorNote, LinkRow, Panel, QueryTabs, SearchBox, SkeletonRows, STALE_TEXT, StaleNote, TableShell, Th, useBaseline, useGateway, useGenerationInfo, useTab } from "@/components/gateway/GatewayUi";
import { Field, GatewayChangeForm, type LocalCheck } from "@/components/gateway/GatewayChangeForm";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";
import { dnsSettingsEdit, sameDnsSettings } from "@/lib/gateway/edits";
import type { DesiredState, DnsSettings, DnsZone, DomainOverride, HostOverride, Reservation } from "@/lib/gateway/types";
import { dnsZoneIdError, hostFqdn, isIPv4, redirectParent, resolveName, splitList } from "@/lib/gateway/validate";
import { KIND_HELP, KIND_LABEL, KIND_TONE, gwPaths, recordHref } from "@/lib/gateway/labels";
import { cn } from "@/lib/utils";

const TABS = ["hosts", "zones", "domains", "resolver"] as const;

export default function GatewayDnsPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <DnsPage />
    </Suspense>
  );
}

function DnsPage() {
  const gw = useGenerationInfo();
  const tab = useTab(TABS);
  const hosts = useGateway<HostOverride[]>(gwPaths.dnsHosts);
  const zones = useGateway<{ zones: DnsZone[] }>(gwPaths.dnsZones);
  const domains = useGateway<DomainOverride[]>(gwPaths.dnsDomainOverrides);
  const settings = useGateway<DnsSettings>(gwPaths.dnsSettings);
  // The Resolver form edits the confirmed state (see useBaseline).
  const desired = useGateway<DesiredState>(tab === "resolver" ? gwPaths.desiredState : null);
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null);
  const zoneList = zones.data?.zones ?? null;
  const count = (k: DnsZone["kind"]) => zoneList?.filter((z) => z.kind === k).length ?? 0;
  const s = settings.data;

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-dns">
        <GatewayHeader
          status={gw.status}
          title="DNS"
          sub={
            hosts.data && zoneList ? (
              <>
                Unbound on the Gateway answers the LAN: {hosts.data.length} host overrides, {zoneList.length} split-horizon zones
                {s ? `, upstream ${s.forward_tls_upstream ? "over DNS over TLS" : "in plain DNS"}${s.dnssec ? " with DNSSEC" : ""}` : ""}.
              </>
            ) : (
              <Skeleton className="h-4 w-96" />
            )
          }
          actions={
            <Button asChild>
              <Link href={`/gateway/dns/new/${tab === "zones" ? "?kind=redirect" : tab === "domains" ? "?kind=domain" : ""}`} data-testid="add-dns-record">
                <Plus className="h-4 w-4" /> Add
              </Link>
            </Button>
          }
        />
        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
          <Kpi
            label="Host overrides"
            testId="stat-hosts"
            value={hosts.data?.length ?? "—"}
            sub={hosts.data ? `${new Set(hosts.data.map((h) => h.domain)).size} domains · ${hosts.data.filter((h) => h.aliases?.length).length} with aliases` : undefined}
          />
          <Kpi
            label="Split horizon"
            testId="stat-zones"
            value={zoneList?.length ?? "—"}
            sub={zoneList ? `${count("redirect")} redirect · ${count("carve_out")} carve-out · ${count("single_name")} single` : undefined}
          />
          <Kpi label="Domain overrides" testId="stat-domains" value={domains.data?.length ?? "—"} sub="forwarded to other servers" />
          <Kpi
            label="Upstream"
            testId="stat-upstream"
            value={s ? (s.forward_tls_upstream ? "DoT" : "plain") : "—"}
            sub={s ? `${s.upstream_servers.length} servers · DNSSEC ${s.dnssec ? "on" : "off"}` : undefined}
          />
        </div>
        <QueryTabs
          label="Sections"
          active={tab}
          tabs={[
            { id: "hosts", label: "Host overrides", count: hosts.data?.length },
            { id: "zones", label: "Split horizon", count: zoneList?.length },
            { id: "domains", label: "Domain overrides", count: domains.data?.length },
            { id: "resolver", label: "Resolver" },
          ]}
        />
        {tab === "hosts" && <HostsTab hosts={hosts.data ?? null} error={hosts.error} zones={zoneList ?? []} reservations={reservations.data ?? []} />}
        {tab === "zones" && <ZonesTab zones={zoneList} error={zones.error} hosts={hosts.data ?? []} />}
        {tab === "domains" && <DomainsTab domains={domains.data ?? null} error={domains.error} />}
        {tab === "resolver" && (desired.data ? <ResolverTab confirmed={desired.data.dns} /> : desired.error ? <ErrorNote error={desired.error} /> : <Skeleton className="h-64 w-full" />)}
      </div>
    </PageTransition>
  );
}

/** Highlight rows touched by the pending Gateway change. */
function usePendingKeys(): Set<string> {
  const { pending } = useChange();
  return useMemo(
    () => new Set(pending?.module === "gateway" ? pending.fields.map((f) => f.host.toLowerCase()) : []),
    [pending],
  );
}

type HostFilter = "all" | "reserved" | "shadowed" | "other";

function HostsTab({ hosts, error, zones, reservations }: { hosts: HostOverride[] | null; error: unknown; zones: DnsZone[]; reservations: Reservation[] }) {
  const [q, setQ] = useState("");
  const [domain, setDomain] = useState("all");
  const [filter, setFilter] = useState<HostFilter>("all");
  const pendingKeys = usePendingKeys();
  const byIp = useMemo(() => new Map(reservations.map((r) => [r.ip, r])), [reservations]);
  const rows = useMemo(
    () =>
      (hosts ?? []).map((h) => {
        const fqdn = hostFqdn(h);
        const shadow = redirectParent(fqdn, zones);
        const reserved = h.ips.map((ip) => byIp.get(ip)).find(Boolean) ?? null;
        return { h, fqdn, shadow, reserved };
      }).sort((a, b) => a.fqdn.localeCompare(b.fqdn)),
    [hosts, zones, byIp],
  );
  const domains = useMemo(() => [...new Set(rows.map((r) => r.h.domain))].sort(), [rows]);
  const kindOf = (r: (typeof rows)[number]): HostFilter => (r.shadow ? "shadowed" : r.reserved ? "reserved" : "other");
  const needle = q.trim().toLowerCase();
  const scoped = rows.filter((r) => (domain === "all" || r.h.domain === domain) && (!needle || [r.fqdn, ...r.h.ips, r.h.description ?? "", ...(r.h.aliases ?? []).map(hostFqdn)].join(" ").toLowerCase().includes(needle)));
  const shown = scoped.filter((r) => filter === "all" || kindOf(r) === filter);
  const n = (f: HostFilter) => scoped.filter((r) => kindOf(r) === f).length;

  return (
    <Panel>
      <div className="flex flex-col gap-2 border-b border-mesh-border p-3 md:flex-row">
        <SearchBox value={q} onChange={setQ} placeholder="Name, address, description" label="Search host overrides" />
        <Select value={domain} onValueChange={setDomain}>
          <SelectTrigger className="h-9 md:w-56" aria-label="Domain">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">All domains</SelectItem>
            {domains.map((d) => (
              <SelectItem key={d} value={d}>
                {d}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border px-3 py-2.5">
        <Chip active={filter === "all"} onClick={() => setFilter("all")} count={scoped.length}>All</Chip>
        <Chip active={filter === "reserved"} onClick={() => setFilter("reserved")} count={n("reserved")}>DHCP reservation</Chip>
        <Chip active={filter === "shadowed"} onClick={() => setFilter("shadowed")} count={n("shadowed")}>Shadowed by a zone</Chip>
        <Chip active={filter === "other"} onClick={() => setFilter("other")} count={n("other")}>Other</Chip>
        <span className="ml-auto text-xs text-mesh-text-mute">{shown.length} of {rows.length} shown</span>
      </div>
      <ErrorNote error={error} className="m-3" />
      <TableShell testId="host-overrides">
        <thead>
          <tr>
            <Th>Name</Th>
            <Th>Answer</Th>
            <Th>Target</Th>
            <Th>Description</Th>
          </tr>
        </thead>
        <tbody>
          {hosts === null && !error && <SkeletonRows cols={4} />}
          {hosts && shown.length === 0 && <EmptyRow cols={4}>{rows.length ? "No host overrides match." : "No host overrides."}</EmptyRow>}
          {shown.map((r) => (
            <LinkRow key={r.fqdn} href={recordHref("host", r.fqdn)} testId={`host-row-${r.fqdn}`} pending={pendingKeys.has(r.fqdn.toLowerCase())}>
              <td className="px-3 py-3">
                <Link href={recordHref("host", r.fqdn)} className="font-mono font-semibold text-mesh-text hover:text-mesh-accent">
                  {r.fqdn}
                </Link>
                {!!r.h.aliases?.length && <div className="mt-0.5 font-mono text-[11px] text-mesh-text-mute">+ {r.h.aliases.map(hostFqdn).join(", ")}</div>}
                {pendingKeys.has(r.fqdn.toLowerCase()) && <div className="mt-1"><Pill tone="warn">awaiting confirm</Pill></div>}
              </td>
              <td className="px-3 py-3 font-mono text-mesh-text">{r.h.ips.join(", ")}</td>
              <td className="px-3 py-3">
                {r.shadow ? (
                  <Pill tone="warn">shadowed by {r.shadow.name}</Pill>
                ) : r.reserved ? (
                  <div>
                    <Pill tone="info">{r.reserved.hostname || r.reserved.mac}</Pill>
                    <div className="mt-0.5 font-mono text-[11px] text-mesh-text-mute">DHCP reservation</div>
                  </div>
                ) : (
                  <span className="text-xs text-mesh-text-mute">—</span>
                )}
              </td>
              <td className="px-3 py-3 text-mesh-text-dim">{r.h.description || "—"}</td>
            </LinkRow>
          ))}
        </tbody>
      </TableShell>
    </Panel>
  );
}

function ZonesTab({ zones, error, hosts }: { zones: DnsZone[] | null; error: unknown; hosts: HostOverride[] }) {
  const pendingKeys = usePendingKeys();
  const [probe, setProbe] = useState("");
  const ordered = useMemo(() => {
    const list = zones ?? [];
    const redirects = list.filter((z) => z.kind === "redirect").sort((a, b) => a.name.localeCompare(b.name));
    const out: { z: DnsZone; nested: boolean }[] = [];
    const placed = new Set<string>();
    for (const r of redirects) {
      out.push({ z: r, nested: false });
      placed.add(r.name);
      for (const c of list.filter((c) => c.kind === "carve_out" && redirectParent(c.name, list, true)?.name === r.name).sort((a, b) => a.name.localeCompare(b.name))) {
        out.push({ z: c, nested: true });
        placed.add(c.name);
      }
    }
    for (const z of list.filter((z) => !placed.has(z.name)).sort((a, b) => a.kind.localeCompare(b.kind) || a.name.localeCompare(b.name))) {
      out.push({ z, nested: false });
    }
    return out;
  }, [zones]);
  const answer = probe.trim() ? resolveName(probe, hosts, zones ?? []) : null;

  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
      <Panel>
        <ErrorNote error={error} className="m-3" />
        <TableShell testId="dns-zones" minWidth={640}>
          <thead>
            <tr>
              <Th>Zone</Th>
              <Th>Kind</Th>
              <Th>Answer</Th>
              <Th>Description</Th>
            </tr>
          </thead>
          <tbody>
            {zones === null && !error && <SkeletonRows cols={4} />}
            {zones && zones.length === 0 && <EmptyRow cols={4}>No zones</EmptyRow>}
            {ordered.map(({ z, nested }) => (
              <LinkRow key={z.name} href={recordHref("zone", z.name)} testId={`zone-row-${z.name}`} pending={pendingKeys.has(z.name.toLowerCase())}>
                <td className={cn("px-3 py-3", nested && "pl-8")}>
                  <Link href={recordHref("zone", z.name)} className="font-mono font-semibold text-mesh-text hover:text-mesh-accent">
                    {nested && <span aria-hidden className="mr-1 text-mesh-text-mute">└</span>}
                    {z.name}
                  </Link>
                  {pendingKeys.has(z.name.toLowerCase()) && <div className="mt-1"><Pill tone="warn">awaiting confirm</Pill></div>}
                </td>
                <td className="px-3 py-3">
                  <Pill tone={KIND_TONE[z.kind]}>{KIND_LABEL[z.kind]}</Pill>
                </td>
                <td className="px-3 py-3 font-mono">{z.ips.length ? z.ips.join(", ") : <span className="text-mesh-text-mute">public answer (upstream)</span>}</td>
                <td className="px-3 py-3 text-mesh-text-dim">{z.description || "—"}</td>
              </LinkRow>
            ))}
          </tbody>
        </TableShell>
      </Panel>
      <div className="space-y-4">
        <GwCard flush title="What does the resolver answer?" right="from the desired state">
          <div className="space-y-3 p-4">
            <Input value={probe} onChange={(e) => setProbe(e.target.value)} placeholder="name, e.g. app.example.com" aria-label="Name to resolve" className="font-mono" />
            {answer && (
              <div data-testid="resolver-answer" className="rounded-md border border-mesh-border p-3 text-sm">
                <div className={cn("font-mono", answer.tone === "warn" ? "text-status-warning" : answer.answer ? "text-mesh-text" : "text-mesh-text-mute")}>
                  {answer.answer ? `A ${answer.answer.join(", ")}` : "no local answer"}
                </div>
                <div className="mt-0.5 text-xs text-mesh-text-dim">{answer.by}</div>
              </div>
            )}
          </div>
        </GwCard>
        <GwCard flush title="Kinds">
          <div className="grid gap-3 p-4 text-sm">
            {(Object.keys(KIND_HELP) as DnsZone["kind"][]).map((k) => (
              <div key={k}>
                <Pill tone={KIND_TONE[k]}>{KIND_LABEL[k]}</Pill>
                <p className="mt-1 text-mesh-text-dim">{KIND_HELP[k]}</p>
              </div>
            ))}
          </div>
        </GwCard>
      </div>
    </div>
  );
}

function DomainsTab({ domains, error }: { domains: DomainOverride[] | null; error: unknown }) {
  return (
    <Panel>
      <ErrorNote error={error} className="m-3" />
      <TableShell testId="domain-overrides" minWidth={560}>
        <thead>
          <tr>
            <Th>Domain</Th>
            <Th>DNS servers</Th>
            <Th>Description</Th>
          </tr>
        </thead>
        <tbody>
          {domains === null && !error && <SkeletonRows cols={3} />}
          {domains && domains.length === 0 && <EmptyRow cols={3}>No domain overrides: every name goes to the upstream servers.</EmptyRow>}
          {(domains ?? []).map((d) => (
            <LinkRow key={d.domain} href={recordHref("domain", d.domain)} testId={`domain-row-${d.domain}`}>
              <td className="px-3 py-3">
                <Link href={recordHref("domain", d.domain)} className="font-mono font-semibold text-mesh-text hover:text-mesh-accent">
                  {d.domain}
                </Link>
              </td>
              <td className="px-3 py-3 font-mono">{d.servers.map((s) => (s.port ? `${s.ip}:${s.port}` : s.ip)).join(", ")}</td>
              <td className="px-3 py-3 text-mesh-text-dim">{d.description || "—"}</td>
            </LinkRow>
          ))}
        </tbody>
      </TableShell>
    </Panel>
  );
}

const TOGGLES: [keyof DnsSettings, string, string][] = [
  ["forward_tls_upstream", "DNS over TLS", "Upstream queries leave on port 853, encrypted."],
  ["dnssec", "DNSSEC", "Validate signatures of upstream answers."],
  ["harden_dnssec_stripped", "Harden DNSSEC stripped", "Refuse answers that lost their signatures on the way."],
  ["rebind_protection", "Rebind protection", "Drop public answers that point into private address space."],
  ["hide_identity", "Hide identity", "Refuse id.server and hostname.bind queries."],
  ["hide_version", "Hide version", "Refuse version.server and version.bind queries."],
];

function ResolverTab({ confirmed }: { confirmed: DnsSettings }) {
  const [draft, setDraft] = useState<DnsSettings>(confirmed);
  const [servers, setServers] = useState(confirmed.upstream_servers.join(", "));
  const upstream = splitList(servers);
  const bad = upstream.filter((s) => !isIPv4(s));
  const serverError = dnsZoneIdError(bad) ?? (bad.length ? `Not an IPv4 address: ${bad.join(", ")}` : null);
  const value: DnsSettings = { ...draft, upstream_servers: upstream };
  const baseline = useBaseline(confirmed, value, sameDnsSettings, (fresh) => {
    setDraft(fresh);
    setServers(fresh.upstream_servers.join(", "));
  });
  const changed = !sameDnsSettings(value, baseline.base);
  const incomplete = baseline.stale
    ? STALE_TEXT
    : !upstream.length
      ? "Enter at least one upstream server."
      : serverError
        ? serverError
        : !changed
          ? "No changes."
          : null;
  const edit = incomplete ? null : dnsSettingsEdit(baseline.base, value);
  const checks: LocalCheck[] = [
    { key: "upstream", title: "Upstream servers", state: serverError || !upstream.length ? "bad" : "ok", detail: serverError ?? `${upstream.length} servers` },
    ...(!value.forward_tls_upstream ? [{ key: "plain", title: "Plain DNS upstream", state: "warn" as const, detail: "Queries to the upstream servers are not encrypted." }] : []),
    ...(!value.dnssec ? [{ key: "dnssec", title: "DNSSEC off", state: "warn" as const, detail: "Forged upstream answers are not detected." }] : []),
  ];
  return (
    <GatewayChangeForm formTitle="Resolver settings" formHint="Unbound on the Gateway" checks={checks} edit={edit} incomplete={incomplete} diffHint="Unbound" emptyDiff="Change a setting to see the diff.">
      {baseline.stale && <StaleNote onReload={baseline.reload} />}
      <Field id="upstream-servers" label="Upstream servers" help="Comma separated IPv4 addresses, tried in order." error={serverError}>
        <Input id="upstream-servers" className="font-mono" value={servers} onChange={(e) => setServers(e.target.value)} />
      </Field>
      <div className="divide-y divide-mesh-border">
        {TOGGLES.map(([k, label, help]) => (
          <div key={k} className="flex items-center justify-between gap-3 py-2.5">
            <div>
              <label htmlFor={`dns-${k}`} className="text-sm text-mesh-text">{label}</label>
              <p className="text-[11px] text-mesh-text-mute">{help}</p>
            </div>
            <Switch id={`dns-${k}`} checked={!!draft[k]} onCheckedChange={(v) => setDraft((d) => ({ ...d, [k]: v }))} />
          </div>
        ))}
      </div>
    </GatewayChangeForm>
  );
}
