"use client";

import { RotateCcw } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { DiffView } from "@/components/caddy/DiffView";
import type { CaddyHostRevision } from "@/lib/types";
import { formatRevisionTime } from "./HostOverviewTab";

/** Per-host revisions, newest first. Undo writes the state before a revision back. */
export function HostHistoryTab({
  history,
  busy,
  disabledReason,
  onUndo,
}: {
  history: CaddyHostRevision[] | null;
  busy: boolean;
  /** Why Undo is disabled (e.g. read-only role), shown as the tooltip. */
  disabledReason?: string;
  onUndo: (rev: CaddyHostRevision) => void;
}) {
  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm text-mesh-text">Host revisions</CardTitle>
        <CardDescription className="text-xs text-mesh-text-mute">
          Every saved change with its diff. Undo restores the definition from before that change and goes through the same apply, confirm and rollback as an edit.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-2" data-testid="host-history">
        {history === null ? (
          <>
            <Skeleton className="h-10 w-full bg-mesh-surface-1" />
            <Skeleton className="h-10 w-full bg-mesh-surface-1" />
          </>
        ) : history.length === 0 ? (
          <p className="text-xs text-mesh-text-mute">No changes recorded yet.</p>
        ) : (
          history.map((r, i) => (
            <details key={r.id} className="mesh-card-2 rounded-md px-3 py-2" data-testid="revision" data-action={r.action}>
              <summary className="flex cursor-pointer flex-wrap items-center justify-between gap-2 text-xs">
                <span className="flex flex-wrap items-center gap-2 text-mesh-text">
                  <span className="font-mono text-mesh-text-mute">#{r.id}</span>
                  <span className="font-medium">{r.action}</span>
                  <span className="text-mesh-text-mute">
                    {formatRevisionTime(r.created_at)} · {r.actor}
                  </span>
                  {i === 0 && (
                    <Badge variant="outline" className="border-mesh-ok/40 px-1.5 py-0 text-[10px] text-mesh-ok">
                      current
                    </Badge>
                  )}
                </span>
                {r.restorable && (
                  <Button
                    size="sm"
                    variant="outline"
                    className="h-7 px-2 text-[11px]"
                    disabled={busy}
                    title={disabledReason}
                    onClick={(e) => {
                      e.preventDefault();
                      onUndo(r);
                    }}
                    aria-label={`Undo #${r.id}`}
                  >
                    <RotateCcw className="mr-1 h-3 w-3" /> Undo
                  </Button>
                )}
              </summary>
              <div className="pt-2">
                <DiffView diff={r.diff} maxHeight="16rem" />
              </div>
            </details>
          ))
        )}
      </CardContent>
    </Card>
  );
}
