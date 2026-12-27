"use client";

import { Fragment, memo } from "react";
import { Check, CircleDashed, RotateCcw, ShieldAlert, TerminalSquare, TriangleAlert, Unplug } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { cn } from "@/lib/utils";
import { restoreFailed, type Change } from "@/lib/changes";
import {
  affectedParts,
  diffParts,
  DISRUPTION_LABELS,
  EVIDENCE_LABELS,
  type ConfirmGate,
  type GatewayConfirmInfo,
  type Part,
} from "@/lib/gateway/confirm";
import { ChangeFieldsTable, Parts, PLAIN_GLYPHS } from "./ChangeDiff";
import { SignedApproval } from "./GatewayApproval";

const WARN = "border-status-warning/50 bg-status-warning/15 text-status-warning";
const BAD = "border-status-offline/50 bg-status-offline/15 text-status-offline";

/** Affected surfaces plus the two facts an operator must not miss. */
export function AffectedBadges({ info, className }: { info: GatewayConfirmInfo; className?: string }) {
  const effects = info.externalEffects?.length ?? 0;
  if (info.affected.length === 0 && !info.managementTouched && effects === 0) return null;
  return (
    <div data-testid="change-affected" className={cn("flex flex-wrap items-center gap-1.5", className)}>
      {info.managementTouched && (
        <Badge data-testid="change-management-touched" variant="outline" className={cn("gap-1", BAD)}>
          <ShieldAlert aria-hidden className="h-3 w-3" />
          Management path touched
        </Badge>
      )}
      {effects > 0 && (
        <Badge data-testid="change-external-effects" variant="outline" className={cn("gap-1", WARN)}>
          <TriangleAlert aria-hidden className="h-3 w-3" />
          {effects === 1 ? "1 effect" : `${effects} effects`} a revert cannot undo
        </Badge>
      )}
      {info.affected.map((a) => (
        <Badge key={a.surface} data-testid="change-affected-item" data-surface={a.surface} className="max-w-full">
          <span className="truncate" title={a.items.join(", ") || undefined}>
            <Parts parts={[{ value: a.label }, ...(a.items.length > 0 ? [": ", { value: a.items[0] }] : [])]} />
            {a.items.length > 1 && ` +${a.items.length - 1}`}
          </span>
        </Badge>
      ))}
    </div>
  );
}

/**
 * Checks that passed before the apply and fail now, shown next to Confirm.
 * Advice only: a person may accept them (ADR #836 §9.4).
 */
export function HealthRegressions({ info, className }: { info: GatewayConfirmInfo | undefined; className?: string }) {
  const regressions = info?.checks.filter((k) => k.regression) ?? [];
  if (regressions.length === 0) return null;
  return (
    <p
      data-testid="change-regressions"
      title="Passed before the apply, fails now. You can still confirm."
      className={cn("flex items-start gap-1.5 rounded border px-2 py-1 text-xs", WARN, className)}
    >
      <TriangleAlert aria-hidden className="mt-0.5 h-3.5 w-3.5 shrink-0" />
      <span className="min-w-0 break-words">
        Health regression (advisory):{" "}
        {regressions.map((k, i) => (
          <Fragment key={i}>
            <Parts parts={[i ? ", " : "", { value: k.name }, ...(k.detail ? [" (", { value: k.detail }, ")"] : [])]} />
          </Fragment>
        ))}
      </span>
    </p>
  );
}

const REACH_ICON = {
  verified: Check,
  reconnecting: CircleDashed,
  lost: Unplug,
  second_path: ShieldAlert,
  console: TerminalSquare,
  unreported: CircleDashed,
};

export function ReachStatus({ reach, className }: { reach: NonNullable<ConfirmGate["reach"]>; className?: string }) {
  const Icon = REACH_ICON[reach.state];
  return (
    <p
      data-testid="change-reach"
      data-reach={reach.state}
      className={cn(
        "flex items-start gap-1.5 text-xs",
        reach.state === "verified"
          ? "text-status-online"
          : reach.state === "unreported"
            ? "text-mesh-text-mute"
            : reach.state === "reconnecting"
              ? "text-status-warning"
              : "text-status-offline",
        className,
      )}
    >
      <Icon aria-hidden className="mt-0.5 h-3.5 w-3.5 shrink-0" />
      <span>
        <Parts parts={reach.parts} />
      </span>
    </p>
  );
}

function Section({ title, testId, children }: { title: string; testId: string; children: React.ReactNode }) {
  return (
    <section data-testid={testId} className="grid gap-1.5 text-sm text-mesh-text-dim">
      <h3 className="font-semibold text-mesh-text">{title}</h3>
      {children}
    </section>
  );
}

const DIFF_TINT: Record<string, string> = {
  "+": "border-[color:var(--diff-add)] bg-[color:var(--diff-add-bg)] text-[color:var(--diff-add)]",
  "-": "border-[color:var(--diff-del)] bg-[color:var(--diff-del-bg)] text-[color:var(--diff-del)]",
  "~": "border-status-warning text-mesh-text",
};

/**
 * One row for each line of a `state_diff`, already escaped. The mark on the
 * left and the hanging indent show where a line begins, so a long description
 * that wraps cannot pass for another change. Memoized: the panel renders with
 * every tick of the countdown and the text can have thousands of lines.
 */
const StateDiff = memo(function StateDiff({ text }: { text: string }) {
  return (
    <ol
      data-testid="state-diff"
      dir="ltr"
      className={cn(
        "grid max-h-72 gap-px overflow-y-auto rounded-md border border-mesh-border bg-mesh-bg p-1 font-mono text-[11px] leading-relaxed",
        PLAIN_GLYPHS,
      )}
    >
      {text.split("\n").map((line, i) => (
        <li
          key={i}
          className={cn(
            "whitespace-pre-wrap break-all border-l-2 border-mesh-border py-0.5 pl-6 pr-2 -indent-4 text-mesh-text-dim",
            DIFF_TINT[line[0]],
          )}
        >
          <Parts parts={diffParts(line || " ")} />
        </li>
      ))}
    </ol>
  );
});

export const NO_VALUES = "The device sent no values for this change, so nobody can see here what it sets.";
const UNUSABLE_PLAN = "The signed plan of this change cannot be used here, so its values are not shown.";

function StateDiffSection({ info, pending }: { info: GatewayConfirmInfo; pending: boolean }) {
  const diff = info.stateDiff;
  if (!diff) return null;
  // Gateway v0 sends an empty text for changes that it does not describe.
  if (diff.text === "" && !diff.fromPlan) return null;
  return (
    <Section title="New values" testId="details-state-diff">
      {diff.text === null ? (
        <p data-testid="state-diff-missing" role={pending ? "alert" : undefined} className={cn("flex items-start gap-1.5 rounded border px-2 py-1 text-xs", WARN)}>
          <TriangleAlert aria-hidden className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span>
            {info.signing?.error && !info.signing.plan ? UNUSABLE_PLAN : NO_VALUES}
            {pending && " Confirm only if you know the document from another source."}
          </span>
        </p>
      ) : diff.text === "" ? (
        <p>The device says that no value in its configuration changes.</p>
      ) : (
        <>
          <StateDiff text={diff.text} />
          <p className="text-xs text-mesh-text-mute">
            + new, - gone, ~ changed.{diff.fromPlan && " From the plan of the device. This page does not check its signature; panoptikon-signer does."}
          </p>
        </>
      )}
    </Section>
  );
}

const NOT_REPORTED = "Not reported by this Gateway.";

function approvalParts(info: GatewayConfirmInfo): Part[] {
  if (info.localOnly) return ["Only on the device's local console. This Gateway refuses remote decisions for this change."];
  const a = info.approval;
  const kind = a?.type ? EVIDENCE_LABELS[a.type] ?? a.type.replace(/_/g, " ") : "approval";
  if (a?.accepted) {
    return [
      "Accepted: ", { value: kind }, ...(a.actor ? [" by ", { value: a.actor }] : []),
      ...(a.keyId ? [", key ", { value: a.keyId.slice(0, 12) }] : []), ".",
    ];
  }
  if (info.requiredEvidence?.length) {
    const kinds = info.requiredEvidence.map((e) => ({ value: EVIDENCE_LABELS[e] ?? e.replace(/_/g, " ") }));
    return ["Accepts: ", ...kinds.flatMap((k, i) => (i ? [" or ", k] : [k])), "."];
  }
  return ["This Gateway accepts the Confirm button as the approval."];
}

/** Side panel with everything the operator needs to decide on a Gateway change. */
export function GatewayChangeDetails({
  change,
  info,
  gate,
  open,
  onOpenChange,
  actions,
}: {
  change: Change;
  info: GatewayConfirmInfo;
  /** null once the change is resolved. */
  gate: ConfirmGate | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Countdown, Roll back and Confirm: the same controls as in the banner. */
  actions?: React.ReactNode;
}) {
  const rolledBack = change.status === "rolled_back";
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent
        data-testid="gateway-change-details"
        className="flex w-full flex-col gap-0 border-mesh-border-strong p-0 sm:max-w-lg"
      >
        <SheetHeader className="border-b border-mesh-border p-5 pr-12 text-left">
          <SheetTitle className="text-mesh-text">{change.title}</SheetTitle>
          <SheetDescription>
            Gateway · {change.target}
            {info.actor && <Parts parts={[" · submitted by ", { value: info.actor }]} />}
          </SheetDescription>
        </SheetHeader>

        <div className="grid min-h-0 flex-1 content-start gap-5 overflow-y-auto p-5">
          <Section title={rolledBack ? "Rolled back" : "Affected resources"} testId="details-affected">
            {info.affected.length === 0 ? (
              <p>{NOT_REPORTED} See Diff for the configuration.</p>
            ) : (
              <ul className="grid gap-1.5">
                {info.affected.map((a) => (
                  <li key={a.surface} data-surface={a.surface} className="rounded-md border border-mesh-border bg-mesh-bg px-3 py-2">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-semibold text-mesh-text">{a.label}</span>
                      {a.disruption && (
                        <span className={cn("text-xs", a.disruption === "none" ? "text-mesh-text-mute" : "text-status-warning")}>
                          {DISRUPTION_LABELS[a.disruption] ?? a.disruption}
                        </span>
                      )}
                    </div>
                    {a.items.map((item) => (
                      <div key={item} className="break-words font-mono text-xs">
                        {item}
                      </div>
                    ))}
                  </li>
                ))}
              </ul>
            )}
            {change.fields.length > 0 && <ChangeFieldsTable fields={change.fields} className="mt-1" />}
          </Section>

          <StateDiffSection info={info} pending={gate !== null} />

          {gate && !restoreFailed(change) && (
            <Section title="Confirm needs" testId="details-missing">
              {gate.canConfirm ? (
                <p className="text-status-online">Nothing else. Confirm is available.</p>
              ) : (
                <ul className="list-disc pl-5 text-status-warning">
                  {gate.missing.map((m) => (
                    <li key={m}>{m}</li>
                  ))}
                </ul>
              )}
            </Section>
          )}

          <Section title="Management path" testId="details-management">
            <p className={info.managementTouched ? "text-status-offline" : undefined}>
              {info.managementTouched === null
                ? `Whether this change touches it: ${NOT_REPORTED.replace("Not", "not")}`
                : info.managementTouched
                  ? "This change touches a management path. Confirm needs a second path that the change does not touch."
                  : "Not touched by this change."}
            </p>
            {gate?.reach && <ReachStatus reach={gate.reach} />}
          </Section>

          <Section title="Approval" testId="details-approval">
            <p>
              <Parts parts={[...approvalParts(info), ...(info.risk ? [" Risk class: ", { value: info.risk }, "."] : [])]} />
            </p>
            {gate && <SignedApproval change={change} />}
          </Section>

          <Section title="Effects a revert cannot undo" testId="details-external">
            {info.externalEffects === null ? (
              <p>{NOT_REPORTED}</p>
            ) : info.externalEffects.length === 0 ? (
              <p>None.</p>
            ) : (
              <ul className="list-disc pl-5 text-status-warning">
                {info.externalEffects.map((e) => (
                  <li key={e}>{e}</li>
                ))}
              </ul>
            )}
          </Section>

          {info.checks.length > 0 && (
            <Section title="Health, before and after the apply" testId="details-checks">
              <ul className="grid gap-1">
                {info.checks.map((k) => (
                  <li key={k.name} data-regression={k.regression} className={k.regression ? "text-status-offline" : undefined}>
                    <bdi className="font-semibold">{k.name}</bdi>: {k.before} → {k.after}
                    {k.regression ? " (regression)" : ""}
                    {k.detail && <Parts parts={[". ", { value: k.detail }]} />}
                  </li>
                ))}
              </ul>
            </Section>
          )}

          {gate && (
            <p data-testid="details-recovery" className="rounded-md border border-mesh-accent/40 bg-mesh-accent/10 p-3 text-xs text-mesh-text">
              If you lose access, wait: the device reverts by itself when the window ends. If it does not come back, use its
              out-of-band console (hypervisor, serial or local).
            </p>
          )}
        </div>
        {actions && <div className="flex flex-wrap items-center gap-2 border-t border-mesh-border p-4">{actions}</div>}
      </SheetContent>
    </Sheet>
  );
}

/** Outcome line of a reverted change: exactly what went back. */
export function RolledBackSummary({ info }: { info: GatewayConfirmInfo }) {
  const effects = info.externalEffects ?? [];
  if (info.affected.length === 0 && effects.length === 0) return null;
  return (
    <div data-testid="change-rolled-back" className="mt-1 grid gap-0.5 text-xs text-mesh-text-dim">
      {info.affected.length > 0 && (
        <p className="flex items-start gap-1.5">
          <RotateCcw aria-hidden className="mt-0.5 h-3 w-3 shrink-0" />
          <span>
            Rolled back: <Parts parts={affectedParts(info.affected)} />
          </span>
        </p>
      )}
      {effects.length > 0 && <p className="text-status-warning">Not undone: <Parts parts={effects.flatMap((value, i) => (i ? ["; ", { value }] : [{ value }]))} />
        </p>}
    </div>
  );
}
