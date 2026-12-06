"use client";

import { ChangeFieldsTable } from "@/components/changes";
import { confirmWord, fixPlanRows } from "@/components/wifi/mesh";
import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import {
  Activity,
  ArrowLeft,
  Cable,
  KeyRound,
  Power,
  RefreshCw,
  ShieldAlert,
  Wrench,
} from "lucide-react";
import {
  fetchMeshLatency,
  fetchMeshManageState,
  fixMeshDrift,
  rebootMeshNode,
  updateMeshManageConfig,
} from "@/lib/api";
import type {
  MeshDriftItem,
  MeshLatencyResponse,
  MeshManageConfig,
  MeshManageState,
  MeshManagedNode,
  MeshNodeClass,
  MeshNodeException,
} from "@/lib/types";
import { PageTransition } from "@/components/PageTransition";
import { Card, CardContent } from "@/components/ui/card";
import { Badge } from "@/components/ui/badge";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Skeleton } from "@/components/ui/skeleton";
import { Sparkline } from "@/components/ui/sparkline";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { SettingsSection } from "@/components/settings/SettingsSection";
import { SaveButton } from "@/components/settings/SaveButton";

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

function nodeLabel(n: MeshManagedNode): string {
  return n.name || n.ip;
}

function driftFor(n: MeshManagedNode, field: string): MeshDriftItem | undefined {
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

function band5Text(r: MeshManagedNode["radio"]): string {
  if (!r) return "—";
  if (r.band5_on === false) return "off";
  return `${r.band5_bandwidth ?? "?"} MHz · ch ${r.band5_channel ?? "?"} · ${r.band5_txpwr ?? "?"}`;
}

function band5Want(n: MeshManagedNode): string {
  const t = n.target;
  if (!t.band5_on) return "off";
  return `${t.band5_bandwidth} MHz · ch ${t.band5_channel} · ${t.band5_txpwr}`;
}

function onOff(v: boolean | null | undefined): string {
  if (v === null || v === undefined) return "—";
  return v ? "on" : "off";
}

function BudgetMeter({ n }: { n: MeshManagedNode }) {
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

export default function MeshHealthPage() {
  const [data, setData] = useState<MeshManageState | null>(null);
  const [latency, setLatency] = useState<MeshLatencyResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ kind: "ok" | "error"; text: string } | null>(null);
  const [fixNode, setFixNode] = useState<MeshManagedNode | null>(null);
  const [fixTyped, setFixTyped] = useState("");
  const [pendingReboot, setPendingReboot] = useState<MeshManagedNode | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirmationPoll, setConfirmationPoll] = useState<string | null>(null);


  const [form, setForm] = useState<MeshManageConfig | null>(null);
  const [savedForm, setSavedForm] = useState<string>("");
  const [saveStatus, setSaveStatus] = useState<"idle" | "loading" | "success" | "error">("idle");
  const [saveMsg, setSaveMsg] = useState("");

  const load = useCallback(async (initial: boolean) => {
    try {
      const [state, lat] = await Promise.all([
        fetchMeshManageState(),
        fetchMeshLatency(24).catch(() => null),
      ]);
      setData(state);
      if (lat) setLatency(lat);
      if (initial) {
        setForm(state.config);
        setSavedForm(JSON.stringify(state.config));
      }
      setError(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load(true);
  }, [load]);

  // The state endpoint reads the poller's cache: no router traffic.
  useEffect(() => {
    const t = setInterval(() => load(false), 30_000);
    return () => clearInterval(t);
  }, [load]);

  const dirty = form !== null && JSON.stringify(form) !== savedForm;
  const actionRunning = data?.running_action != null;
  const manageEnabled = data?.config.manage_enabled ?? false;
  const confirmationCurrent = confirmationPoll !== null && confirmationPoll === data?.polled_at;
  const fixWord = fixNode ? confirmWord(fixNode, {}) : "";
  const fixCurrent = confirmationCurrent && !!fixNode?.auth_mac
    && data?.nodes.find((node) => node.ip === fixNode.ip)?.auth_mac === fixNode.auth_mac;
  const fixConfirmed = fixCurrent && fixTyped.trim().toLowerCase() === fixWord.toLowerCase();
  const rebootCurrent = confirmationCurrent && !!pendingReboot?.auth_mac
    && data?.nodes.find((node) => node.ip === pendingReboot.ip)?.auth_mac === pendingReboot.auth_mac;

  function selectFixNode(node: MeshManagedNode | null) {
    setFixNode(node);
    setFixTyped("");
  }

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

  async function handleFix() {
    // The target and every field shown for this node; the server writes
    // exactly these or refuses.
    const writes = fixNode?.fix_plan ?? [];
    if (!fixNode?.target || !fixNode.auth_mac || writes.length === 0 || !fixConfirmed || !confirmationPoll) return;
    setBusy(true);
    setNotice(null);
    try {
      const res = await fixMeshDrift(fixNode.ip, confirmationPoll, fixNode.target, writes, fixNode.auth_mac);
      setNotice({ kind: "ok", text: res.message });
      await load(false);
    } catch (err) {
      setNotice({ kind: "error", text: errorText(err) });
    } finally {
      setBusy(false);
    }
  }

  async function handleReboot() {
    const node = pendingReboot;
    setPendingReboot(null);
    if (!node?.auth_mac || !rebootCurrent || !confirmationPoll) return;
    setBusy(true);
    setNotice(null);
    try {
      const res = await rebootMeshNode(node.ip, confirmationPoll, node.auth_mac);
      setNotice({ kind: "ok", text: res.message });
      await load(false);
    } catch (err) {
      setNotice({ kind: "error", text: errorText(err) });
    } finally {
      setBusy(false);
    }
  }

  async function handleSave() {
    if (!form) return;
    setSaveStatus("loading");
    setSaveMsg("");
    try {
      const saved = await updateMeshManageConfig(form);
      setForm(saved);
      setSavedForm(JSON.stringify(saved));
      setSaveStatus("success");
      setSaveMsg("Mesh management settings saved.");
      await load(false);
    } catch (err) {
      setSaveStatus("error");
      setSaveMsg(errorText(err));
    }
  }

  function setDesired(patch: Partial<MeshManageConfig["desired"]>) {
    setForm((f) => (f ? { ...f, desired: { ...f.desired, ...patch } } : f));
  }

  function setRadio(patch: Partial<MeshManageConfig["desired"]["radio"]>) {
    setForm((f) =>
      f ? { ...f, desired: { ...f.desired, radio: { ...f.desired.radio, ...patch } } } : f,
    );
  }

  function setException(ip: string, patch: Partial<MeshNodeException>) {
    setForm((f) => {
      if (!f) return f;
      const next: MeshNodeException = { ...(f.desired.exceptions[ip] ?? {}), ...patch };
      const exceptions = { ...f.desired.exceptions };
      const empty =
        !next.ignore &&
        (next.band24_on === null || next.band24_on === undefined) &&
        (next.band5_on === null || next.band5_on === undefined) &&
        !next.band5_bandwidth &&
        !next.band5_channel &&
        !next.band5_txpwr;
      if (empty) delete exceptions[ip];
      else exceptions[ip] = next;
      return { ...f, desired: { ...f.desired, exceptions } };
    });
  }

  // ── Loading / error ───────────────────────────────────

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
            <button type="button" className="btn" onClick={() => load(true)}>
              <RefreshCw className="mr-2 h-4 w-4" />
              Retry
            </button>
          </CardContent>
        </Card>
      </PageTransition>
    );
  }

  const desired = data.config.desired;
  const fixDisabledReason = !data.fix.allowed
    ? data.fix.reason
    : data.fixable_nodes.length === 0
      ? "No fixable drift."
      : null;
  const fixableNodes = data.nodes.filter((node) => data.fixable_nodes.includes(node.ip));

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
          <Badge variant="outline" data-testid="manage-status">
            {manageEnabled ? "Management on" : "Management off (read-only)"}
          </Badge>
          <button type="button" className="btn btn-ghost btn-sm" onClick={() => load(false)} title="Refresh">
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>

        {!manageEnabled && (
          <div className="mesh-card flex items-start gap-3 px-4 py-3" data-testid="manage-disabled-banner">
            <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0" style={{ color: "#fbbf24" }} />
            <p className="text-xs text-mesh-text-dim">
              Write actions are off (<span className="font-mono">xiaomi_mesh_manage_enabled=0</span>).
              Drift is detected and alerted, but Fix and Reboot stay disabled until management is
              enabled below.
            </p>
          </div>
        )}

        {!data.configured && (
          <div className="mesh-card px-4 py-3 text-xs text-mesh-text-dim">
            Xiaomi integration is not enabled or has no password.{" "}
            <Link href="/settings/xiaomi-mesh" className="underline">
              Configure it
            </Link>
            .
          </div>
        )}
        {data.configured && !data.config.monitor_enabled && (
          <div className="mesh-card px-4 py-3 text-xs text-mesh-text-dim" data-testid="monitor-off">
            Mesh polling is off (<span className="font-mono">xiaomi_mesh_monitor_enabled=0</span>).
          </div>
        )}

        {notice && (
          <div
            className="mesh-card px-4 py-3 text-xs"
            style={{ color: notice.kind === "ok" ? "#4ade80" : "#fb7185" }}
            data-testid="mesh-health-notice"
          >
            {notice.text}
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
                Topology unreadable
              </p>
            )}
            {(data.untrusted_nodes ?? []).length > 0 && (
              <p
                className="text-[11px]"
                style={{ color: "#fbbf24" }}
                data-testid="untrusted-nodes"
                title={(data.untrusted_nodes ?? []).map((u) => `${u.ip}: ${u.reason}`).join("\n")}
              >
                {(data.untrusted_nodes ?? []).length} unverified entr
                {(data.untrusted_nodes ?? []).length === 1 ? "y" : "ies"} skipped
              </p>
            )}
          </div>
          <div className="mesh-card px-4 py-3">
            <p className="text-[11px] uppercase tracking-wide text-mesh-text-mute">Drifted nodes</p>
            <p className="font-mono text-lg text-mesh-text" data-testid="drifted-count">
              {data.nodes.filter((n) => n.drift.length > 0).length}
            </p>
          </div>
          <div className="mesh-card flex items-center justify-between gap-3 px-4 py-3">
            <div className="min-w-0">
              <p className="text-[11px] uppercase tracking-wide text-mesh-text-mute">Fix drift</p>
              <p className="truncate text-[11px] text-mesh-text-dim" data-testid="fix-reason">
                {fixDisabledReason ?? `${data.fixable_nodes.length} node(s) to re-apply`}
              </p>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              data-testid="fix-drift"
              disabled={busy || actionRunning || fixDisabledReason !== null}
              title={fixDisabledReason ?? "Reapply radio settings to one node"}
              onClick={() => {
                setConfirmationPoll(data.polled_at);
                selectFixNode(fixableNodes[0] ?? null);
              }}
            >
              <Wrench className="mr-1.5 h-3.5 w-3.5" />
              Fix
            </button>
          </div>
        </div>

        {data.running_action && (
          <div className="mesh-card px-4 py-3 text-xs text-mesh-text-dim" data-testid="running-action">
            Running: {data.running_action.kind} on {data.running_action.nodes.join(", ")} since{" "}
            {fmtTime(data.running_action.started_at)}
          </div>
        )}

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
                <th className="px-3 py-2">Reboot</th>
              </tr>
            </thead>
            <tbody>
              {data.nodes.length === 0 && (
                <tr>
                  <td colSpan={9} className="px-3 py-6 text-center text-mesh-text-mute">
                    {data.config.monitor_enabled
                      ? "No poll yet. The first poll runs shortly after startup."
                      : "No poll data: mesh polling is off."}
                  </td>
                </tr>
              )}
              {data.nodes.map((n) => {
                const color = CLASS_COLORS[n.class];
                const b5drift = n.drift.some((d) => d.field.startsWith("band5_"));
                const r = n.reboot;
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
                          want={desired.require_wired_backhaul ? "wired" : "any"}
                          drifted={!!driftFor(n, "backhaul")}
                        />
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <ActualVsWant
                        testId={`band5-${n.ip}`}
                        actual={band5Text(n.radio)}
                        want={band5Want(n)}
                        drifted={b5drift}
                      />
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
                          want={desired.mlo_off_on_primary ? "off" : "any"}
                          drifted={!!driftFor(n, "mlo")}
                        />
                      ) : (
                        <span className="text-mesh-text-mute">—</span>
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <BudgetMeter n={n} />
                    </td>
                    <td className="px-3 py-2">
                      <button
                        type="button"
                        className="btn btn-sm"
                        data-testid={`reboot-${n.ip}`}
                        disabled={busy || actionRunning || !r.allowed}
                        title={r.reason ?? "Reboot this node (guarded)"}
                        onClick={() => {
                          setConfirmationPoll(data.polled_at);
                          setPendingReboot(n);
                        }}
                      >
                        <Power className="mr-1 h-3.5 w-3.5" />
                        Reboot
                      </button>
                      <div className="mt-1 max-w-[180px] text-[10px] text-mesh-text-mute" data-testid={`reboot-reason-${n.ip}`}>
                        {r.allowed
                          ? ""
                          : r.code === "cooldown" && r.cooldown_until
                            ? `Cooldown until ${fmtTime(r.cooldown_until)}`
                            : r.reason}
                        {r.code !== "cooldown" && r.cooldown_until && (
                          <div>Cooldown until {fmtTime(r.cooldown_until)}</div>
                        )}
                      </div>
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

        {/* Recent actions */}
        <SettingsSection
          icon={<Wrench className="h-4 w-4 text-mesh-primary" />}
          iconBg="bg-mesh-primary/20"
          title="Recent actions"
          description="Fixes and reboots, including refused requests."
        >
          {data.recent_actions.length === 0 ? (
            <p className="text-xs text-mesh-text-mute">No actions yet.</p>
          ) : (
            <ul className="space-y-1.5 text-xs" data-testid="recent-actions">
              {data.recent_actions.map((a) => (
                <li key={a.id} className="flex flex-wrap gap-x-3 gap-y-0.5">
                  <span className="font-mono text-mesh-text-mute">{fmtTime(a.requested_at)}</span>
                  <span className="text-mesh-text">{a.kind}</span>
                  <span className="font-mono text-mesh-text-dim">{a.node_ip}</span>
                  <span
                    style={{
                      color:
                        a.state === "ok" ? "#4ade80" : a.state === "running" ? "#fbbf24" : a.state === "skipped" ? "#94a3b8" : "#fb7185",
                    }}
                  >
                    {a.state}
                  </span>
                  {a.note && <span className="text-mesh-text-mute">{a.note}</span>}
                </li>
              ))}
            </ul>
          )}
        </SettingsSection>

        {/* Settings */}
        {form && (
          <SettingsSection
            icon={<Cable className="h-4 w-4" style={{ color: "#fbbf24" }} />}
            iconBg="bg-mesh-primary/10"
            title="Desired state and guards"
            description="Applies to every node unless an exception says otherwise."
          >
            <div className="space-y-5" data-testid="mesh-manage-settings">
              <div className="grid gap-4 sm:grid-cols-2">
                <div className="flex items-center justify-between gap-3">
                  <div>
                    <Label htmlFor="mesh-manage-enabled" className="text-xs text-mesh-text">
                      Allow write actions (Fix, Reboot)
                    </Label>
                    <p className="text-[11px] text-mesh-text-mute">
                      Stop the external mesh-health cron (heal and fix) first, so the two never act at once.
                    </p>
                  </div>
                  <Switch
                    id="mesh-manage-enabled"
                    checked={form.manage_enabled}
                    onCheckedChange={(v) => setForm({ ...form, manage_enabled: v })}
                  />
                </div>
                <div className="flex items-center justify-between gap-3">
                  <div>
                    <Label htmlFor="mesh-monitor-enabled" className="text-xs text-mesh-text">
                      Poll nodes (read-only)
                    </Label>
                    <p className="text-[11px] text-mesh-text-mute">Health, radio state and drift alerts.</p>
                  </div>
                  <Switch
                    id="mesh-monitor-enabled"
                    checked={form.monitor_enabled}
                    onCheckedChange={(v) => setForm({ ...form, monitor_enabled: v })}
                  />
                </div>
              </div>

              <div className="grid gap-4 sm:grid-cols-3">
                <div className="space-y-1.5">
                  <Label htmlFor="mesh-poll-interval" className="text-xs text-mesh-text-dim">
                    Poll interval (min, 5–120)
                  </Label>
                  <Input
                    id="mesh-poll-interval"
                    type="number"
                    min={5}
                    max={120}
                    value={form.poll_interval_minutes}
                    onChange={(e) => setForm({ ...form, poll_interval_minutes: Number(e.target.value) })}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="mesh-login-budget" className="text-xs text-mesh-text-dim">
                    Login budget per node per day (10–500)
                  </Label>
                  <Input
                    id="mesh-login-budget"
                    type="number"
                    min={10}
                    max={500}
                    value={form.login_budget_per_day}
                    onChange={(e) => setForm({ ...form, login_budget_per_day: Number(e.target.value) })}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="mesh-quiet-window" className="text-xs text-mesh-text-dim">
                    Quiet window (UTC, HH:MM-HH:MM)
                  </Label>
                  <Input
                    id="mesh-quiet-window"
                    value={form.quiet_window}
                    onChange={(e) => setForm({ ...form, quiet_window: e.target.value })}
                  />
                </div>
              </div>

              <div className="grid gap-4 sm:grid-cols-4">
                <div className="space-y-1.5">
                  <Label className="text-xs text-mesh-text-dim">5 GHz width (MHz)</Label>
                  <Select
                    value={form.desired.radio.band5_bandwidth}
                    onValueChange={(v) => setRadio({ band5_bandwidth: v })}
                  >
                    <SelectTrigger data-testid="mesh-band5-bandwidth">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {["20", "40", "80", "160", "320"].map((bw) => (
                        <SelectItem key={bw} value={bw}>
                          {bw}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="mesh-band5-channel" className="text-xs text-mesh-text-dim">
                    5 GHz channel
                  </Label>
                  <Input
                    id="mesh-band5-channel"
                    value={form.desired.radio.band5_channel}
                    onChange={(e) => setRadio({ band5_channel: e.target.value })}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label className="text-xs text-mesh-text-dim">5 GHz tx power</Label>
                  <Select
                    value={form.desired.radio.band5_txpwr}
                    onValueChange={(v) => setRadio({ band5_txpwr: v })}
                  >
                    <SelectTrigger data-testid="mesh-band5-txpwr">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {["min", "mid", "max"].map((p) => (
                        <SelectItem key={p} value={p}>
                          {p}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="mesh-expected-satellites" className="text-xs text-mesh-text-dim">
                    Expected satellites
                  </Label>
                  <Input
                    id="mesh-expected-satellites"
                    type="number"
                    min={0}
                    max={16}
                    value={form.desired.expected_satellites}
                    onChange={(e) => setDesired({ expected_satellites: Number(e.target.value) })}
                  />
                </div>
              </div>

              <div className="grid gap-4 sm:grid-cols-3">
                {(
                  [
                    ["mesh-band24-on", "2.4 GHz on", form.desired.radio.band24_on, (v: boolean) => setRadio({ band24_on: v })],
                    ["mesh-require-wired", "Wired backhaul required", form.desired.require_wired_backhaul, (v: boolean) => setDesired({ require_wired_backhaul: v })],
                    ["mesh-mlo-off", "MLO off on primary", form.desired.mlo_off_on_primary, (v: boolean) => setDesired({ mlo_off_on_primary: v })],
                  ] as const
                ).map(([id, label, checked, onChange]) => (
                  <div key={id} className="flex items-center justify-between gap-3">
                    <Label htmlFor={id} className="text-xs text-mesh-text">
                      {label}
                    </Label>
                    <Switch id={id} checked={checked} onCheckedChange={onChange} />
                  </div>
                ))}
              </div>

              {data.nodes.length > 0 && (
                <div className="space-y-2">
                  <p className="text-xs text-mesh-text">Per-node exceptions</p>
                  {data.nodes.map((n) => {
                    const ex = form.desired.exceptions[n.ip] ?? {};
                    const b24 = ex.band24_on === true ? "on" : ex.band24_on === false ? "off" : "default";
                    return (
                      <div key={n.ip} className="flex flex-wrap items-center gap-3 text-xs" data-testid={`exception-${n.ip}`}>
                        <span className="min-w-[160px] text-mesh-text-dim">
                          {nodeLabel(n)} <span className="font-mono text-mesh-text-mute">{n.ip}</span>
                        </span>
                        <span className="text-mesh-text-mute">2.4 GHz</span>
                        <div className="flex gap-1">
                          {(["default", "on", "off"] as const).map((opt) => (
                            <button
                              key={opt}
                              type="button"
                              className={`btn btn-sm ${b24 === opt ? "" : "btn-ghost"}`}
                              data-testid={`exception-24-${n.ip}-${opt}`}
                              aria-pressed={b24 === opt}
                              onClick={() =>
                                setException(n.ip, { band24_on: opt === "default" ? null : opt === "on" })
                              }
                            >
                              {opt}
                            </button>
                          ))}
                        </div>
                        <label className="flex items-center gap-2 text-mesh-text-mute">
                          <Switch
                            checked={!!ex.ignore}
                            onCheckedChange={(v) => setException(n.ip, { ignore: v })}
                            data-testid={`exception-ignore-${n.ip}`}
                          />
                          ignore drift
                        </label>
                      </div>
                    );
                  })}
                </div>
              )}

              <div className="flex items-center justify-end gap-3">
                {saveMsg && (
                  <p className="text-xs" style={{ color: saveStatus === "error" ? "#fb7185" : "#4ade80" }}>
                    {saveMsg}
                  </p>
                )}
                <SaveButton status={saveStatus} disabled={!dirty} onClick={handleSave} />
              </div>
            </div>
          </SettingsSection>
        )}
      </div>

      <AlertDialog open={fixNode !== null} onOpenChange={(open) => !open && selectFixNode(null)}>
        <AlertDialogContent className="bg-mesh-surface-1/95 border-mesh-border-strong">
          <AlertDialogHeader>
            <AlertDialogTitle className="t-h2">Reapply radio settings?</AlertDialogTitle>
            <AlertDialogDescription className="t-small">
              {confirmationCurrent
                ? "Clients on the selected node may briefly lose Wi-Fi."
                : "Mesh health refreshed. Close this dialog and select the node again."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <div className="space-y-2">
            <Label htmlFor="fix-node">Node</Label>
            <Select
              value={fixNode?.ip}
              onValueChange={(ip) => selectFixNode(fixableNodes.find((node) => node.ip === ip) ?? null)}
              disabled={!confirmationCurrent}
            >
              <SelectTrigger id="fix-node" className="w-full">
                <SelectValue placeholder="Select a node" />
              </SelectTrigger>
              <SelectContent>
                {fixableNodes.map((node) => (
                  <SelectItem key={node.ip} value={node.ip}>
                    {node.name ? `${node.name} (${node.ip})` : node.ip}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          {fixNode && (
            <div className="space-y-1" data-testid="fix-plan">
              <p className="t-small">Every field the Fix writes, unchanged ones included:</p>
              <ChangeFieldsTable fields={fixPlanRows(fixNode, nodeLabel(fixNode))} />
            </div>
          )}
          {fixNode?.auth_mac ? (
            <div className="space-y-2">
              <Label htmlFor="fix-confirm">Type <b className="font-mono">{fixWord}</b> to confirm</Label>
              <Input
                id="fix-confirm"
                data-testid="mesh-health-fix-confirm"
                autoComplete="off"
                value={fixTyped}
                disabled={!fixCurrent || busy}
                onChange={(event) => setFixTyped(event.target.value)}
              />
            </div>
          ) : (
            <p role="alert" className="t-small">The node has no authenticated MAC in the latest observation.</p>
          )}
          <AlertDialogFooter>
            <AlertDialogCancel className="btn">Cancel</AlertDialogCancel>
            <AlertDialogAction
              className="btn"
              disabled={
                !fixConfirmed || busy || actionRunning || !data.fix.allowed
                || (fixNode?.fix_plan ?? []).length === 0
              }
              onClick={handleFix}
            >
              Reapply settings
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      <AlertDialog
        open={pendingReboot !== null}
        onOpenChange={(open) => {
          if (!open) setPendingReboot(null);
        }}
      >
        <AlertDialogContent className="bg-mesh-surface-1/95 border-mesh-border-strong">
          <AlertDialogHeader>
            <AlertDialogTitle className="t-h2">Reboot {pendingReboot ? nodeLabel(pendingReboot) : ""}?</AlertDialogTitle>
            <AlertDialogDescription className="t-small">
              {rebootCurrent
                ? "Clients on this node lose Wi-Fi while it restarts. The node cannot be rebooted again for 12 hours."
                : "Mesh health refreshed. Close this dialog and select the node again."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel className="btn">Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={handleReboot}
              disabled={
                !rebootCurrent || busy || actionRunning
                || !data.nodes.some((node) => node.ip === pendingReboot?.ip && node.reboot.allowed)
              }
              style={{ background: "#fb7185", borderColor: "#fb7185", color: "#ffffff" }}
              className="btn"
              data-testid="confirm-reboot"
            >
              Reboot
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </PageTransition>
  );
}
