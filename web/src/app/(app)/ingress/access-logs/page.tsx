"use client";

import { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Info, Pause, Play, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import { fetchAccessLogs, type AccessLogs, type StatusClass } from "@/lib/ingress";

const STATUS_CHIPS: { key: "all" | StatusClass; label: string; count: keyof AccessLogs["counts"] }[] = [
  { key: "all", label: "All", count: "all" },
  { key: "2xx", label: "2xx", count: "s2xx" },
  { key: "3xx", label: "3xx", count: "s3xx" },
  { key: "4xx", label: "4xx", count: "s4xx" },
  { key: "5xx", label: "5xx", count: "s5xx" },
];

/** Time window → seconds back from now (0 = everything kept in memory). */
const WINDOWS: [string, string, number][] = [
  ["all", "Any time", 0],
  ["5m", "Last 5 min", 300],
  ["15m", "Last 15 min", 900],
  ["1h", "Last hour", 3600],
];

const POLL_MS = 5_000;

function statusTone(status: number): string {
  if (status >= 500) return "border-status-offline/40 bg-status-offline/15 text-status-offline";
  if (status >= 400) return "border-status-warning/40 bg-status-warning/15 text-status-warning";
  if (status >= 300) return "border-sky-400/40 bg-sky-400/15 text-sky-500 dark:text-sky-300";
  return "border-status-online/40 bg-status-online/15 text-status-online";
}

function fmtTime(ts: number): string {
  const d = new Date(ts * 1000);
  return d.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

const selectCls =
  "h-9 min-w-0 rounded-md border border-mesh-border-strong bg-mesh-bg px-3 text-sm text-mesh-text focus:border-mesh-accent focus:outline-none";
const inputCls =
  "h-9 w-full rounded-md border border-mesh-border-strong bg-mesh-bg pl-9 pr-3 text-sm text-mesh-text placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none";

/**
 * Ingress → Access logs: every host's Caddy access log in one stream,
 * filtered by host, status class, client and time; rows link to the host.
 * Filters live in the URL so a view can be shared and survives reload.
 */
export default function IngressAccessLogsPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full bg-mesh-surface-1" />}>
      <AccessLogsView />
    </Suspense>
  );
}

function AccessLogsView() {
  const router = useRouter();
  const params = useSearchParams();
  const host = params.get("host") ?? "";
  const status = (params.get("status") ?? "all") as "all" | StatusClass;
  const windowKey = params.get("window") ?? "all";
  const [client, setClient] = useState(params.get("client") ?? "");
  const [name, setName] = useState("");
  const [live, setLive] = useState(true);
  const [data, setData] = useState<AccessLogs | null>(null);
  const [error, setError] = useState<string | null>(null);

  const setParam = useCallback(
    (key: string, value: string, empty: string) => {
      const next = new URLSearchParams(params.toString());
      if (!value || value === empty) next.delete(key);
      else next.set(key, value);
      const qs = next.toString();
      router.replace(`/ingress/access-logs/${qs ? `?${qs}` : ""}`, { scroll: false });
    },
    [params, router],
  );

  // Client filter → URL after a short pause.
  useEffect(() => {
    const t = setTimeout(() => {
      if ((params.get("client") ?? "") !== client.trim()) setParam("client", client.trim(), "");
    }, 300);
    return () => clearTimeout(t);
  }, [client, params, setParam]);

  const load = useCallback(async () => {
    const secs = WINDOWS.find(([k]) => k === windowKey)?.[2] ?? 0;
    try {
      const res = await fetchAccessLogs({
        host: host || undefined,
        status: status === "all" ? undefined : status,
        client: params.get("client") || undefined,
        since: secs ? Date.now() / 1000 - secs : undefined,
        limit: 500,
      });
      setData(res);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load access logs");
    }
  }, [host, status, windowKey, params]);

  useEffect(() => {
    void load();
    if (!live) return;
    const t = setInterval(load, POLL_MS);
    return () => clearInterval(t);
  }, [load, live]);

  const lines = useMemo(() => {
    const q = name.trim().toLowerCase();
    if (!data) return [];
    return q ? data.lines.filter((l) => l.host.includes(q) || l.uri.toLowerCase().includes(q)) : data.lines;
  }, [data, name]);

  const logsOff = data && (!data.listening || !data.target);

  return (
    <div className="space-y-4" data-testid="ingress-access-logs">
      <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
        <div className="min-w-0">
          <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Ingress</div>
          <h1 className="t-h1 mt-1 text-mesh-text">Access logs</h1>
          <p className="mt-1 text-sm text-mesh-text-dim">
            All hosts in one stream. Filter by host, status, client and time; open a row&apos;s host card.
          </p>
        </div>
        <Button
          variant="outline"
          onClick={() => setLive((v) => !v)}
          aria-pressed={live}
          data-testid="live-tail"
          title={live ? "Pause the live tail" : "Resume the live tail"}
        >
          {live ? <Pause className="h-4 w-4" /> : <Play className="h-4 w-4" />}
          {live ? "Live tail" : "Paused"}
        </Button>
      </div>

      {logsOff && (
        <div
          data-testid="logs-off"
          className="flex items-start gap-2 rounded-lg border border-mesh-accent/40 bg-mesh-primary-soft px-4 py-3 text-sm text-mesh-text"
        >
          <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
          <span>
            Access logs are off. Set the access-log target and listener in{" "}
            <Link href="/settings/caddy/" className="underline hover:text-mesh-accent">
              Caddy settings
            </Link>
            , then push the config. Lines received so far stay listed below.
          </span>
        </div>
      )}

      <section className="mesh-card rounded-lg">
        <div className="grid gap-2 border-b border-mesh-border p-3 md:grid-cols-[minmax(0,2fr)_minmax(0,1.5fr)_minmax(0,1fr)_minmax(0,1fr)]">
          <label className="relative block">
            <Search aria-hidden className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
            <input
              type="search"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Name or path"
              aria-label="Filter by name or path"
              data-testid="log-name-filter"
              className={inputCls}
            />
          </label>
          <select
            id="log-host"
            aria-label="Host"
            value={host}
            onChange={(e) => setParam("host", e.target.value, "")}
            className={selectCls}
          >
            <option value="">All hosts</option>
            {data?.hosts.map((h) => (
              <option key={h.id} value={h.id}>
                {h.domain}
              </option>
            ))}
          </select>
          <label className="relative block">
            <Search aria-hidden className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
            <input
              type="search"
              value={client}
              onChange={(e) => setClient(e.target.value)}
              placeholder="Client IP"
              aria-label="Filter by client"
              data-testid="log-client-filter"
              className={inputCls}
            />
          </label>
          <select
            id="log-window"
            aria-label="Time"
            value={windowKey}
            onChange={(e) => setParam("window", e.target.value, "all")}
            className={selectCls}
          >
            {WINDOWS.map(([k, l]) => (
              <option key={k} value={k}>
                {l}
              </option>
            ))}
          </select>
        </div>
        <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border px-3 py-2.5">
          {STATUS_CHIPS.map((c) => (
            <button
              key={c.key}
              type="button"
              data-testid={`status-chip-${c.key}`}
              aria-pressed={status === c.key}
              onClick={() => setParam("status", c.key, "all")}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[13px] transition-colors",
                status === c.key
                  ? "border-mesh-accent bg-mesh-primary-soft text-mesh-text"
                  : "border-mesh-border-strong text-mesh-text-dim hover:border-mesh-accent/60",
              )}
            >
              {c.label}
              <b className="font-mono text-[11px]">{data ? data.counts[c.count] : "·"}</b>
            </button>
          ))}
          <span className="ml-auto text-[13px] text-mesh-text-mute" data-testid="log-shown">
            {data ? `${lines.length} lines · ${data.received_total} received` : ""}
          </span>
        </div>
        {error && (
          <p role="alert" className="border-b border-mesh-border px-3 py-2 text-sm text-status-offline">
            {error}
          </p>
        )}
        <div className="overflow-x-auto">
          <table className="w-full min-w-[860px] text-left" data-testid="access-log-table">
            <thead>
              <tr className="border-b border-mesh-border font-mono text-[10px] uppercase tracking-[0.14em] text-mesh-text-mute">
                <th className="px-3 py-3 font-semibold">Time</th>
                <th className="px-3 py-3 font-semibold">Client</th>
                <th className="px-3 py-3 font-semibold">Host</th>
                <th className="px-3 py-3 font-semibold">Request</th>
                <th className="px-3 py-3 font-semibold">Status</th>
                <th className="px-3 py-3 text-right font-semibold">Size</th>
                <th className="px-3 py-3 text-right font-semibold">Time, ms</th>
              </tr>
            </thead>
            <tbody>
              {data === null ? (
                Array.from({ length: 6 }, (_, i) => (
                  <tr key={i} className="border-b border-mesh-border">
                    <td colSpan={7} className="px-3 py-3">
                      <Skeleton className="h-4 w-full" />
                    </td>
                  </tr>
                ))
              ) : lines.length === 0 ? (
                <tr>
                  <td colSpan={7} className="px-3 py-8 text-center text-sm text-mesh-text-mute" data-testid="log-empty">
                    No requests match these filters.
                  </td>
                </tr>
              ) : (
                lines.map((l, i) => (
                  <tr
                    key={`${l.ts}-${l.host}-${i}`}
                    data-testid="log-row"
                    data-status={l.status}
                    className="border-b border-mesh-border font-mono text-[12px] text-mesh-text-dim hover:bg-mesh-surface-2/50"
                  >
                    <td className="whitespace-nowrap px-3 py-2">{fmtTime(l.ts)}</td>
                    <td className="whitespace-nowrap px-3 py-2">
                      <button
                        type="button"
                        className="hover:text-mesh-accent"
                        title="Show only this client"
                        onClick={() => setClient(l.remote_ip)}
                      >
                        {l.remote_ip || "—"}
                      </button>
                    </td>
                    <td className="whitespace-nowrap px-3 py-2">
                      {l.host_id ? (
                        <Link
                          href={`/caddy/host/?id=${encodeURIComponent(l.host_id)}&tab=logs`}
                          className="text-mesh-text hover:text-mesh-accent"
                          data-testid="log-host-link"
                        >
                          {l.host}
                        </Link>
                      ) : (
                        <span title="No host serves this name">{l.host}</span>
                      )}
                    </td>
                    <td className="max-w-[28rem] truncate px-3 py-2 text-mesh-text" title={`${l.method} ${l.uri}`}>
                      {l.method} {l.uri}
                    </td>
                    <td className="px-3 py-2">
                      <span className={cn("inline-flex rounded border px-1.5 py-0.5 text-[11px] font-semibold", statusTone(l.status))}>
                        {l.status}
                      </span>
                    </td>
                    <td className="whitespace-nowrap px-3 py-2 text-right tabular-nums">{l.size} B</td>
                    <td className="whitespace-nowrap px-3 py-2 text-right tabular-nums">{l.duration_ms.toFixed(0)}</td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
}
