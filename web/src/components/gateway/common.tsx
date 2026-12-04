"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import { useApiFetch } from "@/hooks/useApiFetch";
import { fetchGatewayStatus, type CommandResult, type GatewayStatus } from "@/lib/gateway";
import { appendSample, type Health, type WanSample } from "@/lib/gateway-utils";

// ─── Page header ─────────────────────────────────────────────────────────

export function GatewayHeader({
  title,
  subtitle,
  onRefresh,
  refreshing,
  actions,
}: {
  title: string;
  subtitle: string;
  onRefresh?: () => void;
  refreshing?: boolean;
  actions?: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div>
        <p className="font-mono text-[10px] uppercase tracking-[0.16em] text-mesh-accent">Panoptikon Gateway</p>
        <h1 className="t-display" style={{ margin: 0 }}>
          {title}
        </h1>
        <p className="text-sm text-mesh-text-dim">{subtitle}</p>
      </div>
      <div className="flex items-center gap-2">
        {actions}
        {onRefresh && (
          <Button
            variant="ghost"
            size="sm"
            onClick={onRefresh}
            aria-label="Refresh"
            className="text-mesh-text-dim"
          >
            <RefreshCw className={cn("h-4 w-4", refreshing && "animate-spin motion-reduce:animate-none")} />
          </Button>
        )}
      </div>
    </div>
  );
}

// ─── Health colours (navy console palette) ───────────────────────────────

export const HEALTH_STYLES: Record<Health, { text: string; badge: string; dot: string; label: string }> = {
  up: {
    text: "text-[#4ade80]",
    badge: "border-[#4ade80]/25 bg-[#4ade80]/10 text-[#4ade80]",
    dot: "bg-[#4ade80]",
    label: "Up",
  },
  degraded: {
    text: "text-[#fbbf24]",
    badge: "border-[#fbbf24]/30 bg-[#fbbf24]/10 text-[#fbbf24]",
    dot: "bg-[#fbbf24]",
    label: "Degraded",
  },
  down: {
    text: "text-[#fb7185]",
    badge: "border-[#fb7185]/30 bg-[#fb7185]/10 text-[#fb7185]",
    dot: "bg-[#fb7185]",
    label: "Down",
  },
  unknown: {
    text: "text-mesh-text-mute",
    badge: "border-mesh-border-strong bg-mesh-surface-2 text-mesh-text-dim",
    dot: "bg-mesh-text-mute",
    label: "Unknown",
  },
};

export function HealthBadge({ health, label, className }: { health: Health; label?: string; className?: string }) {
  const s = HEALTH_STYLES[health];
  return (
    <Badge className={cn(s.badge, "gap-1.5", className)} data-health={health}>
      <span className={cn("inline-block h-1.5 w-1.5 rounded-full", s.dot)} aria-hidden />
      {label ?? s.label}
    </Badge>
  );
}

// ─── Small layout helpers ────────────────────────────────────────────────

export function GatewayCard({
  title,
  icon,
  action,
  children,
  className,
  testId,
}: {
  title: string;
  icon?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
  className?: string;
  testId?: string;
}) {
  return (
    <Card className={className} data-testid={testId}>
      <CardHeader className="flex-row items-center justify-between space-y-0 pb-2">
        <CardTitle className="flex items-center gap-2 text-[11px] font-medium uppercase tracking-wider text-mesh-text-mute">
          {icon}
          {title}
        </CardTitle>
        {action}
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  );
}

export function KV({ label, value, mono }: { label: string; value: ReactNode; mono?: boolean }) {
  return (
    <div className="flex items-baseline justify-between gap-3 py-1 text-sm">
      <span className="text-mesh-text-mute">{label}</span>
      <span className={cn("min-w-0 truncate text-right text-mesh-text", mono && "font-mono text-[13px]")}>{value}</span>
    </div>
  );
}

export function CardSkeleton({ rows = 4 }: { rows?: number }) {
  return (
    <div className="space-y-2" aria-hidden>
      {Array.from({ length: rows }, (_, i) => (
        <Skeleton key={i} className="h-5 w-full" />
      ))}
    </div>
  );
}

export function TableSkeleton({ rows = 5 }: { rows?: number }) {
  return (
    <div className="space-y-2" aria-hidden data-testid="table-skeleton">
      <Skeleton className="h-8 w-full" />
      {Array.from({ length: rows }, (_, i) => (
        <Skeleton key={i} className="h-10 w-full" />
      ))}
    </div>
  );
}

// ─── Command output ──────────────────────────────────────────────────────

export function CommandOutput({ result, testId }: { result: CommandResult; testId?: string }) {
  const ok = result.exit_code === 0 && !result.timed_out;
  return (
    <div className="space-y-2" data-testid={testId}>
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <HealthBadge
          health={ok ? "up" : "down"}
          label={result.timed_out ? "Timed out" : `Exit ${result.exit_code ?? "?"}`}
        />
        <code className="truncate font-mono text-mesh-text-mute">{result.command.join(" ")}</code>
      </div>
      <pre className="max-h-[420px] overflow-auto whitespace-pre-wrap rounded-md border border-mesh-border bg-mesh-bg/70 p-3 font-mono text-[12px] leading-relaxed text-mesh-text-dim">
        {result.output || "(no output)"}
      </pre>
    </div>
  );
}

// ─── Status polling with a client-side WAN history ───────────────────────

/** Survives page navigation: one history per browser tab. */
let wanHistory: WanSample[] = [];

export const GATEWAY_STATUS_KEY = "gateway:status";

export function useGatewayStatus(refreshMs = 5000) {
  const { data, error, isLoading, mutate } = useApiFetch<GatewayStatus>(GATEWAY_STATUS_KEY, fetchGatewayStatus, {
    refreshInterval: refreshMs,
    dedupingInterval: 1000,
  });
  const [history, setHistory] = useState<WanSample[]>(wanHistory);
  const lastTime = useRef<number | null>(null);
  useEffect(() => {
    if (!data || data.time === lastTime.current) return;
    lastTime.current = data.time;
    wanHistory = appendSample(wanHistory, data);
    setHistory(wanHistory);
  }, [data]);
  return { status: data, error, isLoading, mutate, history };
}

/** Seconds ticking for countdowns. */
export function useNow(intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now() / 1000), intervalMs);
    return () => clearInterval(id);
  }, [intervalMs]);
  return now;
}
