"use client";

import { Suspense, useCallback, useState } from "react";
import { useSearchParams } from "next/navigation";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { DnsRecordForm, type DnsOriginal } from "@/components/gateway/DnsRecordForm";
import { EntryHistory } from "@/components/gateway/EntryHistory";
import { EntryPage } from "@/components/gateway/EntryPage";
import { basedOn } from "@/lib/gateway/changes";
import { GwCard, Pill } from "@/components/gateway-ops/GatewayUi";
import { DesiredAppliedObserved, EntryValues, useConfirmedEntry, useGateway, useGenerationInfo } from "@/components/gateway/GatewayUi";
import { gatewayCall, gatewayErrorText, type DnsAnswer } from "@/lib/gateway-ops";
import { domainOverrideEdit, hostOverrideEdit, restoreEdit, zoneEdit } from "@/lib/gateway/edits";
import { KIND_LABEL, KIND_TONE, gwPaths, recordHref } from "@/lib/gateway/labels";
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

  const selectOriginal = useCallback(
    (s: DesiredState): DnsOriginal | null => {
      if (kind === "host") {
        const entry = selectHost(s);
        return entry ? { kind: "host", entry } : null;
      }
      if (kind === "zone") {
        const entry = selectZone(s);
        return entry ? { kind: "zone", entry } : null;
      }
      const entry = selectDomain(s);
      return entry ? { kind: "domain", entry } : null;
    },
    [kind, selectHost, selectZone, selectDomain],
  );
  const editable = useConfirmedEntry(selectOriginal, original);
  const confirmed = editable?.entry ?? null;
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
          basedOn(
            confirmed?.kind === "host" ? hostOverrideEdit("delete", confirmed.entry) : confirmed?.kind === "zone" ? zoneEdit("delete", confirmed.entry) : confirmed?.kind === "domain" ? domainOverrideEdit("delete", confirmed.entry) : null,
            editable?.etag,
          )
        }
        overview={
          original && (
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <div className="space-y-4">
                <AnswerPanel name={name} hosts={hosts.data ?? []} zones={zoneList} kindLabel={label} />
                <GwCard flush title="Settings">
                  <EntryValues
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
                              ["Kind", <Pill key="k" tone={KIND_TONE[zone.kind]}>{KIND_LABEL[zone.kind]}</Pill>],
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
                </GwCard>
                {kind === "zone" && zone?.kind === "redirect" && <ZoneChildren zone={zone} zones={zoneList} hosts={hosts.data ?? []} />}
              </div>
              <div className="space-y-4">
                <StatePanel name={kind === "zone" && zone?.kind === "redirect" ? `probe.${name}` : name} answer={answer} />
              </div>
            </div>
          )
        }
        edit={confirmed && <DnsRecordForm key={JSON.stringify(confirmed.entry)} original={confirmed} baseEtag={editable?.etag} />}
        history={
          kind === "host" ? (
            <EntryHistory label={name} select={selectHost} current={confirmed?.kind === "host" ? confirmed.entry : host} restore={(v, c, g) => basedOn(restoreEdit(hostOverrideEdit, v, c, g), editable?.etag)} />
          ) : kind === "zone" ? (
            <EntryHistory label={name} select={selectZone} current={confirmed?.kind === "zone" ? confirmed.entry : zone} restore={(v, c, g) => basedOn(restoreEdit(zoneEdit, v, c, g), editable?.etag)} />
          ) : (
            <EntryHistory label={name} select={selectDomain} current={confirmed?.kind === "domain" ? confirmed.entry : domain} restore={(v, c, g) => basedOn(restoreEdit(domainOverrideEdit, v, c, g), editable?.etag)} />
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
    <GwCard flush title="Answer" right={<Pill tone={r.tone === "warn" ? "warn" : "ok"}>{r.tone === "warn" ? "shadowed" : "desired"}</Pill>} testId="record-answer">
      <div className="flex flex-col items-stretch gap-2 p-4 md:flex-row md:items-center">
        {box("LAN client asks", name)}
        <span aria-hidden className="text-center text-mesh-text-mute">→</span>
        {box("Unbound on the Gateway", r.answer ? `A ${r.answer.join(", ")}` : "no local data", r.by, true)}
        <span aria-hidden className="text-center text-mesh-text-mute">→</span>
        {box("Kind", kindLabel)}
      </div>
    </GwCard>
  );
}

function ZoneChildren({ zone, zones, hosts }: { zone: DnsZone; zones: DnsZone[]; hosts: HostOverride[] }) {
  const carveOuts = zones.filter((z) => z.kind === "carve_out" && redirectParent(z.name, zones, true)?.name === zone.name);
  const shadowed = hosts.filter((h) => inZone(hostFqdn(h), zone.name));
  return (
    <GwCard flush title="Below this zone">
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
    </GwCard>
  );
}

/** Desired · applied · observed for one name; observed = a query to the Gateway's Unbound on request. */
function StatePanel({ name, answer }: { name: string; answer: string }) {
  const { confirmed, pending } = useGenerationInfo();
  const [probe, setProbe] = useState<{ ok: boolean; text: string } | null>(null);
  const [probing, setProbing] = useState(false);
  const run = async () => {
    setProbing(true);
    try {
      const { data } = await gatewayCall<DnsAnswer>("/diag/dns", { method: "POST", body: { name, type: "A" } });
      const a = data.answers.filter((x) => x.type === "A").map((x) => x.data);
      setProbe({ ok: true, text: `${data.rcode}${a.length ? ` → ${a.join(", ")}` : ""} · ${data.elapsed_ms} ms` });
    } catch (e) {
      setProbe({ ok: false, text: gatewayErrorText(e) });
    } finally {
      setProbing(false);
    }
  };
  return (
    <GwCard flush title="Desired · applied · observed" testId="record-state">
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
    </GwCard>
  );
}
