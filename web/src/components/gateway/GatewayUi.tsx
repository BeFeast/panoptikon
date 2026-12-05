"use client";

/** Shared building blocks of the Gateway screens (DNS, DHCP, Port forwards). */

import { useEffect, useRef, type ReactNode } from "react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import useSWR from "swr";
import { ArrowLeft, Search } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { useChange } from "@/components/changes";
import { gatewayKey, gatewayRequest, gwFetcher, gwPaths, describeError } from "@/lib/gateway/api";
import type { GatewayAccess, Generation } from "@/lib/gateway/types";
import { cn } from "@/lib/utils";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

// ─── Data ──────────────────────────────────────────────

/**
 * A Gateway resource through the Controller proxy. Refetches whenever the
 * shared change workflow moves (apply, confirm, rollback, timer).
 */
export function useGateway<T>(path: string | null) {
  const { revision } = useChange();
  const swr = useSWR(path ? gatewayKey(path) : null, () => gwFetcher<T>(path!), {
    revalidateOnFocus: true,
    shouldRetryOnError: false,
  });
  const { mutate } = swr;
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    void mutate();
  }, [revision, mutate]);
  return swr;
}

/** May the signed-in Controller user write to the Gateway? */
export function useGatewayAccess() {
  const { data: modules } = useModuleConfiguration();
  const supported = !!modules?.capabilities.includes("gateway:write");
  const { data, error } = useSWR(supported ? gatewayKey(gwPaths.access) : null, () => gwFetcher<GatewayAccess>(gwPaths.access));
  return {
    canWrite: supported && data?.can_write === true,
    reason: !modules
      ? "Checking permissions…"
      : !supported
        ? "This Gateway does not offer writes."
        : error
          ? "Could not verify Gateway permissions."
          : !data
            ? "Checking permissions…"
            : data.can_write
              ? null
              : "Your role has read access.",
  };
}

/** Confirmed generation and whether a Gateway change awaits a decision. */
export function useGatewaySync() {
  const { pending, revision } = useChange();
  const { data, mutate } = useSWR(gatewayKey(`${gwPaths.generations}?limit=10`), () =>
    gatewayRequest<{ generations: Generation[] }>(`${gwPaths.generations}?limit=10`).then((r) => r.data.generations),
  );
  useEffect(() => {
    void mutate();
  }, [revision, mutate]);
  const confirmed = data?.find((g) => g.status === "confirmed")?.generation ?? null;
  const gatewayPending = pending?.source === "gateway" ? pending : null;
  return { confirmed, pending: gatewayPending, generations: data ?? null };
}

// ─── Layout ────────────────────────────────────────────

export function SyncPill() {
  const { confirmed, pending } = useGatewaySync();
  if (confirmed === null && !pending) return <Skeleton className="h-6 w-32 rounded-full" />;
  return (
    <span
      data-testid="gateway-sync"
      data-state={pending ? "pending" : "in_sync"}
      className="inline-flex h-7 items-center gap-1.5 self-center rounded-full border border-mesh-border-strong px-2.5 font-mono text-[11px] text-mesh-text-dim"
    >
      <span aria-hidden className={cn("h-2 w-2 rounded-full", pending ? "bg-status-warning" : "bg-status-online")} />
      {pending ? `${pending.target} · awaiting confirm` : `gen ${confirmed} · in sync`}
    </span>
  );
}

export function GatewayHeader({
  eyebrow = "Gateway",
  title,
  subtitle,
  actions,
  back,
  mono,
}: {
  eyebrow?: string;
  title: ReactNode;
  subtitle?: ReactNode;
  actions?: ReactNode;
  back?: { href: string; label: string };
  mono?: boolean;
}) {
  return (
    <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
      <div className="min-w-0">
        {back ? (
          <Link href={back.href} className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-mesh-text">
            <ArrowLeft className="h-3.5 w-3.5" /> {back.label}
          </Link>
        ) : (
          <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">{eyebrow}</div>
        )}
        <h1 className={cn("t-h1 mt-1 break-all text-mesh-text", mono && "font-mono")}>{title}</h1>
        {subtitle && <div className="mt-1 text-sm text-mesh-text-dim">{subtitle}</div>}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <SyncPill />
        {actions}
      </div>
    </div>
  );
}

export function StatCard({ label, value, sub, testId }: { label: string; value: ReactNode; sub?: ReactNode; testId?: string }) {
  return (
    <div data-testid={testId} className="mesh-card min-w-0 rounded-lg p-4">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-2xl font-semibold tabular-nums text-mesh-text">{value}</div>
      {sub && <div className="mt-0.5 truncate text-xs text-mesh-text-dim">{sub}</div>}
    </div>
  );
}

export function StatGrid({ children }: { children: ReactNode }) {
  return <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">{children}</div>;
}

/** Underlined page tabs kept in `?tab=` (first tab = no parameter). */
export function PageTabs({ tabs, active }: { tabs: { id: string; label: string; count?: number | null }[]; active: string }) {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const go = (id: string) => {
    const q = new URLSearchParams(params.toString());
    if (id === tabs[0].id) q.delete("tab");
    else q.set("tab", id);
    const qs = q.toString();
    router.replace(`${pathname}${qs ? `?${qs}` : ""}`, { scroll: false });
  };
  return (
    <div role="tablist" className="flex gap-1 overflow-x-auto border-b border-mesh-border">
      {tabs.map((t) => (
        <button
          key={t.id}
          role="tab"
          type="button"
          aria-selected={active === t.id}
          onClick={() => go(t.id)}
          className={cn(
            "-mb-px whitespace-nowrap border-b-2 px-3.5 py-2.5 text-sm transition-colors",
            active === t.id
              ? "border-mesh-accent text-mesh-text"
              : "border-transparent text-mesh-text-dim hover:text-mesh-text",
          )}
        >
          {t.label}
          {t.count != null && <span className="ml-1.5 font-mono text-[11px] text-mesh-text-mute">{t.count}</span>}
        </button>
      ))}
    </div>
  );
}

export function useTab<T extends string>(tabs: readonly T[]): T {
  const tab = useSearchParams().get("tab");
  return (tabs as readonly string[]).includes(tab ?? "") ? (tab as T) : tabs[0];
}

export function Panel({
  title,
  aside,
  children,
  className,
  testId,
}: {
  title?: ReactNode;
  aside?: ReactNode;
  children: ReactNode;
  className?: string;
  testId?: string;
}) {
  return (
    <section data-testid={testId} className={cn("mesh-card rounded-lg", className)}>
      {(title || aside) && (
        <header className="flex items-center justify-between gap-3 border-b border-mesh-border px-4 py-3">
          {title && <h2 className="text-[15px] font-semibold text-mesh-text">{title}</h2>}
          {aside && <div className="text-xs text-mesh-text-mute">{aside}</div>}
        </header>
      )}
      {children}
    </section>
  );
}

export function SearchBox({ value, onChange, placeholder, label }: { value: string; onChange: (v: string) => void; placeholder: string; label: string }) {
  return (
    <label className="relative block min-w-0 flex-1">
      <Search aria-hidden className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
      <input
        type="search"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        aria-label={label}
        className="h-9 w-full rounded-md border border-mesh-border-strong bg-mesh-bg pl-9 pr-3 text-sm text-mesh-text placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none"
      />
    </label>
  );
}

export function Chip({ active, onClick, children, count }: { active: boolean; onClick: () => void; children: ReactNode; count?: number }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={cn(
        "inline-flex h-7 items-center gap-1.5 rounded-full border px-3 text-xs transition-colors",
        active ? "border-mesh-accent bg-mesh-primary-soft text-mesh-text" : "border-mesh-border-strong text-mesh-text-dim hover:text-mesh-text",
      )}
    >
      {children}
      {count !== undefined && <span className="font-mono text-[10px] font-semibold">{count}</span>}
    </button>
  );
}

const TONES = {
  info: "border-mesh-accent/40 bg-mesh-accent/10 text-mesh-accent",
  ok: "border-status-online/40 bg-status-online/10 text-status-online",
  warn: "border-status-warning/40 bg-status-warning/15 text-status-warning",
  bad: "border-status-offline/40 bg-status-offline/10 text-status-offline",
  violet: "border-violet-400/40 bg-violet-400/10 text-violet-500 dark:text-violet-300",
  mute: "border-mesh-border-strong text-mesh-text-mute",
} as const;

export function Tag({ tone = "mute", children, testId }: { tone?: keyof typeof TONES; children: ReactNode; testId?: string }) {
  return (
    <span data-testid={testId} className={cn("inline-flex items-center whitespace-nowrap rounded border px-1.5 py-0.5 font-mono text-[11px] font-semibold", TONES[tone])}>
      {children}
    </span>
  );
}

export function TableShell({ children, minWidth = 760, testId }: { children: ReactNode; minWidth?: number; testId?: string }) {
  return (
    <div className="overflow-x-auto">
      <table data-testid={testId} className="w-full text-left text-sm" style={{ minWidth }}>
        {children}
      </table>
    </div>
  );
}

export function Th({ children, className }: { children?: ReactNode; className?: string }) {
  return <th className={cn("px-3 py-3 font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute", className)}>{children}</th>;
}

/** A row that opens a detail page (links and buttons inside keep their own click). */
export function LinkRow({ href, children, testId, pending }: { href: string; children: ReactNode; testId?: string; pending?: boolean }) {
  const router = useRouter();
  return (
    <tr
      data-testid={testId}
      onClick={(e) => {
        if ((e.target as HTMLElement).closest("a,button,input,label")) return;
        router.push(href);
      }}
      className={cn("cursor-pointer border-t border-mesh-border transition-colors hover:bg-mesh-surface-2/50", pending && "bg-status-warning/5")}
    >
      {children}
    </tr>
  );
}

export function SkeletonRows({ cols, rows = 5 }: { cols: number; rows?: number }) {
  return (
    <>
      {Array.from({ length: rows }).map((_, i) => (
        <tr key={i} className="border-t border-mesh-border">
          <td colSpan={cols} className="px-3 py-3">
            <Skeleton className="h-6 w-full" />
          </td>
        </tr>
      ))}
    </>
  );
}

export function EmptyRow({ cols, children }: { cols: number; children: ReactNode }) {
  return (
    <tr className="border-t border-mesh-border">
      <td colSpan={cols} className="px-3 py-8 text-center text-sm text-mesh-text-mute">
        {children}
      </td>
    </tr>
  );
}

export function GatewayError({ error, className }: { error: unknown; className?: string }) {
  if (!error) return null;
  const body = describeError(error);
  return (
    <div role="alert" className={cn("rounded-md border border-status-offline/40 bg-status-offline/10 p-3 text-sm text-mesh-text", className)}>
      <p className="font-medium">{body.message}</p>
      {body.details.map((d, i) => (
        <p key={i} className="mt-0.5 text-xs text-mesh-text-dim">
          {d}
        </p>
      ))}
    </div>
  );
}

/** Settings-style key/value list. */
export function KeyValues({ rows, testId }: { rows: [string, ReactNode][]; testId?: string }) {
  return (
    <dl data-testid={testId} className="grid grid-cols-[minmax(7rem,10rem)_minmax(0,1fr)] gap-x-4 gap-y-2 p-4 text-sm">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-mesh-text-mute">{k}</dt>
          <dd className="min-w-0 break-words text-mesh-text">{v ?? "—"}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Desired (store) · applied (active generation) · observed, for one Gateway entry or module. */
export function DesiredAppliedObserved({ desired, applied, observed }: { desired: ReactNode; applied: ReactNode; observed: ReactNode }) {
  const box = (label: string, body: ReactNode, testId: string) => (
    <div data-testid={testId} className="mesh-card-2 min-w-0 p-3">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-sm text-mesh-text">{body}</div>
    </div>
  );
  return (
    <div className="grid gap-2 p-3 sm:grid-cols-3">
      {box("Desired", desired, "state-desired")}
      {box("Applied", applied, "state-applied")}
      {box("Observed", observed, "state-observed")}
    </div>
  );
}

export function Muted({ children }: { children: ReactNode }) {
  return <span className="text-mesh-text-mute">{children}</span>;
}
