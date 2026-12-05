"use client";

import { useState } from "react";
import { Info } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { CONFIRM_WINDOW_SECS } from "@/lib/changes";
import type { GatewayPlan } from "@/lib/gateway-client";
import { gatewayErrorText, submitGatewayChange, type DesiredState } from "@/lib/gateway-ops";
import { useChange } from "./ChangeProvider";
import { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";

/**
 * Apply modal for a Gateway change planned with `planGatewayChange`: the
 * fields, the dry-run result (desired-state diff and rendered files) and
 * the 5-minute confirm window. After Apply the shared banner takes over.
 */
export function GatewayApplyDialog({
  plan,
  onOpenChange,
  onApplied,
}: {
  /** null = closed. */
  plan: GatewayPlan | null;
  onOpenChange: (open: boolean) => void;
  onApplied?: (changeId: string) => void;
}) {
  const { track, pending, busy } = useChange();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const blocked = pending !== null;
  const dry = plan?.dryRun;
  const invalid = !!dry && (!dry.valid || dry.protected_fields.length > 0);
  const mins = CONFIRM_WINDOW_SECS.gateway / 60;

  const run = async () => {
    if (!plan) return;
    setError(null);
    setSubmitting(true);
    try {
      const c = await submitGatewayChange({ operation: "apply_desired_state", state: plan.state as DesiredState }, plan.meta.title, plan.etag);
      // The Gateway stores no per-field view: keep the planned fields for the banner's Diff.
      track({ ...c, fields: plan.meta.fields, host_ids: plan.meta.keys });
      onOpenChange(false);
      onApplied?.(c.id);
    } catch (e) {
      setError(gatewayErrorText(e));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog
      open={plan !== null}
      onOpenChange={(o) => {
        if (!o) setError(null);
        onOpenChange(o);
      }}
    >
      <DialogContent data-testid="gateway-apply-dialog" className="max-h-[90vh] max-w-3xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{plan?.meta.title ?? "Apply change"}</DialogTitle>
          <DialogDescription>Gateway · {plan?.meta.summary}</DialogDescription>
        </DialogHeader>
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">Fields</h3>
          <ChangeFieldsTable fields={plan?.meta.fields ?? []} />
        </section>
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">
            Dry run{dry?.files_changed.length ? ` · ${dry.files_changed.join(", ")}` : ""}
          </h3>
          {dry && dry.errors.length > 0 && (
            <ul data-testid="gateway-dry-run-errors" className="list-disc pl-5 text-sm text-status-offline">
              {dry.errors.map((e) => (
                <li key={e}>{e}</li>
              ))}
            </ul>
          )}
          {dry && dry.protected_fields.length > 0 && (
            <p className="text-sm text-status-offline">Protected fields change: {dry.protected_fields.join(", ")}. The Gateway refuses this.</p>
          )}
          {dry && dry.warnings.length > 0 && (
            <ul className="list-disc pl-5 text-sm text-status-warning">
              {dry.warnings.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          )}
          <ChangeJsonDiff diff={[dry?.state_diff, dry?.rendered_diff].filter(Boolean).join("\n")} maxHeight="18rem" />
        </section>
        <div className="flex gap-2.5 rounded-md border border-mesh-accent/40 bg-mesh-accent/10 p-3 text-sm text-mesh-text">
          <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
          <p>
            Applies on the Gateway as a new generation. Unless you press <b>Confirm</b> within <b>{mins} min</b>, the Gateway
            restores the previous generation. One change at a time.
          </p>
        </div>
        {blocked && (
          <p role="alert" className="text-sm text-status-warning">
            Another change is pending ({pending.title}). Confirm or roll it back first.
          </p>
        )}
        {error && (
          <p role="alert" className="text-sm text-status-offline">
            {error}
          </p>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button onClick={run} disabled={busy || submitting || blocked || !plan || invalid}>
            Apply
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
