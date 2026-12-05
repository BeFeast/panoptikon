"use client";

/**
 * History tab of a Gateway entry: the retained generations in which this
 * entry changed, read from each generation's desired state. "Restore" puts
 * the entry back as it was in that generation: a new change (a new
 * generation) through the banner with the 5-minute confirm window; the
 * old generation itself is never re-activated.
 */

import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ChangeFieldsTable, useChange } from "@/components/changes";
import { GwCard, Pill, generationTone } from "@/components/gateway-ops/GatewayUi";
import { gatewayGet, gatewayErrorText, type Generation } from "@/lib/gateway-ops";
import { diffFields } from "@/lib/gateway/edits";
import { gwPaths } from "@/lib/gateway/labels";
import type { GatewayEdit } from "@/lib/gateway/changes";
import type { DesiredState } from "@/lib/gateway/types";
import { useGatewayAction } from "./GatewayChangeForm";

const MAX_GENERATIONS = 12;

interface Version<T> {
  generation: Generation;
  entry: T | null;
}

function when(epoch?: number | null) {
  if (!epoch) return "";
  return new Date(epoch * 1000).toLocaleString(undefined, { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
}

export function EntryHistory<T extends object>({
  label,
  select,
  current,
  restore,
}: {
  /** Key shown in the field diff (e.g. the FQDN). */
  label: string;
  select: (state: DesiredState) => T | null;
  current: T | null;
  /** The change that puts `version` back (null = it equals the current entry). */
  restore: (version: T | null, current: T | null, generation: number) => GatewayEdit | null;
}) {
  const { revision } = useChange();
  const [versions, setVersions] = useState<Version<T>[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const action = useGatewayAction();

  useEffect(() => {
    let live = true;
    (async () => {
      try {
        const data = await gatewayGet<{ generations: Generation[] }>(`${gwPaths.generations}?limit=${MAX_GENERATIONS}`);
        const list = data.generations.filter((g) => g.has_desired_state);
        const states = await Promise.all(
          list.map((g) =>
            gatewayGet<{ state: DesiredState | null }>(`${gwPaths.generations}/${g.generation}`)
              .then((r) => r.state)
              .catch(() => null),
          ),
        );
        if (!live) return;
        setVersions(list.map((g, i) => ({ generation: g, entry: states[i] ? select(states[i]!) : null })).filter((_, i) => states[i]));
        setError(null);
      } catch (e) {
        if (live) setError(gatewayErrorText(e));
      }
    })();
    return () => {
      live = false;
    };
    // `select` is stable per entry; reload when a change moves.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revision, label]);

  // Newest first; keep generations where the entry differs from the next older one.
  const rows: { v: Version<T>; fields: ReturnType<typeof diffFields>; kind: string }[] = [];
  if (versions) {
    versions.forEach((v, i) => {
      const older = versions[i + 1];
      const before = older ? older.entry : null;
      if (older === undefined && !v.entry) return;
      const fields = diffFields(label, before, v.entry);
      if (older && fields.length === 0) return;
      rows.push({ v, fields, kind: !before ? "added" : !v.entry ? "removed" : "changed" });
    });
  }

  return (
    <GwCard title="History" right={<span className="text-xs text-mesh-text-mute">last {MAX_GENERATIONS} generations</span>} testId="entry-history" flush>
      {error && <p role="alert" className="px-4 py-3 text-sm text-status-offline">{error}</p>}
      {action.error && <p role="alert" className="px-4 py-3 text-sm text-status-offline">{action.error}</p>}
      {!versions && !error && (
        <div className="space-y-2 p-4">
          <Skeleton className="h-10 w-full" />
          <Skeleton className="h-10 w-full" />
        </div>
      )}
      {versions && rows.length === 0 && <p className="px-4 py-6 text-sm text-mesh-text-mute">No change of this entry in the retained generations.</p>}
      <ol className="divide-y divide-mesh-border">
        {rows.map(({ v, fields, kind }) => {
          const restoreEdit = v.generation.status === "confirmed" ? restore(v.entry, current, v.generation.generation) : null;
          return (
            <li key={v.generation.generation} data-testid={`history-gen-${v.generation.generation}`} className="flex flex-col gap-2 px-4 py-3 md:flex-row md:items-start">
              <div className="w-44 shrink-0">
                <div className="font-mono text-sm text-mesh-text">generation {v.generation.generation}</div>
                <div className="mt-0.5 flex items-center gap-1.5 text-xs text-mesh-text-mute">
                  <Pill tone={generationTone(v.generation.status)}>{v.generation.status.replace("_", " ")}</Pill>
                  {when(v.generation.created_at)}
                </div>
              </div>
              <div className="min-w-0 flex-1">
                <div className="mb-1 text-sm text-mesh-text-dim">
                  {kind === "added" ? "Added" : kind === "removed" ? "Removed" : "Changed"}
                  {v.generation.restored_from ? ` (restored from generation ${v.generation.restored_from})` : ""}
                </div>
                <ChangeFieldsTable fields={fields} showHost={false} />
              </div>
              {restoreEdit && (
                <Button size="sm" variant="outline" disabled={action.running} onClick={() => void action.run(restoreEdit)}>
                  Restore this version…
                </Button>
              )}
            </li>
          );
        })}
      </ol>
      {action.dialog}
    </GwCard>
  );
}
