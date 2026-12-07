"use client";

import { ArrowRight, Info } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import type {
  CaddyAccessList,
  CaddyHostCheck,
  CaddyHostRevision,
  CaddyHttpProbe,
  CaddyOverview,
  CaddyOverviewHost,
  CaddyProxyHost,
  CaddyRouteView,
} from "@/lib/types";

const GOOD = "border-mesh-ok/40 text-mesh-ok";
const WARN = "border-mesh-warn/40 text-mesh-warn";
const MUTED = "border-mesh-border-strong text-mesh-text-mute";

export type Verdict = "PASS" | "FAIL" | "unchecked" | "disabled";

/** Lane verdict: does Caddy answer the name the way users need it (last check)? */
export function hostVerdict(host: CaddyProxyHost, check: CaddyHostCheck | null | undefined): Verdict {
  if (!host.enabled) return "disabled";
  if (!check) return "unchecked";
  return check.caddy_ready ? "PASS" : "FAIL";
}

export function VerdictBadge({ verdict }: { verdict: Verdict }) {
  const tone = verdict === "PASS" ? GOOD : verdict === "FAIL" ? WARN : MUTED;
  return (
    <Badge variant="outline" data-testid="host-verdict" data-state={verdict} className={`px-1.5 py-0 text-[10px] font-semibold ${tone}`}>
      {verdict}
    </Badge>
  );
}

/** A unified diff has real changes when it carries +/- lines beyond the headers. */
export function diffHasChanges(diff: string | null | undefined): boolean {
  if (!diff) return false;
  return diff.split("\n").some((l) => (l.startsWith("+") || l.startsWith("-")) && !l.startsWith("+++") && !l.startsWith("---"));
}

function upstreamText(h: CaddyProxyHost) {
  if (h.kind === "redirect") return `→ ${h.redirect_to ?? "—"} (${h.redirect_code})`;
  return `${h.forward_scheme}://${h.forward_host}:${h.forward_port}`;
}

function probeText(p: CaddyHttpProbe | null | undefined) {
  if (!p) return "not probed";
  if (p.status) return `HTTP ${p.status}${p.latency_ms != null ? ` · ${p.latency_ms} ms` : ""}`;
  return p.error ?? "no answer";
}

function cn(issuer: string | null | undefined) {
  return (issuer ?? "").split(",").map((p) => p.trim()).find((p) => p.startsWith("CN="))?.slice(3) ?? issuer ?? "";
}

function fmtTime(s: string) {
  const d = new Date(s.includes("T") || s.endsWith("Z") ? s : `${s.replace(" ", "T")}Z`);
  return Number.isNaN(d.getTime()) ? s : d.toLocaleString(undefined, { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export { fmtTime as formatRevisionTime };

function Node({ title, live, children }: { title: string; live?: boolean; children: React.ReactNode }) {
  return (
    <div className={`min-w-0 flex-1 rounded-md border p-3 ${live ? "border-mesh-accent bg-mesh-primary-soft" : "border-mesh-border-strong bg-mesh-surface-1"}`}>
      <div className="font-mono text-[10px] font-semibold uppercase tracking-wider text-mesh-text-mute">{title}</div>
      <div className="mt-1 break-all font-mono text-xs text-mesh-text">{children}</div>
    </div>
  );
}

function Tile({ k, children, testId }: { k: string; children: React.ReactNode; testId: string }) {
  return (
    <div className="mesh-card-2 rounded-md p-3" data-testid={testId}>
      <div className="font-mono text-[10px] font-semibold uppercase tracking-wider text-mesh-text-mute">{k}</div>
      <div className="mt-1 text-xs text-mesh-text">{children}</div>
    </div>
  );
}

export function HostOverviewTab({
  host,
  overview,
  ops,
  route,
  history,
  acls,
  pending = false,
  onEdit,
  onHistory,
}: {
  host: CaddyProxyHost;
  overview: CaddyOverview | null;
  ops: CaddyOverviewHost | undefined;
  route: CaddyRouteView | null | undefined;
  history: CaddyHostRevision[] | null;
  acls: CaddyAccessList[];
  pending?: boolean;
  onEdit: () => void;
  onHistory: () => void;
}) {
  const check = ops?.last_check ?? null;
  const verdict = hostVerdict(host, check);
  const served = ops?.served_by ?? check?.served_by ?? null;
  const servedLabel = served?.state === "caddy" ? "Caddy" : served?.state === "npm" ? "NPM" : served?.state === "other" ? "other" : null;
  const proxyIp = served?.ips[0] ?? (served?.state === "caddy" ? overview?.caddy_ip : overview?.npm_ip) ?? "—";
  const health = ops?.health ?? check?.upstream ?? null;
  const acl = host.access_list_id ? acls.find((a) => a.id === host.access_list_id) : null;
  const laneName = ops?.lane_name ?? null;
  const timeout = host.upstream_read_timeout_ms ?? host.upstream_write_timeout_ms;

  const settings: [string, React.ReactNode][] = [
    ["Upstream", <span key="u" className="font-mono">{upstreamText(host)}</span>],
    ["Aliases", host.aliases.length ? host.aliases.join(", ") : "—"],
    [
      "TLS",
      !host.tls_enabled
        ? "HTTP only"
        : ops?.cert
          ? `${cn(ops.cert.issuer) || "certificate"} · ${ops.cert.status}${ops.cert.days_remaining != null ? ` · ${ops.cert.days_remaining} days` : ""}`
          : "automatic (Caddy ACME), not probed yet",
    ],
    ["HTTP → HTTPS", host.tls_enabled && host.force_https ? "yes (Caddy 308)" : "no, also served on :80"],
    ["HSTS", host.hsts ? (host.hsts_subdomains ? "on, includeSubDomains" : "on") : "off"],
    ["WebSocket", "automatic (Caddy)"],
    ["Block exploits", host.block_exploits ? "yes, NPM rules ported (403)" : "no"],
    ["Access", acl ? `${acl.name} (${acl.allow_cidrs.length} allow, ${acl.deny_cidrs.length} deny${acl.users.length ? `, ${acl.users.length} users` : ""})` : "public"],
    ["Upstream timeout", timeout ? `${Math.round(timeout / 1000)} s (read/write)` : "Caddy default (no limit)"],
    ["Max body", host.max_body_bytes ? `${Math.round(host.max_body_bytes / 1048576)} MiB` : "no limit"],
  ];
  if (host.upstream_host_header) settings.push(["Upstream Host", host.upstream_host_header]);
  if (host.path_routes.length) settings.push(["Path routes", host.path_routes.map((r) => r.path).join(", ")]);
  if (host.fallback_upstream) settings.push(["Fallback", host.fallback_upstream]);
  if (Object.keys(host.request_headers).length || Object.keys(host.extra_headers).length)
    settings.push(["Headers", `${Object.keys(host.request_headers).length} request, ${Object.keys(host.extra_headers).length} response`]);
  if (host.source === "npm-import") settings.push(["Source", `imported from NPM${host.npm_id ? ` #${host.npm_id}` : ""}`]);

  const routes = 1 + host.path_routes.length;
  const desired = host.enabled ? `enabled, ${routes} ${routes === 1 ? "route" : "routes"}` : "disabled";
  let applied: string;
  if (pending) applied = "awaiting confirm — rolls back unless confirmed";
  else if (route === undefined) applied = "…";
  else if (!route) applied = "unknown";
  else if (route.live_error) applied = `not read: ${route.live_error}`;
  else if (!route.live) applied = host.enabled ? "not in Caddy" : "no route (disabled)";
  else applied = diffHasChanges(route.diff) ? "in Caddy, differs from desired" : `in Caddy, matches${host.updated_at ? ` · since ${fmtTime(host.updated_at)}` : ""}`;
  const observed = !check
    ? "not checked yet"
    : check.caddy_ready
      ? `${host.tls_enabled ? "TLS ok, " : ""}answers via Caddy · ${fmtTime(check.checked_at)}`
      : `${check.via_caddy?.error ?? check.via_caddy_cert?.error ?? probeText(check.via_caddy)} · ${fmtTime(check.checked_at)}`;

  return (
    <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]" data-testid="host-overview">
      <div className="space-y-4">
        <Card>
          <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-3">
            <CardTitle className="text-sm text-mesh-text">Request path</CardTitle>
            <Badge variant="outline" data-testid="served-by" className={`font-mono text-[10px] ${servedLabel === "Caddy" ? GOOD : MUTED}`}>
              {servedLabel ? `served by ${servedLabel}` : "served by: unknown"}
            </Badge>
          </CardHeader>
          <CardContent>
            <div className="flex flex-col items-stretch gap-2 md:flex-row md:items-center">
              <Node title="LAN DNS">
                {host.domain}
                <br />→ {served?.ips.join(", ") || "unresolved"}
              </Node>
              <ArrowRight className="mx-auto h-3.5 w-3.5 shrink-0 rotate-90 text-mesh-text-mute md:rotate-0" />
              <Node title={`${servedLabel ?? "Proxy"} · now`} live>
                {proxyIp}
                {servedLabel !== "Caddy" && laneName && (
                  <div className="mt-1.5 font-sans text-[11px] text-mesh-text-dim">
                    Caddy already answers on <span className="font-mono">{laneName}</span>
                  </div>
                )}
              </Node>
              <ArrowRight className="mx-auto h-3.5 w-3.5 shrink-0 rotate-90 text-mesh-text-mute md:rotate-0" />
              <Node title="Upstream">
                {upstreamText(host)}
                <div className="mt-1.5 flex items-center gap-1.5 font-sans text-[11px]" data-testid="upstream-health" data-state={health ? (health.reachable ? "up" : "down") : "unknown"}>
                  <span className={`h-2 w-2 rounded-full ${health ? (health.reachable ? "bg-mesh-ok" : "bg-mesh-bad") : "bg-mesh-text-mute"}`} />
                  {health ? (health.reachable ? `${health.latency_ms ?? 0} ms${check?.upstream_http?.status ? ` · ${check.upstream_http.status}` : ""}` : health.error ?? "down") : "not checked"}
                </div>
              </Node>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-3">
            <CardTitle className="text-sm text-mesh-text">Lane check{check ? `, ${fmtTime(check.checked_at)}` : ""}</CardTitle>
            <VerdictBadge verdict={verdict} />
          </CardHeader>
          <CardContent data-testid="lane-check">
            {!host.enabled ? (
              <p className="text-xs text-mesh-text-dim">Disabled: not part of the lane check.</p>
            ) : !check ? (
              <p className="text-xs text-mesh-text-dim">Not checked yet. Press Test now to probe the upstream, the name via Caddy and the lane.</p>
            ) : (
              <div className="grid gap-3 sm:grid-cols-3">
                <div className="mesh-card-2 rounded-md p-3">
                  <div className="text-[11px] text-mesh-text-mute">direct · upstream</div>
                  <div className="mt-1 font-mono text-xs text-mesh-text">{probeText(check.upstream_http)}</div>
                </div>
                <div className="mesh-card-2 rounded-md p-3">
                  <div className="truncate text-[11px] text-mesh-text-mute">via Caddy · {host.domain}</div>
                  <div className="mt-1 font-mono text-xs text-mesh-text">{probeText(check.via_caddy)}</div>
                </div>
                <div className="mesh-card-2 rounded-md p-3">
                  <div className="truncate text-[11px] text-mesh-text-mute">lane · {laneName ?? "—"}</div>
                  <div className="mt-1 font-mono text-xs text-mesh-text">{probeText(check.lane)}</div>
                </div>
              </div>
            )}
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-3">
            <CardTitle className="text-sm text-mesh-text">Settings</CardTitle>
            <Button size="sm" variant="outline" onClick={onEdit}>
              Edit
            </Button>
          </CardHeader>
          <CardContent>
            <dl className="grid grid-cols-[minmax(0,10rem)_minmax(0,1fr)] gap-x-4 gap-y-2 text-xs" data-testid="host-settings">
              {settings.map(([k, v]) => (
                <div key={k} className="contents">
                  <dt className="text-mesh-text-dim">{k}</dt>
                  <dd className="break-words text-mesh-text">{v}</dd>
                </div>
              ))}
            </dl>
          </CardContent>
        </Card>
      </div>

      <div className="space-y-4">
        <Card>
          <CardHeader className="pb-3">
            <CardTitle className="text-sm text-mesh-text">Desired · applied · observed</CardTitle>
          </CardHeader>
          <CardContent className="grid grid-cols-1 gap-2 sm:grid-cols-3 lg:grid-cols-3">
            <Tile k="desired" testId="state-desired">{desired}</Tile>
            <Tile k="applied" testId="state-applied">{applied}</Tile>
            <Tile k="observed" testId="state-observed">{observed}</Tile>
          </CardContent>
        </Card>

        {host.needs_review && (
          <Callout tone="warn" title="Flagged for review at import">
            {host.review_reasons.join("; ") || "Check the translated settings."}
          </Callout>
        )}
        {host.enabled && health && !health.reachable && (
          <Callout tone="bad" title="The upstream does not answer.">
            Moving the name to Caddy neither breaks nor fixes it.
          </Callout>
        )}
        {verdict === "FAIL" && (
          <Callout tone="warn" title="Caddy does not answer this name correctly yet.">
            At cutover this name stays on its current proxy until the check passes.
          </Callout>
        )}

        <Card>
          <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-3">
            <CardTitle className="text-sm text-mesh-text">Recent changes</CardTitle>
            <Button size="sm" variant="ghost" onClick={onHistory}>
              All
            </Button>
          </CardHeader>
          <CardContent data-testid="recent-changes">
            {history === null ? (
              <Skeleton className="h-12 w-full bg-mesh-surface-1" />
            ) : history.length === 0 ? (
              <p className="text-xs text-mesh-text-mute">No changes recorded yet.</p>
            ) : (
              <ul className="space-y-2">
                {history.slice(0, 3).map((r) => (
                  <li key={r.id} className="flex gap-2 text-xs">
                    <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-mesh-ok" />
                    <div>
                      <div className="font-medium text-mesh-text">{r.action}</div>
                      <div className="text-[11px] text-mesh-text-mute">
                        {fmtTime(r.created_at)} · {r.actor}
                      </div>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </CardContent>
        </Card>
      </div>
    </div>
  );
}

function Callout({ tone, title, children }: { tone: "warn" | "bad"; title: string; children: React.ReactNode }) {
  const cls = tone === "warn" ? "border-mesh-warn/40 bg-mesh-warn/10" : "border-mesh-bad/40 bg-mesh-bad/10";
  return (
    <div className={`flex gap-2 rounded-md border px-3 py-2.5 text-xs text-mesh-text ${cls}`} role="note">
      <Info className={`mt-0.5 h-3.5 w-3.5 shrink-0 ${tone === "warn" ? "text-mesh-warn" : "text-mesh-bad"}`} />
      <div>
        <b>{title}</b> {children}
      </div>
    </div>
  );
}

