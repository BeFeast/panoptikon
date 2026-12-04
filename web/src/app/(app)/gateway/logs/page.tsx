"use client";

import { useEffect, useRef, useState } from "react";
import { PageTransition } from "@/components/PageTransition";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Skeleton } from "@/components/ui/skeleton";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { GatewayCard, GatewayHeader } from "@/components/gateway/common";
import { useApiFetch } from "@/hooks/useApiFetch";
import { fetchGatewayLogs, LOG_UNITS, type LogLine, type LogsResponse, type LogUnit } from "@/lib/gateway";
import { cn } from "@/lib/utils";

const LINE_OPTIONS = [50, 200, 500, 1000, 2000];
const SINCE_OPTIONS: { value: string; label: string }[] = [
  { value: "15min", label: "Last 15 minutes" },
  { value: "1h", label: "Last hour" },
  { value: "6h", label: "Last 6 hours" },
  { value: "1d", label: "Last day" },
  { value: "7d", label: "Last 7 days" },
  { value: "all", label: "No limit" },
];

const UNIT_LABELS: Partial<Record<LogUnit, string>> = {
  firewall: "firewall (dropped packets)",
  "panoptikon-gw-apply": "panoptikon-gw-apply (apply/rollback)",
};

/** journald priority → colour (0..3 error, 4 warning, 5..7 info/debug). */
function priorityClass(p: number | null | undefined) {
  if (p == null) return "text-mesh-text-dim";
  if (p <= 3) return "text-[#fb7185]";
  if (p === 4) return "text-[#fbbf24]";
  if (p >= 7) return "text-mesh-text-mute";
  return "text-mesh-text-dim";
}

function formatTime(us: number) {
  const d = new Date(us / 1000);
  return `${d.toLocaleDateString(undefined, { month: "short", day: "2-digit" })} ${d.toLocaleTimeString(undefined, { hour12: false })}`;
}

export default function GatewayLogsPage() {
  const [unit, setUnit] = useState<LogUnit>("ppp@wan");
  const [lines, setLines] = useState(200);
  const [since, setSince] = useState("1h");
  const [follow, setFollow] = useState(false);
  const bottom = useRef<HTMLDivElement>(null);

  const { data, error, isLoading } = useApiFetch<LogsResponse>(
    `gateway:logs:${unit}:${lines}:${since}`,
    () => fetchGatewayLogs(unit, lines, since === "all" ? undefined : since),
    { refreshInterval: follow ? 3000 : 0, keepPreviousData: true },
  );

  const shown: LogLine[] = data?.unit === unit ? data.lines : [];
  const lastTime = shown[shown.length - 1]?.time_us;

  useEffect(() => {
    if (follow) bottom.current?.scrollIntoView({ block: "end" });
  }, [follow, lastTime]);

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader title="Logs" subtitle="journald of the gateway services, newest at the bottom" />

        <GatewayCard title="Filter">
          <div className="flex flex-wrap items-end gap-4">
            <div className="w-72 space-y-1">
              <Label>Unit</Label>
              <Select value={unit} onValueChange={(v) => setUnit(v as LogUnit)}>
                <SelectTrigger aria-label="Unit">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {LOG_UNITS.map((u) => (
                    <SelectItem key={u} value={u}>
                      {UNIT_LABELS[u] ?? u}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="w-32 space-y-1">
              <Label>Lines</Label>
              <Select value={String(lines)} onValueChange={(v) => setLines(Number(v))}>
                <SelectTrigger aria-label="Lines">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {LINE_OPTIONS.map((n) => (
                    <SelectItem key={n} value={String(n)}>
                      {n}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="w-44 space-y-1">
              <Label>Since</Label>
              <Select value={since} onValueChange={setSince}>
                <SelectTrigger aria-label="Since">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {SINCE_OPTIONS.map((o) => (
                    <SelectItem key={o.value} value={o.value}>
                      {o.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="flex items-center gap-2 pb-2">
              <Switch id="logs-follow" checked={follow} onCheckedChange={setFollow} aria-label="Follow" />
              <Label htmlFor="logs-follow">Follow (every 3 s)</Label>
            </div>
          </div>
        </GatewayCard>

        <GatewayCard
          title={`${unit} · ${shown.length} line${shown.length === 1 ? "" : "s"}`}
          testId="gw-logs"
          action={follow ? <span className="text-xs text-mesh-accent">following</span> : undefined}
        >
          {error && !data ? (
            <p role="alert" className="text-sm text-[#fb7185]">
              Logs unavailable: {error}
            </p>
          ) : !data || (isLoading && shown.length === 0) ? (
            <div className="space-y-1.5" aria-hidden>
              {Array.from({ length: 12 }, (_, i) => (
                <Skeleton key={i} className="h-4 w-full" />
              ))}
            </div>
          ) : shown.length === 0 ? (
            <p className="text-sm text-mesh-text-mute">No lines in this period.</p>
          ) : (
            <div className="max-h-[65vh] overflow-auto rounded-md border border-mesh-border bg-mesh-bg/70 p-3 font-mono text-[12px] leading-relaxed">
              {shown.map((l, i) => (
                <div key={`${l.time_us}-${i}`} className="flex gap-3 whitespace-pre-wrap" data-testid="gw-log-line">
                  <span className="shrink-0 text-mesh-text-mute">{formatTime(l.time_us)}</span>
                  <span className={cn("min-w-0 break-words", priorityClass(l.priority))}>{l.message}</span>
                </div>
              ))}
              <div ref={bottom} />
            </div>
          )}
        </GatewayCard>
      </div>
    </PageTransition>
  );
}
