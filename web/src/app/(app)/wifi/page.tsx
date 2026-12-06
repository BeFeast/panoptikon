"use client";

import { useState } from "react";
import Link from "next/link";
import { Info, Network, RefreshCw, Settings, ShieldCheck } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { useMeshData } from "@/components/wifi/useMeshData";
import { MeshActionDialog, actionBlock, type MeshActionKind } from "@/components/wifi/MeshActionDialog";
import { BackhaulBadge, Callout, Card, HealthBadge, HealthDot, Kpi, LoginBudget, RoleBadge } from "@/components/wifi/MeshParts";
import {
  WRITES_DISABLED_NOTE,
  driftLabel,
  fixableDrift,
  formatClock,
  formatUptime,
  nodeHealth,
  nodeTitle,
  pendingMeshIps,
  radioSummary,
  radioValue,
  shortIp,
  writesOff,
} from "@/components/wifi/mesh";
import type { MeshManageState, MeshManagedNode } from "@/lib/types";

function nodeHref(ip: string) {
  return `/wifi/node/?ip=${encodeURIComponent(ip)}`;
}

/** Wi-Fi · Mesh: every node with its role, place, radio and login budget. */
export default function WifiMeshPage() {
  const { state, labels, error, refresh } = useMeshData();
  const [action, setAction] = useState<{ kind: MeshActionKind; node: MeshManagedNode } | null>(null);
  const pendingIps = pendingMeshIps(state);
  const nodes = state?.nodes ?? [];
  const drifted = nodes.filter((n) => n.drift.length > 0);
  const satellites = nodes.filter((n) => !n.is_primary);
  const wired = satellites.filter((n) => n.backhaul === "wired").length;
  const up = nodes.filter((n) => n.api_ok).length;
  const lowest = nodes.reduce<MeshManagedNode | null>((a, n) => (!a || n.login_budget.remaining < a.login_budget.remaining ? n : a), null);
  const target = state?.config.desired.radio ?? null;

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="wifi-mesh-page">
        <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
          <div className="min-w-0">
            <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Wi-Fi · Xiaomi mesh</div>
            <h1 className="t-h1 mt-1 text-mesh-text">Mesh</h1>
            <p className="mt-1 text-sm text-mesh-text-dim" data-testid="wifi-subtitle">
              {!state ? (
                <Skeleton className="h-4 w-96" />
              ) : (
                <>
                  {nodes.length} nodes ({satellites.length} satellites) · polled {formatClock(state.polled_at)} · desired radio:{" "}
                  {radioSummary(target)}
                  {state.config.desired.mlo_off_on_primary ? ", MLO off on the primary" : ""}.
                </>
              )}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="outline" asChild>
              <Link href="/wifi/topology/">
                <Network className="h-4 w-4" /> Topology
              </Link>
            </Button>
            <Button variant="outline" asChild>
              <Link href="/mesh/health/">
                <Settings className="h-4 w-4" /> Mesh settings
              </Link>
            </Button>
            <Button variant="outline" onClick={refresh} aria-label="Reload mesh state">
              <RefreshCw className="h-4 w-4" /> Reload
            </Button>
          </div>
        </div>

        {error && <Callout tone="bad">Could not load the mesh state: {error}</Callout>}
        {state && !state.configured && (
          <Callout tone="info" testId="wifi-not-configured">
            The Xiaomi mesh is not configured. Set the primary address and password in{" "}
            <Link className="underline" href="/settings/xiaomi-mesh/">
              Settings · Xiaomi mesh
            </Link>
            .
          </Callout>
        )}
        {state && state.configured && writesOff(state) && (
          <Callout tone="info" testId="wifi-writes-disabled">
            {WRITES_DISABLED_NOTE} Fix and Reboot stay off; overview, nodes, topology, labels, login budget and history work as usual.
          </Callout>
        )}
        {state && state.configured && !state.config.manage_enabled && (
          <Callout tone="info" testId="wifi-read-only">
            Read-only: Fix and Reboot stay off until write actions are enabled in{" "}
            <Link className="underline" href="/mesh/health/">
              Mesh settings
            </Link>
            .
          </Callout>
        )}

        <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
          <Kpi testId="kpi-nodes" label="Nodes up" value={state ? `${up} / ${nodes.length}` : "—"} sub={`primary + ${satellites.length} satellites`} />
          <Kpi testId="kpi-backhaul" label="Backhaul" value={state ? `${wired} / ${satellites.length} wired` : "—"} sub="satellites on Ethernet" />
          <Kpi
            testId="kpi-drift"
            label="Radio drift"
            value={state ? drifted.length : "—"}
            sub={drifted.length ? drifted.map((n) => `${shortIp(n.ip)} ${nodeTitle(n, labels)}`).join(", ") : "all nodes match"}
          />
          <Kpi
            testId="kpi-budget"
            label="Login budget"
            value={lowest ? `${lowest.login_budget.remaining} left` : "—"}
            sub={lowest ? `lowest: ${nodeTitle(lowest, labels)} (${shortIp(lowest.ip)}), today` : "per node, per day"}
          />
        </div>

        <div className="grid gap-4 xl:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
          <ModuleState state={state} drifted={drifted} labels={labels} pendingIps={pendingIps} />
          <DriftCallout state={state} drifted={drifted} labels={labels} onFix={(node) => setAction({ kind: "fix", node })} />
        </div>

        <div className="grid gap-4 md:grid-cols-2" data-testid="wifi-node-cards">
          {!state
            ? [0, 1, 2, 3].map((i) => <Skeleton key={i} className="h-56 rounded-lg" />)
            : nodes.map((n) => (
                <NodeCard
                  key={n.ip}
                  node={n}
                  state={state}
                  labels={labels}
                  pendingIps={pendingIps}
                  onFix={() => setAction({ kind: "fix", node: n })}
                />
              ))}
        </div>
        {state && state.untrusted_nodes && state.untrusted_nodes.length > 0 && (
          <Callout tone="warn" testId="wifi-untrusted">
            {state.untrusted_nodes.length} topology entr{state.untrusted_nodes.length === 1 ? "y" : "ies"} failed the identity check and
            are never polled: {state.untrusted_nodes.map((u) => `${u.ip} (${u.reason})`).join("; ")}.
          </Callout>
        )}
      </div>
      <MeshActionDialog
        kind={action?.kind ?? "fix"}
        node={action ? state?.nodes.find((n) => n.ip === action.node.ip) ?? action.node : null}
        state={state}
        labels={labels}
        open={action !== null}
        onOpenChange={(o) => !o && setAction(null)}
        onStarted={() => refresh()}
      />
    </PageTransition>
  );
}

function StateBox({ label, main, sub, testId }: { label: string; main: React.ReactNode; sub?: React.ReactNode; testId: string }) {
  return (
    <div data-testid={testId} className="mesh-card-2 min-w-0 p-3">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-sm text-mesh-text">{main}</div>
      {sub && <div className="mt-0.5 text-sm text-mesh-text-mute">{sub}</div>}
    </div>
  );
}

function ModuleState({
  state,
  drifted,
  labels,
  pendingIps,
}: {
  state: MeshManageState | null;
  drifted: MeshManagedNode[];
  labels: Record<string, string>;
  pendingIps: string[];
}) {
  const lastFix = state?.recent_actions.find((a) => a.kind === "fix" && a.state !== "refused");
  const status = pendingIps.length ? "awaiting confirm" : drifted.length ? `${drifted.length} drift` : "matches desired";
  return (
    <Card
      testId="wifi-module-state"
      title="Module state"
      right={
        <span
          data-testid="wifi-sync"
          className="inline-flex items-center gap-1.5 rounded-full border border-mesh-border-strong px-2.5 py-0.5 font-mono text-[11px] text-mesh-text-dim"
        >
          <span aria-hidden className={`h-2 w-2 rounded-full ${pendingIps.length || drifted.length ? "bg-mesh-warn" : "bg-mesh-ok"}`} />
          {status}
        </span>
      }
    >
      {!state ? (
        <Skeleton className="h-20" />
      ) : (
        <div className="grid gap-2 sm:grid-cols-3">
          <StateBox testId="state-desired" label="Desired" main={radioSummary(state.config.desired.radio)} sub="Controller SQLite" />
          <StateBox
            testId="state-applied"
            label="Applied"
            main={pendingIps.length ? "Fix applied" : lastFix ? `last Fix ${formatClock(lastFix.requested_at)}` : "no Fix yet"}
            sub={pendingIps.length ? "restores unless confirmed" : lastFix ? `${lastFix.node_ip} · ${lastFix.state}` : "re-applies drifted fields only"}
          />
          <StateBox
            testId="state-observed"
            label="Observed"
            main={
              drifted.length ? (
                <span className="text-mesh-warn">
                  {drifted.length} node{drifted.length === 1 ? "" : "s"} differ{drifted.length === 1 ? "s" : ""}
                </span>
              ) : (
                "all nodes match"
              )
            }
            sub={
              drifted.length
                ? drifted
                    .map((n) => `${shortIp(n.ip)} ${nodeTitle(n, labels)}: ${n.drift.map((d) => `${driftLabel(d.field)} ${radioValue(d.field, d.got)}`).join(", ")}`)
                    .join("; ")
                : `polled ${formatClock(state.polled_at)}`
            }
          />
        </div>
      )}
    </Card>
  );
}

function DriftCallout({
  state,
  drifted,
  labels,
  onFix,
}: {
  state: MeshManageState | null;
  drifted: MeshManagedNode[];
  labels: Record<string, string>;
  onFix: (n: MeshManagedNode) => void;
}) {
  if (!state) return <Skeleton className="h-32 rounded-lg" />;
  const n = drifted[0];
  if (!n) {
    return (
      <Callout tone="ok" testId="wifi-drift-callout">
        <div className="flex gap-2.5">
          <ShieldCheck aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-ok" />
          <p>
            <b>All nodes match the desired radio.</b> Checked every {state.config.poll_interval_minutes} min without extra logins.
          </p>
        </div>
      </Callout>
    );
  }
  const block = actionBlock("fix", n, state);
  return (
    <Callout tone="warn" testId="wifi-drift-callout">
      <div className="flex gap-2.5">
        <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-warn" />
        <div className="min-w-0">
          <p>
            <b>
              {nodeTitle(n, labels)} ({shortIp(n.ip)}) drifted:
            </b>{" "}
            {n.drift.map((d) => `${driftLabel(d.field)} ${radioValue(d.field, d.got)} (desired ${radioValue(d.field, d.want)})`).join("; ")}.
          </p>
          <div className="mt-3 flex flex-wrap gap-2">
            <Button size="sm" variant="outline" asChild>
              <Link href={nodeHref(n.ip)}>Open node</Link>
            </Button>
            {fixableDrift(n).length > 0 && (
              <Button size="sm" variant="outline" onClick={() => onFix(n)} disabled={writesOff(state)} title={block ?? undefined}>
                Fix drift…
              </Button>
            )}
          </div>
        </div>
      </div>
    </Callout>
  );
}

function NodeCard({
  node,
  state,
  labels,
  pendingIps,
  onFix,
}: {
  node: MeshManagedNode;
  state: MeshManageState;
  labels: Record<string, string>;
  pendingIps: string[];
  onFix: () => void;
}) {
  const health = nodeHealth(node, pendingIps);
  const r = node.radio;
  const target = node.target;
  const width = node.drift.some((d) => d.field === "band5_bandwidth" || d.field === "band5_channel");
  return (
    <section data-testid="wifi-node-card" data-ip={node.ip} className="mesh-card min-w-0 rounded-lg">
      <header className="flex items-center gap-2 border-b border-mesh-border px-4 py-3">
        <HealthDot health={health} />
        <h2 className="min-w-0 truncate text-[15px] font-semibold text-mesh-text" data-testid="node-title">
          {nodeTitle(node, labels)} <span className="font-mono text-sm font-medium text-mesh-text-mute">{shortIp(node.ip)}</span>
        </h2>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          <RoleBadge node={node} />
          <HealthBadge node={node} health={health} />
        </div>
      </header>
      <div className="space-y-3 p-4">
        <div className="text-[13px] text-mesh-text-dim" data-testid="node-place">
          {labels[node.ip] ? (
            <>
              {node.name ? <>Xiaomi name: <span className="font-mono">{node.name}</span> · </> : null}
              {node.ip}
            </>
          ) : (
            <>No place label yet · {node.ip}</>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px] text-mesh-text-dim">
          <BackhaulBadge node={node} />
          <span>
            up <b className="text-mesh-text">{formatUptime(node.uptime_s)}</b>
          </span>
          <span>
            login <b className="text-mesh-text">{node.last_login_s !== null ? `${node.last_login_s.toFixed(2)} s` : "—"}</b>
          </span>
        </div>
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[12.5px]">
          <dt className="text-mesh-text-mute">5 GHz</dt>
          <dd className="font-mono text-mesh-text">
            {r?.band5_on === false ? "off" : `${radioValue("band5_bandwidth", r?.band5_bandwidth)} · ch ${radioValue("band5_channel", r?.band5_channel)}`}
            {width && (
              <span className="ml-2 rounded border border-mesh-warn/40 px-1 text-[11px] text-mesh-warn">
                desired {radioValue("band5_bandwidth", target.band5_bandwidth)} · ch {target.band5_channel}
              </span>
            )}
          </dd>
          <dt className="text-mesh-text-mute">2.4 GHz</dt>
          <dd className="font-mono text-mesh-text">{radioValue("band24_on", r?.band24_on)}</dd>
          {node.is_primary && (
            <>
              <dt className="text-mesh-text-mute">MLO</dt>
              <dd className="font-mono text-mesh-text">{node.mlo ?? "—"}</dd>
            </>
          )}
        </dl>
        <LoginBudget node={node} testId={`budget-${node.ip}`} />
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" asChild>
            <Link href={nodeHref(node.ip)} data-testid="node-open">
              Open
            </Link>
          </Button>
          {fixableDrift(node).length > 0 && state.config.manage_enabled && (
            <Button
              size="sm"
              variant="outline"
              onClick={onFix}
              disabled={writesOff(state)}
              title={writesOff(state) ? WRITES_DISABLED_NOTE : undefined}
              data-testid="node-fix"
            >
              Fix drift…
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}
