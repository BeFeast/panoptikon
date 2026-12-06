"use client";

import { useEffect, useRef, useState } from "react";
import { Info, Loader2, TriangleAlert } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { ChangeFieldsTable, useOptionalChange } from "@/components/changes";
import { fixMeshDrift, rebootMeshNode } from "@/lib/api";
import type { MeshManageState, MeshManagedNode } from "@/lib/types";
import { LoginBudget } from "./MeshParts";
import { WRITES_DISABLED_NOTE, budgetCheck, confirmWord, fixPlanRows, fixableDrift, nodeTitle, shortIp, writesOff } from "./mesh";

export type MeshActionKind = "fix" | "reboot";

/** Why the action cannot start now, or null. Budget first: it is the hard limit. */
export function actionBlock(kind: MeshActionKind, node: MeshManagedNode, state: MeshManageState): string | null {
  if (writesOff(state)) return WRITES_DISABLED_NOTE;
  if (!node.auth_mac) return "The node has no authenticated MAC in the latest observation.";
  const need = kind === "fix" ? state.fix_logins_needed ?? 2 : state.reboot_logins_needed ?? 6;
  const budget = budgetCheck(node, need);
  if (!budget.enough) return `Login budget too low: needs ${need}, ${budget.left} left today.`;
  if (state.pending_change) return `Waiting for Confirm: ${state.pending_change.title}.`;
  if (state.running_action) return `A mesh ${state.running_action.kind} is running.`;
  if (kind === "fix") {
    if (fixableDrift(node).length === 0) return "No fixable drift on this node.";
    if ((node.fix_plan ?? []).length === 0) return "The drifted band cannot be read completely; nothing can be written.";
    if (!state.fix.allowed) return state.fix.reason ?? "Fix is not allowed now.";
  } else if (!node.reboot.allowed) {
    return node.reboot.reason ?? "Reboot is not allowed now.";
  }
  return null;
}

/**
 * Guarded Fix / Reboot of one node: what changes, the login budget, the
 * guard verdict and a typed confirmation. Fix opens the 5-minute confirm
 * window of the shared change workflow (the banner takes over); Reboot runs
 * once.
 */
export function MeshActionDialog({
  kind,
  node,
  state,
  labels,
  open,
  onOpenChange,
  onStarted,
}: {
  kind: MeshActionKind;
  node: MeshManagedNode | null;
  state: MeshManageState | null;
  labels: Record<string, string>;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onStarted?: (message: string) => void;
}) {
  const [typed, setTyped] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  // The node (MAC), the plan and the poll the confirmation is for. A refresh
  // that shows another device or another plan resets the confirmation.
  const pin = useRef<{ authMac: string | null; plan: string; polledAt: string | null } | null>(null);
  const [nodeChanged, setNodeChanged] = useState(false);
  const change = useOptionalChange();

  const seenMac = node?.auth_mac ?? null;
  const seenPlan = kind === "fix" ? JSON.stringify(node?.fix_plan ?? []) : "";
  const seenPoll = state?.polled_at ?? null;
  useEffect(() => {
    if (!open || !node) {
      // A closed dialog starts fresh next time.
      pin.current = null;
      setNodeChanged(false);
      return;
    }
    const seen = { authMac: seenMac, plan: seenPlan, polledAt: seenPoll };
    const prev = pin.current;
    if (prev && (prev.authMac !== seen.authMac || prev.plan !== seen.plan)) {
      // Another device or another plan: the confirmation does not carry over.
      setTyped("");
      setNodeChanged(true);
    }
    // Same device and plan: the confirmation carries over to the new poll.
    pin.current = seen;
  }, [open, node, seenMac, seenPlan, seenPoll]);

  if (!node || !state) return null;
  const title = nodeTitle(node, labels);
  const word = confirmWord(node, labels);
  const need = kind === "fix" ? state.fix_logins_needed ?? 2 : state.reboot_logins_needed ?? 6;
  const blocked = actionBlock(kind, node, state);
  const matches = typed.trim().toLowerCase() === word.toLowerCase();
  const plan = fixPlanRows(node, title);
  const minutes = Math.round((state.fix_confirm_secs ?? 300) / 60);
  const clients = state.nodes.length;

  const close = (o: boolean) => {
    if (!o) {
      setTyped("");
      setError(null);
      pin.current = null;
      setNodeChanged(false);
    }
    onOpenChange(o);
  };

  const run = async () => {
    const shown = pin.current;
    const polledAt = shown?.polledAt;
    if (
      sending || !matches || blocked || !polledAt || !shown?.authMac
      || shown.authMac !== seenMac || shown.plan !== seenPlan || polledAt !== seenPoll
    ) return;
    setSending(true);
    setError(null);
    try {
      const res =
        kind === "fix"
          ? await fixMeshDrift(node.ip, polledAt, node.target, node.fix_plan ?? [], shown.authMac)
          : await rebootMeshNode(node.ip, polledAt, shown.authMac);
      toast.success(res.message);
      onStarted?.(res.message);
      close(false);
      // The pending change is recorded before the first write; Confirm
      // opens once the job has written and verified.
      if (kind === "fix") change?.refresh();
    } catch (e) {
      setError((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    } finally {
      setSending(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogContent data-testid={`mesh-${kind}-dialog`} className="max-h-[90vh] max-w-2xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>
            {kind === "fix" ? "Fix radio drift on" : "Reboot"} {title} ({shortIp(node.ip)})
          </DialogTitle>
          <DialogDescription>
            {kind === "fix"
              ? `${plan.length} field${plan.length === 1 ? "" : "s"} written · up to ${need} logins · the radio restarts for about 40 s`
              : `${node.is_primary ? "Primary" : "Satellite"} · up to ${need} logins · back in about ${node.is_primary ? "2–3 min" : "90 s"}`}
          </DialogDescription>
        </DialogHeader>

        {kind === "reboot" && (
          <div className="flex gap-2.5 rounded-md border border-mesh-bad/50 bg-mesh-bad/10 p-3 text-sm text-mesh-text">
            <TriangleAlert aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-bad" />
            <p>
              {node.is_primary ? (
                <>
                  <b>This is the primary.</b> The whole mesh drops while it boots: all {clients} nodes lose their controller and every
                  Wi-Fi client disconnects.
                </>
              ) : (
                "Clients on this satellite drop for about 90 s and roam to the nearest node if they can."
              )}
            </p>
          </div>
        )}

        {kind === "fix" && (
          <section className="grid gap-2">
            <h3 className="text-sm font-semibold text-mesh-text">What is written</h3>
            <p className="text-xs text-mesh-text-mute">
              Every field the Fix sends, unchanged ones included. It writes exactly these or nothing.
            </p>
            <div data-testid="fix-plan">
              <ChangeFieldsTable fields={plan} />
            </div>
          </section>
        )}

        <LoginBudget node={node} need={need} testId="dialog-budget" />

        {blocked && (
          <p role="alert" data-testid="mesh-action-blocked" className="text-sm font-medium text-mesh-bad">
            {blocked}
          </p>
        )}

        {nodeChanged && (
          <p role="alert" data-testid="mesh-node-changed" className="text-sm font-medium text-mesh-bad">
            Node changed since this dialog was opened (another device or another plan). Check the rows above and re-confirm.
          </p>
        )}

        <label className="grid gap-1.5 text-sm text-mesh-text-dim">
          <span>
            Type <b className="font-mono text-mesh-text">{word}</b> to confirm
          </span>
          <input
            data-testid="mesh-confirm-input"
            autoComplete="off"
            value={typed}
            disabled={blocked !== null}
            onChange={(e) => {
              setTyped(e.target.value);
              setNodeChanged(false);
            }}
            onKeyDown={(e) => e.key === "Enter" && run()}
            placeholder={word}
            className="h-9 rounded-md border border-mesh-border-strong bg-mesh-bg px-3 font-mono text-sm text-mesh-text placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none disabled:opacity-50"
          />
        </label>

        <div className="flex gap-2.5 rounded-md border border-mesh-accent/40 bg-mesh-accent/10 p-3 text-sm text-mesh-text">
          <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
          <p>
            {kind === "fix" ? (
              <>
                Applies immediately. Unless you press <b>Confirm</b> within <b>{minutes} min</b>, the node&apos;s previous radio
                settings are written back, even if this page is closed. One change at a time across all modules.
              </>
            ) : (
              "Runs once, nothing to confirm. One action at a time; refused inside the quiet window and while other nodes are degraded."
            )}
          </p>
        </div>

        {error && (
          <p role="alert" data-testid="mesh-action-error" className="text-sm text-mesh-bad">
            {error}
          </p>
        )}

        <DialogFooter>
          <Button variant="outline" onClick={() => close(false)}>
            Cancel
          </Button>
          <Button
            data-testid="mesh-action-submit"
            variant={kind === "reboot" ? "destructive" : "default"}
            disabled={!matches || blocked !== null || sending}
            onClick={run}
          >
            {sending && <Loader2 className="mr-1.5 h-4 w-4 animate-spin" />}
            {kind === "fix" ? "Apply fix" : "Reboot"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
