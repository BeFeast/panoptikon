"use client";

import { Suspense, useCallback } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { EntryHistory } from "@/components/gateway/EntryHistory";
import { EntryPage } from "@/components/gateway/EntryPage";
import { basedOn } from "@/lib/gateway/changes";
import { GwCard, Pill } from "@/components/gateway-ops/GatewayUi";
import { DesiredAppliedObserved, EntryValues, useConfirmedEntry, useGateway, useGenerationInfo } from "@/components/gateway/GatewayUi";
import { ReservationForm } from "@/components/gateway/ReservationForm";
import { reservationEdit, restoreEdit } from "@/lib/gateway/edits";
import { gwPaths, leaseLeft, recordHref } from "@/lib/gateway/labels";
import type { DesiredState, DhcpScope, HostOverride, Lease, Reservation } from "@/lib/gateway/types";
import { hostFqdn, inRange, normalizeMac } from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

export default function ReservationPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <ReservationDetail />
    </Suspense>
  );
}

function ReservationDetail() {
  const mac = normalizeMac(useSearchParams().get("mac") ?? "");
  const reservations = useGateway<Reservation[]>(gwPaths.dhcpReservations);
  const leases = useGateway<{ leases: Lease[] }>(gwPaths.dhcpLeases).data?.leases ?? [];
  const scope = useGateway<DhcpScope>(gwPaths.dhcpScope).data;
  const { data: modules } = useModuleConfiguration();
  const hosts = useGateway<HostOverride[]>(modules?.capabilities.includes("gateway:dns") ? gwPaths.dnsHosts : null).data ?? [];
  const { confirmed, pending } = useGenerationInfo();
  const r = reservations.data?.find((x) => normalizeMac(x.mac) === mac) ?? null;
  const lease = leases.find((l) => normalizeMac(l.mac) === mac);
  const names = r ? hosts.filter((h) => h.ips.includes(r.ip)) : [];
  const select = useCallback((s: DesiredState) => s.dhcp?.reservations.find((x) => normalizeMac(x.mac) === mac) ?? null, [mac]);
  const editable = useConfirmedEntry(select, r);

  return (
    <PageTransition>
      <EntryPage
        back={{ href: "/gateway/dhcp/?tab=reservations", label: "DHCP" }}
        title={r?.hostname || mac}
        subtitle={r ? `DHCP reservation · ${r.ip} · ${mac}${r.description ? ` · ${r.description}` : ""}` : undefined}
        loading={!reservations.data && !reservations.error}
        missing={!r}
        deleteEdit={editable?.entry ? basedOn(reservationEdit("delete", editable.entry), editable.etag) : null}
        overview={
          r && (
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <GwCard flush title="Reservation">
                <EntryValues
                  testId="reservation-settings"
                  rows={[
                    ["MAC", <span key="m" className="font-mono">{mac}</span>],
                    ["IP", <span key="i" className="font-mono">{r.ip} {scope && inRange(r.ip, scope.range_start, scope.range_end) && <Pill tone="warn">inside the pool</Pill>}</span>],
                    ["Hostname", r.hostname ? <span key="h" className="font-mono">{r.hostname}</span> : "—"],
                    ["Description", r.description || "—"],
                    ["Lease time", r.default_lease_secs ? `${r.default_lease_secs} s` : scope ? `scope default (${scope.default_lease_secs} s)` : "scope default"],
                    ["Source", r.from_overlay ? "overlay (kept on import)" : "desired state"],
                    [
                      "DNS names",
                      names.length ? (
                        <span key="n" className="flex flex-wrap gap-2">
                          {names.map((h) => (
                            <a key={hostFqdn(h)} href={recordHref("host", hostFqdn(h))} className="font-mono text-mesh-accent hover:underline">
                              {hostFqdn(h)}
                            </a>
                          ))}
                        </span>
                      ) : (
                        "—"
                      ),
                    ],
                  ]}
                />
              </GwCard>
              <GwCard flush title="Desired · applied · observed" testId="reservation-state">
                <DesiredAppliedObserved
                  desired={
                    <>
                      {r.ip}
                      <div className="text-xs text-mesh-text-mute">generation {confirmed ?? "…"}</div>
                    </>
                  }
                  applied={
                    <>
                      {pending ? "awaiting confirm" : "in dnsmasq"}
                      <div className="text-xs text-mesh-text-mute">{pending ? pending.target : `generation ${confirmed ?? "…"}`}</div>
                    </>
                  }
                  observed={
                    lease ? (
                      <>
                        <span className={lease.online ? "text-status-online" : "text-mesh-text-mute"}>{lease.online ? "online" : "offline"}</span> · {lease.ip}
                        <div className="text-xs text-mesh-text-mute">
                          lease {leaseLeft(lease.expires)}
                          {lease.ip !== r.ip ? " · moves on renewal" : ""}
                        </div>
                      </>
                    ) : (
                      <span className="text-mesh-text-mute">no lease</span>
                    )
                  }
                />
              </GwCard>
            </div>
          )
        }
        edit={editable?.entry && <ReservationForm key={JSON.stringify(editable.entry)} original={editable.entry} baseEtag={editable.etag} />}
        history={<EntryHistory label={mac} select={select} current={editable?.entry ?? r} restore={(v, c, g) => basedOn(restoreEdit(reservationEdit, v, c, g), editable?.etag)} />}
      />
    </PageTransition>
  );
}
