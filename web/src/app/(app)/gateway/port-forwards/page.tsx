"use client";

import { Suspense } from "react";
import Link from "next/link";
import { Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { useChange } from "@/components/changes";
import { GatewayHeader, GwCard, Pill, useCanWrite } from "@/components/gateway-ops/GatewayUi";
import { DesiredAppliedObserved, EmptyRow, ErrorNote, LinkRow, QueryTabs, SkeletonRows, TableShell, Th, useDesiredSnapshot, useGateway, useGenerationInfo, useTab } from "@/components/gateway/GatewayUi";
import { useGatewayAction } from "@/components/gateway/GatewayChangeForm";
import { outboundEdit, outboundId } from "@/lib/gateway/edits";
import { basedOn } from "@/lib/gateway/changes";
import { forwardHref, gwPaths, protocolLabel } from "@/lib/gateway/labels";
import type { OutboundMapping, PortForward, Reservation } from "@/lib/gateway/types";
import { forwardId } from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const TABS = ["forwards", "outbound"] as const;

export default function GatewayPortForwardsPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <PortForwardsPage />
    </Suspense>
  );
}

interface Outbound {
  outbound_mode: "automatic" | "hybrid";
  mappings: OutboundMapping[];
}

function PortForwardsPage() {
  const gw = useGenerationInfo();
  const tab = useTab(TABS);
  const forwards = useGateway<PortForward[]>(gwPaths.natForwards);
  const outbound = useGateway<Outbound>(gwPaths.natOutbound);
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];
  const { confirmed, pending } = gw;
  const { pending: change } = useChange();
  const touched = new Set(change?.module === "gateway" ? change.fields.map((f) => f.host) : []);
  const list = [...(forwards.data ?? [])].sort((a, b) => a.external_port - b.external_port || a.protocol.localeCompare(b.protocol));
  const nameOf = (ip: string) => reservations.find((r) => r.ip === ip)?.hostname;

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-port-forwards">
        <GatewayHeader
          status={gw.status}
          title="Port forwards"
          sub="What the internet can reach behind the Gateway. Every change is one generation with a 5-minute confirm."
          actions={
            <Button asChild>
              <Link href={`/gateway/port-forwards/new/${tab === "outbound" ? "?type=outbound" : ""}`} data-testid="add-port-forward">
                <Plus className="h-4 w-4" /> {tab === "outbound" ? "Add mapping" : "Add forward"}
              </Link>
            </Button>
          }
        />
        <QueryTabs
          label="Sections"
          active={tab}
          tabs={[
            { id: "forwards", label: "Port forwards", count: forwards.data?.length },
            { id: "outbound", label: "Outbound NAT", count: outbound.data?.mappings.length },
          ]}
        />
        {tab === "forwards" ? (
          <>
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <GwCard flush title="What the internet can reach" testId="exposure">
                <ul className="space-y-2 p-4 text-sm">
                  {!forwards.data && !forwards.error && <Skeleton className="h-16 w-full" />}
                  {list.map((f) => (
                    <li key={forwardId(f)} className="flex flex-wrap items-center gap-2">
                      <Pill tone="info">
                        {protocolLabel(f.protocol)} {f.external_port}
                      </Pill>
                      <span className="text-mesh-text">{f.description || nameOf(f.target) || "—"}</span>
                      <span className="font-mono text-xs text-mesh-text-mute">{f.target}</span>
                      <span className="ml-auto">
                        <Pill tone="warn">any source</Pill>
                      </span>
                    </li>
                  ))}
                  {forwards.data && list.length === 0 && <li className="text-mesh-text-mute">Nothing: no port forwards.</li>}
                </ul>
              </GwCard>
              <GwCard flush title="Module state" testId="module-state">
                <DesiredAppliedObserved
                  desired={
                    <>
                      generation {confirmed ?? "…"} confirmed
                      <div className="text-xs text-mesh-text-mute">store on the Gateway</div>
                    </>
                  }
                  applied={
                    <>
                      {pending ? pending.target : `generation ${confirmed ?? "…"}`} active
                      <div className="text-xs text-mesh-text-mute">{pending ? "rolls back unless confirmed" : "apply actions finished"}</div>
                    </>
                  }
                  observed={
                    <>
                      {list.length} forwards in the ruleset
                      <div className="text-xs text-mesh-text-mute">applied view of the Gateway API</div>
                    </>
                  }
                />
              </GwCard>
            </div>
            <GwCard flush title="Port forwards" right={`${list.length} rules · prerouting dnat on WAN`}>
              <ErrorNote error={forwards.error} className="m-3" />
              <TableShell testId="port-forwards">
                <thead>
                  <tr>
                    <Th>Proto</Th>
                    <Th>WAN port</Th>
                    <Th>Target</Th>
                    <Th>Description</Th>
                    <Th>Filter</Th>
                  </tr>
                </thead>
                <tbody>
                  {!forwards.data && !forwards.error && <SkeletonRows cols={5} />}
                  {forwards.data && list.length === 0 && <EmptyRow cols={5}>No port forwards: nothing behind the Gateway is reachable from the internet.</EmptyRow>}
                  {list.map((f) => {
                    const id = forwardId(f);
                    return (
                      <LinkRow key={id} href={forwardHref(f)} testId={`forward-row-${id}`} pending={touched.has(id)}>
                        <td className="px-3 py-3">
                          <Pill tone="info">{protocolLabel(f.protocol)}</Pill>
                        </td>
                        <td className="px-3 py-3">
                          <Link href={forwardHref(f)} className="font-mono font-semibold text-mesh-text hover:text-mesh-accent">
                            {f.external_port}
                          </Link>
                          {touched.has(id) && <div className="mt-1"><Pill tone="warn">awaiting confirm</Pill></div>}
                        </td>
                        <td className="px-3 py-3">
                          <div className="font-mono text-mesh-text">→ {f.target}:{f.target_port}</div>
                          <div className="font-mono text-[11px] text-mesh-text-mute">{nameOf(f.target) ?? "no reservation"}</div>
                        </td>
                        <td className="px-3 py-3 text-mesh-text-dim">{f.description || "—"}</td>
                        <td className="px-3 py-3 text-xs text-mesh-text-mute">{f.filter === "pass" ? "pass" : "associated rule"}</td>
                      </LinkRow>
                    );
                  })}
                </tbody>
              </TableShell>
            </GwCard>
          </>
        ) : (
          <OutboundTab error={outbound.error} />
        )}
      </div>
    </PageTransition>
  );
}

function OutboundTab({ error: listError }: { error: unknown }) {
  const access = useCanWrite("apply_desired_state");
  const { pending } = useChange();
  const action = useGatewayAction();
  // Rows and the ETag edits are planned on come from one confirmed snapshot:
  // a Delete from a stale view is refused (412), never applied to rows the
  // operator did not see.
  const snap = useDesiredSnapshot();
  const snapshot = snap.error ? null : snap.data;
  const outbound: Outbound | null = snapshot ? { outbound_mode: snapshot.state.nat.outbound_mode, mappings: snapshot.state.nat.outbound_mappings } : null;
  const mappings = outbound?.mappings ?? [];
  const error = listError ?? snap.error;
  return (
    <GwCard flush
      title="Outbound NAT"
      right={outbound ? `mode ${outbound.outbound_mode}${outbound.outbound_mode === "hybrid" ? ": automatic NAT plus the mappings below" : ""}` : undefined}
      testId="outbound"
    >
      <ErrorNote error={error} className="m-3" />
      {action.error && <p role="alert" className="px-4 py-2 text-sm text-status-offline">{action.error}</p>}
      <TableShell testId="outbound-mappings" minWidth={620}>
        <thead>
          <tr>
            <Th>Source</Th>
            <Th>Protocol</Th>
            <Th>Source port</Th>
            <Th>Static port</Th>
            <Th>Description</Th>
            <Th className="text-right"> </Th>
          </tr>
        </thead>
        <tbody>
          {!outbound && !error && <SkeletonRows cols={6} />}
          {outbound && mappings.length === 0 && <EmptyRow cols={6}>No static-port mappings: every LAN client is masqueraded with random ports.</EmptyRow>}
          {mappings.map((m, i) => (
            // Mappings may repeat (imported rule order): rows are positions.
            <tr key={i} data-testid={`outbound-row-${i + 1}`} data-mapping={outboundId(m)} className="border-t border-mesh-border">
              <td className="px-3 py-3 font-mono">{m.source}</td>
              <td className="px-3 py-3">{protocolLabel(m.protocol)}</td>
              <td className="px-3 py-3 font-mono">{m.source_port ?? "any"}</td>
              <td className="px-3 py-3">{m.static_port ? <Pill tone="ok">static</Pill> : <Pill tone="off">random</Pill>}</td>
              <td className="px-3 py-3 text-mesh-text-dim">{m.description || "—"}</td>
              <td className="px-3 py-3 text-right">
                <Button
                  size="icon"
                  variant="ghost"
                  aria-label={`Delete row ${i + 1}: ${outboundId(m)}`}
                  disabled={!access.allowed || !!pending || action.running || !!error || !snapshot}
                  onClick={() => snapshot && void action.run(basedOn(outboundEdit("delete", m, undefined, i), snapshot))}
                >
                  <Trash2 className="h-4 w-4" />
                </Button>
              </td>
            </tr>
          ))}
        </tbody>
      </TableShell>
      {action.dialog}
    </GwCard>
  );
}
