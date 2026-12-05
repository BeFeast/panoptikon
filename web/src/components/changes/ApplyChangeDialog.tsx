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
import { CONFIRM_WINDOW_SECS, type ChangePlan, type IngressChangeRequest } from "@/lib/changes";
import { useChange } from "./ChangeProvider";
import { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";

function window_(module: string, plan: ChangePlan | null): string {
  const s = plan?.confirm_timeout_secs || CONFIRM_WINDOW_SECS[module] || 120;
  return s % 60 === 0 ? `${s / 60} min` : `${s} s`;
}

/**
 * The Apply modal: what the change does (fields + Caddy JSON) and how the
 * confirm window works. `onApplied` gets the pending change; the banner
 * takes over from there.
 */
export function ApplyChangeDialog({
  open,
  onOpenChange,
  plan,
  request,
  subtitle,
  module = "ingress",
  onApplied,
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
}) {
  const { apply, pending, busy } = useChange();
  const [error, setError] = useState<string | null>(null);
  const blocked = pending !== null;

  const run = async () => {
    if (!request) return;
    setError(null);
    try {
      const c = await apply(request);
      onOpenChange(false);
      onApplied?.(c.id);
    } catch (e) {
      setError((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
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
          <h3 className="text-sm font-semibold text-mesh-text">{module === "ingress" ? "Caddy JSON" : "Config"}</h3>
          <ChangeJsonDiff diff={plan?.diff ?? ""} maxHeight="18rem" />
        </section>
        <div className="flex gap-2.5 rounded-md border border-mesh-accent/40 bg-mesh-accent/10 p-3 text-sm text-mesh-text">
          <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
          <p>
            Applies immediately. Unless you press <b>Confirm</b> within <b>{window_(module, plan)}</b>,{" "}
            {module === "ingress" ? "Caddy returns to the previous generation" : "the previous state is restored"}.
            One change at a time across all modules.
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
          <Button onClick={run} disabled={busy || blocked || !request || (plan?.fields.length ?? 0) === 0}>
            Apply
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
