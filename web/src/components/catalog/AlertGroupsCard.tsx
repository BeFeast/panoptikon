"use client";

import { useState } from "react";
import Link from "next/link";
import useSWR from "swr";
import { Skeleton } from "@/components/ui/skeleton";
import { apiGet } from "@/lib/api";
import { cn } from "@/lib/utils";

export interface AlertGroup {
  key: string;
  type: string;
  device_id: string | null;
  device_name: string | null;
  agent_id: string | null;
  severity: "CRITICAL" | "WARNING" | "INFO" | string;
  /** The group had problems, and all of them are over. */
  solved?: boolean;
  count: number;
  unread: number;
  first_at: string;
  last_at: string;
  latest_id: string;
  latest_message: string;
}

export interface AlertGroupsResponse {
  total: number;
  groups: AlertGroup[];
}

export const fetchAlertGroups = (status: "active" | "all" = "active") =>
  apiGet<AlertGroupsResponse>(`/api/v1/alerts/groups?status=${status}`);

const SEV: Record<string, string> = {
  CRITICAL: "border-status-offline/40 bg-status-offline/15 text-status-offline",
  WARNING: "border-status-warning/40 bg-status-warning/15 text-status-warning",
  INFO: "border-mesh-accent/40 bg-mesh-accent/10 text-mesh-accent",
  SOLVED: "border-status-online/40 bg-status-online/15 text-status-online",
};

const TYPE_LABELS: Record<string, string> = {
  device_offline: "Device offline",
  device_online: "Device online",
  new_device: "New device",
  agent_offline: "Agent offline",
  high_bandwidth: "High bandwidth",
  certificate_expiring: "Certificate expiring",
};

function when(iso: string): string {
  const d = new Date(iso.includes("T") || iso.endsWith("Z") ? iso : `${iso.replace(" ", "T")}Z`);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString(undefined, { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
}

const COLLAPSED = 8;

/**
 * Alerts nobody has acknowledged, folded by type and device (server side, `/alerts/groups`):
 * "N alerts → M groups", one row per problem instead of one per event.
 */
export function AlertGroupsCard({ revision = 0 }: { revision?: number }) {
  const [all, setAll] = useState(false);
  const { data, isLoading, error } = useSWR(["/api/v1/alerts/groups", revision], () => fetchAlertGroups("active"), { refreshInterval: 30_000 });
  const groups = data?.groups ?? [];
  const shown = all ? groups : groups.slice(0, COLLAPSED);

  return (
    <section className="mesh-card" style={{ padding: 0 }} data-testid="alert-groups">
      <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border px-[14px] py-[10px]">
        <h3 className="t-h3" style={{ margin: 0 }}>
          Grouped
        </h3>
        <span className="font-mono text-[11px] text-mesh-text-mute" data-testid="alert-groups-summary">
          {data ? `${data.total} alert${data.total === 1 ? "" : "s"} not acknowledged → ${groups.length} group${groups.length === 1 ? "" : "s"} by type and device` : "· by type and device"}
        </span>
      </div>
      {isLoading ? (
        <div className="grid gap-2 p-3">
          <Skeleton className="h-6 w-full" />
          <Skeleton className="h-6 w-full" />
        </div>
      ) : error ? (
        <p className="px-[14px] py-3 text-sm text-mesh-text-mute">Grouping is unavailable right now.</p>
      ) : groups.length === 0 ? (
        <p className="px-[14px] py-3 text-sm text-mesh-text-mute">Nothing to group.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-[13px]">
            <thead>
              <tr className="text-left font-mono text-[10.5px] uppercase tracking-[0.1em] text-mesh-text-mute">
                <th className="px-3 py-2">Severity</th>
                <th className="px-3 py-2">Problem</th>
                <th className="px-3 py-2">Device</th>
                <th className="px-3 py-2 text-right">Events</th>
                <th className="px-3 py-2">Last</th>
              </tr>
            </thead>
            <tbody>
              {shown.map((g) => {
                const severity = g.solved ? "SOLVED" : g.severity;
                return (
                <tr key={g.key} className="border-t border-mesh-border" data-testid="alert-group" data-type={g.type} data-count={g.count}>
                  <td className="px-3 py-2">
                    <span className={cn("inline-flex rounded border px-1.5 py-0.5 font-mono text-[11px] font-semibold", SEV[severity] ?? SEV.INFO)}>
                      {severity.toLowerCase()}
                    </span>
                  </td>
                  <td className="px-3 py-2">
                    <div className="font-semibold text-mesh-text">{TYPE_LABELS[g.type] ?? g.type.replace(/_/g, " ")}</div>
                    <div className="max-w-[420px] truncate text-xs text-mesh-text-mute" title={g.latest_message}>
                      {g.latest_message}
                    </div>
                  </td>
                  <td className="px-3 py-2">
                    {g.device_id ? (
                      <Link href={`/network/devices/detail/?id=${encodeURIComponent(g.device_id)}&tab=alerts`} className="text-mesh-accent hover:underline">
                        {g.device_name ?? "device"}
                      </Link>
                    ) : (
                      <span className="text-mesh-text-mute">{g.agent_id ? "agent" : "—"}</span>
                    )}
                  </td>
                  <td className="px-3 py-2 text-right font-mono" data-testid="alert-group-count">
                    {g.count}
                    {g.unread > 0 && g.unread < g.count && <span className="text-mesh-text-mute"> ({g.unread} unread)</span>}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2 text-mesh-text-dim">{when(g.last_at)}</td>
                </tr>
                );
              })}
            </tbody>
          </table>
          {groups.length > COLLAPSED && (
            <button type="button" className="w-full border-t border-mesh-border px-3 py-2 text-xs text-mesh-accent hover:underline" onClick={() => setAll((v) => !v)}>
              {all ? "Show fewer" : `Show all ${groups.length} groups`}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
