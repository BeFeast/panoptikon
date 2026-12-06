/**
 * Shared helpers of the Wi-Fi pages (Xiaomi mesh): node names, radio rows,
 * drift text and the login budget arithmetic. Pure functions only.
 */
import type { MeshDriftItem, MeshManageState, MeshManagedNode, MeshRadioActual, MeshRadioTarget } from "@/lib/types";

export type RadioField = keyof MeshRadioTarget;

export const RADIO_ROWS: [RadioField, string][] = [
  ["band5_on", "5 GHz radio"],
  ["band5_bandwidth", "5 GHz width"],
  ["band5_channel", "5 GHz channel"],
  ["band5_txpwr", "5 GHz TX power"],
  ["band24_on", "2.4 GHz radio"],
];

const FIELD_LABEL: Record<string, string> = {
  ...Object.fromEntries(RADIO_ROWS),
  backhaul: "Backhaul",
  mlo: "MLO (primary)",
  satellites: "Satellites",
};

export function driftLabel(field: string): string {
  return FIELD_LABEL[field] ?? field.replace(/_/g, " ");
}

/** "160" → "160 MHz", true → "on". */
export function radioValue(field: string, v: string | boolean | null | undefined): string {
  if (v === null || v === undefined || v === "") return "—";
  if (typeof v === "boolean") return v ? "on" : "off";
  if (field === "band5_bandwidth" && /^\d+$/.test(v)) return `${v} MHz`;
  if (field === "band5_channel" && v === "0") return "auto";
  return v;
}

export function observed(n: MeshManagedNode, field: RadioField): string | boolean | null {
  const r: MeshRadioActual | null = n.radio;
  return r ? r[field] : null;
}

/** ".53" for IPv4, the address otherwise. */
export function shortIp(ip: string): string {
  const m = /^\d+\.\d+\.\d+\.(\d+)$/.exec(ip);
  return m ? `.${m[1]}` : ip;
}

/** Operator place label, else the name in the Xiaomi UI, else the role. */
export function nodeTitle(n: MeshManagedNode, labels: Record<string, string>): string {
  return labels[n.ip]?.trim() || n.name?.trim() || (n.is_primary ? "Primary" : "Satellite");
}

/** Word the operator types to confirm an action on this node. */
export function confirmWord(n: MeshManagedNode, labels: Record<string, string>): string {
  const label = labels[n.ip]?.trim();
  return label && label.length <= 24 ? label : n.ip;
}

/** Shown wherever Fix or Reboot is disabled by the server build. */
export const WRITES_DISABLED_NOTE = "AP writes are disabled in this build.";

/** The server build refuses Fix and Reboot (PANOPTIKON_MESH_WRITES_EXPERIMENTAL unset). */
export function writesOff(state: MeshManageState): boolean {
  return state.writes_enabled === false;
}

export function fixableDrift(n: MeshManagedNode): MeshDriftItem[] {
  return n.ignored ? [] : n.drift.filter((d) => d.fixable);
}

const WRITE_BAND: Record<string, string> = { "5g": "5 GHz", "24g": "2.4 GHz" };
const WRITE_FIELD: Record<string, string> = { on: "radio", channel: "channel", bandwidth: "width", txpwr: "TX power" };

/** Every field a Fix of this node writes, as ChangeFieldsTable rows. */
export function fixPlanRows(n: MeshManagedNode, host: string) {
  return (n.fix_plan ?? []).map((w) => {
    const value = (v: string) =>
      w.field === "bandwidth" && /^\d+$/.test(v) ? `${v} MHz` : w.field === "channel" && v === "0" ? "auto" : v;
    return {
      host,
      field: `${WRITE_BAND[w.band] ?? w.band} ${WRITE_FIELD[w.field] ?? w.field}`,
      before: value(w.before),
      after: value(w.after),
    };
  });
}

export type NodeHealth = "ok" | "drift" | "pending" | "down" | "unknown";

export function nodeHealth(n: MeshManagedNode, pendingIps: string[]): NodeHealth {
  if (pendingIps.includes(n.ip)) return "pending";
  if (n.class === "unknown") return "unknown";
  if (!n.api_ok || n.class === "dead" || n.class === "alive") return "down";
  if (n.drift.length > 0) return "drift";
  return "ok";
}

/** Nodes the pending mesh change touches. */
export function pendingMeshIps(state: MeshManageState | null): string[] {
  const c = state?.pending_change;
  return c && c.module === "mesh" ? c.host_ids : [];
}

export interface BudgetCheck {
  /** Logins left today. */
  left: number;
  need: number;
  enough: boolean;
}

export function budgetCheck(n: MeshManagedNode, need: number): BudgetCheck {
  const left = n.login_budget.remaining;
  return { left, need, enough: left >= need };
}

export function formatUptime(s: number | null): string {
  if (s === null || !Number.isFinite(s)) return "—";
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

export function formatClock(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
}

/** "5 GHz 160 MHz · ch 40 · 2.4 GHz on". */
export function radioSummary(r: MeshRadioTarget | MeshRadioActual | null): string {
  if (!r) return "not read";
  const five =
    r.band5_on === false
      ? "5 GHz off"
      : `5 GHz ${radioValue("band5_bandwidth", r.band5_bandwidth)} · ch ${radioValue("band5_channel", r.band5_channel)}`;
  const two = r.band24_on === null ? "2.4 GHz ?" : `2.4 GHz ${r.band24_on ? "on" : "off"}`;
  return `${five} · ${two}`;
}
