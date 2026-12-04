"use client";

import { Badge } from "@/components/ui/badge";
import type {
  CaddyHealth,
  CaddyOverviewHost,
  CaddyProxyHost,
  CaddyServedBy,
} from "@/lib/types";

const GOOD = "border-[#4ade80]/30 text-[#4ade80]";
const WARN = "border-[#fbbf24]/40 text-[#fbbf24]";
const BAD = "border-[#fb7185]/40 text-[#fb7185]";
const MUTED = "border-mesh-border-strong text-mesh-text-mute";

export type HealthState = "up" | "down" | "unknown";
export type CertState = "ok" | "expiring" | "expired" | "error" | "none";

export function healthState(h: CaddyHealth | null | undefined): HealthState {
  if (!h) return "unknown";
  return h.reachable ? "up" : "down";
}

export function certState(o: CaddyOverviewHost | undefined, host: CaddyProxyHost): CertState {
  if (!host.tls_enabled || !o?.cert) return "none";
  return o.cert.status;
}

export function HealthCell({ health }: { health: CaddyHealth | null | undefined }) {
  const s = healthState(health);
  const dot = s === "up" ? "bg-[#4ade80]" : s === "down" ? "bg-[#fb7185]" : "bg-mesh-text-mute";
  return (
    <span
      className="inline-flex items-center gap-1.5 text-xs"
      data-testid="health-cell"
      data-state={s}
      title={health ? `${health.error ?? "reachable"} · checked ${health.checked_at}` : "not checked yet"}
    >
      <span className={`h-2 w-2 rounded-full ${dot}`} />
      {s === "up" ? (
        <span className="tabular-nums text-mesh-text">{health?.latency_ms ?? 0} ms</span>
      ) : s === "down" ? (
        <span className="text-[#fb7185]">down</span>
      ) : (
        <span className="text-mesh-text-mute">—</span>
      )}
    </span>
  );
}

export function CertCell({ o, host }: { o: CaddyOverviewHost | undefined; host: CaddyProxyHost }) {
  const s = certState(o, host);
  if (s === "none") {
    return <span className="text-xs text-mesh-text-mute">{host.tls_enabled ? "not probed" : "HTTP"}</span>;
  }
  const cert = o!.cert!;
  const cn = (cert.issuer ?? "").split(",").map((p) => p.trim()).find((p) => p.startsWith("CN="));
  const tone = s === "ok" ? GOOD : s === "expiring" ? WARN : BAD;
  const text =
    s === "error" ? "error" : s === "expired" ? "expired" : `${cert.days_remaining ?? 0}d`;
  return (
    <span className="inline-flex items-center gap-1.5 text-xs" data-testid="cert-cell" data-state={s}>
      <Badge variant="outline" className={`px-1.5 py-0 text-[10px] ${tone}`} title={cert.error ?? cert.issuer ?? ""}>
        {text}
      </Badge>
      <span className="text-mesh-text-dim">{cn ? cn.slice(3) : ""}</span>
    </span>
  );
}

const SERVED_LABEL: Record<CaddyServedBy["state"], string> = {
  caddy: "Caddy",
  npm: "NPM",
  other: "other",
  unresolved: "no DNS",
};

/**
 * Where users reach the name today, plus whether Caddy is ready to take it
 * (last check through the Caddy host / lane).
 */
export function ServedByCell({ o, host }: { o: CaddyOverviewHost | undefined; host: CaddyProxyHost }) {
  const served = o?.served_by;
  const check = o?.last_check;
  const tone =
    served?.state === "caddy" ? GOOD : served?.state === "npm" ? "border-mesh-primary/40 text-mesh-primary" : MUTED;
  let lane: { text: string; tone: string; title: string } | null = null;
  if (check) {
    lane = check.caddy_ready
      ? { text: "Caddy ready", tone: GOOD, title: `checked ${check.checked_at}` }
      : { text: "Caddy not ready", tone: BAD, title: check.via_caddy?.error ?? check.via_caddy_cert?.error ?? `checked ${check.checked_at}` };
  } else if (host.enabled) {
    lane = { text: "unchecked", tone: MUTED, title: o?.lane_name ? `lane ${o.lane_name}` : "" };
  }
  return (
    <span className="inline-flex flex-wrap items-center gap-1" data-testid="served-cell" data-state={served?.state ?? "unknown"}>
      <Badge variant="outline" className={`px-1.5 py-0 text-[10px] ${tone}`} title={served?.ips.join(", ")}>
        {served ? SERVED_LABEL[served.state] : "—"}
      </Badge>
      {lane && (
        <Badge variant="outline" data-testid="cutover-state" className={`px-1.5 py-0 text-[10px] ${lane.tone}`} title={lane.title}>
          {lane.text}
        </Badge>
      )}
    </span>
  );
}

export function HostBadges({ host }: { host: CaddyProxyHost }) {
  const paths = host.path_routes.length;
  const aliases = host.aliases.length;
  const cls = "px-1.5 py-0 text-[10px]";
  return (
    <span className="inline-flex flex-wrap gap-0.5 align-middle">
      {aliases > 0 && (
        <Badge variant="outline" data-testid="badge-aliases" className={cls} title={host.aliases.join(", ")}>
          {aliases === 1 ? "+1 alias" : `+${aliases} aliases`}
        </Badge>
      )}
      {paths > 0 && (
        <Badge variant="outline" data-testid="badge-paths" className={cls}>
          {paths === 1 ? "1 path" : `${paths} paths`}
        </Badge>
      )}
      {host.fallback_upstream && (
        <Badge variant="outline" data-testid="badge-fallback" className={cls}>
          fallback
        </Badge>
      )}
      {host.hsts && (
        <Badge variant="outline" data-testid="badge-hsts" className={cls}>
          HSTS
        </Badge>
      )}
      {host.access_list_id && (
        <Badge variant="outline" data-testid="badge-access" className={cls}>
          access list
        </Badge>
      )}
      {host.forward_scheme === "https" && host.upstream_tls_insecure && (
        <Badge variant="outline" data-testid="badge-insecure-upstream" className={cls}>
          insecure upstream
        </Badge>
      )}
      {host.kind === "redirect" && (
        <Badge variant="outline" data-testid="badge-redirect" className={cls}>
          redirect
        </Badge>
      )}
      {host.source === "npm-import" && (
        <Badge variant="outline" data-testid="badge-source-npm" className={cls}>
          NPM
        </Badge>
      )}
      {host.needs_review && (
        <Badge variant="outline" data-testid="badge-needs-review" className={`${cls} ${WARN}`}>
          needs review
        </Badge>
      )}
      {host.tags
        .filter((t) => t !== "npm")
        .map((t) => (
          <Badge key={t} variant="outline" data-testid="badge-tag" className={`${cls} ${MUTED}`}>
            #{t}
          </Badge>
        ))}
    </span>
  );
}
