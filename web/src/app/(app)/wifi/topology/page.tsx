"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { Server } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { useMeshData } from "@/components/wifi/useMeshData";
import { Callout, Card } from "@/components/wifi/MeshParts";
import { formatClock, nodeHealth, nodeTitle, pendingMeshIps, shortIp, type NodeHealth } from "@/components/wifi/mesh";
import type { MeshManagedNode } from "@/lib/types";

const W = 760;
const BOX_W = 168;
const BOX_H = 58;

function stroke(h: NodeHealth): string {
  return h === "ok" ? "rgb(var(--mesh-accent))" : h === "down" ? "rgb(var(--mesh-bad))" : h === "unknown" ? "var(--mesh-border-strong)" : "rgb(var(--mesh-warn))";
}

function trim(s: string, n: number) {
  return s.length > n ? `${s.slice(0, n - 1)}…` : s;
}

/** Wi-Fi · Topology: the primary, its satellites and how each one is linked. */
export default function WifiTopologyPage() {
  const router = useRouter();
  const { state, labels, error } = useMeshData();
  const nodes = state?.nodes ?? [];
  const primary = nodes.find((n) => n.is_primary) ?? null;
  const sats = nodes.filter((n) => !n.is_primary);
  const pendingIps = pendingMeshIps(state);
  const gap = sats.length > 0 ? (W - 40) / sats.length : W;
  const satX = (i: number) => 20 + gap * i + (gap - BOX_W) / 2;
  const height = sats.length ? 330 : 200;

  const open = (n: MeshManagedNode) => router.push(`/wifi/node/?ip=${encodeURIComponent(n.ip)}`);

  const nodeBox = (n: MeshManagedNode, x: number, y: number) => {
    const h = nodeHealth(n, pendingIps);
    return (
      <g
        key={n.ip}
        data-testid="topo-node"
        data-ip={n.ip}
        data-health={h}
        role="link"
        tabIndex={0}
        aria-label={`${nodeTitle(n, labels)} ${n.ip}`}
        className="cursor-pointer focus:outline-none"
        onClick={() => open(n)}
        onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && open(n)}
      >
        <rect x={x} y={y} width={BOX_W} height={BOX_H} rx={8} fill="rgb(var(--mesh-surface-2))" stroke={stroke(h)} strokeWidth={1.5} />
        <text x={x + 10} y={y + 21} fill="rgb(var(--mesh-text))" fontSize={12.5} fontWeight={600}>
          {trim(nodeTitle(n, labels), 20)}
        </text>
        <text x={x + 10} y={y + 40} fill="rgb(var(--mesh-text-mute))" fontSize={10.5} fontFamily="var(--font-mono)">
          {shortIp(n.ip)} · {n.is_primary ? "primary" : "satellite"}
          {h === "drift" ? " · drift" : h === "pending" ? " · confirm" : h === "down" ? " · down" : ""}
        </text>
      </g>
    );
  };

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="wifi-topology-page">
        <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
          <div className="min-w-0">
            <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Wi-Fi · Xiaomi mesh</div>
            <h1 className="t-h1 mt-1 text-mesh-text">Topology</h1>
            <p className="mt-1 text-sm text-mesh-text-dim">
              From the primary&apos;s topology graph, polled {formatClock(state?.polled_at)}. Solid: wired backhaul; dashed: wireless. Click a node to open it.
            </p>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" asChild>
              <Link href="/wifi/">Mesh</Link>
            </Button>
            <Button variant="outline" asChild>
              <Link href="/mesh/">Client map</Link>
            </Button>
          </div>
        </div>
        {error && <Callout tone="bad">Could not load the mesh state: {error}</Callout>}
        {state?.topology_ok === false && (
          <Callout tone="warn" testId="topo-unreadable">
            The topology graph could not be read{state.topology_error ? `: ${state.topology_error}` : ""}. Links below are from the last node reports.
          </Callout>
        )}
        <Card title="Mesh">
          {!state ? (
            <Skeleton className="h-72" />
          ) : !primary ? (
            <p className="text-sm text-mesh-text-dim">No poll yet: the primary has not been observed.</p>
          ) : (
            <div className="overflow-x-auto">
              <svg viewBox={`0 0 ${W} ${height}`} className="block h-auto w-full min-w-[640px]" role="img" aria-label="Mesh topology" data-testid="topo-svg">
                {/* Controller LAN → primary uplink */}
                <path d={`M${W / 2} 62 V100`} stroke="rgb(var(--mesh-accent))" strokeWidth={2} fill="none" />
                <rect x={W / 2 - 90} y={18} width={180} height={44} rx={6} fill="rgb(var(--mesh-surface-1))" stroke="var(--mesh-border-strong)" />
                <text x={W / 2 - 80} y={36} fill="rgb(var(--mesh-text))" fontSize={12}>
                  LAN · Controller
                </text>
                <text x={W / 2 - 80} y={52} fill="rgb(var(--mesh-text-mute))" fontSize={10.5} fontFamily="var(--font-mono)">
                  wired uplink of the primary
                </text>
                {sats.map((s, i) => {
                  const x = satX(i) + BOX_W / 2;
                  const wired = s.backhaul === "wired";
                  const unknown = !s.backhaul;
                  return (
                    <path
                      key={`l-${s.ip}`}
                      data-testid="topo-link"
                      data-backhaul={s.backhaul ?? "unknown"}
                      d={`M${W / 2} ${100 + BOX_H} V${190} H${x} V${230}`}
                      stroke={unknown ? "var(--mesh-border-strong)" : wired ? "rgb(var(--mesh-ok))" : "#a78bfa"}
                      strokeWidth={2}
                      strokeDasharray={wired || unknown ? undefined : "5 5"}
                      fill="none"
                    />
                  );
                })}
                {nodeBox(primary, W / 2 - BOX_W / 2, 100)}
                {sats.map((s, i) => nodeBox(s, satX(i), 230))}
              </svg>
            </div>
          )}
          <div className="mt-3 flex flex-wrap gap-x-5 gap-y-1 text-xs text-mesh-text-dim">
            <span className="inline-flex items-center gap-1.5">
              <span className="h-0.5 w-5 bg-mesh-ok" /> wired backhaul
            </span>
            <span className="inline-flex items-center gap-1.5">
              <span className="h-0.5 w-5 border-t-2 border-dashed border-[#a78bfa]" /> wireless backhaul
            </span>
            <span className="inline-flex items-center gap-1.5">
              <span className="h-2 w-2 rounded-full bg-mesh-warn" /> drift or awaiting confirm
            </span>
            <span className="inline-flex items-center gap-1.5">
              <span className="h-2 w-2 rounded-full bg-mesh-bad" /> unreachable
            </span>
          </div>
        </Card>
        {state && (
          <div className="grid gap-4 md:grid-cols-2">
            <Card title="Satellites">
              <p className="text-sm text-mesh-text-dim" data-testid="topo-satellites">
                {state.satellites_seen ?? 0} of {state.expected_satellites} expected satellites in the graph;{" "}
                {sats.filter((s) => s.backhaul === "wired").length} on wired backhaul.
              </p>
            </Card>
            <Card title="Unverified entries">
              {state.untrusted_nodes && state.untrusted_nodes.length > 0 ? (
                <ul className="space-y-1 text-sm text-mesh-text-dim">
                  {state.untrusted_nodes.map((u) => (
                    <li key={u.ip} className="flex gap-2">
                      <Server aria-hidden className="mt-0.5 h-3.5 w-3.5 text-mesh-warn" />
                      <span className="font-mono">{u.ip}</span> · {u.reason}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-sm text-mesh-text-dim">None: every node in the graph passed the identity check.</p>
              )}
            </Card>
          </div>
        )}
      </div>
    </PageTransition>
  );
}
