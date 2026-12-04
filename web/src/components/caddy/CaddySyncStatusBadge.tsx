"use client";

import { Badge } from "@/components/ui/badge";
import type { CaddyStatus } from "@/lib/types";

export type CaddySyncLabel = "Unmanaged" | "Synced" | "Sync failed" | "Locked out";

/** One of four states, derived only from the status endpoint. */
export function caddySyncLabel(status: CaddyStatus): CaddySyncLabel {
  if (!status.managed) return "Unmanaged";
  if (status.last_sync_locked_out) return "Locked out";
  if (status.last_sync_ok === false) return "Sync failed";
  return "Synced";
}

const TONE: Record<CaddySyncLabel, string> = {
  Unmanaged: "border-mesh-border-strong text-mesh-text-mute",
  Synced: "border-[#4ade80]/30 text-[#4ade80]",
  "Sync failed": "border-[#fbbf24]/40 text-[#fbbf24]",
  "Locked out": "border-[#fb7185]/40 text-[#fb7185]",
};

export function CaddySyncStatusBadge({ status }: { status: CaddyStatus }) {
  const label = caddySyncLabel(status);
  const title = [
    status.last_sync_at ? `Last push ${status.last_sync_at}` : "No push yet",
    status.last_sync_route_count != null
      ? `${status.last_sync_route_count} routes`
      : null,
    status.last_sync_error,
    status.gate_change_pending
      ? "Admin gate settings changed — confirm the next sync"
      : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Badge
      variant="outline"
      data-testid="caddy-sync-status"
      title={title}
      className={TONE[label]}
    >
      {label}
    </Badge>
  );
}
