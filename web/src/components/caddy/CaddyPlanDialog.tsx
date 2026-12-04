"use client";

import { useEffect, useState } from "react";
import { AlertTriangle, Loader2, UploadCloud } from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { toast } from "sonner";
import { fetchCaddyPlan, syncCaddyConfig } from "@/lib/api";
import type { CaddyPlan } from "@/lib/types";
import { DiffView } from "./DiffView";

/**
 * "Review & push": shows exactly what a push changes (generated config vs
 * what Caddy runs now), then loads it atomically with POST /load.
 */
export function CaddyPlanDialog({
  open,
  onOpenChange,
  onPushed,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPushed: () => void;
}) {
  const [plan, setPlan] = useState<CaddyPlan | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pushing, setPushing] = useState(false);
  const [showFull, setShowFull] = useState(false);

  useEffect(() => {
    if (!open) return;
    setPlan(null);
    setError(null);
    setShowFull(false);
    fetchCaddyPlan()
      .then(setPlan)
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [open]);

  const changes = plan?.changes;
  const risky =
    !!changes &&
    (changes.gate_changed || changes.admin_changed || changes.removed_hosts.length > 0);
  const blocked = !plan || !!plan.config_error || !!plan.live_error;

  async function push() {
    setPushing(true);
    try {
      const r = await syncCaddyConfig({ confirm: true });
      if (r.skipped) {
        toast.info("Sync skipped: Caddy is unmanaged");
      } else if (r.ok) {
        toast.success(`Caddy config synced (${r.route_count} routes)`);
        onOpenChange(false);
      } else if (r.locked_out) {
        toast.error(
          `Caddy loaded the config but the admin gate is unreachable: ${r.error}`,
        );
      } else {
        toast.error(`Caddy sync failed: ${r.error}`);
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Caddy sync failed");
    } finally {
      setPushing(false);
      onPushed();
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="sm:max-w-3xl"
        data-testid="caddy-plan-dialog"
      >
        <DialogHeader>
          <DialogTitle className="text-white">Review changes before push</DialogTitle>
          <DialogDescription>
            Generated config vs what Caddy runs now. The push replaces the whole
            config atomically; if Caddy rejects it, the current config stays.
          </DialogDescription>
        </DialogHeader>

        {!plan && !error && (
          <div className="space-y-2" data-testid="caddy-plan-skeleton">
            <Skeleton className="h-5 w-2/3 bg-mesh-surface-1" />
            <Skeleton className="h-40 w-full bg-mesh-surface-1" />
          </div>
        )}
        {error && <p className="text-sm text-[#fb7185]">{error}</p>}

        {plan && (
          <div className="space-y-3">
            {plan.config_error && (
              <p className="text-sm text-[#fb7185]" data-testid="caddy-plan-config-error">
                Config cannot be generated: {plan.config_error}
              </p>
            )}
            {plan.live_error && (
              <p className="text-sm text-[#fb7185]">
                Cannot read the live config: {plan.live_error}
              </p>
            )}
            {changes && (
              <div className="flex flex-wrap gap-2" data-testid="caddy-plan-summary">
                {changes.unchanged && (
                  <Badge variant="outline" className="text-mesh-text-dim">
                    No changes
                  </Badge>
                )}
                {changes.added_hosts.length > 0 && (
                  <Badge variant="outline" className="border-[#4ade80]/30 text-[#4ade80]">
                    +{changes.added_hosts.length} hosts
                  </Badge>
                )}
                {changes.changed_hosts.length > 0 && (
                  <Badge variant="outline" className="border-mesh-primary/40 text-mesh-primary">
                    ~{changes.changed_hosts.length} changed
                  </Badge>
                )}
                {changes.removed_hosts.length > 0 && (
                  <Badge variant="outline" className="border-[#fb7185]/40 text-[#fb7185]">
                    −{changes.removed_hosts.length} removed
                  </Badge>
                )}
                {changes.tls_changed && (
                  <Badge variant="outline" className="text-mesh-text-dim">
                    TLS policy changes
                  </Badge>
                )}
                {(changes.gate_changed || changes.admin_changed) && (
                  <Badge variant="outline" className="border-[#fbbf24]/40 text-[#fbbf24]">
                    Admin gate changes
                  </Badge>
                )}
              </div>
            )}
            {risky && (
              <div className="flex gap-2 rounded-md border border-[#fbbf24]/30 bg-[#fbbf24]/10 px-3 py-2 text-xs text-[#fbbf24]">
                <AlertTriangle className="h-4 w-4 shrink-0" />
                <span>
                  {changes?.removed_hosts.length
                    ? `Caddy stops serving: ${changes.removed_hosts.join(", ")}. `
                    : ""}
                  {changes?.gate_changed || changes?.admin_changed
                    ? "The admin gate changes: a wrong gate locks Panoptikon out of Caddy (recovery runs on the Caddy host). "
                    : ""}
                  Push only if this is intended.
                </span>
              </div>
            )}
            {plan.host_diffs.length > 0 && (
              <div className="space-y-2">
                {plan.host_diffs.slice(0, 20).map((h) => (
                  <details key={`${h.change}-${h.host}`} className="group">
                    <summary className="cursor-pointer text-xs text-mesh-text">
                      <span className="font-mono">{h.host}</span>{" "}
                      <span className="text-mesh-text-mute">({h.change})</span>
                    </summary>
                    <DiffView diff={h.diff} maxHeight="14rem" />
                  </details>
                ))}
                {plan.host_diffs.length > 20 && (
                  <p className="text-xs text-mesh-text-mute">
                    …and {plan.host_diffs.length - 20} more hosts (see full diff)
                  </p>
                )}
              </div>
            )}
            {plan.diff && (
              <div>
                <button
                  type="button"
                  className="text-xs text-mesh-primary hover:underline"
                  onClick={() => setShowFull((v) => !v)}
                >
                  {showFull ? "Hide full diff" : "Show full diff"}
                </button>
                {showFull && <DiffView diff={plan.diff} testId="caddy-plan-diff" />}
              </div>
            )}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-2">
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button onClick={push} disabled={blocked || pushing}>
            {pushing ? (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            ) : (
              <UploadCloud className="mr-1.5 h-3.5 w-3.5" />
            )}
            {risky ? "Push anyway" : "Push to Caddy"}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
