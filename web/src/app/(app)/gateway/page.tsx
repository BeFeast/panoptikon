"use client";

import Link from "next/link";
import { ArrowRightLeft, Globe, Network, Router } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { GatewayLoadError, GatewayPageHeader, StagedChangesPanel, useGw } from "@/components/gateway/GatewayUi";
import { gwPaths } from "@/lib/gateway/api";
import type { GatewayStatus, TransactionList } from "@/lib/gateway/types";
import { cn } from "@/lib/utils";

/** Gateway overview — placeholder until the full dashboard lands. */
export default function GatewayOverviewPage() {
  const status = useGw<GatewayStatus>(gwPaths.status, 30_000);
  const txs = useGw<TransactionList>(gwPaths.transactions);
  const s = status.data;

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayPageHeader
          icon={Router}
          title="Gateway"
          subtitle="Status of the Panoptikon Gateway and shortcuts to its settings."
          onRefresh={() => {
            void status.mutate();
            void txs.mutate();
          }}
        />
        <StagedChangesPanel />
        <section className="grid gap-4 md:grid-cols-3">
          {[
            { href: "/gateway/dns", icon: Globe, title: "DNS", text: "Host overrides, zones, domain overrides" },
            { href: "/gateway/dhcp", icon: Network, title: "DHCP", text: "Reservations and live leases" },
            { href: "/gateway/port-forwards", icon: ArrowRightLeft, title: "Port forwards", text: "Inbound NAT and outbound mappings" },
          ].map((l) => (
            <Link key={l.href} href={l.href} className="block">
              <Card className="h-full p-4 transition-colors hover:border-mesh-border-strong">
                <div className="flex items-center gap-3">
                  <l.icon className="h-5 w-5 text-mesh-accent" />
                  <div>
                    <div className="text-sm font-medium text-mesh-text">{l.title}</div>
                    <div className="t-small text-mesh-text-dim">{l.text}</div>
                  </div>
                </div>
              </Card>
            </Link>
          ))}
        </section>
        {status.error ? (
          <GatewayLoadError error={status.error} onRetry={() => void status.mutate()} />
        ) : (
          <div className="grid gap-4 lg:grid-cols-2">
            <Card>
              <CardHeader className="pb-2">
                <CardTitle className="t-h3">WAN</CardTitle>
                <CardDescription className="t-small">{s ? `${s.hostname} · panoptikon-gw ${s.version}` : "Loading…"}</CardDescription>
              </CardHeader>
              <CardContent className="space-y-2">
                {!s ? (
                  <Skeleton className="h-16 bg-mesh-surface-1" />
                ) : (
                  <>
                    <div className="flex items-center gap-2 text-sm">
                      <span className={cn("h-2 w-2 rounded-full", s.wan.link_up ? "bg-status-online" : "bg-status-offline")} />
                      <span className="text-mesh-text">{s.wan.link_up ? "Link up" : "Link down"}</span>
                      <span className="mono text-mesh-text-dim">{s.wan.ifname}</span>
                    </div>
                    <div className="mono text-sm text-mesh-text">{s.wan.ipv4 ?? "no address"}</div>
                    <div className="t-small text-mesh-text-dim">
                      {s.wan.mtu ? `MTU ${s.wan.mtu}` : null}
                      {s.wan.connected_since ? ` · up since ${new Date(s.wan.connected_since * 1000).toLocaleString()}` : null}
                      {s.wan.monitor?.state ? ` · monitor ${s.wan.monitor.state}` : null}
                      {typeof s.wan.monitor?.rtt_avg_ms === "number" ? ` · ${s.wan.monitor.rtt_avg_ms} ms` : null}
                    </div>
                  </>
                )}
              </CardContent>
            </Card>
            <Card>
              <CardHeader className="pb-2">
                <CardTitle className="t-h3">Services</CardTitle>
                <CardDescription className="t-small">
                  Generation {s?.generation.current ?? "—"}
                </CardDescription>
              </CardHeader>
              <CardContent>
                {!s ? (
                  <Skeleton className="h-16 bg-mesh-surface-1" />
                ) : (
                  <div className="grid grid-cols-2 gap-2">
                    {s.services.map((svc) => (
                      <div key={svc.name} className="flex items-center gap-2 text-xs">
                        <span className={cn("h-1.5 w-1.5 rounded-full", svc.active_state === "active" ? "bg-status-online" : "bg-status-offline")} />
                        <span className="mono text-mesh-text">{svc.name}</span>
                        <span className="text-mesh-text-mute">{svc.active_state}</span>
                      </div>
                    ))}
                  </div>
                )}
              </CardContent>
            </Card>
          </div>
        )}
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="t-h3">Recent changes</CardTitle>
          </CardHeader>
          <CardContent>
            {!txs.data ? (
              <Skeleton className="h-16 bg-mesh-surface-1" />
            ) : txs.data.generations.length === 0 ? (
              <p className="t-small text-mesh-text-dim">No generations yet.</p>
            ) : (
              <ul className="space-y-1.5" data-testid="gateway-generations">
                {txs.data.generations.slice(0, 10).map((g) => (
                  <li key={g.generation} className="flex flex-wrap items-center gap-2 text-xs">
                    <span className="mono text-mesh-text">#{g.generation}</span>
                    <span
                      className={cn(
                        g.status === "confirmed" || g.status === "no_change"
                          ? "text-status-online"
                          : g.status === "pending"
                            ? "text-status-warning"
                            : "text-status-offline",
                      )}
                    >
                      {g.status.replace("_", " ")}
                    </span>
                    <span className="text-mesh-text-mute">{new Date(g.created * 1000).toLocaleString()}</span>
                    <span className="text-mesh-text-dim">{g.actor ?? g.by}</span>
                    {g.reason && <span className="text-mesh-text-mute">· {g.reason}</span>}
                    {g.summary && <span className="mono truncate text-mesh-text-dim">{g.summary.split("\n")[0]}</span>}
                  </li>
                ))}
              </ul>
            )}
          </CardContent>
        </Card>
      </div>
    </PageTransition>
  );
}
