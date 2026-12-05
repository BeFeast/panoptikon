"use client";

import { useEffect, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ChangeDiffDialog, ChangeStatusPill, useChange } from "@/components/changes";
import { fetchChanges, MODULE_LABELS, type Change } from "@/lib/changes";
import { cn } from "@/lib/utils";

function formatTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

/** One stream for every module: what, where, result, diff. */
export default function ChangesPage() {
  const { revision } = useChange();
  const [changes, setChanges] = useState<Change[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [module, setModule] = useState("all");
  const [open, setOpen] = useState<Change | null>(null);

  useEffect(() => {
    fetchChanges({ limit: 200 })
      .then((c) => {
        setChanges(c);
        setError(null);
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [revision]);

  const modules = useMemo(() => {
    const m = new Map<string, number>();
    for (const c of changes ?? []) m.set(c.module, (m.get(c.module) ?? 0) + 1);
    return [...m.entries()].sort();
  }, [changes]);
  const shown = (changes ?? []).filter((c) => module === "all" || c.module === module);

  return (
    <div className="space-y-4">
      <div>
        <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Overview</div>
        <h1 className="t-h1 mt-1 text-mesh-text">Changes</h1>
        <p className="mt-1 text-sm text-mesh-text-dim">
          One stream for every module: what changed, where, the result, the diff and the rollback.
        </p>
      </div>
      <section className="mesh-card rounded-lg">
        <div className="flex flex-wrap gap-2 border-b border-mesh-border px-3 py-2.5">
          {[["all", changes?.length ?? 0] as [string, number], ...modules].map(([m, n]) => (
            <button
              key={m}
              type="button"
              data-testid={`changes-chip-${m}`}
              aria-pressed={module === m}
              onClick={() => setModule(m)}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[13px]",
                module === m ? "border-mesh-accent bg-mesh-primary-soft text-mesh-text" : "border-mesh-border-strong text-mesh-text-dim",
              )}
            >
              {m === "all" ? "All modules" : (MODULE_LABELS[m] ?? m)}
              <b className="font-mono text-[11px]">{n}</b>
            </button>
          ))}
        </div>
        {error && <p role="alert" className="px-4 py-3 text-sm text-status-offline">{error}</p>}
        <div className="overflow-x-auto">
          <table className="w-full min-w-[760px] text-left" data-testid="changes-table">
            <thead>
              <tr className="border-b border-mesh-border font-mono text-[10px] uppercase tracking-[0.14em] text-mesh-text-mute">
                <th className="px-3 py-3 font-semibold">When</th>
                <th className="px-3 py-3 font-semibold">Module</th>
                <th className="px-3 py-3 font-semibold">Change</th>
                <th className="px-3 py-3 font-semibold">Result</th>
                <th className="px-3 py-3" />
              </tr>
            </thead>
            <tbody>
              {changes === null &&
                Array.from({ length: 4 }).map((_, i) => (
                  <tr key={i}>
                    <td colSpan={5} className="px-3 py-2">
                      <Skeleton className="h-10 w-full" />
                    </td>
                  </tr>
                ))}
              {shown.map((c) => (
                <tr key={c.id} data-testid="change-row" data-status={c.status} className="border-b border-mesh-border align-top">
                  <td className="whitespace-nowrap px-3 py-3 font-mono text-[13px] text-mesh-text">{formatTime(c.created_at)}</td>
                  <td className="px-3 py-3">
                    <span className="rounded bg-mesh-primary-soft px-1.5 py-0.5 font-mono text-[11px] text-mesh-accent">{c.module}</span>
                  </td>
                  <td className="px-3 py-3">
                    <div className="text-sm font-semibold text-mesh-text">{c.title}</div>
                    <div className="font-mono text-[11px] text-mesh-text-mute">
                      {c.target} · {c.summary}
                    </div>
                  </td>
                  <td className="px-3 py-3">
                    <ChangeStatusPill change={c} />
                    <div className="mt-1 max-w-md font-mono text-[11px] text-mesh-text-mute">{c.result}</div>
                  </td>
                  <td className="px-3 py-3 text-right">
                    <Button size="sm" variant="outline" onClick={() => setOpen(c)}>
                      Diff
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {changes !== null && shown.length === 0 && (
          <p className="px-4 py-6 text-center text-sm text-mesh-text-mute">No changes yet.</p>
        )}
      </section>
      {open && <ChangeDiffDialog change={open} open onOpenChange={(o) => !o && setOpen(null)} />}
    </div>
  );
}
