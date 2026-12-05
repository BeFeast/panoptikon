"use client";

import { Suspense } from "react";
import Link from "next/link";
import { Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { useChange } from "@/components/changes";
import {
  DesiredAppliedObserved,
  EmptyRow,
  GatewayError,
  GatewayHeader,
  LinkRow,
  PageTabs,
  Panel,
  SkeletonRows,
  TableShell,
  Tag,
  Th,
  useGateway,
  useGatewayAccess,
  useGatewaySync,
  useTab,
} from "@/components/gateway/GatewayUi";
import { useGatewayAction } from "@/components/gateway/GatewayChangeForm";
import { gwPaths } from "@/lib/gateway/api";
import { outboundEdit, outboundId } from "@/lib/gateway/edits";
import { forwardHref, protocolLabel } from "@/lib/gateway/labels";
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
  const tab = useTab(TABS);
  const forwards = useGateway<PortForward[]>(gwPaths.natForwards);
  const outbound = useGateway<Outbound>(gwPaths.natOutbound);
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];
  const { confirmed, pending } = useGatewaySync();
  const { pending: change } = useChange();
  const touched = new Set(change?.source === "gateway" ? change.fields.map((f) => f.host) : []);
  const list = [...(forwards.data ?? [])].sort((a, b) => a.external_port - b.external_port || a.protocol.localeCompare(b.protocol));
  const nameOf = (ip: string) => reservations.find((r) => r.ip === ip)?.hostname;

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-port-forwards">
        <GatewayHeader
          title="Port forwards"
          subtitle="What the internet can reach behind the Gateway. Every change is one generation with a 5-minute confirm."
          actions={
            <Button asChild>
              <Link href={`/gateway/port-forwards/new/${tab === "outbound" ? "?type=outbound" : ""}`} data-testid="add-port-forward">
                <Plus className="h-4 w-4" /> {tab === "outbound" ? "Add mapping" : "Add forward"}
              </Link>
            </Button>
          }
        />
        <PageTabs
          active={tab}
          tabs={[
            { id: "forwards", label: "Port forwards", count: forwards.data?.length },
            { id: "outbound", label: "Outbound NAT", count: outbound.data?.mappings.length },
          ]}
        />
        {tab === "forwards" ? (
          <>
            <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
              <Panel title="What the internet can reach" testId="exposure">
                <ul className="space-y-2 p-4 text-sm">
                  {!forwards.data && !forwards.error && <Skeleton className="h-16 w-full" />}
                  {list.map((f) => (
                    <li key={forwardId(f)} className="flex flex-wrap items-center gap-2">
                      <Tag tone="info">
                        {protocolLabel(f.protocol)} {f.external_port}
                      </Tag>
                      <span className="text-mesh-text">{f.description || nameOf(f.target) || "—"}</span>
                      <span className="font-mono text-xs text-mesh-text-mute">{f.target}</span>
                      <span className="ml-auto">
                        <Tag tone="warn">any source</Tag>
                      </span>
                    </li>
                  ))}
                  {forwards.data && list.length === 0 && <li className="text-mesh-text-mute">Nothing: no port forwards.</li>}
                </ul>
              </Panel>
              <Panel title="Module state" testId="module-state">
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
              </Panel>
            </div>
            <Panel title="Port forwards" aside={`${list.length} rules · prerouting dnat on WAN`}>
              <GatewayError error={forwards.error} className="m-3" />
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
                          <Tag tone="info">{protocolLabel(f.protocol)}</Tag>
                        </td>
                        <td className="px-3 py-3">
                          <Link href={forwardHref(f)} className="font-mono font-semibold text-mesh-text hover:text-mesh-accent">
                            {f.external_port}
                          </Link>
                          {touched.has(id) && <div className="mt-1"><Tag tone="warn">awaiting confirm</Tag></div>}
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
            </Panel>
          </>
        ) : (
          <OutboundTab outbound={outbound.data ?? null} error={outbound.error} />
        )}
      </div>
    </PageTransition>
  );
}

function OutboundTab({ outbound, error }: { outbound: Outbound | null; error: unknown }) {
  const access = useGatewayAccess();
  const { pending } = useChange();
  const action = useGatewayAction();
  const mappings = outbound?.mappings ?? [];
  return (
    <Panel
      title="Outbound NAT"
      aside={outbound ? `mode ${outbound.outbound_mode}${outbound.outbound_mode === "hybrid" ? ": automatic NAT plus the mappings below" : ""}` : undefined}
      testId="outbound"
    >
      <GatewayError error={error} className="m-3" />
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
          {mappings.map((m) => (
            <tr key={outboundId(m)} data-testid={`outbound-row-${outboundId(m)}`} className="border-t border-mesh-border">
              <td className="px-3 py-3 font-mono">{m.source}</td>
              <td className="px-3 py-3">{protocolLabel(m.protocol)}</td>
              <td className="px-3 py-3 font-mono">{m.source_port ?? "any"}</td>
              <td className="px-3 py-3">{m.static_port ? <Tag tone="ok">static</Tag> : <Tag>random</Tag>}</td>
              <td className="px-3 py-3 text-mesh-text-dim">{m.description || "—"}</td>
              <td className="px-3 py-3 text-right">
                <Button
                  size="icon"
                  variant="ghost"
                  aria-label={`Delete ${outboundId(m)}`}
                  disabled={!access.canWrite || !!pending || action.running}
                  onClick={() => void action.run(outboundEdit("delete", m))}
                >
                  <Trash2 className="h-4 w-4" />
                </Button>
              </td>
            </tr>
          ))}
        </tbody>
      </TableShell>
      {action.dialog}
    </Panel>
  );
}
