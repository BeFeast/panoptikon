"use client";

import { Suspense, useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { ArrowLeft, Loader2, Power, RefreshCw, Save, Wrench } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageTransition } from "@/components/PageTransition";
import { ChangeStatusPill, useOptionalChange } from "@/components/changes";
import { useMeshData } from "@/components/wifi/useMeshData";
import { MeshActionDialog, actionBlock, type MeshActionKind } from "@/components/wifi/MeshActionDialog";
import { BackhaulBadge, Callout, Card, HealthBadge, LoginBudget, RoleBadge } from "@/components/wifi/MeshParts";
import {
  RADIO_ROWS,
  WRITES_DISABLED_NOTE,
  driftLabel,
  fixableDrift,
  formatClock,
  formatUptime,
  nodeHealth,
  nodeTitle,
  observed,
  pendingMeshIps,
  radioSummary,
  radioValue,
  shortIp,
  writesOff,
} from "@/components/wifi/mesh";
import { fetchMeshClients, fetchMeshLatency, saveMeshLabel } from "@/lib/api";
import { fetchChanges, type Change } from "@/lib/changes";
import type { MeshClientsResponse, MeshLoginSample, MeshManageState, MeshManagedNode } from "@/lib/types";

const TABS = ["overview", "radio", "clients", "budget", "history"] as const;
type Tab = (typeof TABS)[number];

export default function WifiNodePage() {
  return (
    <Suspense fallback={<Skeleton className="mt-4 h-64 rounded-lg" />}>
      <NodeRoute />
    </Suspense>
  );
}

function NodeRoute() {
  const params = useSearchParams();
  const ip = params.get("ip") ?? "";
  const t = params.get("tab");
  const initial: Tab = (TABS as readonly string[]).includes(t ?? "") ? (t as Tab) : "overview";
  return <NodeDetail key={ip} ip={ip} initialTab={initial} />;
}

function NodeDetail({ ip, initialTab }: { ip: string; initialTab: Tab }) {
  const { state, labels, setLabels, error, refresh } = useMeshData();
  const [tab, setTab] = useState<Tab>(initialTab);
  const [action, setAction] = useState<MeshActionKind | null>(null);
  const node = state?.nodes.find((n) => n.ip === ip) ?? null;

  if (!state) {
    return error ? <Callout tone="bad">Could not load the mesh state: {error}</Callout> : <Skeleton className="mt-4 h-64 rounded-lg" />;
  }
  if (!node) {
    return (
      <div className="mesh-card mt-4 rounded-lg p-6 text-sm text-mesh-text-dim" data-testid="wifi-node-missing">
        Node {ip || "?"} is not in the latest poll.{" "}
        <Link className="underline" href="/wifi/">
          Back to the mesh
        </Link>
      </div>
    );
  }
  const pendingIps = pendingMeshIps(state);
  const health = nodeHealth(node, pendingIps);
  const drift = fixableDrift(node);
  const fixBlock = actionBlock("fix", node, state);
  const rebootBlock = actionBlock("reboot", node, state);

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="wifi-node-page" data-ip={node.ip}>
        <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
          <div className="min-w-0 space-y-1">
            <Link href="/wifi/" className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-mesh-text" aria-label="Back to the mesh">
              <ArrowLeft className="h-3.5 w-3.5" /> Mesh
            </Link>
            <h1 className="t-h1 text-mesh-text" data-testid="wifi-node-title">
              {nodeTitle(node, labels)} <span className="font-mono text-mesh-text-mute">· {shortIp(node.ip)}</span>
            </h1>
            <div className="flex flex-wrap items-center gap-1.5 text-xs text-mesh-text-dim">
              <span className="font-mono">{node.ip}</span>
              <RoleBadge node={node} />
              <BackhaulBadge node={node} />
              <HealthBadge node={node} health={health} />
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="outline" onClick={refresh} aria-label="Reload node state">
              <RefreshCw className="h-4 w-4" /> Reload
            </Button>
            {state.config.manage_enabled && (
              <>
                <Button
                  variant="outline"
                  className="border-mesh-bad/50 text-mesh-bad"
                  onClick={() => setAction("reboot")}
                  disabled={writesOff(state)}
                  title={rebootBlock ?? undefined}
                  data-testid="node-reboot"
                >
                  <Power className="h-4 w-4" /> Reboot…
                </Button>
                {drift.length > 0 && (
                  <Button
                    onClick={() => setAction("fix")}
                    disabled={writesOff(state)}
                    title={fixBlock ?? undefined}
                    data-testid="node-fix"
                  >
                    <Wrench className="h-4 w-4" /> Fix drift…
                  </Button>
                )}
              </>
            )}
          </div>
        </div>

        {writesOff(state) && (
          <Callout tone="info" testId="wifi-writes-disabled">
            {WRITES_DISABLED_NOTE}
          </Callout>
        )}

        <Tabs value={tab} onValueChange={(v) => setTab(v as Tab)}>
          <TabsList aria-label="Node sections">
            <TabsTrigger value="overview">Overview</TabsTrigger>
            <TabsTrigger value="radio">
              Radio{node.drift.length ? <span className="ml-1.5 rounded bg-mesh-warn/20 px-1 font-mono text-[10px] text-mesh-warn">{node.drift.length}</span> : null}
            </TabsTrigger>
            <TabsTrigger value="clients">Clients</TabsTrigger>
            <TabsTrigger value="budget">Login budget</TabsTrigger>
            <TabsTrigger value="history">History</TabsTrigger>
          </TabsList>
          <TabsContent value="overview" className="mt-4">
            <OverviewTab node={node} state={state} labels={labels} onSaved={(place) => setLabels({ ...labels, [node.ip]: place })} onFix={() => setAction("fix")} />
          </TabsContent>
          <TabsContent value="radio" className="mt-4">
            <RadioTab node={node} state={state} onFix={() => setAction("fix")} />
          </TabsContent>
          <TabsContent value="clients" className="mt-4">
            {tab === "clients" && <ClientsTab node={node} />}
          </TabsContent>
          <TabsContent value="budget" className="mt-4">
            {tab === "budget" && <BudgetTab node={node} state={state} />}
          </TabsContent>
          <TabsContent value="history" className="mt-4">
            {tab === "history" && <HistoryTab node={node} state={state} />}
          </TabsContent>
        </Tabs>
      </div>
      <MeshActionDialog
        kind={action ?? "fix"}
        node={node}
        state={state}
        labels={labels}
        open={action !== null}
        onOpenChange={(o) => !o && setAction(null)}
        onStarted={() => refresh()}
      />
    </PageTransition>
  );
}

function Dl({ rows }: { rows: [string, React.ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[minmax(7rem,auto)_1fr] gap-x-4 gap-y-2 text-sm">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-mesh-text-mute">{k}</dt>
          <dd className="min-w-0 break-words text-mesh-text">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

function PlaceEditor({ node, labels, onSaved }: { node: MeshManagedNode; labels: Record<string, string>; onSaved: (place: string) => void }) {
  const current = labels[node.ip] ?? "";
  const [value, setValue] = useState(current);
  const [saving, setSaving] = useState(false);
  const save = async () => {
    setSaving(true);
    try {
      const res = await saveMeshLabel(node.ip, value);
      onSaved(res.place);
      toast.success(res.place ? "Place label saved" : "Place label removed");
    } catch (e) {
      toast.error((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    } finally {
      setSaving(false);
    }
  };
  return (
    <form
      className="flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        save();
      }}
    >
      <input
        id="place-label"
        data-testid="place-input"
        aria-label="Physical place"
        value={value}
        maxLength={80}
        onChange={(e) => setValue(e.target.value)}
        placeholder="e.g. 2nd floor, hallway"
        className="h-9 min-w-0 flex-1 rounded-md border border-mesh-border-strong bg-mesh-bg px-3 text-sm text-mesh-text placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none"
      />
      <Button type="submit" size="sm" variant="outline" disabled={saving || value.trim() === current} data-testid="place-save">
        {saving ? <Loader2 className="h-4 w-4 animate-spin" /> : <Save className="h-4 w-4" />} Save
      </Button>
    </form>
  );
}

function OverviewTab({
  node,
  state,
  labels,
  onSaved,
  onFix,
}: {
  node: MeshManagedNode;
  state: MeshManageState;
  labels: Record<string, string>;
  onSaved: (place: string) => void;
  onFix: () => void;
}) {
  const pending = pendingMeshIps(state).includes(node.ip);
  const lastFix = state.recent_actions.find((a) => a.node_ip === node.ip && a.kind === "fix" && a.state !== "refused");
  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
      <div className="grid content-start gap-4">
        <Card title="Node">
          <Dl
            rows={[
              ["Address", <span key="a" className="font-mono">{node.ip}</span>],
              ["Physical place", <PlaceEditor key={`p-${labels[node.ip] ?? ""}`} node={node} labels={labels} onSaved={onSaved} />],
              ["Role", node.is_primary ? "Primary · runs the mesh controller and the topology graph" : "Satellite"],
              ["Name in Xiaomi UI", <span key="n" className="font-mono">{node.name ?? "—"}</span>],
              ["Backhaul", <BackhaulBadge key="b" node={node} />],
              ["Uptime", formatUptime(node.uptime_s)],
              ["Last login", node.last_login_s !== null ? `${node.last_login_s.toFixed(2)} s · ${formatClock(node.last_login_at)}` : "—"],
              ["Health", `${node.class}${node.error ? ` · ${node.error}` : ""}`],
            ]}
          />
        </Card>
      </div>
      <div className="grid content-start gap-4">
        <Card title="Desired · applied · observed">
          <Dl
            rows={[
              ["Desired", radioSummary(node.target)],
              ["Applied", pending ? "Fix applied, awaiting confirm" : lastFix ? `last Fix ${formatClock(lastFix.requested_at)} (${lastFix.state})` : "no Fix yet"],
              [
                "Observed",
                node.drift.length ? (
                  <span key="o" className="text-mesh-warn">
                    {node.drift.map((d) => `${driftLabel(d.field)} ${radioValue(d.field, d.got)}`).join(", ")}
                  </span>
                ) : (
                  radioSummary(node.radio)
                ),
              ],
            ]}
          />
          {node.drift.length > 0 && fixableDrift(node).length > 0 && state.config.manage_enabled && (
            <div className="mt-3">
              <Button size="sm" variant="outline" onClick={onFix} disabled={writesOff(state)} title={writesOff(state) ? WRITES_DISABLED_NOTE : undefined}>
                Fix drift…
              </Button>
            </div>
          )}
        </Card>
        <Card title="Guarded actions">
          <LoginBudget node={node} />
          <p className="mt-3 text-xs text-mesh-text-mute">
            Reads reuse the node&apos;s session; a login happens only when the session expires (at most {node.login_budget.hourly_limit ?? 2}{" "}
            per hour). Fix may use {state.fix_logins_needed ?? 2} logins, Reboot {state.reboot_logins_needed ?? 6}. Actions are refused inside the
            quiet window {state.config.quiet_window} UTC, while another node is degraded, and while any change waits for Confirm.
          </p>
        </Card>
      </div>
    </div>
  );
}

function RadioTab({ node, state, onFix }: { node: MeshManagedNode; state: MeshManageState; onFix: () => void }) {
  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]">
      <Card
        title="Radio: desired vs observed"
        right={
          fixableDrift(node).length > 0 && state.config.manage_enabled ? (
            <Button size="sm" onClick={onFix} disabled={writesOff(state)} title={writesOff(state) ? WRITES_DISABLED_NOTE : undefined}>
              Fix drift…
            </Button>
          ) : node.drift.length === 0 ? (
            <span className="font-mono text-[11px] text-mesh-ok">in sync</span>
          ) : null
        }
      >
        <table className="w-full text-sm" data-testid="radio-table">
          <thead>
            <tr className="text-left text-xs text-mesh-text-mute">
              <th className="py-1.5 font-medium">Setting</th>
              <th className="py-1.5 font-medium">Desired</th>
              <th className="py-1.5 font-medium">Observed</th>
              <th className="py-1.5" />
            </tr>
          </thead>
          <tbody>
            {RADIO_ROWS.map(([field, label]) => {
              const d = node.drift.find((x) => x.field === field);
              return (
                <tr key={field} data-field={field} className="border-t border-mesh-border">
                  <td className="py-1.5 text-mesh-text-dim">{label}</td>
                  <td className="py-1.5 font-mono text-mesh-text">{radioValue(field, node.target[field])}</td>
                  <td className={`py-1.5 font-mono ${d ? "text-mesh-warn" : "text-mesh-text"}`}>{radioValue(field, observed(node, field))}</td>
                  <td className="py-1.5 text-right">
                    <span className={`font-mono text-[11px] ${d ? "text-mesh-warn" : "text-mesh-ok"}`}>{d ? "drift" : "ok"}</span>
                  </td>
                </tr>
              );
            })}
            {node.drift
              .filter((d) => !RADIO_ROWS.some(([f]) => f === d.field))
              .map((d) => (
                <tr key={d.field} data-field={d.field} className="border-t border-mesh-border">
                  <td className="py-1.5 text-mesh-text-dim">{driftLabel(d.field)}</td>
                  <td className="py-1.5 font-mono text-mesh-text">{d.want}</td>
                  <td className="py-1.5 font-mono text-mesh-warn">{d.got}</td>
                  <td className="py-1.5 text-right font-mono text-[11px] text-mesh-warn">{d.fixable ? "drift" : "drift · manual"}</td>
                </tr>
              ))}
          </tbody>
        </table>
        <p className="mt-3 text-xs text-mesh-text-mute">Observed from the node&apos;s radio state and the primary&apos;s topology graph. The Wi-Fi password is never shown or stored.</p>
      </Card>
      <div className="grid content-start gap-4">
        <Card title="Fix: how it is applied">
          <p className="text-sm text-mesh-text-dim">
            Check the budget → snapshot the node&apos;s current radio → set only the drifted fields → the radio restarts (~40 s) → read back →{" "}
            <b>{Math.round((state.fix_confirm_secs ?? 300) / 60)} min</b> to confirm. Without Confirm the snapshot is written back by the controller,
            also after a page close or a controller restart.
          </p>
        </Card>
        <Card title="Rules">
          <ul className="list-disc space-y-1 pl-5 text-sm text-mesh-text-dim">
            <li>The same 5 GHz channel on every node: different channels break the mesh.</li>
            <li>Never the primary and a satellite at the same time: one action at a time.</li>
            <li>160 MHz on channel 36–64 includes DFS channels: a radar event can push a node down to 80 MHz.</li>
          </ul>
        </Card>
      </div>
    </div>
  );
}

function ClientsTab({ node }: { node: MeshManagedNode }) {
  const [data, setData] = useState<MeshClientsResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setData(await fetchMeshClients(node.ip));
    } catch (e) {
      setError((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    } finally {
      setLoading(false);
    }
  }, [node.ip]);
  return (
    <Card
      title="Wi-Fi clients"
      testId="clients-card"
      right={
        <Button size="sm" variant="outline" onClick={load} disabled={loading} data-testid="clients-load">
          {loading ? <Loader2 className="h-4 w-4 animate-spin" /> : <RefreshCw className="h-4 w-4" />} {data ? "Reload" : "Load clients"}
        </Button>
      }
    >
      {!data && !error && (
        <p className="text-sm text-mesh-text-dim">
          Loaded on request: one read over the poller&apos;s session of the node. It never logs in; without a session the list is available after the next poll. Answers are kept for 60 s.
        </p>
      )}
      {error && <p className="text-sm text-mesh-bad">{error}</p>}
      {data && data.available === false && (
        <p className="text-sm text-mesh-text-dim" data-testid="clients-after-poll">
          {data.note ?? "Clients are available after the next poll."}
        </p>
      )}
      {data && data.available !== false && (
        <>
          <table className="w-full text-sm" data-testid="clients-table">
            <thead>
              <tr className="text-left text-xs text-mesh-text-mute">
                <th className="py-1.5 font-medium">Client</th>
                <th className="py-1.5 font-medium">Address</th>
                <th className="py-1.5 font-medium">Band</th>
                <th className="py-1.5 text-right font-medium">Signal</th>
              </tr>
            </thead>
            <tbody>
              {data.clients.map((c, i) => (
                <tr key={`${c.mac ?? i}`} className="border-t border-mesh-border">
                  <td className="py-1.5 font-mono text-mesh-text">{c.name || c.mac || "—"}</td>
                  <td className="py-1.5 font-mono text-mesh-text-dim">{c.ip ?? "—"}</td>
                  <td className="py-1.5 text-mesh-text-dim">{c.band ?? "—"}</td>
                  <td className={`py-1.5 text-right font-mono ${c.signal !== null && c.signal < -67 ? "text-mesh-warn" : "text-mesh-text"}`}>
                    {c.signal !== null ? `${c.signal} dBm` : "—"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="mt-2 text-xs text-mesh-text-mute">
            {data.clients.length} client{data.clients.length === 1 ? "" : "s"} · read {formatClock(data.fetched_at)}
            {data.cached ? " (cached)" : ""}
          </p>
        </>
      )}
    </Card>
  );
}

function BudgetTab({ node, state }: { node: MeshManagedNode; state: MeshManageState }) {
  const [samples, setSamples] = useState<MeshLoginSample[] | null>(null);
  useEffect(() => {
    fetchMeshLatency(24)
      .then((r) => setSamples((r.nodes[node.ip] ?? []).slice(-20).reverse()))
      .catch(() => setSamples([]));
  }, [node.ip]);
  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]">
      <Card title="Login budget" testId="budget-card">
        <LoginBudget node={node} testId="node-budget" />
        <ul className="mt-4 space-y-1 text-sm text-mesh-text-dim">
          <li>Daily limit {node.login_budget.limit} per node (UTC day), set in Mesh settings.</li>
          <li>Rolling hourly cap {node.login_budget.hourly_limit ?? 2} per node: a login storm once crashed the primary.</li>
          <li>Fix needs {state.fix_logins_needed ?? 2} logins of today&apos;s budget, Reboot {state.reboot_logins_needed ?? 6}; with less, both are blocked.</li>
          <li>Refused logins today: {node.login_budget.refused}.</li>
        </ul>
      </Card>
      <Card title="Recent logins (24 h)">
        {samples === null ? (
          <Skeleton className="h-24" />
        ) : samples.length === 0 ? (
          <p className="text-sm text-mesh-text-dim">No logins recorded in the last 24 h.</p>
        ) : (
          <table className="w-full text-sm">
            <tbody>
              {samples.map((s, i) => (
                <tr key={`${s.at}-${i}`} className="border-t border-mesh-border first:border-t-0">
                  <td className="py-1 font-mono text-mesh-text-dim">{formatClock(s.at)}</td>
                  <td className={`py-1 ${s.ok ? "text-mesh-ok" : "text-mesh-bad"}`}>{s.ok ? "ok" : "failed"}</td>
                  <td className="py-1 text-right font-mono text-mesh-text">{s.ms !== null ? `${(s.ms / 1000).toFixed(2)} s` : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </div>
  );
}

type HistoryRow = { at: string; kind: "change" | "action"; title: string; detail: string; change?: Change; state?: string };

function HistoryTab({ node, state }: { node: MeshManagedNode; state: MeshManageState }) {
  const [changes, setChanges] = useState<Change[] | null>(null);
  const revision = useOptionalChange()?.revision ?? 0;
  useEffect(() => {
    fetchChanges({ module: "mesh", hostId: node.ip, limit: 50 })
      .then(setChanges)
      .catch(() => setChanges([]));
  }, [node.ip, revision]);
  const rows: HistoryRow[] = [
    ...(changes ?? []).map((c) => ({ at: c.created_at, kind: "change" as const, title: c.title, detail: c.result || c.summary, change: c })),
    ...state.recent_actions
      .filter((a) => a.node_ip === node.ip)
      .map((a) => ({ at: a.requested_at, kind: "action" as const, title: `${a.kind === "fix" ? "Fix" : "Reboot"} request`, detail: a.note ?? "", state: a.state })),
  ].sort((a, b) => b.at.localeCompare(a.at));
  return (
    <Card title="History" testId="history-card">
      {changes === null ? (
        <Skeleton className="h-24" />
      ) : rows.length === 0 ? (
        <p className="text-sm text-mesh-text-dim">No Fix or Reboot of this node yet.</p>
      ) : (
        <table className="w-full text-sm" data-testid="history-table">
          <tbody>
            {rows.map((r, i) => (
              <tr key={`${r.at}-${i}`} className="border-t border-mesh-border first:border-t-0 align-top">
                <td className="whitespace-nowrap py-2 pr-3 font-mono text-mesh-text-dim">{formatClock(r.at)}</td>
                <td className="py-2">
                  <div className="font-medium text-mesh-text">{r.title}</div>
                  {r.detail && <div className="text-xs text-mesh-text-mute">{r.detail}</div>}
                </td>
                <td className="py-2 text-right">
                  {r.change ? (
                    <ChangeStatusPill change={r.change} />
                  ) : (
                    <span className="rounded border border-mesh-border-strong px-1.5 py-0.5 font-mono text-[11px] text-mesh-text-dim">{r.state}</span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Card>
  );
}
