"use client";

/**
 * Building blocks of the Gateway operator pages: data hooks (capabilities,
 * access, status), the page header with the generation pill, the
 * desired · applied · observed strip, cards, meters, a trend chart and the
 * Apply dialog that hands a change to the shared banner.
 */
import { useEffect, useState, type ReactNode } from "react";
import Link from "next/link";
import { ArrowLeft, Info } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ChangeJsonDiff, useChange } from "@/components/changes";
import { useApiFetch } from "@/hooks/useApiFetch";
import type { Change } from "@/lib/changes";
import { cn } from "@/lib/utils";
import {
  GATEWAY_CONFIRM_SECS,
  fmtEpoch,
  gatewayErrorText,
  isPlanChanged,
  gatewayGet,
  operationsOf,
  type GatewayAccess,
  type GatewayCapabilities,
  type GatewayStatus,
} from "@/lib/gateway-ops";

// ─── Data hooks ────────────────────────────────────────────────────────

export function useGatewayCapabilities() {
  const r = useApiFetch("/api/v1/gateway/capabilities", () => gatewayGet<GatewayCapabilities>("/capabilities"), {
    revalidateOnFocus: true,
  });
  return { ...r, ops: operationsOf(r.data) };
}

export function useGatewayAccess() {
  return useApiFetch("/api/v1/gateway/access", () => gatewayGet<GatewayAccess>("/access"));
}

/** `GET /status`, polled and re-read on every change transition (pill, strip). */
export function useGatewayStatus(refreshInterval = 5_000) {
  const r = useApiFetch("/api/v1/gateway/status", () => gatewayGet<GatewayStatus>("/status"), { refreshInterval });
  const { revision } = useChange();
  const { mutate } = r;
  useEffect(() => {
    if (revision > 0) void mutate();
  }, [revision, mutate]);
  return r;
}

/**
 * Whether the signed-in role may change configuration at all (`can_write`
 * from `/api/v1/gateway/access`). Write controls stay disabled while loading.
 */
export function useWriteAccess(subject = "the Gateway"): { allowed: boolean; reason: string | null; readOnly: boolean } {
  const { data: access } = useGatewayAccess();
  if (!access) return { allowed: false, reason: "Loading permissions…", readOnly: false };
  if (!access.can_write) {
    return { allowed: false, reason: `Your role (${access.role ?? "read-only"}) may only read ${subject}.`, readOnly: true };
  }
  return { allowed: true, reason: null, readOnly: false };
}

/** Whether this session may submit `operation` (role and advertisement). */
export function useCanWrite(operation: string): { allowed: boolean; reason: string | null } {
  const { ops, data: caps } = useGatewayCapabilities();
  const role = useWriteAccess();
  if (!role.allowed) return { allowed: false, reason: role.reason };
  if (!caps) return { allowed: false, reason: "Loading permissions…" };
  if (!ops.has(operation)) return { allowed: false, reason: "The Gateway does not advertise this operation." };
  return { allowed: true, reason: null };
}

// ─── Layout ────────────────────────────────────────────────────────────

/** "gen N · in sync" / "awaiting confirm" pill shown in every page header. */
export function GenerationPill({ status }: { status: GatewayStatus | null }) {
  const { pending } = useChange();
  if (!status) return <Skeleton className="h-7 w-36 rounded-full" />;
  const awaiting = pending?.module === "gateway" || !!status.pending_change_id;
  const gen = status.applied.generation ?? status.desired.generation;
  const drift = status.observed.matches_applied === false;
  const label = awaiting ? "awaiting confirm" : drift ? "drift" : status.stale_since ? "stale" : "in sync";
  const dot = awaiting || status.stale_since ? "bg-status-warning" : drift ? "bg-status-offline" : "bg-status-online";
  return (
    <span
      data-testid="gateway-generation-pill"
      data-state={label}
      className="inline-flex h-8 items-center gap-1.5 rounded-full border border-mesh-border-strong px-3 font-mono text-[11px] text-mesh-text-dim"
    >
      <span aria-hidden className={cn("h-2 w-2 rounded-full", dot)} />
      gen {gen ?? "—"} · {label}
    </span>
  );
}

export function GatewayHeader({
  title,
  sub,
  actions,
  status,
  eyebrow = "Gateway",
  back,
  mono,
}: {
  title: ReactNode;
  sub?: ReactNode;
  actions?: ReactNode;
  status: GatewayStatus | null;
  eyebrow?: string;
  /** Add and detail pages: a back link instead of the eyebrow. */
  back?: { href: string; label: string };
  /** Monospace title (names, addresses). */
  mono?: boolean;
}) {
  return (
    <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
      <div className="min-w-0">
        {back ? (
          <Link href={back.href} className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-mesh-text">
            <ArrowLeft aria-hidden className="h-3.5 w-3.5" /> {back.label}
          </Link>
        ) : (
          <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">{eyebrow}</div>
        )}
        <h1 className={cn("t-h1 mt-1 break-all text-mesh-text", mono && "font-mono")}>{title}</h1>
        {sub && <div className="mt-1 max-w-3xl text-sm text-mesh-text-dim">{sub}</div>}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <GenerationPill status={status} />
        {actions}
      </div>
    </div>
  );
}

export function GwCard({
  title,
  right,
  children,
  testId,
  className,
  flush,
}: {
  title: ReactNode;
  right?: ReactNode;
  children: ReactNode;
  testId?: string;
  className?: string;
  /** No body padding (tables). */
  flush?: boolean;
}) {
  return (
    <section data-testid={testId} className={cn("mesh-card min-w-0 rounded-lg", className)}>
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-mesh-border px-4 py-3">
        <h2 className="text-[15px] font-semibold text-mesh-text">{title}</h2>
        {right && <div className="flex flex-wrap items-center gap-2 text-sm">{right}</div>}
      </header>
      <div className={flush ? "" : "p-4"}>{children}</div>
    </section>
  );
}

export function Kpi({ label, value, sub, testId, tone }: { label: string; value: ReactNode; sub?: ReactNode; testId?: string; tone?: "ok" | "warn" | "bad" }) {
  return (
    <div data-testid={testId} className="mesh-card min-w-0 rounded-lg p-4">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div
        className={cn(
          "mt-1 truncate text-xl font-semibold text-mesh-text",
          tone === "ok" && "text-status-online",
          tone === "warn" && "text-status-warning",
          tone === "bad" && "text-status-offline",
        )}
      >
        {value}
      </div>
      {sub && <div className="mt-0.5 truncate text-xs text-mesh-text-mute">{sub}</div>}
    </div>
  );
}

export function KeyValues({ rows }: { rows: [string, ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[minmax(7rem,10rem)_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-mesh-text-mute">{k}</dt>
          <dd className="min-w-0 break-words text-mesh-text">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Dot({ tone }: { tone: "ok" | "warn" | "bad" | "off" }) {
  return (
    <span
      aria-hidden
      className={cn(
        "inline-block h-2 w-2 shrink-0 rounded-full",
        tone === "ok" && "bg-status-online",
        tone === "warn" && "bg-status-warning",
        tone === "bad" && "bg-status-offline",
        tone === "off" && "bg-mesh-text-mute",
      )}
    />
  );
}

const PILL_TONE = {
  ok: "border-status-online/40 bg-status-online/15 text-status-online",
  warn: "border-status-warning/40 bg-status-warning/15 text-status-warning",
  bad: "border-status-offline/40 bg-status-offline/15 text-status-offline",
  info: "border-mesh-accent/40 bg-mesh-accent/15 text-mesh-accent",
  off: "border-mesh-border-strong bg-mesh-surface-2 text-mesh-text-dim",
} as const;

export function Pill({ tone, children, testId }: { tone: keyof typeof PILL_TONE; children: ReactNode; testId?: string }) {
  return (
    <span data-testid={testId} className={cn("inline-flex items-center whitespace-nowrap rounded border px-1.5 py-0.5 font-mono text-[11px] font-semibold", PILL_TONE[tone])}>
      {children}
    </span>
  );
}

export function generationTone(status: string): keyof typeof PILL_TONE {
  return status === "confirmed" ? "ok" : status === "pending" ? "warn" : status === "rolled_back" || status === "failed" ? "bad" : "off";
}

export function Meter({ value, label, detail }: { value: number | null; label: string; detail: string }) {
  const v = value == null ? 0 : Math.max(0, Math.min(100, value));
  const tone = v >= 90 ? "bg-status-offline" : v >= 75 ? "bg-status-warning" : "bg-mesh-accent";
  return (
    <div className="grid gap-1.5">
      <div className="flex justify-between gap-3 text-[13px]">
        <span className="text-mesh-text-dim">{label}</span>
        <span className="font-mono text-mesh-text">{detail}</span>
      </div>
      <div role="meter" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(v)} className="h-1.5 w-full overflow-hidden rounded-full bg-mesh-surface-2">
        <div className={cn("h-full rounded-full transition-[width] duration-300", tone)} style={{ width: `${v}%` }} />
      </div>
    </div>
  );
}

/** Horizontal bars (Conntrack): label, bar, count. */
export function Bars({ rows, testId }: { rows: [string, number][]; testId?: string }) {
  const max = Math.max(1, ...rows.map(([, n]) => n));
  if (!rows.length) return <p className="text-sm text-mesh-text-mute">No data.</p>;
  return (
    <div data-testid={testId} className="grid gap-1.5">
      {rows.map(([k, n]) => (
        <div key={k} className="grid grid-cols-[minmax(6rem,10rem)_minmax(0,1fr)_3.5rem] items-center gap-2 text-[13px]">
          <span className="truncate font-mono text-mesh-text-dim" title={k}>{k}</span>
          <div className="h-1.5 overflow-hidden rounded-full bg-mesh-surface-2">
            <div className="h-full rounded-full bg-mesh-accent" style={{ width: `${(n / max) * 100}%` }} />
          </div>
          <span className="text-right font-mono text-mesh-text">{n}</span>
        </div>
      ))}
    </div>
  );
}

/** Responsive SVG trend with one or two series (values ≥ 0). */
export function Trend({
  series,
  height = 56,
  label,
  testId,
}: {
  series: { values: number[]; className: string; name: string }[];
  height?: number;
  label: string;
  testId?: string;
}) {
  const width = 300;
  const max = Math.max(1, ...series.flatMap((s) => s.values));
  const longest = Math.max(0, ...series.map((s) => s.values.length));
  return (
    <div data-testid={testId} data-points={longest}>
      {longest < 2 ? (
        <div className="flex items-center justify-center rounded-md border border-dashed border-mesh-border text-xs text-mesh-text-mute" style={{ height }}>
          Collecting samples…
        </div>
      ) : (
        <svg role="img" aria-label={label} viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" className="block w-full" style={{ height }}>
          {series.map((s) => {
            const d = s.values
              .map((v, i) => `${i === 0 ? "M" : "L"}${((i / Math.max(1, s.values.length - 1)) * width).toFixed(1)},${(height - 2 - (v / max) * (height - 4)).toFixed(1)}`)
              .join(" ");
            return <path key={s.name} d={d} vectorEffect="non-scaling-stroke" className={cn("fill-none stroke-[1.5]", s.className)} />;
          })}
        </svg>
      )}
    </div>
  );
}

export function Callout({ tone = "info", children, testId }: { tone?: "info" | "warn" | "bad"; children: ReactNode; testId?: string }) {
  return (
    <div
      data-testid={testId}
      className={cn(
        "flex gap-2 rounded-md border px-3 py-2.5 text-sm",
        tone === "info" && "border-mesh-accent/30 bg-mesh-accent/10 text-mesh-text-dim",
        tone === "warn" && "border-status-warning/40 bg-status-warning/10 text-mesh-text-dim",
        tone === "bad" && "border-status-offline/40 bg-status-offline/10 text-mesh-text-dim",
      )}
    >
      <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0" />
      <div className="min-w-0">{children}</div>
    </div>
  );
}

/** The Gateway cannot be read: unconfigured, unreachable or an API error. */
export function GatewayUnavailable({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  return (
    <div data-testid="gateway-unavailable" className="mesh-card rounded-lg p-6 text-center">
      <p className="text-sm font-semibold text-mesh-text">Gateway data is unavailable</p>
      <p className="mt-1 text-sm text-mesh-text-dim">{typeof error === "string" ? error : gatewayErrorText(error)}</p>
      {onRetry && (
        <Button size="sm" variant="outline" className="mt-4" onClick={onRetry}>
          Retry
        </Button>
      )}
    </div>
  );
}

export function SkeletonGrid({ count = 4, className = "h-24" }: { count?: number; className?: string }) {
  return (
    <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
      {Array.from({ length: count }, (_, i) => (
        <Skeleton key={i} className={className} />
      ))}
    </div>
  );
}

// ─── Desired · applied · observed ──────────────────────────────────────

function Box({ label, main, sub, testId }: { label: string; main: ReactNode; sub?: ReactNode; testId: string }) {
  return (
    <div data-testid={testId} className="mesh-card-2 min-w-0 p-3">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-sm text-mesh-text">{main}</div>
      {sub && <div className="mt-0.5 text-sm text-mesh-text-mute">{sub}</div>}
    </div>
  );
}

/** Desired (confirmed generation) · applied (active link) · observed (verification). */
export function GenerationStrip({ status }: { status: GatewayStatus | null }) {
  const { pending } = useChange();
  return (
    <GwCard title="Desired · applied · observed" testId="gateway-generation-strip" flush>
      <div className="grid gap-2 p-3 sm:grid-cols-3">
        {!status ? (
          [0, 1, 2].map((i) => <Skeleton key={i} className="h-[74px]" />)
        ) : (
          <>
            <Box
              testId="gw-desired"
              label="Desired"
              main={status.desired.generation ? `generation ${status.desired.generation} confirmed` : "no confirmed generation"}
              sub={status.desired.etag ? `ETag ${status.desired.etag.replace(/"/g, "").slice(0, 12)}` : "store on the Gateway"}
            />
            <Box
              testId="gw-applied"
              label="Applied"
              main={status.applied.generation ? `generation ${status.applied.generation} active` : "nothing applied"}
              sub={
                pending?.module === "gateway" || status.pending_change_id
                  ? "rolls back unless confirmed"
                  : status.applied.ready
                    ? "apply actions finished"
                    : "apply actions running"
              }
            />
            <Box
              testId="gw-observed"
              label="Observed"
              main={
                status.observed.matches_applied === true
                  ? "matches applied"
                  : status.observed.matches_applied === false
                    ? `drift in ${status.observed.drift.length} ${status.observed.drift.length === 1 ? "check" : "checks"}`
                    : "not verified"
              }
              sub={
                status.observed.drift.length
                  ? status.observed.drift.map((d) => `${d.component}: ${d.message}`).join("; ")
                  : `${status.observed.checks?.length ? status.observed.checks.join(", ") : "no checks reported"} · ${fmtEpoch(status.observed.checked_at)}`
              }
            />
          </>
        )}
      </div>
    </GwCard>
  );
}

// ─── Apply dialog ──────────────────────────────────────────────────────

/**
 * Review a Gateway change and submit it. `submit` posts the change and
 * returns it mapped; the shared banner tracks it from there (5-minute
 * confirm window, rollback by the Gateway unless confirmed).
 */
export function GatewayApplyDialog({
  open,
  onOpenChange,
  title,
  description,
  diff,
  diffLabel = "What changes",
  notes,
  direct,
  submit,
  onPlanChanged,
  applyLabel = "Apply",
  disabled,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: ReactNode;
  diff?: string | null;
  diffLabel?: string;
  notes?: ReactNode;
  /** A direct command: no generation, no confirm window. */
  direct?: boolean;
  submit: () => Promise<Change>;
  onPlanChanged?: () => Promise<boolean>;
  applyLabel?: string;
  /** Keep Apply off (e.g. until a typed confirmation matches). */
  disabled?: boolean;
  children?: ReactNode;
}) {
  const { track, pending } = useChange();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [invalidated, setInvalidated] = useState(false);
  const blocked = pending !== null;
  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      const c = await submit();
      track(c);
      onOpenChange(false);
    } catch (e) {
      setError(gatewayErrorText(e));
      if (onPlanChanged && isPlanChanged(e)) {
        setInvalidated(true);
        try {
          if (await onPlanChanged()) {
            setError(null);
            setInvalidated(false);
          }
        } catch (checkError) {
          setError(`${gatewayErrorText(e)} ${gatewayErrorText(checkError)}`);
        }
      }
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o && busy) return;
        if (!o) {
          setError(null);
          setInvalidated(false);
        }
        onOpenChange(o);
      }}
    >
      <DialogContent data-testid="gateway-apply-dialog" className="max-h-[90vh] max-w-3xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {description && <DialogDescription>{description}</DialogDescription>}
        </DialogHeader>
        {children}
        {diff !== undefined && (
          <section className="grid gap-2">
            <h3 className="text-sm font-semibold text-mesh-text">{diffLabel}</h3>
            {diff === null ? (
              <Skeleton className="h-40 w-full" />
            ) : (
              <ChangeJsonDiff diff={diff} maxHeight="20rem" emptyText="No difference." testId="gateway-apply-diff" />
            )}
          </section>
        )}
        {notes}
        <Callout tone={direct ? "warn" : "info"}>
          {direct ? (
            <>A direct command: it runs at once, creates no new generation and cannot be rolled back.</>
          ) : (
            <>
              Applied as a new generation with a {GATEWAY_CONFIRM_SECS / 60}-minute confirm window. Unless you confirm it in the banner, the Gateway
              restores the previous generation by itself (the timer runs on the Gateway and survives a closed browser).
            </>
          )}
        </Callout>
        {blocked && <p className="text-sm text-status-warning">Another change is pending; confirm or roll it back first.</p>}
        {error && (
          <p role="alert" data-testid="gateway-apply-error" className="text-sm text-status-offline">
            {error}
          </p>
        )}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => {
            setError(null);
            setInvalidated(false);
            onOpenChange(false);
          }}>
            Cancel
          </Button>
          <Button data-testid="gateway-apply-submit" disabled={busy || blocked || invalidated || diff === null || disabled} onClick={run}>
            {busy ? "Submitting…" : applyLabel}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

// ─── Tabs ──────────────────────────────────────────────────────────────

/** Page tabs (state lives in the URL hash via `useHashTab`). */
export function TabBar<T extends string>({
  tabs,
  value,
  onChange,
  label,
}: {
  tabs: { id: T; label: string; count?: number }[];
  value: T;
  onChange: (id: T) => void;
  label: string;
}) {
  return (
    <div role="tablist" aria-label={label} className="flex flex-wrap gap-1 border-b border-mesh-border">
      {tabs.map((t) => (
        <button
          key={t.id}
          type="button"
          role="tab"
          aria-selected={value === t.id}
          data-testid={`tab-${t.id}`}
          onClick={() => onChange(t.id)}
          className={cn(
            "-mb-px inline-flex items-center gap-1.5 border-b-2 px-3 py-2 text-sm transition-colors",
            value === t.id ? "border-mesh-accent text-mesh-text" : "border-transparent text-mesh-text-dim hover:text-mesh-text",
          )}
        >
          {t.label}
          {t.count !== undefined && <span className="rounded bg-mesh-surface-2 px-1.5 font-mono text-[11px] text-mesh-text-mute">{t.count}</span>}
        </button>
      ))}
    </div>
  );
}
