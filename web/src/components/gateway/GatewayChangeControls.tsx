"use client";

import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { GatewayErrorMessage } from "./GatewayUi";
import { isActiveChange, useGatewayTx } from "./GatewayTxProvider";

export function GatewayReviewDialog() {
  const { reviewOpen, review, reviewError, writeLock, busy, closeReview, applyStaged } = useGatewayTx();
  const preview = review?.preview;
  return (
    <Dialog open={reviewOpen} onOpenChange={(open) => { if (!open) closeReview(); }}>
      <DialogContent className="max-h-[90dvh] max-w-3xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Review Gateway changes</DialogTitle>
          <DialogDescription>
            Review the planned changes. After applying, confirm them within the selected time to keep them.
          </DialogDescription>
        </DialogHeader>
        {busy === "review" && <Skeleton aria-label="Checking the proposed configuration" className="h-32" />}
        <GatewayErrorMessage error={reviewError} />
        {preview && (
          <div className="space-y-3">
            {!preview.valid && <p role="alert" className="text-sm text-status-offline">The Gateway could not validate this configuration.</p>}
            {[...preview.errors, ...preview.protected_fields.map((field) => `Protected field: ${field}`)].map((message, index) => (
              <p key={index} className="break-words text-sm text-status-offline">{message}</p>
            ))}
            {preview.warnings.map((warning, index) => (
              <p key={index} className="break-words text-sm text-status-warning">{warning}</p>
            ))}
            <section aria-label="Desired state diff" className="space-y-2">
              <h3 className="text-sm font-semibold">Desired state diff</h3>
              {preview.state_diff
                ? <pre className="max-h-56 overflow-auto rounded-md bg-mesh-bg p-3 text-xs" tabIndex={0}>{preview.state_diff}</pre>
                : <p className="text-sm text-mesh-text-dim">No configuration changes.</p>}
            </section>
            {preview.rendered_diff && (
              <details className="space-y-2">
                <summary className="cursor-pointer text-sm font-semibold">Rendered configuration diff</summary>
                <pre className="max-h-56 overflow-auto rounded-md bg-mesh-bg p-3 text-xs" tabIndex={0}>{preview.rendered_diff}</pre>
              </details>
            )}
          </div>
        )}
        {writeLock && <p className="text-sm text-status-warning">{writeLock}</p>}
        <DialogFooter>
          <Button variant="outline" disabled={!!busy} onClick={closeReview}>Back to draft</Button>
          <Button
            disabled={!!busy || !!writeLock || !preview?.valid || preview.protected_fields.length > 0}
            onClick={() => void applyStaged()}
          >
            {busy === "apply" ? "Submitting…" : "Apply changes"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function GatewayChangeBanner() {
  const { status, trackedId, statusError, decisionError, canWrite, busy, decide, dismissOutcome } = useGatewayTx();
  const active = !!trackedId;
  const change = active && status?.change.id !== trackedId ? null : status?.change;
  const [remaining, setRemaining] = useState<number | null>(null);

  useEffect(() => {
    if (!status || !change || change.deadline === null) {
      setRemaining(null);
      return;
    }
    const windowMs = (change.deadline - change.server_time) * 1000;
    const tick = () => setRemaining(Math.max(0, Math.ceil((windowMs - performance.now() + status.sampledAt) / 1000)));
    tick();
    const timer = setInterval(tick, 250);
    return () => clearInterval(timer);
  }, [change, status]);

  if (!active && (!change || isActiveChange(change))) return null;

  if (!active && change) {
    const title = change.status === "confirmed" ? "Gateway change confirmed"
      : change.status === "rolled_back" ? "Gateway change rolled back" : "Gateway change failed";
    return (
      <Card className="mb-4 space-y-2 p-4" data-testid="gw-change-outcome">
        <div className="flex items-center justify-between gap-2">
          <p role="status" className="text-sm font-semibold">{title}</p>
          <Button variant="ghost" size="sm" onClick={dismissOutcome}>Dismiss</Button>
        </div>
        <GatewayErrorMessage error={change.failure} />
      </Card>
    );
  }

  const pending = !!change && status?.pending === trackedId;
  const mayDecide = pending && change?.decision_scope === "remote" && canWrite && !statusError && !busy;
  const title = change?.status === "pending" ? "Gateway change awaiting confirmation"
    : change?.status === "validating" ? "Validating Gateway change"
    : "Applying Gateway change";

  return (
    <Card className="mb-4 space-y-2 border-status-warning/50 p-4" data-testid="gw-pending-banner">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="space-y-1">
          <p role="status" className="text-sm font-semibold">{title}</p>
          {pending && change?.deadline != null && remaining !== null && (
            <p className="text-sm text-mesh-text-dim">
              {remaining > 0
                ? <>Automatic rollback in <span role="timer" className="font-mono">{Math.floor(remaining / 60)}:{String(remaining % 60).padStart(2, "0")}</span></>
                : "Waiting for the Gateway to finish rollback…"}
            </p>
          )}
          {change?.decision_scope === "local" && <p className="text-sm">Decide this recovery change on the Gateway.</p>}
        </div>
        {pending && change?.decision_scope === "remote" && canWrite && (
          <div className="flex gap-2">
            <Button variant="outline" size="sm" disabled={!mayDecide || remaining === 0} onClick={() => void decide("rollback")}>Rollback</Button>
            <Button size="sm" disabled={!mayDecide || change.status !== "pending" || !remaining} onClick={() => void decide("confirm")}>Confirm</Button>
          </div>
        )}
      </div>
      {!!change?.steps.length && (
        <details className="text-sm">
          <summary className="cursor-pointer text-mesh-text-dim">Apply steps</summary>
          <ol aria-label="Apply steps" className="mt-2 flex flex-wrap gap-x-4 gap-y-1">
            {change.steps.map((step, index) => (
              <li key={index} className="capitalize">{step.name.replaceAll("_", " ")} · {step.status}</li>
            ))}
          </ol>
        </details>
      )}
      <GatewayErrorMessage error={statusError ?? decisionError} />
    </Card>
  );
}
