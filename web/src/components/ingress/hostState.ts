/**
 * Derived per-host state for the Ingress host list: lane verdict, health,
 * TLS subject and zone. Pure functions over the host row and the overview
 * row (`GET /caddy/overview`).
 */
import type { CaddyOverviewHost, CaddyProxyHost } from "@/lib/types";

export type Verdict = "pass" | "fail" | "broken" | "disabled" | "unchecked";

export const VERDICT_LABEL: Record<Verdict, string> = {
  pass: "PASS",
  fail: "FAIL",
  broken: "broken on NPM too",
  disabled: "disabled",
  unchecked: "not checked",
};

/**
 * - broken: the upstream does not accept connections, so neither NPM nor
 *   Caddy can serve the name;
 * - pass / fail: the last check through Caddy (host or verification lane);
 * - unchecked: enabled, no check yet.
 */
export function laneVerdict(h: CaddyProxyHost, o: CaddyOverviewHost | undefined): Verdict {
  if (!h.enabled) return "disabled";
  const check = o?.last_check;
  const upstream = check?.upstream ?? o?.health ?? null;
  if (h.kind !== "redirect" && upstream && !upstream.reachable) return "broken";
  if (check) return check.caddy_ready || check.lane?.ok ? "pass" : "fail";
  return "unchecked";
}

/** Upstream down, by the periodic TCP check (enabled hosts only). */
export function upstreamDown(h: CaddyProxyHost, o: CaddyOverviewHost | undefined): boolean {
  if (h.kind === "redirect") return false;
  const up = o?.last_check?.upstream ?? o?.health;
  return !!up && !up.reachable;
}

const PRIVATE_TLDS = ["ok", "lan", "local", "home", "internal", "main", "nas", "mox", "localhost"];

export function isPrivateName(name: string): boolean {
  const tld = name.split(".").pop() ?? "";
  return PRIVATE_TLDS.includes(tld);
}

/** Registrable zone of a name ("a.b.example.com" → "example.com"). */
export function zoneOf(name: string): string {
  const parts = name.toLowerCase().split(".").filter(Boolean);
  if (parts.length <= 2) return parts.join(".");
  const twoLevel = ["co.uk", "org.uk", "ac.uk", "com.au", "co.il", "org.il"];
  const last2 = parts.slice(-2).join(".");
  return twoLevel.includes(last2) ? parts.slice(-3).join(".") : last2;
}

/** The wildcard certificate subject Caddy uses for a name. */
export function tlsSubject(name: string): string {
  const zone = zoneOf(name);
  return name === zone ? zone : `*.${name.split(".").slice(1).join(".")}`;
}

export function upstreamUrl(h: CaddyProxyHost): string {
  if (h.kind === "redirect") return h.redirect_to ?? "";
  const host = h.forward_host.includes(":") ? `[${h.forward_host}]` : h.forward_host;
  return `${h.forward_scheme}://${host}:${h.forward_port}`;
}

export function formatDay(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleDateString("en-GB", { day: "2-digit", month: "short", year: "numeric" });
}

export function formatTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}
