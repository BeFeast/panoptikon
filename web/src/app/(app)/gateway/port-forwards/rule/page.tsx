"use client";

import { Suspense, useCallback } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { EntryHistory } from "@/components/gateway/EntryHistory";
import { EntryPage } from "@/components/gateway/EntryPage";
import { basedOn } from "@/lib/gateway/changes";
import { ForwardForm } from "@/components/gateway/ForwardForm";
import { GwCard, Pill } from "@/components/gateway-ops/GatewayUi";
import { DesiredAppliedObserved, EntryValues, useSnapshotEntry, useGateway, useGenerationInfo } from "@/components/gateway/GatewayUi";
import { forwardEdit, restoreEdit } from "@/lib/gateway/edits";
import { gwPaths, protocolLabel, reservationHref } from "@/lib/gateway/labels";
import type { DesiredState, Reservation } from "@/lib/gateway/types";
import { forwardId } from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

export default function ForwardRulePage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <ForwardRule />
    </Suspense>
  );
}

function ForwardRule() {
  const id = useSearchParams().get("id") ?? "";
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];
  const { confirmed, pending } = useGenerationInfo();
  const select = useCallback((s: DesiredState) => s.nat.port_forwards.find((x) => forwardId(x) === id) ?? null, [id]);
  // Overview, Edit, Delete and Restore read the rule from one snapshot.
  const { view, entry: f, loading, error } = useSnapshotEntry(select);
  const reserved = f ? reservations.find((r) => r.ip === f.target) : undefined;

  return (
    <PageTransition>
      <EntryPage
        back={{ href: "/gateway/port-forwards/", label: "Port forwards" }}
        title={f ? `${protocolLabel(f.protocol)} ${f.external_port}` : id}
        subtitle={f ? `Port forward · → ${f.target}:${f.target_port}${f.description ? ` · ${f.description}` : ""}` : undefined}
        loading={loading}
        error={error}
        missing={!f}
        cloneHref={f ? `/gateway/port-forwards/new/?${new URLSearchParams({ target: f.target, target_port: String(f.target_port), description: f.description ?? "" }).toString()}` : undefined}
        deleteEdit={f ? basedOn(forwardEdit("delete", f), view) : null}
        overview={
          f && (
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <GwCard flush title="Forward">
                <EntryValues
                  testId="forward-settings"
                  rows={[
                    ["Protocol", <Pill key="p" tone="info">{protocolLabel(f.protocol)}</Pill>],
                    ["WAN port", <span key="w" className="font-mono">{f.external_port}</span>],
                    ["Target", <span key="t" className="font-mono">{f.target}:{f.target_port}</span>],
                    [
                      "Target host",
                      reserved ? (
                        <a key="r" href={reservationHref(reserved.mac)} className="text-mesh-accent hover:underline">
                          {reserved.hostname || reserved.mac} (DHCP reservation)
                        </a>
                      ) : (
                        "no reservation: the address can change"
                      ),
                    ],
                    ["Source", "any"],
                    ["Filter", f.filter === "pass" ? "pass (no separate rule)" : "associated firewall rule"],
                    ["Description", f.description || "—"],
                  ]}
                />
              </GwCard>
              <GwCard flush title="Desired · applied · observed" testId="forward-state">
                <DesiredAppliedObserved
                  desired={
                    <>
                      → {f.target}:{f.target_port}
                      <div className="text-xs text-mesh-text-mute">generation {confirmed ?? "…"}</div>
                    </>
                  }
                  applied={
                    <>
                      {pending ? "awaiting confirm" : "in nftables"}
                      <div className="text-xs text-mesh-text-mute">{pending ? pending.target : `generation ${confirmed ?? "…"}`}</div>
                    </>
                  }
                  observed={
                    <>
                      dnat on WAN
                      <div className="text-xs text-mesh-text-mute">applied view of the Gateway API</div>
                    </>
                  }
                />
              </GwCard>
            </div>
          )
        }
        edit={f && <ForwardForm key={JSON.stringify(f)} original={f} view={view} />}
        history={<EntryHistory label={id} select={select} current={f} restore={(v, c, g) => basedOn(restoreEdit(forwardEdit, v, c, g), view)} />}
      />
    </PageTransition>
  );
}
