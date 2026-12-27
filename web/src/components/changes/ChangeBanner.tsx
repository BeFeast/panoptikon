"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { Check, CircleDashed, Minus, RotateCcw, TriangleAlert, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import { MODULE_LABELS, pendingDoubt, restoreFailed, statusLabel, type Change, type ChangeStep, type PendingView } from "@/lib/changes";
import { needsSignature } from "@/lib/gateway/confirm";
import { formatCountdown, useChange, useChangeCountdown, useConfirmGate } from "./ChangeProvider";
import { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";
import { AffectedBadges, GatewayChangeDetails, HealthRegressions, NO_VALUES, ReachStatus, RolledBackSummary } from "./GatewayChangeDetails";

function StepIcon({ state }: { state: ChangeStep["state"] }) {
  const cls = "h-3.5 w-3.5 shrink-0";
  switch (state) {
    case "ok":
      return <Check aria-hidden className={cn(cls, "text-status-online")} />;
    case "warn":
      return <TriangleAlert aria-hidden className={cn(cls, "text-status-warning")} />;
    case "failed":
      return <X aria-hidden className={cn(cls, "text-status-offline")} />;
    case "skipped":
      return <Minus aria-hidden className={cn(cls, "text-mesh-text-mute")} />;
    default:
      return <CircleDashed aria-hidden className={cn(cls, "text-status-warning")} />;
  }
}

/** The steps of a change as one wrapping row (detail on hover). */
export function ChangeSteps({ steps, className }: { steps: ChangeStep[]; className?: string }) {
  return (
    <ol data-testid="change-steps" className={cn("flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px]", className)}>
      {steps.map((s) => (
        <li
          key={s.key}
          data-step={s.key}
          data-state={s.state}
          title={s.detail}
          className={cn(
            "inline-flex items-center gap-1.5",
            s.state === "failed" ? "text-status-offline" : s.state === "skipped" ? "text-mesh-text-mute" : "text-mesh-text-dim",
          )}
        >
          <StepIcon state={s.state} />
          {s.label}
        </li>
      ))}
    </ol>
  );
}

const PILL: Record<Change["status"], string> = {
  pending: "border-status-warning/40 bg-status-warning/15 text-status-warning",
  confirmed: "border-status-online/40 bg-status-online/15 text-status-online",
  rolled_back: "border-status-offline/40 bg-status-offline/15 text-status-offline",
  failed: "border-status-offline/40 bg-status-offline/15 text-status-offline",
};

export function ChangeStatusPill({
  change,
  view,
  className,
}: {
  change: Pick<Change, "status" | "resolved_by"> & { restore_state?: Change["restore_state"] };
  /** For the tracked pending change: lost contact and a closed window change the label. */
  view?: PendingView;
  className?: string;
}) {
  const failedRestore = restoreFailed(change);
  return (
    <span
      data-testid="change-status"
      data-status={failedRestore ? "restore_failed" : pendingDoubt(change, view) ?? change.status}
      className={cn(
        "inline-flex items-center rounded border px-1.5 py-0.5 font-mono text-[11px] font-semibold",
        failedRestore ? PILL.failed : PILL[change.status],
        className,
      )}
    >
      {statusLabel(change, view)}
    </span>
  );
}

/** Fields + Caddy JSON of a change, in a dialog. */
export function ChangeDiffDialog({
  change,
  open,
  onOpenChange,
}: {
  change: Change;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const values = change.gateway?.stateDiff;
  const emptyText = values?.fromPlan
    ? values.text === null
      ? NO_VALUES
      : "The device says that no value in its configuration changes."
    : change.module === "gateway"
      ? "No configuration change: a direct command or an identical state."
      : undefined;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>{change.title}</DialogTitle>
          <DialogDescription>
            {MODULE_LABELS[change.module] ?? change.module} · {change.target} · {change.summary}
          </DialogDescription>
        </DialogHeader>
        {(change.module !== "gateway" || change.fields.length > 0) && (
          <section className="grid gap-2">
            <h3 className="text-sm font-semibold text-mesh-text">Fields</h3>
            <ChangeFieldsTable fields={change.fields} />
          </section>
        )}
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">
            {change.module === "ingress"
              ? "Caddy JSON"
              : change.module === "cutover"
                ? "DNS records"
                : values?.fromPlan
                  ? "Values in the plan of the device"
                  : change.module === "gateway"
                    ? "Rendered config"
                    : change.module === "mesh"
                      ? "Radio settings"
                      : "Config"}
          </h3>
          <ChangeJsonDiff
            diff={change.diff}
            emptyText={emptyText}
          />
        </section>
        {change.result && <p className="text-sm text-mesh-text-dim">{change.result}</p>}
      </DialogContent>
    </Dialog>
  );
}

const URGENT_MS = 60_000;

/** The live countdown. Silent for screen readers: it changes every second. */
function Countdown({ remaining, className, testId }: { remaining: number | null; className?: string; testId: string }) {
  const urgency = remaining === null ? "none" : remaining === 0 ? "expired" : remaining < URGENT_MS ? "urgent" : "normal";
  return (
    <span
      role="timer"
      aria-live="off"
      data-testid={testId}
      data-urgency={urgency}
      className={cn(
        "font-mono font-semibold tabular-nums",
        urgency === "urgent" || urgency === "expired" ? "text-status-offline" : "text-mesh-text",
        className,
      )}
    >
      {remaining === null ? "—" : formatCountdown(remaining)}
    </span>
  );
}

/** Roll back / Confirm of the pending change, in the banner and the details panel. */
function DecisionButtons() {
  const { pending, busy, rollingBack, confirm, rollback } = useChange();
  const gate = useConfirmGate();
  if (!pending || !gate) return null;
  return (
    <>
      <HealthRegressions info={pending.gateway} className="w-full" />
      <Button
        size="sm"
        variant="outline"
        // Going back must never wait for a slow Confirm.
        disabled={rollingBack}
        onClick={rollback}
        className="border-status-offline/60 text-status-offline hover:border-status-offline hover:bg-status-offline/10"
      >
        Roll back
      </Button>
      <Button
        size="sm"
        disabled={busy || !gate.canConfirm}
        title={restoreFailed(pending) ? "Keep the current settings and stop the restore retries" : gate.missing.join(". ") || undefined}
        onClick={confirm}
        className="bg-status-online text-[#04210f] shadow-none hover:bg-status-online/90"
      >
        Confirm
      </Button>
    </>
  );
}

/**
 * Full-width bar under the top bar: the pending change with steps,
 * countdown, Diff / Roll back / Confirm; then its outcome until dismissed.
 * One component for every module (Ingress now, DNS / Gateway next).
 */
export function ChangeBanner() {
  const { pending, outcome, contactLost, approval, dismissOutcome } = useChange();
  const [diffOpen, setDiffOpen] = useState(false);
  // By id: the panel must not open by itself for the next change.
  const [detailsFor, setDetailsFor] = useState<string | null>(null);
  const change = pending ?? outcome;
  const remaining = useChangeCountdown();
  const gate = useConfirmGate();

  // A confirmed outcome fades; a rollback or failure stays until dismissed.
  useEffect(() => {
    if (pending || outcome?.status !== "confirmed") return;
    const id = setTimeout(dismissOutcome, 15_000);
    return () => clearTimeout(id);
  }, [pending, outcome, dismissOutcome]);

  if (!change) return null;
  const isPending = change.status === "pending";
  const failedRestore = restoreFailed(change);
  const info = change.gateway;
  const urgent = remaining !== null && remaining < URGENT_MS;
  const total = change.confirm_timeout_secs * 1000;
  const fraction = remaining === null || total <= 0 ? 0 : Math.min(1, remaining / total);
  const moduleLabel = MODULE_LABELS[change.module] ?? change.module;

  return (
    <div
      role="status"
      aria-live="polite"
      data-testid="change-banner"
      data-state={change.status}
      data-restore={failedRestore ? "failed" : undefined}
      data-change-id={change.id}
      className={cn(
        "relative z-20 border-b px-3 py-2.5 md:px-6",
        isPending
          ? "border-status-warning/40 bg-[color:var(--banner-pending-bg)]"
          : change.status === "confirmed"
            ? "border-status-online/30 bg-[color:var(--banner-ok-bg)]"
            : "border-status-offline/30 bg-[color:var(--banner-bad-bg)]",
      )}
    >
      <div className="flex flex-col gap-2 md:flex-row md:items-center md:gap-4">
        <div className="flex w-16 shrink-0 items-center justify-center md:w-20">
          {failedRestore ? (
            <TriangleAlert aria-hidden data-testid="change-restore-icon" className="h-6 w-6 text-status-offline" />
          ) : isPending ? (
            <Countdown testId="change-countdown" remaining={remaining} className="text-2xl" />
          ) : change.status === "confirmed" ? (
            <Check aria-hidden className="h-6 w-6 text-status-online" />
          ) : change.status === "failed" ? (
            <X aria-hidden className="h-6 w-6 text-status-offline" />
          ) : (
            <RotateCcw aria-hidden className="h-6 w-6 text-status-offline" />
          )}
        </div>

        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span data-testid="change-title" className="font-semibold text-mesh-text">
              {change.title}
            </span>
            <ChangeStatusPill change={change} view={{ contactLost, remainingMs: remaining }} />
            <span className="text-sm text-mesh-text-mute">
              · {moduleLabel} · {change.target}
            </span>
          </div>
          <ChangeSteps steps={change.steps} className="mt-1" />
          {/* A revert names the same resources in its summary below. */}
          {info && change.status !== "rolled_back" && <AffectedBadges info={info} className="mt-1.5" />}
          {failedRestore ? (
            <p data-testid="change-restore-failed" role="alert" className="mt-1 text-xs text-status-offline">
              Automatic restore failed{change.restore_error ? `: ${change.restore_error}` : ""}. Retrying
              {change.next_restore_at ? ` at ${new Date(change.next_restore_at).toLocaleTimeString()}` : " automatically"}
              {change.restore_attempts ? ` (attempt ${change.restore_attempts + 1})` : ""}. Roll back retries now; Confirm
              keeps the current settings.
            </p>
          ) : isPending ? (
            <>
              <div className="mt-1.5 h-0.5 w-full max-w-xl overflow-hidden rounded bg-mesh-border">
                <div
                  className={cn("h-full transition-[width] duration-300 ease-linear", urgent ? "bg-status-offline" : "bg-status-warning")}
                  style={{ width: `${fraction * 100}%` }}
                />
              </div>
              <p data-testid="change-note" className="mt-1 text-xs text-mesh-text-mute">
                {change.module === "cutover"
                  ? `${change.summary} Confirm or Roll back only closes the simulation.`
                  : change.module === "gateway" && !change.deadline
                    ? "The Gateway is working on it; steps update live."
                    : change.module === "gateway" && remaining === 0
                      ? "The window closed. Waiting for the device to report the outcome."
                      : change.module === "gateway"
                        ? "Check the change from a LAN client. Unless confirmed, the Gateway restores the previous generation by itself."
                        : change.module === "mesh"
                          ? "Check a 5 GHz client on this node (e.g. a speed test). Unless confirmed, the node's previous radio settings are written back automatically."
                          : "Rolls back automatically unless confirmed. Check the service in another tab."}
              </p>
              {/* "Not reported" belongs in the details; the note above already asks to check. */}
              {gate?.reach && gate.reach.state !== "unreported" && <ReachStatus reach={gate.reach} className="mt-1" />}
              {info && change.deadline && gate && !gate.canConfirm && (
                <p data-testid="change-missing" className="mt-1 text-xs text-status-warning">
                  Confirm needs: {gate.missing.join("; ")}
                </p>
              )}
            </>
          ) : (
            <>
              {change.result && (
                <p data-testid="change-result" className="mt-1 text-xs text-mesh-text-mute">
                  {change.result}
                </p>
              )}
              {info && change.status === "rolled_back" && <RolledBackSummary info={info} />}
            </>
          )}
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2 md:max-w-sm md:justify-end">
          {info && (
            <Button size="sm" variant={isPending ? "outline" : "ghost"} onClick={() => setDetailsFor(change.id)}>
              {isPending && info.signing && !approval && needsSignature(info) ? "Details and approval" : "Details"}
            </Button>
          )}
          {isPending ? (
            <>
              <Button size="sm" variant="outline" onClick={() => setDiffOpen(true)}>
                Diff
              </Button>
              <DecisionButtons />
            </>
          ) : (
            <>
              <Button size="sm" variant="ghost" onClick={() => setDiffOpen(true)}>
                Diff
              </Button>
              <Button size="sm" variant="ghost" asChild>
                <Link href={change.module === "gateway" ? "/gateway/history/" : "/changes/"}>History</Link>
              </Button>
              <Button size="icon" variant="ghost" aria-label="Dismiss" onClick={dismissOutcome} className="h-9 w-9">
                <X className="h-4 w-4" />
              </Button>
            </>
          )}
        </div>
      </div>
      <ChangeDiffDialog change={change} open={diffOpen} onOpenChange={setDiffOpen} />
      {info && (
        <GatewayChangeDetails
          change={change}
          info={info}
          gate={gate}
          open={detailsFor === change.id}
          onOpenChange={(open) => setDetailsFor(open ? change.id : null)}
          actions={
            isPending ? (
              <>
                <Countdown testId="details-countdown" remaining={remaining} className="mr-auto text-lg" />
                <DecisionButtons />
              </>
            ) : undefined
          }
        />
      )}
    </div>
  );
}

/** Top-bar pill "1 change" while a change is pending. */
export function PendingChangePill() {
  const { pending } = useChange();
  const remaining = useChangeCountdown();
  if (!pending) return null;
  return (
    <span
      data-testid="pending-change-pill"
      title={`${pending.title} — ${remaining === null ? "" : formatCountdown(remaining)} to confirm`}
      className="inline-flex h-7 items-center gap-1.5 rounded-full border border-status-warning/50 px-2.5 font-mono text-[11px] text-mesh-text"
    >
      <span aria-hidden className="h-2 w-2 rounded-full bg-status-warning" />1 change
    </span>
  );
}
