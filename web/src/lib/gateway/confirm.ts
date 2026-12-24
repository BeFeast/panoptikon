/**
 * What the operator has to know before confirming a Gateway change
 * (docs/ADR-gateway-commit-confirm.md §9.5), independent of React.
 *
 * Every wire field here is optional. The Gateway API that ships today sends
 * none of them: the affected resources are then derived from `state_diff`,
 * and the remaining items read "not reported" instead of a guess. An absent
 * field never blocks Confirm; a reported one that is not satisfied does.
 */
import { restoreFailed, stillApplying, type Change } from "../changes";

// ─── Wire fields ───────────────────────────────────────────────────────

export type EvidenceType = "local" | "operator_signed" | "operator" | "health_policy";
type CheckResult = "pass" | "fail" | "unknown";

/**
 * Optional additions to the change resource. `affected`, `remaining_ms`,
 * `required_evidence`, `management_touched`, `external_effects`, `risk`,
 * `phase`, `checks` and `reason` are named by the ADRs (#884 §14.5, #836
 * §14). The ADRs leave the item shapes of `external_effects` and `checks`
 * open and name no field for the state of the path evidence or approval, so
 * `path_evidence` and `approval` are provisional until Core exposes them.
 */
export interface GatewayConfirmFields {
  remaining_ms?: number | null;
  affected?: (string | { resource: string; disruption?: string; summary?: string })[];
  management_touched?: boolean;
  external_effects?: (string | { summary?: string; message?: string; code?: string })[];
  risk?: string;
  phase?: string;
  reason?: string | null;
  required_evidence?: string[];
  checks?: { name: string; before?: CheckResult; after?: CheckResult; detail?: string }[];
  path_evidence?: { state: string; path?: string; required_path?: string; detail?: string } | null;
  approval?: { status: string; type?: string; actor?: string; key_id?: string } | null;
}

// ─── View model ────────────────────────────────────────────────────────

export interface AffectedSurface {
  /** `dns`, `dhcp`, `nat`, … */
  surface: string;
  label: string;
  /** Concrete resources: "TCP 443 on WAN". */
  items: string[];
  disruption: string | null;
}

export interface GatewayConfirmInfo {
  affected: AffectedSurface[];
  /** null = the Gateway does not report it. */
  managementTouched: boolean | null;
  externalEffects: string[] | null;
  risk: string | null;
  phase: string | null;
  requiredEvidence: string[] | null;
  checks: { name: string; before: CheckResult; after: CheckResult; detail?: string; regression: boolean }[];
  path: { state: string; path?: string; requiredPath?: string; detail?: string } | null;
  approval: { accepted: boolean; type?: string; actor?: string; keyId?: string } | null;
  /** Who submitted the change. */
  actor: string | null;
  /** Started on the device: the API refuses remote decisions (409 `local_transaction`). */
  localOnly: boolean;
}

const SURFACES: Record<string, string> = {
  dns: "DNS",
  dhcp: "DHCP",
  nat: "NAT",
  firewall: "Firewall",
  wan: "WAN",
  route: "Routes",
  routes: "Routes",
  routing: "Routes",
  lan: "LAN",
  interface: "Interfaces",
  interfaces: "Interfaces",
  vpn: "VPN",
  ddns: "Dynamic DNS",
  ntp: "NTP",
  system: "System",
};

// The firewall capability has two halves (`firewall.filter`, `firewall.nat`).
const surfaceOf = (resource: string) => (resource === "firewall.nat" ? "nat" : resource.split(/[.[]/, 1)[0].toLowerCase());
const surfaceLabel = (surface: string) => SURFACES[surface] ?? surface.replace(/_/g, " ");

const LISTS: Record<string, string> = {
  "dns.host_overrides": "Host override",
  "dns.zones": "Zone",
  "dhcp.reservations": "Reservation",
};

/** `nat.port_forwards[tcp 443].target` → "TCP 443 on WAN". */
function itemOf(path: string): string {
  const m = /^([a-z_]+\.[a-z_]+)\[([^\]]+)\]/.exec(path);
  if (m) {
    if (m[1] === "nat.port_forwards") return `${m[2].replace(/^[a-z/]+/, (p) => p.toUpperCase())} on WAN`;
    return `${LISTS[m[1]] ?? m[1].split(".")[1].replace(/_/g, " ")} ${m[2]}`;
  }
  const keyed = /^[a-z_]+\[([^\]]+)\]/.exec(path);
  if (keyed) return keyed[1];
  return path.split(".").slice(1).join(" ").replace(/_/g, " ");
}

/** Affected surfaces named by a Gateway `state_diff` (`+ dns.host_overrides[x].host: y`). */
export function affectedFromDiff(diff: string | null | undefined): AffectedSurface[] {
  const out = new Map<string, AffectedSurface>();
  for (const line of (diff ?? "").split("\n")) {
    const m = /^[+~-] ([a-z_]+(?:\.[a-z_]+)*(?:\[[^\]]+\])?)/.exec(line);
    if (!m) continue;
    // `- dhcp.reservations: []` only says that the list was empty before.
    if (/: \[\]$/.test(line)) continue;
    const surface = surfaceOf(m[1]);
    const entry = out.get(surface) ?? { surface, label: surfaceLabel(surface), items: [], disruption: null };
    const item = itemOf(m[1]);
    if (item && !entry.items.includes(item)) entry.items.push(item);
    out.set(surface, entry);
  }
  return Array.from(out.values());
}

const DISRUPTION_RANK = ["none", "sessions", "link"];

function reportedAffected(list: NonNullable<GatewayConfirmFields["affected"]>, derived: AffectedSurface[]): AffectedSurface[] {
  const out = new Map<string, AffectedSurface>();
  for (const raw of list) {
    const a = typeof raw === "string" ? { resource: raw } : raw;
    if (!a || typeof a.resource !== "string") continue;
    const surface = surfaceOf(a.resource);
    const entry = out.get(surface) ?? { surface, label: surfaceLabel(surface), items: [], disruption: null };
    if (a.summary && !entry.items.includes(a.summary)) entry.items.push(a.summary);
    if (a.disruption && DISRUPTION_RANK.indexOf(a.disruption) >= DISRUPTION_RANK.indexOf(entry.disruption ?? "")) {
      entry.disruption = a.disruption;
    }
    out.set(surface, entry);
  }
  // A bare capability id says little: name the entries from the diff.
  for (const entry of Array.from(out.values())) {
    if (entry.items.length === 0) entry.items = derived.find((d) => d.surface === entry.surface)?.items ?? [];
  }
  return Array.from(out.values());
}

export function confirmInfo(
  c: GatewayConfirmFields & { state_diff?: string; actor?: string | null; decision_scope?: string },
): GatewayConfirmInfo {
  const derived = affectedFromDiff(c.state_diff);
  return {
    affected: Array.isArray(c.affected) ? reportedAffected(c.affected, derived) : derived,
    managementTouched: typeof c.management_touched === "boolean" ? c.management_touched : null,
    externalEffects: Array.isArray(c.external_effects)
      ? c.external_effects.map((e) => (typeof e === "string" ? e : e.summary ?? e.message ?? e.code ?? "Unnamed effect"))
      : null,
    risk: c.risk ?? null,
    phase: c.phase ?? null,
    requiredEvidence: Array.isArray(c.required_evidence) ? c.required_evidence : null,
    checks: Array.isArray(c.checks)
      ? c.checks.map((k) => {
          const before = k.before ?? "unknown";
          const after = k.after ?? "unknown";
          return { name: k.name, before, after, detail: k.detail, regression: before === "pass" && after === "fail" };
        })
      : [],
    path: c.path_evidence
      ? {
          state: c.path_evidence.state,
          path: c.path_evidence.path,
          requiredPath: c.path_evidence.required_path,
          detail: c.path_evidence.detail,
        }
      : null,
    approval: c.approval
      ? { accepted: c.approval.status === "accepted", type: c.approval.type, actor: c.approval.actor, keyId: c.approval.key_id }
      : null,
    actor: c.actor ?? null,
    localOnly: c.decision_scope === "local",
  };
}

/** "DNS (Host override nas.home.test), NAT (TCP 443 on WAN)" */
export function affectedText(affected: AffectedSurface[]): string {
  return affected.map((a) => (a.items.length ? `${a.label} (${a.items.join(", ")})` : a.label)).join(", ");
}

export const DISRUPTION_LABELS: Record<string, string> = {
  none: "no disruption",
  sessions: "sessions drop",
  link: "link restarts",
};

export const EVIDENCE_LABELS: Record<string, string> = {
  local: "confirm on the device console",
  operator_signed: "signed operator approval",
  operator: "operator confirm in this UI",
  health_policy: "device health policy",
};

// ─── May this change be confirmed now? ─────────────────────────────────

export type ReachState = "verified" | "reconnecting" | "lost" | "second_path" | "console" | "unreported";

export interface ConfirmGate {
  canConfirm: boolean;
  /** Why Confirm is disabled, in the operator's words. Empty when it can succeed. */
  missing: string[];
  /** null while there is nothing to reach yet (still applying, or not a Gateway change). */
  reach: { state: ReachState; text: string } | null;
}

const CONSOLE_HINT = "Use the device's out-of-band console.";
const CONSOLE_MISSING = "Access through the device console";

function reachOf(info: GatewayConfirmInfo | undefined, contactLost: boolean): ConfirmGate["reach"] {
  if (contactLost) {
    return {
      state: "lost",
      text: `No contact with the Gateway. Reconnecting to verify reachability… Unless confirmed, the device reverts by itself when the window ends. If it stays unreachable: ${CONSOLE_HINT.toLowerCase()}`,
    };
  }
  if (info?.localOnly) {
    return {
      state: "console",
      text: "This change was started on the device and can only be decided there. Confirm it or roll it back on the device's local console.",
    };
  }
  const p = info?.path;
  const detail = p?.detail ? ` ${p.detail}` : "";
  if (!p) {
    if (info?.managementTouched) {
      return { state: "second_path", text: `This change touches a management path and no independent path is verified. ${CONSOLE_HINT}` };
    }
    return { state: "unreported", text: "This Gateway does not report a reachability check. Check access from a LAN client." };
  }
  switch (p.state) {
    case "verified":
      return { state: "verified", text: `Reachable after the apply${p.path ? ` through ${p.path}` : ""}.${detail}` };
    case "console_required":
      return { state: "console", text: `Out-of-band console recovery required. ${CONSOLE_HINT}${detail}` };
    case "insufficient":
      return {
        state: "second_path",
        text: `${p.path ? `The path ${p.path} is` : "The path in use is"} part of this change. Reconnect through ${p.requiredPath ?? "a management path that the change does not touch"}.${detail}`,
      };
    default:
      // `reconnecting`, or a state this UI does not know: not verified.
      return { state: "reconnecting", text: `Reconnecting to verify reachability…${detail}` };
  }
}

export function confirmGate(change: Change, remainingMs: number | null, contactLost = false): ConfirmGate {
  // A failed restore can always be confirmed (keeps the current settings),
  // even when its apply never finished.
  if (restoreFailed(change)) return { canConfirm: true, missing: [], reach: null };
  const info = change.gateway;
  const missing: string[] = [];
  const reverting = info?.phase === "reverting";
  const applying = stillApplying(change) || !change.deadline || info?.phase === "applying";
  if (reverting) missing.push("The device is reverting this change");
  else if (applying) missing.push("Confirm opens once the apply finishes");
  else if (remainingMs === 0) missing.push("The window closed; waiting for the device");
  if (change.module !== "gateway") return { canConfirm: missing.length === 0, missing, reach: null };

  const reach = contactLost || !(applying || reverting) ? reachOf(info, contactLost) : null;
  if (reach && reach.state !== "verified" && reach.state !== "unreported") {
    missing.push(
      { lost: "Contact with the Gateway", reconnecting: "A new connection after the apply", second_path: "A management path that the change does not touch", console: CONSOLE_MISSING }[reach.state],
    );
  }
  // The local console is the only approval; nothing else can be missing.
  if (info?.localOnly) {
    const local = "A decision on the device's local console";
    return { canConfirm: false, missing: [...missing.filter((m) => m !== CONSOLE_MISSING), local], reach };
  }
  const required = info?.requiredEvidence;
  const accepted = info?.approval?.accepted === true;
  // The click on Confirm is itself the `operator` evidence.
  if (!applying && !reverting && !accepted && required?.length && !required.includes("operator")) {
    missing.push(`Approval: ${required.map((e) => EVIDENCE_LABELS[e] ?? e.replace(/_/g, " ")).join(" or ")}`);
  }
  return { canConfirm: missing.length === 0, missing, reach };
}
