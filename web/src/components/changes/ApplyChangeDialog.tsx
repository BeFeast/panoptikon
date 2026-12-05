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
import { CONFIRM_WINDOW_SECS, type Change, type ChangePlan, type IngressChangeRequest } from "@/lib/changes";
import { useChange } from "./ChangeProvider";
import { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";

function window_(module: string, plan: ChangePlan | null): string {
  const s = plan?.confirm_timeout_secs || CONFIRM_WINDOW_SECS[module] || 120;
  return s % 60 === 0 ? `${s / 60} min` : `${s} s`;
}

/**
 * The Apply modal: what the change does (fields + config diff) and how the
 * confirm window works. `onApplied` gets the pending change; the banner
 * takes over from there.
 *
 * Ingress passes `request` (applied through `useChange().apply`). Modules
 * with their own change API (Gateway) pass `submit`, which returns the
 * opened change; the dialog hands it to `useChange().track`.
 */
export function ApplyChangeDialog({
  open,
  onOpenChange,
  plan,
  request,
  subtitle,
  module = "ingress",
  onApplied,
  submit,
  diffLabel,
  blocker,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Result of the dry run (`planIngressChange`). */
  plan: ChangePlan | null;
  /** The same op that was planned; sent without `dry_run`. */
  request: IngressChangeRequest | null;
  /** e.g. "#223 · 2 fields" */
  subtitle?: string;
  module?: string;
  onApplied?: (changeId: string) => void;
  /** Apply through another change API; the change is then tracked in the banner. */
  submit?: () => Promise<Change>;
  /** Heading of the diff section (default by module). */
  diffLabel?: string;
  /** Why Apply is not possible (e.g. the dry run failed). */
  blocker?: string | null;
}) {
  const { apply, track, pending, busy } = useChange();
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const blocked = pending !== null;

  const run = async () => {
    if (!request && !submit) return;
    setError(null);
    setSubmitting(true);
    try {
      let c: Change;
      if (submit) {
        c = await submit();
        track(c);
      } else {
        c = await apply(request!);
      }
      onOpenChange(false);
      onApplied?.(c.id);
    } catch (e) {
      setError((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) setError(null);
        onOpenChange(o);
      }}
    >
      <DialogContent data-testid="apply-change-dialog" className="max-h-[90vh] max-w-3xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{plan?.title ?? "Apply change"}</DialogTitle>
          <DialogDescription>{subtitle ?? plan?.summary}</DialogDescription>
        </DialogHeader>
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">Fields</h3>
          <ChangeFieldsTable fields={plan?.fields ?? []} />
        </section>
        <section className="grid gap-2">
          <h3 className="text-sm font-semibold text-mesh-text">{diffLabel ?? (module === "ingress" ? "Caddy JSON" : "Config")}</h3>
          <ChangeJsonDiff
            diff={plan?.diff ?? ""}
            maxHeight="18rem"
            emptyText={module === "ingress" ? undefined : "No configuration diff."}
          />
        </section>
        <div className="flex gap-2.5 rounded-md border border-mesh-accent/40 bg-mesh-accent/10 p-3 text-sm text-mesh-text">
          <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
          <p>
            Applies immediately. Unless you press <b>Confirm</b> within <b>{window_(module, plan)}</b>,{" "}
            {module === "ingress"
              ? "Caddy returns to the previous generation"
              : module === "gateway"
                ? "the Gateway restores the previous generation by itself"
                : "the previous state is restored"}
            .
            One change at a time across all modules.
          </p>
        </div>
        {blocked && (
          <p role="alert" className="text-sm text-status-warning">
            Another change is pending ({pending.title}). Confirm or roll it back first.
          </p>
        )}
        {blocker && (
          <p role="alert" className="text-sm text-status-offline">
            {blocker}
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
          <Button
            onClick={run}
            disabled={busy || submitting || blocked || !!blocker || (!request && !submit) || (!submit && (plan?.fields.length ?? 0) === 0)}
          >
            {submitting ? "Applying…" : "Apply"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
