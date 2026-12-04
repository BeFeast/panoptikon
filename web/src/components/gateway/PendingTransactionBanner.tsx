"use client";

import { useState } from "react";
import { Check, Clock, Undo2 } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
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
import {
  confirmGatewayTransaction,
  gatewayErrorMessage,
  isGatewayError,
  rollbackGatewayTransaction,
  type PendingTransaction,
} from "@/lib/gateway";
import { formatDuration } from "@/lib/gateway-utils";
import { useNow } from "./common";

/**
 * Pending gateway transaction: countdown to the automatic rollback, Keep
 * (POST /confirm) and Roll back (POST /rollback), both naming the
 * transaction shown here by id. A transaction started with the CLI on the
 * gateway is decided there only (`409 local_transaction`), so it gets no
 * buttons.
 *
 * Local to the Gateway pages of this change; the global pending-change
 * banner built for the DNS/DHCP/port-forward pages follows the same
 * contract (`Status.pending` / `TransactionList.pending`) and replaces it
 * once both land.
 */
export function PendingTransactionBanner({
  pending,
  onDone,
}: {
  pending: PendingTransaction | null | undefined;
  onDone: () => void;
}) {
  const now = useNow();
  const [busy, setBusy] = useState<"confirm" | "rollback" | null>(null);
  const [askRollback, setAskRollback] = useState(false);
  const [problem, setProblem] = useState<{ id: string; message: string } | null>(null);
  if (!pending) return null;
  const local = pending.source === "cli";

  const left = Math.max(0, Math.round(pending.deadline - now));

  const fail = (what: string, e: unknown) => {
    const msg = gatewayErrorMessage(e);
    // The decision did not apply to this transaction: say why next to it.
    if (isGatewayError(e, "local_transaction") || isGatewayError(e, "transaction_mismatch")) setProblem({ id: pending.id, message: msg });
    toast.error(`${what} failed: ${msg}`);
    onDone();
  };

  const confirm = async () => {
    setBusy("confirm");
    setProblem(null);
    try {
      const out = await confirmGatewayTransaction(pending.id);
      toast.success(`Generation ${out.generation} confirmed`);
      onDone();
    } catch (e) {
      fail("Confirm", e);
    } finally {
      setBusy(null);
    }
  };

  const rollback = async () => {
    setBusy("rollback");
    setProblem(null);
    try {
      const out = await rollbackGatewayTransaction(pending.id);
      toast.success(`Generation ${out.generation} rolled back`);
      onDone();
    } catch (e) {
      fail("Rollback", e);
    } finally {
      setBusy(null);
      setAskRollback(false);
    }
  };

  return (
    <div
      role="status"
      data-testid="gateway-pending"
      className="flex flex-wrap items-center justify-between gap-3 rounded-md border border-[#fbbf24]/40 bg-[#fbbf24]/[0.07] px-4 py-3"
    >
      <div className="flex min-w-0 items-start gap-3">
        <Clock className="mt-0.5 h-4 w-4 shrink-0 text-[#fbbf24]" aria-hidden />
        <div className="min-w-0 text-sm">
          <p className="font-medium text-mesh-text">
            Generation {pending.generation} is applied and waits for confirmation
          </p>
          <p className="text-mesh-text-dim">
            {pending.source === "restore" ? "Restore" : "Change"} by{" "}
            <span className="font-mono">{pending.actor || pending.by}</span>
            {local ? " on the gateway" : ""}. Without {local ? "a decision" : "Keep"} the gateway rolls it back in{" "}
            <span className="font-mono text-[#fbbf24]" data-testid="gateway-pending-countdown">
              {left > 0 ? formatDuration(left) : "now"}
            </span>
            .
          </p>
          {local && (
            <p className="mt-1 text-mesh-text" data-testid="gateway-pending-local">
              Started with the CLI on the gateway: decide it there (
              <span className="font-mono">panoptikon-gw confirm</span> or{" "}
              <span className="font-mono">panoptikon-gw rollback</span>).
            </p>
          )}
          {problem?.id === pending.id && (
            <p className="mt-1 text-[#fb7185]" role="alert" data-testid="gateway-pending-problem">
              {problem.message}
            </p>
          )}
          <p className="mt-0.5 font-mono text-[11px] text-mesh-text-mute">transaction {pending.id}</p>
        </div>
      </div>
      {!local && (
      <div className="flex gap-2">
        <Button
          size="sm"
          variant="outline"
          onClick={() => setAskRollback(true)}
          disabled={busy !== null}
          className="border-mesh-border-strong"
        >
          <Undo2 className="h-4 w-4" /> Roll back
        </Button>
        <Button size="sm" onClick={confirm} disabled={busy !== null}>
          <Check className="h-4 w-4" /> {busy === "confirm" ? "Confirming…" : "Keep changes"}
        </Button>
      </div>
      )}

      <AlertDialog open={askRollback} onOpenChange={setAskRollback}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Roll back generation {pending.generation}?</AlertDialogTitle>
            <AlertDialogDescription>
              The gateway restores the previous files and reloads the affected services now.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy !== null}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={(e) => {
                e.preventDefault();
                void rollback();
              }}
              disabled={busy !== null}
            >
              {busy === "rollback" ? "Rolling back…" : "Roll back now"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}
