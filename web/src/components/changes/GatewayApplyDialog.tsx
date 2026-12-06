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
import { leaseConflictWarnings } from "@/lib/catalog";
import { fetchGwLeases, type GatewayPlan } from "@/lib/gateway-client";
import { gatewayErrorText, isPlanChanged, LEGACY_PLAN_NOTE, submitGatewayChange, type DesiredState } from "@/lib/gateway-ops";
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
  onRechecked,
}: {
  /** null = closed. */
  plan: GatewayPlan | null;
  onOpenChange: (open: boolean) => void;
  onApplied?: (changeId: string) => void;
  onRechecked: (plan: GatewayPlan) => void;
}) {
  const { track, pending, busy } = useChange();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [invalidated, setInvalidated] = useState<GatewayPlan | null>(null);
  const [leaseReview, setLeaseReview] = useState<{ plan: GatewayPlan; warnings: string[] } | null>(null);
  const [acknowledgment, setAcknowledgment] = useState<string | null>(null);
  const open = plan !== null;
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    setAcknowledgment(null);
  }
  const warnings = (leaseReview?.plan === plan ? leaseReview?.warnings : plan?.leaseReview?.warnings) ?? [];
  const warningKey = JSON.stringify([plan?.idempotencyKey, warnings]);
  const acknowledged = acknowledgment === warningKey;
  const blocked = pending !== null;
  const dry = plan?.dryRun;
  const invalid = !!dry && (!dry.valid || dry.protected_fields.length > 0);
  const mins = CONFIRM_WINDOW_SECS.gateway / 60;

  const run = async () => {
    if (!plan || (warnings.length > 0 && !acknowledged)) return;
    setError(null);
    setSubmitting(true);
    try {
      if (plan.leaseReview) {
        const { addresses, mac } = plan.leaseReview;
        const currentWarnings = leaseConflictWarnings(await fetchGwLeases(), addresses, mac);
        setLeaseReview({ plan, warnings: currentWarnings });
        if (currentWarnings.length && JSON.stringify([plan.idempotencyKey, currentWarnings]) !== acknowledgment) {
          setAcknowledgment(null);
          return;
        }
        if (!currentWarnings.length) setAcknowledgment(null);
      }
      const c = await submitGatewayChange(
        { operation: "apply_desired_state", state: plan.state as DesiredState, plan_digest: plan.dryRun.plan_digest },
        plan.meta.title,
        plan.etag,
        plan.idempotencyKey,
      );
      // The Gateway stores no per-field view: keep the planned fields for the banner's Diff.
      track({ ...c, fields: plan.meta.fields, host_ids: plan.meta.keys });
      onOpenChange(false);
      onApplied?.(c.id);
    } catch (e) {
      setError(gatewayErrorText(e));
      if (isPlanChanged(e)) {
        setInvalidated(plan);
        if (plan.recheck) {
          try {
            onRechecked(await plan.recheck());
            setError(null);
          } catch (checkError) {
            setError(`${gatewayErrorText(e)} ${gatewayErrorText(checkError)}`);
          }
        }
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o && submitting) return;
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
          {dry && !dry.plan_digest && <p className="text-xs text-mesh-text-dim">{LEGACY_PLAN_NOTE}</p>}
          <ChangeJsonDiff diff={[dry?.state_diff, dry?.rendered_diff].filter(Boolean).join("\n")} maxHeight="18rem" />
        </section>
        {warnings.length > 0 && (
          <div className="grid gap-2 rounded-md border border-status-warning/40 p-3 text-sm text-status-warning">
            <div role="alert" data-testid="gateway-lease-warning">
              <p className="font-semibold">Warning: DHCP lease conflict</p>
              <ul className="list-disc pl-5">
                {warnings.map((warning) => <li key={warning}>{warning}</li>)}
              </ul>
            </div>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={acknowledged}
                disabled={submitting}
                onChange={(e) => setAcknowledgment(e.target.checked ? warningKey : null)}
              />
              Apply anyway
            </label>
          </div>
        )}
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
          <Button variant="outline" disabled={submitting} onClick={() => { setError(null); onOpenChange(false); }}>
            Cancel
          </Button>
          <Button onClick={run} disabled={busy || submitting || blocked || !plan || invalidated === plan || invalid || (warnings.length > 0 && !acknowledged)}>
            Apply
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
