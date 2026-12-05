"use client";

import { Suspense, useCallback, useState } from "react";
import { useSearchParams } from "next/navigation";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { DnsRecordForm, type DnsOriginal } from "@/components/gateway/DnsRecordForm";
import { EntryHistory } from "@/components/gateway/EntryHistory";
import { EntryPage } from "@/components/gateway/EntryPage";
import { DesiredAppliedObserved, KeyValues, Panel, Tag, useGateway, useGatewaySync } from "@/components/gateway/GatewayUi";
import { gatewayRequest, gwPaths, errorMessage } from "@/lib/gateway/api";
import { domainOverrideEdit, hostOverrideEdit, restoreEdit, zoneEdit } from "@/lib/gateway/edits";
import { KIND_LABEL, KIND_TONE, recordHref } from "@/lib/gateway/labels";
import type { DesiredState, DnsZone, DomainOverride, HostOverride, Reservation } from "@/lib/gateway/types";
import { hostFqdn, inZone, redirectParent, resolveName } from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

export default function DnsRecordPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <DnsRecord />
    </Suspense>
  );
}

const norm = (s: string) => s.trim().toLowerCase().replace(/\.$/, "");

function DnsRecord() {
  const params = useSearchParams();
  const kind = (params.get("kind") ?? "host") as "host" | "zone" | "domain";
  const name = norm(params.get("name") ?? "");
  const hosts = useGateway<HostOverride[]>(gwPaths.dnsHosts);
  const zones = useGateway<{ zones: DnsZone[] }>(gwPaths.dnsZones);
  const domains = useGateway<DomainOverride[]>(gwPaths.dnsDomainOverrides);
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];
  const zoneList = zones.data?.zones ?? [];

  const host = hosts.data?.find((h) => norm(hostFqdn(h)) === name) ?? null;
  const zone = zones.data?.zones.find((z) => norm(z.name) === name) ?? null;
  const domain = domains.data?.find((d) => norm(d.domain) === name) ?? null;
  const loaded = kind === "host" ? hosts.data : kind === "zone" ? zones.data : domains.data;
  const original: DnsOriginal | null =
    kind === "host" && host ? { kind, entry: host } : kind === "zone" && zone ? { kind, entry: zone } : kind === "domain" && domain ? { kind, entry: domain } : null;

  const selectHost = useCallback((s: DesiredState) => s.dns.host_overrides.find((h) => norm(hostFqdn(h)) === name) ?? null, [name]);
  const selectZone = useCallback((s: DesiredState) => (s.dns.zones ?? []).find((z) => norm(z.name) === name) ?? null, [name]);
  const selectDomain = useCallback((s: DesiredState) => (s.dns.domain_overrides ?? []).find((d) => norm(d.domain) === name) ?? null, [name]);

  const label = kind === "host" ? "Host override" : kind === "zone" ? (zone ? KIND_LABEL[zone.kind] : "Zone") : "Domain override";
  const answer = kind === "host" && host ? host.ips.join(", ") : kind === "zone" && zone ? zone.ips.join(", ") || "public answer" : domain ? domain.servers.map((s) => s.ip).join(", ") : "";
  const description = original?.entry.description;

  return (
    <PageTransition>
      <EntryPage
        back={{ href: `/gateway/dns/${kind === "zone" ? "?tab=zones" : kind === "domain" ? "?tab=domains" : ""}`, label: "DNS" }}
        title={name}
        subtitle={original ? [label, answer, description].filter(Boolean).join(" · ") : undefined}
        loading={!loaded && !hosts.error && !zones.error && !domains.error}
        missing={!original}
        cloneHref={
          original
            ? `/gateway/dns/new/?${new URLSearchParams({
                kind: kind === "zone" ? zone!.kind : kind,
                address: kind === "domain" ? domain!.servers.map((s) => (s.port ? `${s.ip}:${s.port}` : s.ip)).join(", ") : (host ?? zone)!.ips.join(", "),
                description: description ?? "",
              }).toString()}`
            : undefined
        }
        deleteEdit={
          kind === "host" && host ? hostOverrideEdit("delete", host) : kind === "zone" && zone ? zoneEdit("delete", zone) : kind === "domain" && domain ? domainOverrideEdit("delete", domain) : null
        }
        overview={
          original && (
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <div className="space-y-4">
                <AnswerPanel name={name} hosts={hosts.data ?? []} zones={zoneList} kindLabel={label} />
                <Panel title="Settings">
                  <KeyValues
                    testId="record-settings"
                    rows={
                      kind === "host" && host
                        ? [
                            ["Name", <span key="n" className="font-mono">{hostFqdn(host)}</span>],
                            ["Address", <span key="a" className="font-mono">{host.ips.join(", ")}</span>],
                            ["Aliases", host.aliases?.length ? <span key="al" className="font-mono">{host.aliases.map(hostFqdn).join(", ")}</span> : "—"],
                            ["Description", host.description || "—"],
                            ["Domain", <span key="d" className="font-mono">{host.domain}</span>],
                            [
                              "Target",
                              (() => {
                                const r = reservations.find((x) => host.ips.includes(x.ip));
                                return r ? `${r.hostname || r.mac} (DHCP reservation)` : "—";
                              })(),
                            ],
                          ]
                        : kind === "zone" && zone
                          ? [
                              ["Zone", <span key="n" className="font-mono">{zone.name}</span>],
                              ["Kind", <Tag key="k" tone={KIND_TONE[zone.kind]}>{KIND_LABEL[zone.kind]}</Tag>],
                              ["Answer", zone.ips.length ? <span key="a" className="font-mono">{zone.ips.join(", ")}</span> : "public answer (upstream)"],
                              ["Description", zone.description || "—"],
                            ]
                          : domain
                            ? [
                                ["Domain", <span key="n" className="font-mono">{domain.domain}</span>],
                                ["DNS servers", <span key="s" className="font-mono">{domain.servers.map((s) => (s.port ? `${s.ip}:${s.port}` : s.ip)).join(", ")}</span>],
                                ["Description", domain.description || "—"],
                              ]
                            : []
                    }
                  />
                </Panel>
                {kind === "zone" && zone?.kind === "redirect" && <ZoneChildren zone={zone} zones={zoneList} hosts={hosts.data ?? []} />}
              </div>
              <div className="space-y-4">
                <StatePanel name={kind === "zone" && zone?.kind === "redirect" ? `probe.${name}` : name} answer={answer} />
              </div>
            </div>
          )
        }
        edit={original && <DnsRecordForm key={JSON.stringify(original.entry)} original={original} />}
        history={
          kind === "host" ? (
            <EntryHistory label={name} select={selectHost} current={host} restore={(v, c, g) => restoreEdit(hostOverrideEdit, v, c, g)} />
          ) : kind === "zone" ? (
            <EntryHistory label={name} select={selectZone} current={zone} restore={(v, c, g) => restoreEdit(zoneEdit, v, c, g)} />
          ) : (
            <EntryHistory label={name} select={selectDomain} current={domain} restore={(v, c, g) => restoreEdit(domainOverrideEdit, v, c, g)} />
          )
        }
      />
    </PageTransition>
  );
}

function AnswerPanel({ name, hosts, zones, kindLabel }: { name: string; hosts: HostOverride[]; zones: DnsZone[]; kindLabel: string }) {
  const r = resolveName(name, hosts, zones);
  const box = (label: string, main: string, sub?: string, highlight?: boolean) => (
    <div className={`min-w-0 flex-1 rounded-md border p-3 ${highlight ? "border-mesh-accent/60" : "border-mesh-border"}`}>
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 break-all font-mono text-sm text-mesh-text">{main}</div>
      {sub && <div className="mt-1 text-xs text-mesh-text-mute">{sub}</div>}
    </div>
  );
  return (
    <Panel title="Answer" aside={<Tag tone={r.tone === "warn" ? "warn" : "ok"}>{r.tone === "warn" ? "shadowed" : "desired"}</Tag>} testId="record-answer">
      <div className="flex flex-col items-stretch gap-2 p-4 md:flex-row md:items-center">
        {box("LAN client asks", name)}
        <span aria-hidden className="text-center text-mesh-text-mute">→</span>
        {box("Unbound on the Gateway", r.answer ? `A ${r.answer.join(", ")}` : "no local data", r.by, true)}
        <span aria-hidden className="text-center text-mesh-text-mute">→</span>
        {box("Kind", kindLabel)}
      </div>
    </Panel>
  );
}

function ZoneChildren({ zone, zones, hosts }: { zone: DnsZone; zones: DnsZone[]; hosts: HostOverride[] }) {
  const carveOuts = zones.filter((z) => z.kind === "carve_out" && redirectParent(z.name, zones, true)?.name === zone.name);
  const shadowed = hosts.filter((h) => inZone(hostFqdn(h), zone.name));
  return (
    <Panel title="Below this zone">
      <div className="space-y-3 p-4 text-sm">
        <p className="text-mesh-text-dim">
          Every name ending in <b className="font-mono text-mesh-text">{zone.name}</b> answers <b className="font-mono text-mesh-text">{zone.ips.join(", ")}</b> in the LAN
          {carveOuts.length ? `, except ${carveOuts.length} carve-out${carveOuts.length === 1 ? "" : "s"}` : ""}. Outside the LAN the public DNS answers.
        </p>
        {carveOuts.map((c) => (
          <a key={c.name} href={recordHref("zone", c.name)} className="block font-mono text-mesh-accent hover:underline">
            {c.name} → {c.ips.join(", ") || "public answer"}
          </a>
        ))}
        {shadowed.length > 0 && (
          <p className="text-status-warning">
            {shadowed.length} host override{shadowed.length === 1 ? "" : "s"} under this zone never answer: {shadowed.slice(0, 5).map(hostFqdn).join(", ")}
          </p>
        )}
      </div>
    </Panel>
  );
}

interface DnsAnswer {
  rcode: string;
  answers: { type: string; data: string; ttl: number }[];
  elapsed_ms: number;
}

/** Desired · applied · observed for one name; observed = a query to the Gateway's Unbound on request. */
function StatePanel({ name, answer }: { name: string; answer: string }) {
  const { confirmed, pending } = useGatewaySync();
  const [probe, setProbe] = useState<{ ok: boolean; text: string } | null>(null);
  const [probing, setProbing] = useState(false);
  const run = async () => {
    setProbing(true);
    try {
      const { data } = await gatewayRequest<DnsAnswer>("/diag/dns", { method: "POST", body: JSON.stringify({ name, type: "A" }) });
      const a = data.answers.filter((x) => x.type === "A").map((x) => x.data);
      setProbe({ ok: true, text: `${data.rcode}${a.length ? ` → ${a.join(", ")}` : ""} · ${data.elapsed_ms} ms` });
    } catch (e) {
      setProbe({ ok: false, text: errorMessage(e) });
    } finally {
      setProbing(false);
    }
  };
  return (
    <Panel title="Desired · applied · observed" testId="record-state">
      <DesiredAppliedObserved
        desired={
          <>
            {answer}
            <div className="text-xs text-mesh-text-mute">generation {pending ? `${confirmed} confirmed` : confirmed ?? "…"}</div>
          </>
        }
        applied={
          <>
            {pending ? "awaiting confirm" : "in Unbound"}
            <div className="text-xs text-mesh-text-mute">{pending ? pending.target : `generation ${confirmed ?? "…"}`}</div>
          </>
        }
        observed={
          <>
            {probe ? <span className={probe.ok ? "" : "text-status-offline"}>{probe.text}</span> : <span className="text-mesh-text-mute">not queried</span>}
            <div className="mt-1">
              <Button size="sm" variant="outline" disabled={probing} onClick={run}>
                {probing ? "Querying…" : "Query Unbound"}
              </Button>
            </div>
          </>
        }
      />
    </Panel>
  );
}
