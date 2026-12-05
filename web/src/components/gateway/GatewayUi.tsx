"use client";

/**
 * Table and data helpers of the Gateway DNS, DHCP and Port forward screens.
 * Header, generation pill, cards, pills and the Apply dialog come from
 * `@/components/gateway-ops/GatewayUi`; transport from `@/lib/gateway-ops`.
 */

import { useEffect, useRef, useState, type ReactNode } from "react";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { Search, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useChange } from "@/components/changes";
import { TabBar, useGatewayStatus } from "@/components/gateway-ops/GatewayUi";
import { useApiFetch } from "@/hooks/useApiFetch";
import { gatewayCall, gatewayErrorText, gatewayGet } from "@/lib/gateway-ops";
import { gwPaths } from "@/lib/gateway/labels";
import type { DesiredState } from "@/lib/gateway/types";
import { cn } from "@/lib/utils";

/**
 * A Gateway resource through the Controller proxy. Refetches whenever the
 * shared change workflow moves (apply, confirm, rollback, timer).
 */
export function useGateway<T>(path: string | null) {
  return useGatewayFetch<T>(path ? `/api/v1/gateway${path}` : null, () => gatewayGet<T>(path!));
}

function useGatewayFetch<T>(key: string | null, fetcher: () => Promise<T>) {
  const { revision } = useChange();
  const r = useApiFetch<T>(key, fetcher, {
    revalidateOnFocus: true,
    shouldRetryOnError: false,
  });
  const { mutate } = r;
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    void mutate();
  }, [revision, mutate]);
  return r;
}

/** The confirmed desired state with its ETag: one snapshot a view renders. */
export interface DesiredSnapshot {
  state: DesiredState;
  etag: string | null;
}

/**
 * `GET /desired-state` with its ETag. A list view renders its rows from this
 * snapshot and plans its edits on the snapshot's ETag (`basedOn`), so an edit
 * made from a stale view is refused by the Gateway (412) instead of applying
 * to a list the operator never saw.
 */
export function useDesiredSnapshot() {
  return useGatewayFetch<DesiredSnapshot>("/api/v1/gateway/desired-state#snapshot", async () => {
    const r = await gatewayCall<DesiredState>(gwPaths.desiredState);
    return { state: r.data, etag: r.etag };
  });
}

/**
 * The baseline of a settings form: the confirmed values, read only from
 * `GET /desired-state` (the If-Match base). The fine-grained resources show
 * the installed generation while a change awaits its decision; this one
 * never does, so a pending value (even one fetched before the change banner
 * knows about it) never becomes the baseline and a rollback never drops the
 * draft. Edits are planned against the baseline, so a change confirmed by
 * someone else after the form loaded is refused by the edit's stale check
 * instead of being reverted. When the confirmed value moves, the baseline
 * follows silently if the form is untouched (`load` refills it) or already
 * shows the new value (our own change landed); otherwise `stale` is set and
 * `reload()` drops the draft.
 */
export function useBaseline<T>(confirmed: T, current: T, same: (a: T, b: T) => boolean, load: (fresh: T) => void) {
  const [base, setBase] = useState(confirmed);
  const moved = !same(confirmed, base);
  const landed = moved && same(confirmed, current);
  const untouched = moved && same(current, base);
  useEffect(() => {
    // `load` is a fresh closure every render; the guards make this a no-op
    // once the baseline caught up.
    if (untouched) load(confirmed);
    if (landed || untouched) setBase(confirmed);
  }, [landed, untouched, confirmed, load]);
  return {
    base,
    stale: moved && !landed && !untouched,
    reload: () => {
      load(confirmed);
      setBase(confirmed);
    },
  };
}

/**
 * The entry an edit form, Delete or Restore starts from, read from the
 * confirmed snapshot (`useDesiredSnapshot`; never a pending generation),
 * with the snapshot's ETag for `basedOn`. `undefined` while loading; the
 * entry is `fallback` when it is not in the confirmed state. Keying the form
 * on it means a focus refetch that only reflects a pending generation never
 * resets the draft.
 */
export function useConfirmedEntry<T>(select: (s: DesiredState) => T | null, fallback: T | null): { entry: T | null; etag: string | null } | undefined {
  const snap = useDesiredSnapshot().data;
  if (!snap) return undefined;
  return { entry: select(snap.state) ?? fallback, etag: snap.etag };
}

export const STALE_TEXT = "Changed on the Gateway since this form loaded. Reload the current values before applying.";

/** The Gateway's value moved under an open form: reload, dropping the draft. */
export function StaleNote({ onReload }: { onReload: () => void }) {
  return (
    <div role="alert" data-testid="stale-note" className="flex flex-wrap items-center gap-3 rounded-md border border-status-warning/40 bg-status-warning/10 px-3 py-2 text-sm text-mesh-text">
      <TriangleAlert className="h-4 w-4 shrink-0 text-status-warning" aria-hidden />
      <span className="min-w-0 flex-1">{STALE_TEXT} Your unapplied edits are dropped.</span>
      <Button type="button" size="sm" variant="outline" onClick={onReload}>
        Reload current values
      </Button>
    </div>
  );
}

/** Gateway status (header pill) plus the confirmed generation and the pending Gateway change. */
export function useGenerationInfo() {
  const { data: status } = useGatewayStatus(15_000);
  const { pending } = useChange();
  return {
    status,
    confirmed: status?.desired.generation ?? null,
    pending: pending?.module === "gateway" ? pending : null,
  };
}

/** Tab from `?tab=` (the first tab has no parameter). */
export function useTab<T extends string>(tabs: readonly T[]): T {
  const tab = useSearchParams().get("tab");
  return (tabs as readonly string[]).includes(tab ?? "") ? (tab as T) : tabs[0];
}

/** Page tabs kept in `?tab=`, so a tab survives reload and back. */
export function QueryTabs<T extends string>({ tabs, active, label }: { tabs: { id: T; label: string; count?: number | null }[]; active: T; label: string }) {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const go = (id: T) => {
    const q = new URLSearchParams(params.toString());
    if (id === tabs[0].id) q.delete("tab");
    else q.set("tab", id);
    const qs = q.toString();
    router.replace(`${pathname}${qs ? `?${qs}` : ""}`, { scroll: false });
  };
  return <TabBar label={label} value={active} onChange={go} tabs={tabs.map((t) => ({ id: t.id, label: t.label, count: t.count ?? undefined }))} />;
}

/** Card without a header (tables with their own toolbar). */
export function Panel({ children, className, testId }: { children: ReactNode; className?: string; testId?: string }) {
  return (
    <section data-testid={testId} className={cn("mesh-card min-w-0 rounded-lg", className)}>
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

export function ErrorNote({ error, className }: { error: unknown; className?: string }) {
  if (!error) return null;
  return (
    <p role="alert" className={cn("rounded-md border border-status-offline/40 bg-status-offline/10 px-3 py-2 text-sm text-mesh-text", className)}>
      {gatewayErrorText(error)}
    </p>
  );
}

/** Key/value list with a test id (settings of one entry). */
export function EntryValues({ rows, testId }: { rows: [string, ReactNode][]; testId?: string }) {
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

/** Desired · applied · observed of one entry. */
export function DesiredAppliedObserved({ desired, applied, observed }: { desired: ReactNode; applied: ReactNode; observed: ReactNode }) {
  const box = (label: string, body: ReactNode, testId: string) => (
    <div data-testid={testId} className="mesh-card-2 min-w-0 p-3">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-sm text-mesh-text">{body}</div>
    </div>
  );
  return (
    <div className="grid gap-2 p-3 sm:grid-cols-3">
      {box("Desired", desired, "entry-desired")}
      {box("Applied", applied, "entry-applied")}
      {box("Observed", observed, "entry-observed")}
    </div>
  );
}
