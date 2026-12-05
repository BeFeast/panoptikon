"use client";

import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import type { IngressState } from "@/lib/changes";
import { formatTime } from "./hostState";

const STATUS: Record<IngressState["status"], { label: string; dot: string }> = {
  in_sync: { label: "in sync", dot: "bg-status-online" },
  awaiting_confirm: { label: "awaiting confirm", dot: "bg-status-warning" },
  drift: { label: "drift", dot: "bg-status-offline" },
  unmanaged: { label: "not managed", dot: "bg-mesh-text-mute" },
  unreachable: { label: "Caddy unreachable", dot: "bg-status-offline" },
};

function Box({ label, main, sub, testId }: { label: string; main: string; sub?: string; testId: string }) {
  return (
    <div data-testid={testId} className="mesh-card-2 min-w-0 p-3">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-sm text-mesh-text">{main}</div>
      {sub && <div className="mt-0.5 truncate text-sm text-mesh-text-mute" title={sub}>{sub}</div>}
    </div>
  );
}

/** Desired (SQLite) · applied (last push) · observed (live read-back). */
export function ModuleStateCard({ state, className }: { state: IngressState | null; className?: string }) {
  const s = state ? STATUS[state.status] : null;
  const drift = state
    ? state.observed.added_hosts.length + state.observed.removed_hosts.length + state.observed.changed_hosts.length
    : 0;
  return (
    <section data-testid="module-state" className={cn("mesh-card rounded-lg", className)}>
      <header className="flex items-center justify-between border-b border-mesh-border px-4 py-3">
        <h2 className="text-[15px] font-semibold text-mesh-text">Module state</h2>
        {s && (
          <span
            data-testid="module-status"
            data-status={state!.status}
            className="inline-flex items-center gap-1.5 rounded-full border border-mesh-border-strong px-2.5 py-0.5 font-mono text-[11px] text-mesh-text-dim"
          >
            <span aria-hidden className={cn("h-2 w-2 rounded-full", s.dot)} />
            {s.label}
          </span>
        )}
      </header>
      <div className="grid gap-2 p-3 sm:grid-cols-3">
        {!state ? (
          [0, 1, 2].map((i) => <Skeleton key={i} className="h-[74px]" />)
        ) : (
          <>
            <Box
              testId="state-desired"
              label="Desired"
              main={`${state.desired.enabled_hosts} enabled hosts → ${state.desired.routes} routes`}
              sub={state.desired.source}
            />
            <Box
              testId="state-applied"
              label="Applied"
              main={
                state.pending?.module === "ingress"
                  ? "new generation applied"
                  : !state.applied.managed
                    ? "Caddy not managed by Panoptikon"
                    : state.applied.last_sync_ok === false
                      ? "last push failed"
                      : state.applied.route_count !== null
                        ? `${state.applied.route_count} routes loaded`
                        : "no push since start"
              }
              sub={
                state.pending?.module === "ingress"
                  ? "rolls back unless confirmed"
                  : state.applied.last_sync_error ?? (state.applied.last_sync_at ? `Caddy, ${formatTime(state.applied.last_sync_at)}` : "Caddy")
              }
            />
            <Box
              testId="state-observed"
              label="Observed"
              main={
                !state.applied.managed
                  ? "not read back"
                  : !state.observed.reachable
                    ? "Caddy unreachable"
                    : state.observed.unchanged
                      ? "read-back matches"
                      : `read-back differs on ${drift} name${drift === 1 ? "" : "s"}`
              }
              sub={
                state.observed.error ??
                (state.applied.managed && state.observed.reachable
                  ? `plan: ${state.observed.unchanged ? "unchanged" : "changes"} · drift ${drift}`
                  : "enable caddy_managed to compare")
              }
            />
          </>
        )}
      </div>
    </section>
  );
}
