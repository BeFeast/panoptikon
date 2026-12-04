"use client";

import { useCallback, useEffect, useState } from "react";
import { Activity } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { fetchCaddyHostLogs } from "@/lib/api";
import type { CaddyHostLogs, CaddyMinuteStats } from "@/lib/types";

const OK = "#4ade80";
const REDIRECT = "#38bdf8";
const CLIENT = "#fbbf24";
const SERVER = "#fb7185";

/** Requests per minute (stacked by status class) with the p95 latency line. */
function RequestChart({ minutes }: { minutes: CaddyMinuteStats[] }) {
  const w = 360;
  const h = 80;
  if (minutes.length === 0) return null;
  const first = minutes[0].minute;
  const last = minutes[minutes.length - 1].minute;
  const span = Math.max(1, last - first + 1);
  const bw = w / span;
  const maxCount = Math.max(...minutes.map((m) => m.count), 1);
  const maxLat = Math.max(...minutes.map((m) => m.p95_ms), 1);
  const line = minutes
    .map((m) => `${((m.minute - first) * bw + bw / 2).toFixed(1)},${(h - (m.p95_ms / maxLat) * (h - 4)).toFixed(1)}`)
    .join(" ");
  return (
    <svg viewBox={`0 0 ${w} ${h}`} className="h-20 w-full" role="img" aria-label="Requests per minute and p95 latency" data-testid="log-chart">
      {minutes.map((m) => {
        const x = (m.minute - first) * bw;
        let y = h;
        return [
          [m.s2xx, OK],
          [m.s3xx, REDIRECT],
          [m.s4xx, CLIENT],
          [m.s5xx, SERVER],
        ].map(([n, color], i) => {
          const hh = ((n as number) / maxCount) * (h - 4);
          y -= hh;
          return hh > 0 ? <rect key={`${m.minute}-${i}`} x={x + 0.5} y={y} width={Math.max(1, bw - 1)} height={hh} fill={color as string} opacity={0.75} /> : null;
        });
      })}
      {minutes.length > 1 && <polyline points={line} fill="none" stroke="#e2e8f0" strokeWidth={1} opacity={0.8} />}
    </svg>
  );
}

export function AccessLogPanel({
  hostId,
  lineLimit = 50,
  detailed = false,
}: {
  hostId: string;
  /** Most recent lines to list. */
  lineLimit?: number;
  /** Full-width view: client IP and size columns, taller list. */
  detailed?: boolean;
}) {
  const [logs, setLogs] = useState<CaddyHostLogs | null>(null);

  const load = useCallback(async () => {
    try {
      setLogs(await fetchCaddyHostLogs(hostId));
    } catch {
      // advisory
    }
  }, [hostId]);

  useEffect(() => {
    load();
    const t = setInterval(load, 15_000);
    return () => clearInterval(t);
  }, [load]);

  const totals = logs?.minutes.reduce(
    (a, m) => ({ count: a.count + m.count, s5xx: a.s5xx + m.s5xx, s4xx: a.s4xx + m.s4xx }),
    { count: 0, s5xx: 0, s4xx: 0 },
  );

  return (
    <Card>
      <CardHeader className="pb-2">
        <CardTitle className="flex items-center gap-2 text-sm text-white">
          <Activity className="h-4 w-4" /> Traffic (last hour)
        </CardTitle>
        <CardDescription className="text-xs text-mesh-text-mute">
          Caddy access logs streamed to Panoptikon: requests by status class and p95 latency.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-2" data-testid="access-log-panel">
        {!logs ? (
          <Skeleton className="h-20 w-full bg-mesh-surface-1" />
        ) : !logs.listening || !logs.target ? (
          <p className="text-xs text-mesh-text-mute" data-testid="logs-off">
            Access logs are off. Set the access-log target and listener in Caddy settings, then push the config.
          </p>
        ) : logs.minutes.length === 0 ? (
          <p className="text-xs text-mesh-text-mute">No requests for {logs.names.join(", ")} in the last hour.</p>
        ) : (
          <>
            <RequestChart minutes={logs.minutes} />
            <p className="text-xs text-mesh-text-dim tabular-nums">
              {totals?.count} requests · {totals?.s4xx} 4xx · {totals?.s5xx} 5xx
            </p>
            <div className={`${detailed ? "max-h-[32rem]" : "max-h-56"} overflow-auto font-mono text-[11px]`} data-testid="access-log-lines">
              {logs.lines.slice(0, lineLimit).map((l, i) => (
                <div key={i} className="flex gap-2 whitespace-nowrap text-mesh-text-dim" data-testid="access-log-line">
                  <span className="text-mesh-text-mute">{new Date(l.ts * 1000).toLocaleTimeString()}</span>
                  <span style={{ color: l.status >= 500 ? SERVER : l.status >= 400 ? CLIENT : l.status >= 300 ? REDIRECT : OK }}>
                    {l.status}
                  </span>
                  <span>{l.method}</span>
                  {detailed && <span className="w-28 shrink-0 truncate text-mesh-text-mute">{l.remote_ip}</span>}
                  {detailed && l.host && <span className="shrink-0 text-mesh-text-mute">{l.host}</span>}
                  <span className="truncate text-mesh-text">{l.uri}</span>
                  {detailed && <span className="tabular-nums text-mesh-text-mute">{l.size} B</span>}
                  <span className="ml-auto tabular-nums">{l.duration_ms.toFixed(0)} ms</span>
                </div>
              ))}
            </div>
          </>
        )}
      </CardContent>
    </Card>
  );
}
