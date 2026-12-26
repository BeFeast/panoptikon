import type { Alert } from "@/lib/types";

/** What an alert is now: an open one has its severity. */
export type SevKey = "critical" | "warning" | "info" | "solved" | "acknowledged";

export function sevFromAlert(alert: Alert): SevKey {
  if (alert.acknowledged_at) return "acknowledged";
  if (alert.resolved_at) return "solved";
  switch (alert.severity) {
    case "CRITICAL":
      return "critical";
    case "WARNING":
      return "warning";
    default:
      return "info";
  }
}
