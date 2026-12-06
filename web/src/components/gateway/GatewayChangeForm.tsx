"use client";

/**
 * Add / edit pages of the Gateway: the form on the left, Checks and
 * "What changes" on the right, then Check and Apply…. Check runs the local
 * checks and a dry run on the Gateway (nothing is applied); Apply… opens
 * the shared Apply dialog and the change goes through the global banner
 * with the Gateway's 5-minute confirm window.
 */

import { useCallback, useMemo, useState, type ReactNode } from "react";
import { Check, Minus, TriangleAlert, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ChangeFieldsTable, ChangeJsonDiff, useChange } from "@/components/changes";
import { GatewayApplyDialog as ApplyDialog, useCanWrite } from "@/components/gateway-ops/GatewayUi";
import { gatewayErrorText, LEGACY_PLAN_NOTE } from "@/lib/gateway-ops";
import { planBlocker, planGatewayChange, submitPlan, type GatewayEdit, type GatewayPlan } from "@/lib/gateway/changes";
import { cn } from "@/lib/utils";

export type CheckState = "ok" | "warn" | "bad" | "idle";

export interface LocalCheck {
  key: string;
  title: string;
  state: CheckState;
  detail: ReactNode;
}

function StateIcon({ state }: { state: CheckState | "running" }) {
  if (state === "running") return <span className="mt-1 block h-3 w-3 animate-pulse rounded-full bg-mesh-surface-3" aria-label="running" />;
  if (state === "ok") return <Check className="h-4 w-4 text-status-online" aria-label="passed" />;
  if (state === "warn") return <TriangleAlert className="h-4 w-4 text-status-warning" aria-label="warning" />;
  if (state === "bad") return <X className="h-4 w-4 text-status-offline" aria-label="failed" />;
  return <Minus className="h-4 w-4 text-mesh-text-mute" aria-label="not run" />;
}

export function CheckRow({ check, running }: { check: LocalCheck; running?: boolean }) {
  return (
    <div className="flex gap-3 py-2.5" data-testid={`check-${check.key}`} data-state={running ? "running" : check.state}>
      <div className="w-4 shrink-0 pt-0.5">
        <StateIcon state={running ? "running" : check.state} />
      </div>
      <div className="min-w-0">
        <div className="text-sm font-medium text-mesh-text">{check.title}</div>
        <div className="break-words text-xs text-mesh-text-dim">{check.detail}</div>
      </div>
    </div>
  );
}

function dryRunCheck(plan: GatewayPlan | null, error: string | null): LocalCheck | null {
  if (error) return { key: "dry-run", title: "Dry run on the Gateway", state: "bad", detail: error };
  if (!plan) return null;
  const p = plan.preview;
  const files = p.files_changed.length ? `${p.files_changed.length} file${p.files_changed.length === 1 ? "" : "s"}: ${p.files_changed.join(", ")}` : "no rendered files change";
  if (!p.valid || p.errors.length) {
    return { key: "dry-run", title: "Dry run on the Gateway", state: "bad", detail: p.errors.join(" ") || "The Gateway refused this configuration." };
  }
  if (p.protected_fields.length) {
    return { key: "dry-run", title: "Dry run on the Gateway", state: "bad", detail: `Changes protected fields: ${p.protected_fields.join(", ")}` };
  }
  return {
    key: "dry-run",
    title: "Dry run on the Gateway",
    state: p.warnings.length ? "warn" : "ok",
    detail: [`checks passed · ${files} · no protected fields`, ...p.warnings].join(" · "),
  };
}

/** Plan state for one edit: Check → plan, stale once the edit changes. */
export function useGatewayPlan(edit: GatewayEdit | null) {
  const [plan, setPlan] = useState<{ key: string; plan: GatewayPlan } | null>(null);
  const [error, setError] = useState<{ key: string; message: string } | null>(null);
  const [running, setRunning] = useState(false);
  const key = useMemo(() => (edit ? JSON.stringify({ t: edit.target, f: edit.fields, s: edit.summary }) : ""), [edit]);

  const check = useCallback(async () => {
    if (!edit) return null;
    setRunning(true);
    setError(null);
    try {
      const p = await planGatewayChange(edit);
      setPlan({ key, plan: p });
      return p;
    } catch (e) {
      setError({ key, message: gatewayErrorText(e) });
      setPlan(null);
      return null;
    } finally {
      setRunning(false);
    }
  }, [edit, key]);

  const reset = useCallback(() => {
    setPlan(null);
    setError(null);
  }, []);

  return {
    plan: plan && plan.key === key ? plan.plan : null,
    error: error && error.key === key ? error.message : null,
    running,
    check,
    reset,
  };
}

/**
 * The Gateway Apply dialog (`@/components/gateway-ops`) for a plan: field
 * diff, rendered diff and the 5-minute confirm note; the change then goes
 * to the shared banner.
 */
export function GatewayApplyDialog({
  plan,
  open,
  onOpenChange,
  onApplied,
  onRecheck,
  checkError,
}: {
  plan: GatewayPlan | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onApplied?: (changeId: string) => void;
  onRecheck: () => Promise<boolean>;
  checkError?: string | null;
}) {
  const blocker = plan ? planBlocker(plan) : checkError;
  const warnings = plan?.preview.confirm_warnings ?? [];
  // Acknowledgement belongs to this plan and this opening of the dialog.
  const [acked, setAcked] = useState<GatewayPlan | null>(null);
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    setAcked(null);
  }
  const ack = acked !== null && acked === plan;
  return (
    <ApplyDialog
      open={open}
      onOpenChange={onOpenChange}
      title={plan?.edit.title ?? "Apply change"}
      description={plan ? `${plan.edit.target} · generation ${plan.generation ?? "?"} → next` : undefined}
      diff={plan ? plan.preview.rendered_diff || plan.preview.state_diff : null}
      diffLabel={plan?.preview.rendered_diff ? "Rendered config" : "Desired state"}
      disabled={!plan || !!blocker || (warnings.length > 0 && !ack)}
      onPlanChanged={onRecheck}
      notes={
        blocker ? (
          <p role="alert" className="text-sm text-status-offline">
            {blocker}
          </p>
        ) : warnings.length > 0 ? (
          <ConfirmWarnings warnings={warnings} checked={ack} onChange={(v) => setAcked(v ? plan : null)} />
        ) : undefined
      }
      submit={async () => {
        const change = await submitPlan(plan!);
        onApplied?.(change.id);
        return change;
      }}
    >
      {plan && !plan.preview.plan_digest && <p className="text-xs text-mesh-text-dim">{LEGACY_PLAN_NOTE}</p>}
      {plan && plan.edit.fields.length > 0 && (
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">Fields</h3>
          <ChangeFieldsTable fields={plan.edit.fields} showHost={false} />
        </section>
      )}
    </ApplyDialog>
  );
}

/** Dry-run warnings that never block: listed, then "Apply anyway" to go on. */
function ConfirmWarnings({ warnings, checked, onChange }: { warnings: { code: string; message: string }[]; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div data-testid="confirm-warnings" className="space-y-2 rounded-md border border-status-warning/40 bg-status-warning/10 p-3 text-sm text-mesh-text">
      <ul className="space-y-1">
        {warnings.map((w, i) => (
          <li key={i} data-code={w.code} className="flex gap-2">
            <TriangleAlert className="mt-0.5 h-4 w-4 shrink-0 text-status-warning" aria-hidden />
            <span className="break-words">{w.message}</span>
          </li>
        ))}
      </ul>
      <label className="flex items-center gap-2 text-xs text-mesh-text-dim">
        <input type="checkbox" data-testid="apply-anyway" checked={checked} onChange={(e) => onChange(e.target.checked)} className="h-4 w-4 accent-mesh-accent" />
        Apply anyway. The 5-minute confirm window and automatic rollback still apply.
      </label>
    </div>
  );
}

/**
 * One-click changes (delete, restore a version, carve-out): plan, then the
 * Apply dialog. `run(edit)` returns false when planning failed (see `error`).
 */
export function useGatewayAction(onApplied?: (changeId: string) => void) {
  const [plan, setPlan] = useState<GatewayPlan | null>(null);
  const [open, setOpen] = useState(false);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = useCallback(async (edit: GatewayEdit) => {
    setRunning(true);
    setError(null);
    try {
      setPlan(await planGatewayChange(edit));
      setOpen(true);
      return true;
    } catch (e) {
      setError(gatewayErrorText(e));
      setPlan(null);
      return false;
    } finally {
      setRunning(false);
    }
  }, []);
  const dialog = <GatewayApplyDialog plan={plan} open={open} onOpenChange={setOpen} onApplied={onApplied} checkError={error} onRecheck={async () => !!plan && run(plan.edit)} />;
  return { run, running, error, dialog };
}

/** Hint under the Apply button for the change this page submitted. */
export function useOwnChange() {
  const { pending, outcome } = useChange();
  const [id, setId] = useState<string | null>(null);
  return {
    setId,
    pending: id && pending?.id === id ? pending : null,
    outcome: id && outcome?.id === id ? outcome : null,
  };
}

export function GatewayChangeForm({
  formTitle,
  formHint,
  children,
  checks,
  edit,
  incomplete,
  diffHint,
  emptyDiff,
  onApplied,
}: {
  formTitle: string;
  formHint?: string;
  children: ReactNode;
  /** Local checks, shown with the dry run after Check. */
  checks: LocalCheck[];
  /** The edit to plan, or null while the form is incomplete. */
  edit: GatewayEdit | null;
  /** Why Check is disabled (first missing field). */
  incomplete?: string | null;
  /** Right side of the "What changes" header (rendered file). */
  diffHint?: string;
  emptyDiff?: string;
  onApplied?: (changeId: string) => void;
}) {
  const { pending } = useChange();
  const access = useCanWrite("apply_desired_state");
  const { plan, error, running, check } = useGatewayPlan(edit);
  const [open, setOpen] = useState(false);
  const own = useOwnChange();
  const [checked, setChecked] = useState<string | null>(null);
  const editKey = edit ? JSON.stringify(edit.fields) : "";

  const runCheck = async () => {
    setChecked(editKey);
    return (await check()) !== null;
  };

  const shown = checked === editKey && (plan || error || running);
  const dry = dryRunCheck(plan, error);
  const localBad = checks.some((c) => c.state === "bad");
  const blocker = !access.allowed
    ? access.reason
    : pending
      ? `Another change is pending (${pending.title}). Confirm or roll it back first.`
      : incomplete
        ? incomplete
        : localBad
          ? checks.find((c) => c.state === "bad")!.title
          : running
            ? "Checking…"
            : !plan
              ? error ?? "Press Check: validation and a dry run on the Gateway."
              : planBlocker(plan);
  const passed = !blocker;

  const hint = own.pending
    ? "Applied. Confirm in the banner within the countdown, or the Gateway rolls back."
    : own.outcome && own.outcome.status !== "confirmed"
      ? `${own.outcome.result || own.outcome.status}. Adjust and apply again.`
      : own.outcome
        ? "Confirmed."
        : passed
          ? "Checks passed."
          : blocker;

  return (
    <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,28rem)]">
      <section className="mesh-card rounded-lg">
        <header className="flex items-center justify-between border-b border-mesh-border px-4 py-3">
          <h2 className="text-[15px] font-semibold text-mesh-text">{formTitle}</h2>
          {formHint && <span className="text-xs text-mesh-text-mute">{formHint}</span>}
        </header>
        <form className="space-y-5 p-4" onSubmit={(e) => e.preventDefault()}>
          {children}
        </form>
      </section>

      <div className="space-y-4">
        <section className="mesh-card rounded-lg" data-testid="checks">
          <header className="flex items-center justify-between border-b border-mesh-border px-4 py-3">
            <h2 className="text-[15px] font-semibold text-mesh-text">Checks</h2>
            <Button size="sm" variant="outline" onClick={runCheck} disabled={!edit || running}>
              Check
            </Button>
          </header>
          <div className="divide-y divide-mesh-border px-4 py-1">
            {!shown ? (
              <p className="py-3 text-sm text-mesh-text-mute">Press Check: validation and a dry run on the Gateway. Nothing is applied.</p>
            ) : (
              <>
                {checks.map((c) => (
                  <CheckRow key={c.key} check={c} />
                ))}
                {running ? (
                  <CheckRow check={{ key: "dry-run", title: "Dry run on the Gateway", state: "idle", detail: "Rendering and checking on the Gateway…" }} running />
                ) : (
                  dry && <CheckRow check={dry} />
                )}
                {passed && (
                  <div className="py-3">
                    <div data-testid="ready-callout" className="rounded-md border border-status-online/40 bg-status-online/10 px-3 py-2 text-xs text-mesh-text">
                      Dry run passed. Apply goes through the global banner with auto-rollback.
                    </div>
                  </div>
                )}
              </>
            )}
          </div>
        </section>

        <section className="mesh-card rounded-lg" data-testid="what-changes">
          <header className="flex items-center justify-between border-b border-mesh-border px-4 py-3">
            <h2 className="text-[15px] font-semibold text-mesh-text">What changes</h2>
            {diffHint && <span className="text-xs text-mesh-text-mute">{diffHint}</span>}
          </header>
          <div className="space-y-3 p-4">
            {!edit || edit.fields.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">{emptyDiff ?? "No changes yet."}</p>
            ) : (
              <ChangeFieldsTable fields={edit.fields} showHost={false} />
            )}
            {running && checked === editKey ? (
              <Skeleton className="h-32 w-full" />
            ) : plan && (plan.preview.rendered_diff || plan.preview.state_diff) ? (
              <ChangeJsonDiff diff={plan.preview.rendered_diff || plan.preview.state_diff} maxHeight="20rem" testId="gateway-diff" />
            ) : null}
          </div>
        </section>

        <div className="space-y-1.5 text-right">
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="outline" onClick={runCheck} disabled={!edit || running}>
              Check
            </Button>
            <Button onClick={() => setOpen(true)} disabled={!passed || !!own.pending} data-testid="apply-gateway-change">
              Apply…
            </Button>
          </div>
          <p data-testid="apply-hint" className={cn("text-xs", passed || own.pending ? "text-mesh-text-mute" : "text-mesh-text-dim")}>
            {hint}
          </p>
        </div>
      </div>

      <GatewayApplyDialog
        plan={plan}
        open={open}
        onOpenChange={setOpen}
        onRecheck={runCheck}
        checkError={error}
        onApplied={(id) => {
          own.setId(id);
          onApplied?.(id);
        }}
      />
    </div>
  );
}

// ─── Form fields ───────────────────────────────────────

export function Field({
  id,
  label,
  help,
  error,
  warning,
  children,
}: {
  id: string;
  label: string;
  help?: ReactNode;
  error?: string | null;
  warning?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="text-xs text-mesh-text-dim">
        {label}
      </label>
      {children}
      {error ? (
        <p data-testid={`${id}-error`} className="text-[11px] text-status-offline">
          {error}
        </p>
      ) : warning ? (
        <p data-testid={`${id}-warning`} className="text-[11px] text-status-warning">
          {warning}
        </p>
      ) : help ? (
        <p className="text-[11px] text-mesh-text-mute">{help}</p>
      ) : null}
    </div>
  );
}

export function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
  disabled,
}: {
  label: string;
  value: T;
  options: { value: T; label: string }[];
  onChange: (v: T) => void;
  disabled?: boolean;
}) {
  return (
    <div role="radiogroup" aria-label={label} className="inline-flex max-w-full flex-wrap divide-x divide-mesh-border-strong overflow-hidden rounded-md border border-mesh-border-strong">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          disabled={disabled}
          onClick={() => onChange(o.value)}
          className={cn(
            "px-3 py-1.5 text-sm transition-colors disabled:opacity-50",
            value === o.value ? "bg-mesh-primary-soft text-mesh-text" : "text-mesh-text-dim hover:text-mesh-text",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
