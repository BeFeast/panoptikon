"use client";

/**
 * Overview cards. Each card takes `undefined` while loading (skeleton),
 * `null` when its source failed (error line) and shows an honest empty
 * state when the module behind it has no backend.
 */
import Link from "next/link";
import { useState, type ReactNode } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import { formatBps, formatBytes, timeAgo } from "@/lib/format";
import { sevFromAlert, type SevKey } from "@/lib/alerts";
import type { Alert, MeshManageState } from "@/lib/types";
import { MODULE_LABELS, type Change } from "@/lib/changes";
import { ChangeDiffDialog, ChangeStatusPill, formatCountdown, HealthRegressions, useChangeCountdown, useConfirmGate, useOptionalChange } from "@/components/changes";
import {
  meshFieldLabel,
  meshNodeDown,
  meshNodeUp,
  type CertSummary,
  type Decision,
  type GatewayDhcpScope,
  type GatewayDnsSettings,
  type GatewayLease,
  type GatewayProbe,
  type GatewayReservation,
  type GatewayStatus,
  type IngressCounts,
  type Loaded,
  type PoolUsage,
  type StripTile,
  type Tone,
} from "@/lib/dashboard";
import type { IngressState } from "@/lib/changes";
import s from "./dashboard.module.css";

// ─── Shared bits ──────────────────────────────────────────────────────

export function Card({
  title,
  actions,
  children,
  testId,
  dot,
}: {
  title: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  testId: string;
  dot?: Tone | "info";
}) {
  return (
    <section className={s.card} data-testid={testId}>
      <header className={s.hd}>
        {dot && <span aria-hidden className={cn(s.dot, s[`dot-${dot}`])} />}
        <h2>{title}</h2>
        {actions && <div className={s.hdR}>{actions}</div>}
      </header>
      <div className={s.bd}>{children}</div>
    </section>
  );
}

function Badge({ tone, children, testId }: { tone: Tone | "info" | "vio"; children: ReactNode; testId?: string }) {
  return (
    <span className={cn(s.badge, s[`b-${tone}`])} data-testid={testId}>
      {children}
    </span>
  );
}

function Empty({ title, children, testId }: { title: string; children?: ReactNode; testId: string }) {
  return (
    <div className={s.empty} data-testid={testId}>
      <b>{title}</b>
      {children}
    </div>
  );
}

function Lines({ n = 3 }: { n?: number }) {
  return (
    <div className="grid gap-2" data-testid="card-skeleton">
      {Array.from({ length: n }).map((_, i) => (
        <Skeleton key={i} className="h-5 w-full" />
      ))}
    </div>
  );
}

function Failed({ what }: { what: string }) {
  return <p className={s.err}>Could not load {what}.</p>;
}

function CardLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <Link href={href} className={cn(s.btn, s.sm)}>
      {children}
    </Link>
  );
}

/** Area-free polyline over 0..max, stretched to the card width. */
export function Spark({ data, color, height = 30, max, label }: { data: number[]; color: string; height?: number; max?: number; label: string }) {
  if (data.length < 2) return null;
  const top = Math.max(max ?? 0, ...data, 1);
  const pts = data.map((v, i) => `${(i / (data.length - 1)) * 100},${height - (v / top) * (height - 2) - 1}`).join(" ");
  return (
    <svg className={s.spark} viewBox={`0 0 100 ${height}`} preserveAspectRatio="none" height={height} role="img" aria-label={label}>
      <polyline points={pts} fill="none" stroke={color} strokeWidth={1.5} vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

function fmtDuration(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

function fmtEpoch(epoch: number): string {
  return new Date(epoch * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function fmtWhen(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

// ─── Module strip ─────────────────────────────────────────────────────

export function ModuleStrip({ tiles }: { tiles: StripTile[] }) {
  return (
    <div className={s.strip} data-testid="module-strip">
      {tiles.map((t) => {
        const body = (
          <>
            <div className={s.tileT}>
              <span data-testid="module-tile-title">{t.title}</span>
              {t.loading ? <Skeleton className="ml-auto h-4 w-16" /> : <Badge tone={t.tone} testId="module-tile-status">{t.status}</Badge>}
            </div>
            {t.loading ? (
              <div className="mt-2 grid gap-1.5">
                <Skeleton className="h-3.5 w-full" />
                <Skeleton className="h-3.5 w-4/5" />
                <Skeleton className="h-3.5 w-3/5" />
              </div>
            ) : t.empty ? (
              <p className={s.tileEmpty} data-testid="module-tile-empty">{t.empty}</p>
            ) : (
              <div className={s.l3}>
                <span className={s.l3K}>desired</span>
                <span className={s.l3V} data-testid="tile-desired">{t.desired}</span>
                <span className={s.l3K}>applied</span>
                <span className={s.l3V} data-testid="tile-applied">{t.applied}</span>
                <span className={s.l3K}>observed</span>
                <span className={s.l3V} data-testid="tile-observed">{t.observed}</span>
              </div>
            )}
          </>
        );
        const common = {
          "data-testid": "module-tile",
          "data-module": t.group,
          "data-tone": t.loading ? "loading" : t.tone,
          className: s.tile,
        };
        return t.route ? (
          <Link key={t.group} href={t.route} aria-label={`${t.title}: ${t.status}`} {...common}>
            {body}
          </Link>
        ) : (
          <div key={t.group} {...common}>
            {body}
          </div>
        );
      })}
    </div>
  );
}

// ─── WAN ──────────────────────────────────────────────────────────────

export interface WanSample {
  t: number;
  rxBps: number | null;
  txBps: number | null;
  rtt: number | null;
}

export function WanCard({ probe, samples }: { probe: Loaded<GatewayProbe<GatewayStatus>>; samples: WanSample[] }) {
  let body: ReactNode;
  if (probe === undefined) body = <Lines n={4} />;
  else if (probe === null) body = <Failed what="the Gateway status" />;
  else if (probe.state === "absent") {
    body = (
      <Empty title="Needs the Panoptikon Gateway" testId="wan-empty">
        <span>WAN status, address, latency and throughput come from the Panoptikon Gateway. The Controller has no working Gateway API connection.</span>
      </Empty>
    );
  } else if (probe.state === "down") {
    body = (
      <Empty title="Gateway unreachable" testId="wan-unreachable">
        <span className={s.err}>{probe.message}</span>
      </Empty>
    );
  } else {
    const w = probe.data.wan;
    const m = w.monitor;
    const down = !w.link_up;
    const rates = samples.filter((x) => x.rxBps !== null && x.txBps !== null);
    const rx = rates.map((x) => (x.rxBps ?? 0) / 1e6);
    const tx = rates.map((x) => (x.txBps ?? 0) / 1e6);
    const rtt = samples.flatMap((x) => (x.rtt === null ? [] : [x.rtt]));
    const last = rates.length ? rates[rates.length - 1] : null;
    const monitorTone = !m?.state ? "var(--c-mute)" : m.state === "up" ? "var(--c-ok)" : m.state === "degraded" ? "var(--c-warn)" : "var(--c-bad)";
    body = (
      <>
        {down && (
          <div className={cn(s.callout, s["callout-bad"])} data-testid="wan-down">
            <div>
              <b>WAN is down.</b> {w.ifname} reports no link (unit {w.unit_state})
              {m?.state === "down" && m.since ? ` · monitor down since ${fmtEpoch(m.since)}` : ""}. LAN, local DNS and DHCP keep working.
            </div>
          </div>
        )}
        <div className={s.g2}>
          <div>
            <div className={s.small}>Public IPv4</div>
            <div className={s.bigIp} data-testid="wan-ip">{!down && w.ipv4 ? w.ipv4 : "—"}</div>
            <div className={s.statRow} style={{ marginTop: 6 }}>
              <span>
                {w.ifname} <b data-testid="wan-link">{down ? "down" : "up"}</b>
              </span>
              {w.mtu != null && (
                <span>
                  MTU <b>{w.mtu}</b>
                </span>
              )}
              {w.connected_since != null && !down && (
                <span>
                  since <b>{fmtEpoch(w.connected_since)}</b>
                </span>
              )}
            </div>
            <div className={s.statRow} style={{ marginTop: 6 }} data-testid="wan-monitor">
              <span>
                monitor <b style={{ color: monitorTone }}>{m?.state ?? "no data"}</b>
              </span>
              {m && (
                <>
                  <span>
                    loss <b>{m.loss_percent ?? "—"} %</b>
                  </span>
                  <span>
                    RTT <b>{m.rtt_avg_ms != null ? `${m.rtt_avg_ms} ms` : "—"}</b>
                  </span>
                </>
              )}
            </div>
            {rtt.length >= 2 && (
              <div style={{ marginTop: 10 }}>
                <div className={s.small}>Monitor RTT, ms</div>
                <Spark data={rtt} color="var(--c-ok)" label="Monitor round-trip time" />
              </div>
            )}
          </div>
          <div>
            <div className={s.small}>Throughput</div>
            {last ? (
              <>
                <Spark data={rx} color="var(--c-cyan)" height={40} label="Download rate" />
                <Spark data={tx} color="var(--c-vio)" height={24} max={Math.max(...rx)} label="Upload rate" />
                <div className={s.legend} data-testid="wan-rate">
                  <span>
                    <i style={{ background: "var(--c-cyan)" }} />↓ {last?.rxBps != null ? formatBps(last.rxBps) : "—"}
                  </span>
                  <span>
                    <i style={{ background: "var(--c-vio)" }} />↑ {last?.txBps != null ? formatBps(last.txBps) : "—"}
                  </span>
                </div>
              </>
            ) : (
              <p className={s.hint} data-testid="wan-collecting">The rate appears after the second Gateway sample (every 10 s while this page is open).</p>
            )}
            <div className={s.statRow} style={{ marginTop: 6 }}>
              <span>
                session ↓ <b data-testid="wan-rx">{w.rx_bytes != null ? formatBytes(w.rx_bytes) : "—"}</b>
              </span>
              <span>
                ↑ <b>{w.tx_bytes != null ? formatBytes(w.tx_bytes) : "—"}</b>
              </span>
            </div>
          </div>
        </div>
        <p className={s.hint} style={{ marginTop: 10 }}>
          Samples are taken in this browser from the Gateway counters; nothing is stored.
        </p>
      </>
    );
  }
  const tone = probe?.state === "ok" ? (probe.data.wan.link_up ? "ok" : "bad") : probe?.state === "down" ? "bad" : undefined;
  return (
    <Card title="WAN" testId="wan-card" dot={tone}>
      {body}
    </Card>
  );
}

// ─── DNS / DHCP ───────────────────────────────────────────────────────

function gatewayEmpty(probe: Loaded<GatewayProbe<unknown>>, testId: string, what: string): ReactNode | null {
  if (probe === undefined) return <Lines />;
  if (probe === null) return <Failed what={what} />;
  if (probe.state === "absent") {
    return (
      <Empty title="Needs the Panoptikon Gateway" testId={testId}>
        <span>{what} is served by the Gateway; the Controller has no Gateway API connection.</span>
      </Empty>
    );
  }
  if (probe.state === "down") {
    return (
      <Empty title="Gateway unreachable" testId={testId}>
        <span className={s.err}>{probe.message}</span>
      </Empty>
    );
  }
  return null;
}

export function DnsCard({
  gateway,
  settings,
  hosts,
}: {
  gateway: Loaded<GatewayProbe<GatewayStatus>>;
  settings: Loaded<GatewayProbe<GatewayDnsSettings>>;
  hosts: Loaded<GatewayProbe<unknown[]>>;
}) {
  const gate = gatewayEmpty(gateway, "dns-empty", "DNS");
  const unbound = gateway?.state === "ok" ? gateway.data.services.find((x) => x.name.startsWith("unbound")) : undefined;
  let body: ReactNode = gate;
  if (!gate) {
    body = gatewayEmpty(settings, "dns-empty", "DNS") ?? (settings?.state === "ok" && (
      <div data-testid="dns-summary">
        <div className={s.statRow}>
          <span>
            resolver <b>{unbound ? unbound.active_state : "—"}</b>
          </span>
          <span>
            DoT <b data-testid="dns-dot">{settings.data.forward_tls_upstream ? "on" : "off"}</b>
          </span>
          <span>
            DNSSEC <b>{settings.data.dnssec ? "on" : "off"}</b>
          </span>
          <span>
            overrides <b data-testid="dns-overrides">{hosts?.state === "ok" ? hosts.data.length : "—"}</b>
          </span>
        </div>
        <div className={s.small} style={{ marginTop: 10 }}>
          Upstreams ({settings.data.forwarding ? "forwarding" : "recursive"})
        </div>
        <div className={s.mono} style={{ marginTop: 2 }}>
          {settings.data.upstream_servers.length ? settings.data.upstream_servers.join(", ") : "—"}
        </div>
        <p className={s.hint} style={{ marginTop: 10 }}>Query rates and block counts are not reported by the Gateway yet.</p>
      </div>
    ));
  }
  return (
    <Card
      title="DNS"
      testId="dns-card"
      actions={gateway?.state === "ok" ? <CardLink href="/gateway/dns">DNS</CardLink> : undefined}
    >
      {body}
    </Card>
  );
}

export function DhcpCard({
  gateway,
  scope,
  leases,
  reservations,
  usage,
}: {
  gateway: Loaded<GatewayProbe<GatewayStatus>>;
  scope: Loaded<GatewayProbe<GatewayDhcpScope>>;
  leases: Loaded<GatewayProbe<{ leases: GatewayLease[] }>>;
  reservations: Loaded<GatewayProbe<GatewayReservation[]>>;
  usage: PoolUsage | null;
}) {
  const gate = gatewayEmpty(gateway, "dhcp-empty", "DHCP");
  let body: ReactNode = gate;
  if (!gate) {
    body = gatewayEmpty(scope, "dhcp-empty", "DHCP") ?? (scope?.state === "ok" && (
      <div data-testid="dhcp-summary">
        <div className={s.statRow}>
          <span>
            pool <b data-testid="dhcp-pool">{scope.data.range_start}–{scope.data.range_end.split(".").pop()}</b>
          </span>
          {usage && (
            <span>
              size <b>{usage.size}</b>
            </span>
          )}
        </div>
        {usage ? (
          <>
            <div style={{ marginTop: 10, fontSize: 13 }}>
              <b className={s.mono} data-testid="dhcp-used">{usage.used}</b> <span className={s.dim}>leases in the pool</span>
            </div>
            <div className={s.meter}>
              <div style={{ width: `${Math.min(100, usage.percent)}%`, background: usage.percent > 85 ? "var(--c-warn)" : "var(--c-ok)" }} />
            </div>
            <div className={s.hint} style={{ marginTop: 4 }}>{usage.percent.toFixed(0)} % used</div>
          </>
        ) : leases === undefined ? (
          <Skeleton className="mt-3 h-5 w-2/3" />
        ) : null}
        <div className={s.statRow} style={{ marginTop: 10 }}>
          <span>
            reservations <b data-testid="dhcp-reservations">{reservations?.state === "ok" ? reservations.data.length : "—"}</b>
          </span>
          <span>
            online <b>{usage ? usage.online : "—"}</b>
          </span>
          <span>
            domain <b>{scope.data.domain || "—"}</b>
          </span>
        </div>
      </div>
    ));
  }
  return (
    <Card title="DHCP" testId="dhcp-card" actions={gateway?.state === "ok" ? <CardLink href="/gateway/dhcp">Open</CardLink> : undefined}>
      {body}
    </Card>
  );
}

// ─── Ingress ──────────────────────────────────────────────────────────

export function IngressCard({
  state,
  counts,
  certs,
}: {
  state: Loaded<IngressState>;
  counts: Loaded<IngressCounts>;
  certs: Loaded<CertSummary>;
}) {
  let body: ReactNode;
  if (counts === undefined) body = <Lines />;
  else if (counts === null) body = <Failed what="Ingress hosts" />;
  else if (counts.total === 0) {
    body = (
      <Empty title="No hosts yet" testId="ingress-empty">
        <Link href="/caddy/new/" className={s.link}>
          Add a host
        </Link>
      </Empty>
    );
  } else {
    const enabled = counts.total - counts.disabled;
    const seg = (n: number, color: string, label: string) =>
      n > 0 ? <div key={label} style={{ width: `${(n / Math.max(1, enabled)) * 100}%`, background: color }} title={`${label}: ${n}`} /> : null;
    body = (
      <div data-testid="ingress-summary">
        <div className={s.statRow}>
          <span>
            hosts <b data-testid="ingress-total">{counts.total}</b>
          </span>
          <span>
            enabled <b>{enabled}</b>
          </span>
          {state && (
            <span>
              Caddy <b>{state.applied.managed ? "managed" : "not managed"}</b>
            </span>
          )}
        </div>
        <div className={s.stack} role="img" aria-label="Hosts by health">
          {seg(counts.pass, "var(--c-ok)", "pass")}
          {seg(counts.fail, "var(--c-warn)", "fail")}
          {seg(counts.broken, "var(--c-bad)", "dead upstream")}
          {seg(counts.unchecked, "var(--c-mute)", "not checked")}
        </div>
        <div className={s.legend} data-testid="ingress-health">
          <span><span className={s.sw} style={{ background: "var(--c-ok)" }} />pass {counts.pass}</span>
          <span><span className={s.sw} style={{ background: "var(--c-warn)" }} />fail {counts.fail}</span>
          <span><span className={s.sw} style={{ background: "var(--c-bad)" }} />dead upstream {counts.broken}</span>
          <span><span className={s.sw} style={{ background: "var(--c-mute)" }} />not checked {counts.unchecked}</span>
        </div>
        <div style={{ marginTop: 12 }} data-testid="ingress-certs">
          {certs === undefined ? (
            <Skeleton className="h-5 w-3/4" />
          ) : certs === null ? (
            <span className={s.hint}>Certificate probe unavailable.</span>
          ) : certs.names === 0 ? (
            <span className={s.hint}>No certificate probe yet.</span>
          ) : (
            <div className={s.statRow}>
              <span>
                first expiry{" "}
                <b data-testid="cert-soonest">
                  {certs.soonest ? `${certs.soonest.domain} · ${certs.soonest.days} d` : "—"}
                </b>
              </span>
              <span>
                &lt; {certs.thresholdDays} d <b style={{ color: certs.expiring.length ? "var(--c-warn)" : undefined }}>{certs.expiring.length}</b>
              </span>
              <span>
                errors <b style={{ color: certs.errors.length ? "var(--c-bad)" : undefined }}>{certs.errors.length}</b>
              </span>
            </div>
          )}
        </div>
      </div>
    );
  }
  return (
    <Card
      title="Ingress"
      testId="ingress-card"
      actions={
        <>
          <CardLink href="/certificates">Certificates</CardLink>
          <CardLink href="/caddy">Hosts</CardLink>
        </>
      }
    >
      {body}
    </Card>
  );
}

// ─── Mesh ─────────────────────────────────────────────────────────────

const CLASS_LABEL: Record<string, string> = {
  ok: "up",
  slow: "slow login",
  alive: "API down",
  dead: "unreachable",
  unknown: "not polled",
};

export function MeshCard({ mesh }: { mesh: Loaded<MeshManageState> }) {
  let body: ReactNode;
  if (mesh === undefined) body = <Lines n={4} />;
  else if (mesh === null) body = <Failed what="mesh health" />;
  else if (!mesh.configured) {
    body = (
      <Empty title="Mesh not configured" testId="mesh-empty">
        <span>Set the Xiaomi mesh address and credentials to see node health.</span>
        <Link href="/settings/xiaomi-mesh" className={s.link}>
          Xiaomi mesh settings
        </Link>
      </Empty>
    );
  } else if (!mesh.polled_at) {
    body = (
      <Empty title="Not polled yet" testId="mesh-empty">
        <span>The first poll runs within {mesh.config.poll_interval_minutes} min.</span>
      </Empty>
    );
  } else {
    const missing = Math.max(0, mesh.expected_satellites - mesh.nodes.filter((n) => !n.is_primary).length);
    body = (
      <div data-testid="mesh-summary">
        {mesh.nodes.map((n) => {
          const tone = meshNodeDown(n) ? "bad" : n.drift.length ? "warn" : meshNodeUp(n) ? "ok" : "off";
          const d = n.drift[0];
          return (
            <div key={n.ip} className={s.node} data-testid="mesh-node" data-tone={tone}>
              <span>
                {n.name || n.ip}
                <div className={s.alias}>
                  {n.is_primary ? "primary" : "satellite"}
                  {n.backhaul ? ` · ${n.backhaul} backhaul` : ""}
                  {n.uptime_s != null ? ` · up ${fmtDuration(n.uptime_s)}` : ""}
                </div>
              </span>
              <span className={s.right}>
                <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
                  <span aria-hidden className={cn(s.dot, s[`dot-${tone}`])} /> {CLASS_LABEL[n.class] ?? n.class}
                </span>
                <div className={s.alias}>{d ? `${meshFieldLabel(d.field)} ${d.got}, desired ${d.want}` : n.ignored ? "ignored" : "matches desired"}</div>
              </span>
            </div>
          );
        })}
        {missing > 0 && (
          <div className={s.node} data-testid="mesh-missing">
            <span className={s.err}>{missing} satellite{missing === 1 ? "" : "s"} not in the topology</span>
            <span />
          </div>
        )}
        <p className={s.hint} style={{ marginTop: 6 }}>
          Polled {timeAgo(mesh.polled_at)}. Read-only: Panoptikon does not write to the routers. Client counts are not collected.
        </p>
      </div>
    );
  }
  return (
    <Card title="Wi-Fi mesh" testId="mesh-card" actions={<CardLink href="/mesh/health">Mesh</CardLink>}>
      {body}
    </Card>
  );
}

// ─── Pending change ───────────────────────────────────────────────────

export function PendingChangeCard({ lastConfirmed }: { lastConfirmed: Change | null | undefined }) {
  const ctx = useOptionalChange();
  const pending = ctx?.pending ?? null;
  const remaining = useChangeCountdown();
  const gate = useConfirmGate();
  const [diffOpen, setDiffOpen] = useState(false);
  if (!pending) {
    return (
      <Card title="Change in progress" testId="pending-card" dot="ok">
        <p className={s.dim} style={{ fontSize: 13, margin: 0 }} data-testid="pending-none">
          None. One change at a time across all modules.
        </p>
        {lastConfirmed === undefined ? (
          <Skeleton className="mt-2 h-4 w-3/4" />
        ) : lastConfirmed ? (
          <p className={s.hint} style={{ marginTop: 8 }} data-testid="last-confirmed">
            Last confirmed: {MODULE_LABELS[lastConfirmed.module] ?? lastConfirmed.module}, {fmtWhen(lastConfirmed.resolved_at ?? lastConfirmed.created_at)}: {lastConfirmed.title}
          </p>
        ) : null}
      </Card>
    );
  }
  return (
    <Card title="Change in progress" testId="pending-card" dot="warn">
      <div style={{ fontWeight: 600 }} data-testid="pending-title">
        {pending.title}
      </div>
      <div className={s.small} style={{ marginTop: 2 }}>
        {MODULE_LABELS[pending.module] ?? pending.module} · {pending.target}
      </div>
      <div style={{ marginTop: 8 }} className="flex flex-wrap items-center gap-2">
        <ChangeStatusPill change={pending} view={{ contactLost: ctx?.contactLost ?? false, remainingMs: remaining }} />
        {pending.deadline ? (
          <>
            <span className={s.mono} data-testid="pending-countdown">
              {remaining === null ? "—" : formatCountdown(remaining)}
            </span>
            <span className={s.small}>then it rolls back automatically</span>
          </>
        ) : (
          <span className={s.small}>Confirm opens once the apply finishes</span>
        )}
      </div>
      <div className="mt-2.5 flex flex-wrap gap-2">
        <HealthRegressions info={pending.gateway} className="w-full" />
        <button type="button" className={cn(s.btn, s.sm)} onClick={() => setDiffOpen(true)}>
          Diff
        </button>
        <button type="button" className={cn(s.btn, s.sm, s.badBtn)} disabled={ctx?.rollingBack} onClick={() => ctx?.rollback()}>
          Roll back
        </button>
        <button type="button" className={cn(s.btn, s.sm, s.okBtn)} disabled={ctx?.busy || !gate?.canConfirm} title={gate?.missing.join(". ") || undefined} onClick={() => ctx?.confirm()}>
          Confirm
        </button>
      </div>
      <ChangeDiffDialog change={pending} open={diffOpen} onOpenChange={setDiffOpen} />
    </Card>
  );
}

// ─── Needs a decision ─────────────────────────────────────────────────

export function DecisionsCard({ items, ready }: { items: Decision[]; ready: boolean }) {
  return (
    <Card title="Needs a decision" testId="decisions-card" dot={items.some((d) => d.tone === "bad") ? "bad" : items.length ? "warn" : "ok"}>
      {!ready && items.length === 0 ? (
        <Lines />
      ) : items.length === 0 ? (
        <p className={s.dim} style={{ fontSize: 13, margin: 0 }} data-testid="decisions-none">
          Nothing needs a decision.
        </p>
      ) : (
        <div className={s.list}>
          {items.map((d) => (
            <div key={d.key} className={s.row} data-testid="decision" data-tone={d.tone} data-key={d.key}>
              <span className={cn(s.rowMark, s[`mark-${d.tone}`])}>{d.tone === "info" ? "i" : "!"}</span>
              <Link href={d.href} className={s.rowLink}>
                {d.text}
              </Link>
              <span />
            </div>
          ))}
        </div>
      )}
    </Card>
  );
}

// ─── Alerts ───────────────────────────────────────────────────────────

const SEV: Record<SevKey, "bad" | "warn" | "info" | "ok" | "off"> = { critical: "bad", warning: "warn", info: "info", solved: "ok", acknowledged: "off" };

export function AlertsCard({ alerts, unread }: { alerts: Loaded<Alert[]>; unread: number | null | undefined }) {
  return (
    <Card
      title={
        <>
          Alerts{" "}
          {unread != null && (
            <span className={s.mono} style={{ fontSize: 11, color: "var(--c-mute)" }} data-testid="alerts-unread">
              {unread} unread
            </span>
          )}
        </>
      }
      testId="alerts-card"
      actions={<CardLink href="/alerts">All</CardLink>}
    >
      {alerts === undefined ? (
        <Lines n={4} />
      ) : alerts === null ? (
        <Failed what="alerts" />
      ) : alerts.length === 0 ? (
        <p className={s.dim} style={{ fontSize: 13, margin: 0 }} data-testid="alerts-none">
          No alerts.
        </p>
      ) : (
        <div className={s.list}>
          {alerts.slice(0, 5).map((a) => (
            <div key={a.id} className={s.row} data-testid="alert-row" data-severity={sevFromAlert(a)}>
              <span className={cn(s.rowMark, s[`mark-${SEV[sevFromAlert(a)]}`])}>•</span>
              <div>
                <span style={{ fontWeight: a.is_read ? 400 : 600 }}>{a.message}</span>
                <div className={s.rowMeta}>
                  {timeAgo(a.created_at)}
                  {a.resolved_at && !a.acknowledged_at && " · solved"}
                </div>
              </div>
              <span />
            </div>
          ))}
        </div>
      )}
    </Card>
  );
}

// ─── Recent changes ───────────────────────────────────────────────────

const CHANGE_TONE: Record<Change["status"], "ok" | "warn" | "bad"> = {
  confirmed: "ok",
  pending: "warn",
  rolled_back: "bad",
  failed: "bad",
};

export function RecentChangesCard({ changes }: { changes: Loaded<Change[]> }) {
  return (
    <Card title="Recent changes" testId="changes-card" actions={<CardLink href="/changes/">All</CardLink>}>
      {changes === undefined ? (
        <Lines n={4} />
      ) : changes === null ? (
        <Failed what="changes" />
      ) : changes.length === 0 ? (
        <p className={s.dim} style={{ fontSize: 13, margin: 0 }} data-testid="changes-none">
          No changes yet.
        </p>
      ) : (
        <div className={s.list}>
          {changes.slice(0, 8).map((c) => (
            <div key={c.id} className={s.row} data-testid="change-row" data-status={c.status}>
              <span className={cn(s.rowMark, s[`mark-${CHANGE_TONE[c.status]}`])}>•</span>
              <div>
                <span style={{ fontWeight: 500 }}>{c.title}</span>
                <div className={s.rowMeta}>
                  <span className={s.mono} style={{ fontSize: 11.5 }}>{fmtWhen(c.created_at)}</span>
                  <Badge tone={c.module === "gateway" ? "vio" : "info"}>{MODULE_LABELS[c.module] ?? c.module}</Badge>
                  {c.status !== "confirmed" && <Badge tone={CHANGE_TONE[c.status]}>{c.status.replace("_", " ")}</Badge>}
                </div>
              </div>
              <span />
            </div>
          ))}
        </div>
      )}
    </Card>
  );
}

export { fmtDuration };
