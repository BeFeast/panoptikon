"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { Activity, ArrowLeft, KeyRound, RefreshCw, ShieldAlert } from "lucide-react";
import { fetchMeshHealthState, fetchMeshLatency } from "@/lib/api";
import type {
  MeshDriftItem,
  MeshHealthNode,
  MeshHealthState,
  MeshLatencyResponse,
  MeshNodeClass,
} from "@/lib/types";
import { PageTransition } from "@/components/PageTransition";
import { Card, CardContent } from "@/components/ui/card";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { Sparkline } from "@/components/ui/sparkline";
import { SettingsSection } from "@/components/settings/SettingsSection";

// Read-only view: nothing on this page writes to a router.

// ─── Helpers ────────────────────────────────────────────

const CLASS_COLORS: Record<MeshNodeClass, string> = {
  ok: "#4ade80",
  slow: "#fbbf24",
  alive: "#fb923c",
  dead: "#fb7185",
  unknown: "#94a3b8",
};

const CLASS_LABELS: Record<MeshNodeClass, string> = {
  ok: "OK",
  slow: "Slow login",
  alive: "API down",
  dead: "Unreachable",
  unknown: "Not polled",
};

function fmtUptime(s: number | null): string {
  if (s === null || Number.isNaN(s)) return "—";
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

function fmtTime(iso: string | null): string {
  if (!iso) return "—";
  const t = new Date(iso);
  if (Number.isNaN(t.getTime())) return iso;
  return t.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function median(xs: number[]): number | null {
  if (xs.length === 0) return null;
  const s = [...xs].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

function nodeLabel(n: MeshHealthNode): string {
  return n.name || n.ip;
}

function driftFor(n: MeshHealthNode, field: string): MeshDriftItem | undefined {
  return n.drift.find((d) => d.field === field);
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message.replace(/^API error \d+: /, "") : String(err);
}

// ─── Cells ──────────────────────────────────────────────

function ActualVsWant({
  actual,
  want,
  drifted,
  testId,
}: {
  actual: string;
  want: string;
  drifted: boolean;
  testId: string;
}) {
  return (
    <div data-testid={testId} data-drift={drifted ? "1" : "0"}>
      <div
        className="font-mono text-xs"
        style={{ color: drifted ? "#fb7185" : undefined }}
      >
        {actual}
      </div>
      <div className="font-mono text-[10px] text-mesh-text-mute">want {want}</div>
    </div>
  );
}

function band5Text(r: MeshHealthNode["radio"]): string {
  if (!r) return "—";
  if (r.band5_on === false) return "off";
  return `${r.band5_bandwidth ?? "?"} MHz · ch ${r.band5_channel ?? "?"} · ${r.band5_txpwr ?? "?"}`;
}

function band5Want(n: MeshHealthNode): string {
  const t = n.target;
  if (!t.band5_on) return "off";
  return `${t.band5_bandwidth} MHz · ch ${t.band5_channel} · ${t.band5_txpwr}`;
}

function onOff(v: boolean | null | undefined): string {
  if (v === null || v === undefined) return "—";
  return v ? "on" : "off";
}

function BudgetMeter({ n }: { n: MeshHealthNode }) {
  const { used, limit, refused } = n.login_budget;
  const pct = Math.min(100, Math.round((used / Math.max(limit, 1)) * 100));
  const color = refused > 0 || pct >= 100 ? "#fb7185" : pct >= 80 ? "#fbbf24" : "#4ade80";
  return (
    <div className="min-w-[96px]" data-testid={`budget-${n.ip}`}>
      <div className="flex items-baseline justify-between gap-2 font-mono text-xs text-mesh-text">
        <span>
          {used}/{limit}
        </span>
        {refused > 0 && (
          <span className="text-[10px]" style={{ color: "#fb7185" }}>
            {refused} refused
          </span>
        )}
      </div>
      <div className="mt-1 h-1.5 w-full overflow-hidden rounded-full bg-mesh-border">
        <div className="h-full rounded-full" style={{ width: `${pct}%`, background: color }} />
      </div>
    </div>
  );
}

// ─── Page ───────────────────────────────────────────────


// ─── Page ───────────────────────────────────────────────

export default function MeshHealthPage() {
  const [data, setData] = useState<MeshHealthState | null>(null);
  const [latency, setLatency] = useState<MeshLatencyResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [state, lat] = await Promise.all([
        fetchMeshHealthState(),
        fetchMeshLatency(24).catch(() => null),
      ]);
      setData(state);
      if (lat) setLatency(lat);
      setError(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  // The state endpoint reads the poller's cache: no router traffic.
  useEffect(() => {
    const t = setInterval(load, 30_000);
    return () => clearInterval(t);
  }, [load]);

  const latencyStats = useMemo(() => {
    const out: Record<string, { series: number[]; max: number | null; med: number | null; fails: number }> = {};
    for (const [ip, samples] of Object.entries(latency?.nodes ?? {})) {
      const ok = samples.filter((s) => s.ok && s.ms !== null).map((s) => (s.ms as number) / 1000);
      out[ip] = {
        series: ok,
        max: ok.length ? Math.max(...ok) : null,
        med: median(ok),
        fails: samples.filter((s) => !s.ok).length,
      };
    }
    return out;
  }, [latency]);

  if (loading) {
    return (
      <PageTransition>
        <div className="space-y-4" data-testid="mesh-health-loading">
          <Skeleton className="h-8 w-56" />
          <Skeleton className="h-24 w-full" />
          <Skeleton className="h-64 w-full" />
        </div>
      </PageTransition>
    );
  }

  if (error || !data) {
    return (
      <PageTransition>
        <Card className="mx-auto max-w-md">
          <CardContent className="flex flex-col items-center gap-4 py-12">
            <ShieldAlert className="h-8 w-8" style={{ color: "#fb7185" }} />
            <h1 className="t-h1 text-mesh-text">Mesh Health Unavailable</h1>
            <p className="text-center text-sm text-mesh-text-dim">{error}</p>
            <button type="button" className="btn" onClick={() => load()}>
              <RefreshCw className="mr-2 h-4 w-4" />
              Retry
            </button>
          </CardContent>
        </Card>
      </PageTransition>
    );
  }

  const untrusted = data.untrusted_nodes ?? [];
  const cfg = data.config;
  const want = cfg.desired;

  return (
    <PageTransition>
      <div className="space-y-6" data-testid="mesh-health-page">
        {/* Header */}
        <div className="flex flex-wrap items-center gap-3">
          <Link href="/mesh" className="btn btn-ghost btn-sm h-8 w-8 justify-center px-0" title="Topology">
            <ArrowLeft className="h-4 w-4" />
          </Link>
          <div className="min-w-0 flex-1">
            <h1 className="t-h1 text-mesh-text">Mesh health</h1>
            <p className="text-xs text-mesh-text-mute">
              Desired vs actual state of every Xiaomi mesh node · last poll {fmtTime(data.polled_at)}
            </p>
          </div>
          <Badge variant="outline" data-testid="read-only-badge">
            Read-only
          </Badge>
          <button type="button" className="btn btn-ghost btn-sm" onClick={() => load()} title="Refresh">
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>

        {!data.configured && (
          <div className="mesh-card px-4 py-3 text-xs text-mesh-text-dim">
            Xiaomi integration is not enabled or has no password.{" "}
            <Link href="/settings/xiaomi-mesh" className="underline">
              Configure it
            </Link>
            .
          </div>
        )}
        {data.configured && !cfg.monitor_enabled && (
          <div className="mesh-card px-4 py-3 text-xs text-mesh-text-dim" data-testid="monitor-off">
            Mesh polling is off (<span className="font-mono">xiaomi_mesh_monitor_enabled=0</span>).
          </div>
        )}

        {/* Summary */}
        <div className="grid gap-3 sm:grid-cols-3">
          <div className="mesh-card px-4 py-3">
            <p className="text-[11px] uppercase tracking-wide text-mesh-text-mute">Satellites</p>
            <p className="font-mono text-lg text-mesh-text" data-testid="satellites-count">
              {data.satellites_seen ?? "—"} / {data.expected_satellites}
            </p>
            {data.topology_ok === false && (
              <p className="text-[11px]" style={{ color: "#fb7185" }}>
                Topology unreadable; satellites not polled
              </p>
            )}
            {untrusted.length > 0 && (
              <p
                className="text-[11px]"
                style={{ color: "#fbbf24" }}
                data-testid="untrusted-nodes"
                title={untrusted.map((u) => `${u.ip}: ${u.reason}`).join("\n")}
              >
                {untrusted.length} unverified entr{untrusted.length === 1 ? "y" : "ies"} skipped
              </p>
            )}
          </div>
          <div className="mesh-card px-4 py-3">
            <p className="text-[11px] uppercase tracking-wide text-mesh-text-mute">Drifted nodes</p>
            <p className="font-mono text-lg text-mesh-text" data-testid="drifted-count">
              {data.nodes.filter((n) => n.drift.length > 0).length}
            </p>
          </div>
          <div className="mesh-card px-4 py-3" data-testid="monitor-config">
            <p className="text-[11px] uppercase tracking-wide text-mesh-text-mute">Monitoring</p>
            <p className="text-xs text-mesh-text-dim">
              every {cfg.poll_interval_minutes} min · {cfg.login_budget_per_day} logins/node/day max
            </p>
            <p className="font-mono text-[10px] text-mesh-text-mute">
              want {want.expected_satellites} satellites
              {want.require_wired_backhaul ? ", wired" : ""}
              {want.mlo_off_on_primary ? ", MLO off" : ""}
            </p>
          </div>
        </div>

        {/* Desired vs actual */}
        <div className="mesh-card overflow-x-auto">
          <table className="w-full text-left text-xs" data-testid="mesh-desired-vs-actual">
            <thead className="border-b border-mesh-border text-[11px] uppercase tracking-wide text-mesh-text-mute">
              <tr>
                <th className="px-3 py-2">Node</th>
                <th className="px-3 py-2">Health</th>
                <th className="px-3 py-2">Uptime</th>
                <th className="px-3 py-2">Backhaul</th>
                <th className="px-3 py-2">5 GHz</th>
                <th className="px-3 py-2">2.4 GHz</th>
                <th className="px-3 py-2">MLO</th>
                <th className="px-3 py-2">Logins today</th>
              </tr>
            </thead>
            <tbody>
              {data.nodes.length === 0 && (
                <tr>
                  <td colSpan={8} className="px-3 py-6 text-center text-mesh-text-mute">
                    No poll yet. The first poll runs shortly after startup.
                  </td>
                </tr>
              )}
              {data.nodes.map((n) => {
                const color = CLASS_COLORS[n.class];
                const b5drift = n.drift.some((d) => d.field.startsWith("band5_"));
                return (
                  <tr key={n.ip} className="border-b border-mesh-border/50 align-top" data-testid={`mesh-node-row-${n.ip}`}>
                    <td className="px-3 py-2">
                      <div className="font-medium text-mesh-text">
                        {nodeLabel(n)}
                        {n.is_primary && (
                          <span className="ml-1.5 text-[10px]" style={{ color: "#fbbf24" }}>
                            primary
                          </span>
                        )}
                      </div>
                      <div className="font-mono text-[10px] text-mesh-text-mute">{n.ip}</div>
                      {n.ignored && <div className="text-[10px] text-mesh-text-mute">ignored by exception</div>}
                      {n.error && (
                        <div className="max-w-[220px] truncate text-[10px]" style={{ color: "#fb7185" }} title={n.error}>
                          {n.error}
                        </div>
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <span
                        className="inline-flex items-center gap-1.5 rounded px-1.5 py-0.5 text-[11px]"
                        style={{ color, background: `${color}1a` }}
                        data-testid={`class-${n.ip}`}
                      >
                        <Activity className="h-3 w-3" />
                        {CLASS_LABELS[n.class]}
                      </span>
                      <div className="mt-1 font-mono text-[10px] text-mesh-text-mute">
                        login {n.last_login_s !== null ? `${n.last_login_s.toFixed(2)} s` : "—"}
                      </div>
                    </td>
                    <td className="px-3 py-2 font-mono text-mesh-text">{fmtUptime(n.uptime_s)}</td>
                    <td className="px-3 py-2">
                      {n.is_primary ? (
                        <span className="text-mesh-text-mute">—</span>
                      ) : (
                        <ActualVsWant
                          testId={`backhaul-${n.ip}`}
                          actual={n.backhaul ?? "—"}
                          want={want.require_wired_backhaul ? "wired" : "any"}
                          drifted={!!driftFor(n, "backhaul")}
                        />
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <ActualVsWant testId={`band5-${n.ip}`} actual={band5Text(n.radio)} want={band5Want(n)} drifted={b5drift} />
                    </td>
                    <td className="px-3 py-2">
                      <ActualVsWant
                        testId={`band24-${n.ip}`}
                        actual={onOff(n.radio?.band24_on)}
                        want={onOff(n.target.band24_on)}
                        drifted={!!driftFor(n, "band24_on")}
                      />
                    </td>
                    <td className="px-3 py-2">
                      {n.is_primary ? (
                        <ActualVsWant
                          testId={`mlo-${n.ip}`}
                          actual={n.mlo === null ? "—" : n.mlo === "0" ? "off" : `on (${n.mlo})`}
                          want={want.mlo_off_on_primary ? "off" : "any"}
                          drifted={!!driftFor(n, "mlo")}
                        />
                      ) : (
                        <span className="text-mesh-text-mute">—</span>
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <BudgetMeter n={n} />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>

        {/* Login latency history */}
        <SettingsSection
          icon={<KeyRound className="h-4 w-4 text-mesh-primary" />}
          iconBg="bg-mesh-primary/20"
          title="Login latency (24 h)"
          description="Every real MiWiFi login per node. A slow login is the earliest sign of a hanging node."
        >
          <div className="grid gap-3 sm:grid-cols-2" data-testid="latency-history">
            {data.nodes.map((n) => {
              const s = latencyStats[n.ip];
              return (
                <div key={n.ip} className="mesh-card-2 flex items-center gap-3 px-3 py-2" data-testid={`latency-${n.ip}`}>
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-xs text-mesh-text">{nodeLabel(n)}</p>
                    <p className="font-mono text-[10px] text-mesh-text-mute">
                      {s && s.series.length > 0
                        ? `${s.series.length} logins · median ${s.med?.toFixed(2)} s · max ${s.max?.toFixed(2)} s${s.fails ? ` · ${s.fails} failed` : ""}`
                        : "no logins recorded"}
                    </p>
                  </div>
                  {s && s.series.length >= 2 && (
                    <Sparkline data={s.series} width={96} height={24} strokeClass="stroke-mesh-accent" />
                  )}
                </div>
              );
            })}
          </div>
        </SettingsSection>
      </div>
    </PageTransition>
  );
}
