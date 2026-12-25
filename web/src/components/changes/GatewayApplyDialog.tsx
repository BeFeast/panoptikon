"use client";

import { useCallback, useEffect, useRef, useState } from "react";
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
import { readGwLeasesForReview, type GatewayPlan } from "@/lib/gateway-client";
import { gatewayErrorText, isPlanChanged, LEGACY_PLAN_NOTE, submitGatewayChange, type DesiredState } from "@/lib/gateway-ops";
import { useChange } from "./ChangeProvider";
import { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";

/**
 * Apply modal for a Gateway change planned with `planGatewayChange`: the
 * fields, the dry-run result (desired-state diff and rendered files) and
 * the 5-minute confirm window. After Apply the shared banner takes over.
 *
 * Lease conflicts are warnings, never Gateway blocks: the dialog re-reads
 * the leases when it opens and again on every Apply click. Apply stays
 * clickable; it submits when a successful read finds no conflict, or when
 * "Apply anyway" covers exactly the current state (conflicts, or leases that
 * could not be read), and otherwise shows the fresh state.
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
  const [leaseReview, setLeaseReview] = useState<{ plan: GatewayPlan; warnings: string[]; unreadable: boolean } | null>(null);
  const [acknowledgment, setAcknowledgment] = useState<string | null>(null);
  // "Apply anyway" belongs to one opening of the dialog: reopening asks again (#980).
  const open = plan !== null;
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    setAcknowledgment(null);
  }
  const review = leaseReview?.plan === plan ? leaseReview : null;
  const warnings = (review ? review.warnings : plan?.leaseReview?.warnings) ?? [];
  const leasesUnreadable = review ? review.unreadable : !!plan?.leaseReview?.leasesUnreadable;
  // Unknown leases need the same explicit "Apply anyway" as a known conflict.
  const ackKey = (p: GatewayPlan | null, w: string[], unreadable: boolean) => JSON.stringify([p?.idempotencyKey, w, unreadable]);
  const needsAck = warnings.length > 0 || leasesUnreadable;
  const warningKey = ackKey(plan, warnings, leasesUnreadable);
  const acknowledged = acknowledgment === warningKey;
  const blocked = pending !== null;
  const dry = plan?.dryRun;
  const invalid = !!dry && (!dry.valid || dry.protected_fields.length > 0);
  const mins = CONFIRM_WINDOW_SECS.gateway / 60;

  // Each lease read takes a token; only the newest read may update the
  // review, so a slow open-time read cannot overwrite the Apply-time result.
  const readToken = useRef(0);

  /**
   * Re-read the leases for this plan; null when the plan has no lease review.
   * A failed read is never "no conflict": the last known warnings (`known`)
   * stay and still need "Apply anyway".
   */
  const recheck = useCallback(async (p: GatewayPlan, known: string[]) => {
    if (!p.leaseReview) return null;
    const token = ++readToken.current;
    const { addresses, mac, reservedFor = [] } = p.leaseReview;
    const leases = await readGwLeasesForReview();
    // Reservation conflicts come from the planned state and do not change with the leases.
    const next = {
      plan: p,
      warnings: leases ? [...reservedFor, ...leaseConflictWarnings(leases, addresses, mac)] : known,
      unreadable: !leases,
    };
    if (token === readToken.current) setLeaseReview(next);
    return next;
  }, []);

  // The plan-time review may be stale by the time the dialog opens: read again on every open.
  useEffect(() => {
    if (plan?.leaseReview) void recheck(plan, plan.leaseReview.warnings);
  }, [plan, recheck]);

  // A second click while the lease re-read runs must not submit twice.
  const inFlight = useRef(false);

  const run = async () => {
    if (!plan || inFlight.current) return;
    inFlight.current = true;
    setError(null);
    setSubmitting(true);
    try {
      const current = await recheck(plan, warnings);
      if (current) {
        // A new or changed conflict, or leases that could not be re-checked,
        // need a fresh "Apply anyway" for exactly this state.
        const unclear = current.warnings.length > 0 || current.unreadable;
        if (unclear && ackKey(plan, current.warnings, current.unreadable) !== acknowledgment) {
          setAcknowledgment(null);
          return;
        }
        if (!unclear) setAcknowledgment(null);
      }
      const c = await submitGatewayChange(
        { operation: "apply_desired_state", state: plan.state as DesiredState, plan_digest: plan.dryRun.plan_digest },
        plan.meta.title,
        plan.etag,
        plan.idempotencyKey,
        plan.meta.fields,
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
      inFlight.current = false;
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
        {needsAck && (
          <div className="grid gap-2 rounded-md border border-status-warning/40 p-3 text-sm text-status-warning">
            {leasesUnreadable && (
              <p role="alert" data-testid="gateway-lease-unreadable">
                {warnings.length
                  ? "Warning: could not re-check the DHCP leases. The conflicts below are the last known ones."
                  : "Warning: could not re-check the DHCP leases, so lease conflicts are unknown."}
              </p>
            )}
            {warnings.length > 0 && (
              <div role="alert" data-testid="gateway-lease-warning">
                <p className="font-semibold">Warning: DHCP lease or reservation conflict</p>
                <ul className="list-disc pl-5">
                  {warnings.map((warning) => <li key={warning}>{warning}</li>)}
                </ul>
              </div>
            )}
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
          <Button onClick={run} disabled={busy || submitting || blocked || !plan || invalidated === plan || invalid}>
            Apply
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
