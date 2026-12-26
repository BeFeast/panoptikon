"use client";

import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "next/navigation";
import { Pause, Play, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { useApiFetch } from "@/hooks/useApiFetch";
import { cn } from "@/lib/utils";
import { GatewayHeader, GatewayUnavailable, GwCard, useGatewayStatus } from "@/components/gateway-ops/GatewayUi";
import { LOG_UNITS, gatewayGet, type LogLine, type LogUnit } from "@/lib/gateway-ops";

/** Shortcuts for the journals operators open most (owner brief). */
const QUICK: { unit: LogUnit; label: string }[] = [
  { unit: "ppp@wan", label: "PPP" },
  { unit: "dnsmasq", label: "dnsmasq" },
  { unit: "unbound", label: "unbound" },
  { unit: "firewall", label: "Firewall drops" },
  { unit: "panoptikon-gw-apply", label: "Apply log" },
];

const SINCE: [string, string][] = [
  ["30min", "30 min"],
  ["2h", "2 h"],
  ["1d", "1 day"],
  ["", "Any time"],
];

const LINES = [50, 200, 1000];
const TAIL_MS = 3_000;

const selectCls = "h-9 min-w-0 rounded-md border border-mesh-border-strong bg-mesh-bg px-3 text-sm text-mesh-text focus:border-mesh-accent focus:outline-none";

function fmtTs(us: number): string {
  const d = new Date(us / 1000);
  return d.toLocaleString("en-GB", { month: "short", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export default function GatewayLogsPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <LogsView />
    </Suspense>
  );
}

function LogsView() {
  const params = useSearchParams();
  const { data: status } = useGatewayStatus(30_000);
  const unitParam = params.get("unit") ?? "";
  const unit: LogUnit = (LOG_UNITS as readonly string[]).includes(unitParam) ? (unitParam as LogUnit) : "firewall";
  const since = params.get("since") ?? "2h";
  const lines = Number(params.get("lines") ?? 200) || 200;
  const [q, setQ] = useState("");
  const [live, setLive] = useState(false);
  const bodyRef = useRef<HTMLDivElement>(null);

  // The address changes at once, and the next choice starts from it. A router
  // navigation would end later: a reload or a second choice before that would
  // lose this one.
  const setParam = useCallback((key: string, value: string) => {
    const next = new URLSearchParams(window.location.search);
    next.set(key, value);
    window.history.replaceState(null, "", `/gateway/logs/?${next.toString()}`);
  }, []);

  const query = `/logs?unit=${encodeURIComponent(unit)}${since ? `&since=${encodeURIComponent(since)}` : ""}&lines=${lines}`;
  const { data, error, mutate, isLoading } = useApiFetch(`/api/v1/gateway${query}`, () => gatewayGet<{ unit: string; lines: LogLine[] }>(query), {
    refreshInterval: live ? TAIL_MS : 0,
    keepPreviousData: true,
  });

  const shown = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const all = data?.lines ?? [];
    return needle ? all.filter((l) => l.message.toLowerCase().includes(needle)) : all;
  }, [data, q]);

  // Live tail keeps the newest line in view.
  useEffect(() => {
    if (live && bodyRef.current) bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
  }, [live, shown]);

  if (error && !data) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;

  return (
    <div className="space-y-4" data-testid="gateway-logs">
      <GatewayHeader
        title="Logs"
        status={status}
        sub={
          <>
            Journal of one allow-listed unit at a time, oldest first. <span className="font-mono">firewall</span> = rate-limited drops of WAN traffic
            (prefix pgw-drop); <span className="font-mono">panoptikon-gw-apply</span> = apply, confirm and rollback of every generation.
          </>
        }
        actions={
          <Button variant="outline" data-testid="logs-live" aria-pressed={live} onClick={() => setLive((v) => !v)}>
            {live ? <Pause className="h-4 w-4" /> : <Play className="h-4 w-4" />}
            {live ? "Live" : "Live tail"}
          </Button>
        }
      />
      <div className="flex flex-wrap gap-2" role="group" aria-label="Common journals">
        {QUICK.map((x) => (
          <button
            key={x.unit}
            type="button"
            data-testid={`logs-quick-${x.unit}`}
            aria-pressed={unit === x.unit}
            onClick={() => setParam("unit", x.unit)}
            className={cn(
              "rounded-full border px-3 py-1 text-sm transition-colors",
              unit === x.unit ? "border-mesh-accent bg-mesh-accent/15 text-mesh-text" : "border-mesh-border-strong text-mesh-text-dim hover:text-mesh-text",
            )}
          >
            {x.label}
          </button>
        ))}
      </div>
      <GwCard
        title={<span className="font-mono">{unit}</span>}
        testId="logs-card"
        right={<span data-testid="logs-count" className="text-xs text-mesh-text-mute">{data ? `${shown.length} of ${data.lines.length} lines` : ""}</span>}
        flush
      >
        <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border px-4 py-2">
          <select data-testid="logs-unit" aria-label="Unit" className={selectCls} value={unit} onChange={(e) => setParam("unit", e.target.value)}>
            {LOG_UNITS.map((u) => (
              <option key={u} value={u}>
                {u}
              </option>
            ))}
          </select>
          <select data-testid="logs-since" aria-label="Since" className={selectCls} value={since} onChange={(e) => setParam("since", e.target.value)}>
            {SINCE.map(([v, l]) => (
              <option key={v} value={v}>
                {l}
              </option>
            ))}
          </select>
          <select aria-label="Lines" className={selectCls} value={lines} onChange={(e) => setParam("lines", e.target.value)}>
            {LINES.map((n) => (
              <option key={n} value={n}>
                {n} lines
              </option>
            ))}
          </select>
          <label className="relative min-w-[12rem] flex-1">
            <Search aria-hidden className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
            <Input data-testid="logs-search" className="pl-9" placeholder="Search in messages" value={q} onChange={(e) => setQ(e.target.value)} aria-label="Search in messages" />
          </label>
        </div>
        <div className="p-3">
          {!data && isLoading ? (
            <Skeleton className="h-64 w-full" />
          ) : (
            <div
              ref={bodyRef}
              data-testid="logs-body"
              className="max-h-[36rem] overflow-auto rounded-md border border-mesh-border bg-mesh-bg py-2 font-mono text-xs leading-relaxed"
            >
              {shown.length === 0 ? (
                <div className="px-3 text-mesh-text-mute">No lines in this window.</div>
              ) : (
                shown.map((l, i) => (
                  <div
                    key={`${l.time_us}-${i}`}
                    data-testid="log-line"
                    className={cn(
                      "whitespace-pre-wrap break-words px-3",
                      l.priority != null && l.priority <= 3 && "text-status-offline",
                      l.priority === 4 && "text-status-warning",
                      (l.priority == null || l.priority > 4) && "text-mesh-text-dim",
                    )}
                  >
                    <span className="text-mesh-text-mute">{fmtTs(l.time_us)}</span> {l.unit && <span className="text-mesh-primary">{l.unit}</span>} {l.message}
                  </div>
                ))
              )}
            </div>
          )}
        </div>
      </GwCard>
    </div>
  );
}
