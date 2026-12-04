"use client";

import { useMemo, useState } from "react";
import { Download, FileDiff, History } from "lucide-react";
import { toast } from "sonner";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { GatewayCard, GatewayHeader, HealthBadge, TableSkeleton } from "@/components/gateway/common";
import { PendingTransactionBanner } from "@/components/gateway/PendingTransactionBanner";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  fetchGatewayDesiredState,
  fetchGatewayGeneration,
  fetchGatewayTransactions,
  gatewayErrorMessage,
  GatewayError,
  hideRedactedLines,
  isGatewayError,
  restoreGatewayGeneration,
  withoutRedacted,
  type GenerationRecord,
  type TransactionList,
} from "@/lib/gateway";
import { collapseDiff, diffLines, formatEpoch, stableJson, type DiffHunk, type Health } from "@/lib/gateway-utils";

const STATUS_HEALTH: Record<GenerationRecord["status"], Health> = {
  confirmed: "up",
  no_change: "unknown",
  pending: "degraded",
  rolled_back: "down",
  failed: "down",
};

const CONFIRM_TIMEOUT_SECS = 300;

function downloadJson(value: unknown, filename: string) {
  const blob = new Blob([stableJson(value) + "\n"], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export default function GatewayHistoryPage() {
  const { data, error, isLoading, mutate } = useApiFetch<TransactionList>(
    "gateway:transactions:100",
    () => fetchGatewayTransactions(100),
    { refreshInterval: 10_000 },
  );
  const [diffFor, setDiffFor] = useState<GenerationRecord | null>(null);
  const [restoreFor, setRestoreFor] = useState<GenerationRecord | null>(null);
  const [restoring, setRestoring] = useState(false);
  const [restoreProblem, setRestoreProblem] = useState<string | null>(null);

  const previousOf = useMemo(() => {
    const map = new Map<number, number | null>();
    const gens = [...(data?.generations ?? [])].sort((a, b) => b.generation - a.generation);
    gens.forEach((g, i) => map.set(g.generation, gens[i + 1]?.generation ?? null));
    return map;
  }, [data]);

  const exportCurrent = async () => {
    try {
      const res = await fetchGatewayDesiredState();
      const gen = data?.current_generation ?? "current";
      downloadJson(res.data, `gateway-desired-state-gen${gen}.json`);
      toast.success("Desired state exported");
    } catch (e) {
      toast.error(`Export failed: ${gatewayErrorMessage(e)}`);
    }
  };

  const exportGeneration = async (g: GenerationRecord) => {
    try {
      const res = await fetchGatewayGeneration(g.generation);
      downloadJson(res.state, `gateway-desired-state-gen${g.generation}.json`);
    } catch (e) {
      toast.error(`Export failed: ${gatewayErrorMessage(e)}`);
    }
  };

  const restore = async () => {
    if (!restoreFor || !data) return;
    if (!data.etag) {
      toast.error("The current state has no ETag; reload and try again");
      return;
    }
    setRestoring(true);
    setRestoreProblem(null);
    try {
      const res = await restoreGatewayGeneration(restoreFor.generation, data.etag, CONFIRM_TIMEOUT_SECS);
      if (res.data.status === "pending") {
        toast.message(`Generation ${restoreFor.generation} applied as ${res.data.generation}; confirm to keep it`);
      } else if (res.data.status === "no_change") {
        toast.success(`Recorded as generation ${res.data.generation}; the rendered files did not change`);
      } else {
        toast.message("Nothing to do: that is the current state");
      }
      setRestoreFor(null);
    } catch (e) {
      if (isGatewayError(e, "store_write_failed")) {
        // 502 after an apply: the gateway restored the previous files itself.
        setRestoreProblem(
          `Restore of generation ${restoreFor.generation} was rolled back: ${gatewayErrorMessage(e)}`,
        );
        toast.error(gatewayErrorMessage(e));
      } else if (e instanceof GatewayError && e.status === 412) {
        toast.error("The configuration changed meanwhile; the list was reloaded, check it and retry");
      } else if (e instanceof GatewayError && e.status === 409) {
        toast.error(gatewayErrorMessage(e));
      } else {
        toast.error(`Restore failed: ${gatewayErrorMessage(e)}`);
      }
      setRestoreFor(null);
    } finally {
      setRestoring(false);
      void mutate();
    }
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader
          title="Configuration history"
          subtitle="Desired-state generations: who changed what, when; restore any of them"
          onRefresh={() => void mutate()}
          refreshing={isLoading}
          actions={
            <Button size="sm" variant="outline" className="border-mesh-border-strong" onClick={exportCurrent}>
              <Download className="h-4 w-4" /> Export desired state
            </Button>
          }
        />

        {data && <PendingTransactionBanner pending={data.pending} onDone={() => void mutate()} />}
        {restoreProblem && (
          <div
            role="alert"
            data-testid="gw-restore-problem"
            className="flex items-start justify-between gap-3 rounded-md border border-[#fb7185]/40 bg-[#fb7185]/[0.08] px-4 py-3 text-sm text-mesh-text"
          >
            <span>{restoreProblem}</span>
            <Button size="sm" variant="ghost" onClick={() => setRestoreProblem(null)}>
              Dismiss
            </Button>
          </div>
        )}

        {error && !data ? (
          <ErrorState message={`History unavailable: ${error}`} onRetry={() => void mutate()} />
        ) : (
          <GatewayCard
            title={data ? `Generations · current ${data.current_generation ?? "none"}` : "Generations"}
            icon={<History className="h-3.5 w-3.5" />}
            testId="gw-history"
          >
            {!data ? (
              <TableSkeleton rows={6} />
            ) : data.generations.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">No generation yet.</p>
            ) : (
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>Gen</TableHead>
                    <TableHead>When</TableHead>
                    <TableHead>Who</TableHead>
                    <TableHead>Status</TableHead>
                    <TableHead>Change</TableHead>
                    <TableHead className="text-right">Actions</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {data.generations.map((g) => (
                    <TableRow key={g.generation} data-testid={`gw-gen-${g.generation}`}>
                      <TableCell className="font-mono text-[13px]">
                        {g.generation}
                        {g.current && (
                          <Badge className="ml-2" variant="default">
                            current
                          </Badge>
                        )}
                      </TableCell>
                      <TableCell className="whitespace-nowrap text-sm text-mesh-text-dim">{formatEpoch(g.created)}</TableCell>
                      <TableCell className="text-sm">
                        <span className="font-mono text-[12px]">{g.actor || g.by}</span>
                        <span className="block text-xs text-mesh-text-mute">
                          {g.source}
                          {g.restored_from ? ` of gen ${g.restored_from}` : ""}
                          {g.actor ? ` · ${g.by}` : ""}
                        </span>
                      </TableCell>
                      <TableCell>
                        <HealthBadge health={STATUS_HEALTH[g.status] ?? "unknown"} label={g.status.replace("_", " ")} />
                      </TableCell>
                      <TableCell className="max-w-[420px]">
                        <span className="line-clamp-2 font-mono text-[12px] text-mesh-text-dim">
                          {hideRedactedLines(g.summary).split("\n")[0] || "—"}
                        </span>
                      </TableCell>
                      <TableCell className="text-right">
                        <div className="flex justify-end gap-1">
                          <Button size="sm" variant="ghost" onClick={() => setDiffFor(g)} aria-label={`Diff generation ${g.generation}`}>
                            <FileDiff className="h-4 w-4" /> Diff
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => void exportGeneration(g)}
                            aria-label={`Download generation ${g.generation}`}
                          >
                            <Download className="h-4 w-4" />
                          </Button>
                          <Button
                            size="sm"
                            variant="outline"
                            className="border-mesh-border-strong"
                            disabled={g.current || !!data.pending || g.status === "pending"}
                            onClick={() => setRestoreFor(g)}
                          >
                            Restore
                          </Button>
                        </div>
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            )}
          </GatewayCard>
        )}
      </div>

      <DiffDialog
        generation={diffFor}
        previous={diffFor ? previousOf.get(diffFor.generation) ?? null : null}
        onClose={() => setDiffFor(null)}
      />

      <AlertDialog open={!!restoreFor} onOpenChange={(open) => !open && !restoring && setRestoreFor(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Restore generation {restoreFor?.generation}?</AlertDialogTitle>
            <AlertDialogDescription>
              The gateway applies that desired state as a new generation. You then have{" "}
              {CONFIRM_TIMEOUT_SECS / 60} minutes to keep it; without confirmation it rolls back by itself, so a
              restore that cuts this browser off reverts automatically.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={restoring}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={(e) => {
                e.preventDefault();
                void restore();
              }}
              disabled={restoring}
            >
              {restoring ? "Applying…" : "Restore and apply"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </PageTransition>
  );
}

function DiffDialog({
  generation,
  previous,
  onClose,
}: {
  generation: GenerationRecord | null;
  previous: number | null;
  onClose: () => void;
}) {
  const key = generation ? `gateway:diff:${generation.generation}:${previous ?? "none"}` : null;
  const { data, error } = useApiFetch<DiffHunk[]>(key, async () => {
    const after = await fetchGatewayGeneration(generation!.generation);
    const before = previous != null ? await fetchGatewayGeneration(previous) : null;
    return collapseDiff(
      diffLines(before ? stableJson(withoutRedacted(before.state)) : "", stableJson(withoutRedacted(after.state))),
    );
  });

  return (
    <Dialog open={!!generation} onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-w-4xl">
        <DialogHeader>
          <DialogTitle>
            Generation {generation?.generation}
            {previous != null ? ` vs ${previous}` : " (first generation)"}
          </DialogTitle>
          <DialogDescription>
            {generation ? `${formatEpoch(generation.created)} · ${generation.actor || generation.by} · ${generation.source}` : ""}
          </DialogDescription>
        </DialogHeader>
        {hideRedactedLines(generation?.summary) && (
          <pre className="max-h-32 overflow-auto whitespace-pre-wrap rounded border border-mesh-border bg-mesh-bg/60 p-2 font-mono text-[11px] text-mesh-text-dim">
            {hideRedactedLines(generation?.summary)}
          </pre>
        )}
        <div
          data-testid="gw-diff"
          className="max-h-[60vh] overflow-auto rounded-md border border-mesh-border bg-mesh-bg/70 font-mono text-[12px] leading-[1.55]"
        >
          {error ? (
            <p className="p-3 text-[#fb7185]">Diff unavailable: {error}</p>
          ) : !data ? (
            <div className="space-y-1 p-3">
              {Array.from({ length: 10 }, (_, i) => (
                <Skeleton key={i} className="h-4 w-full" />
              ))}
            </div>
          ) : (
            data.map((h, i) =>
              h.kind === "skip" ? (
                <div key={i} className="border-y border-mesh-border bg-mesh-surface-2/40 px-3 py-0.5 text-mesh-text-mute">
                  ⋯ {h.count} unchanged line{h.count > 1 ? "s" : ""}
                </div>
              ) : (
                h.lines.map((l, j) => (
                  <div
                    key={`${i}-${j}`}
                    className={
                      l.kind === "+"
                        ? "whitespace-pre bg-[#4ade80]/10 px-3 text-[#86efac]"
                        : l.kind === "-"
                          ? "whitespace-pre bg-[#fb7185]/10 px-3 text-[#fda4af]"
                          : "whitespace-pre px-3 text-mesh-text-dim"
                    }
                  >
                    {l.kind}
                    {l.text}
                  </div>
                ))
              ),
            )
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
