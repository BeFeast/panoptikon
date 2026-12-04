"use client";

import Link from "next/link";
import {
  Activity,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  Cpu,
  GitCommitHorizontal,
  Globe,
  Radar,
  Server,
  Wifi,
} from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Progress } from "@/components/ui/progress";
import { Sparkline } from "@/components/ui/sparkline";
import {
  CardSkeleton,
  GatewayCard,
  GatewayHeader,
  HealthBadge,
  KV,
  useGatewayStatus,
  useNow,
} from "@/components/gateway/common";
import { PendingTransactionBanner } from "@/components/gateway/PendingTransactionBanner";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  fetchGatewayDdns,
  fetchGatewayTransactions,
  hideRedactedLines,
  type DdnsStatus,
  type GatewayStatus,
  type TransactionList,
} from "@/lib/gateway";
import {
  epochAgo,
  formatBytesShort,
  formatDuration,
  formatRate,
  serviceHealth,
  wanHealth,
  type WanSample,
} from "@/lib/gateway-utils";

export default function GatewayDashboardPage() {
  const { status, error, isLoading, mutate, history } = useGatewayStatus(5000);
  const tx = useApiFetch<TransactionList>("gateway:transactions:5", () => fetchGatewayTransactions(5), {
    refreshInterval: 15_000,
  });
  const ddns = useApiFetch<DdnsStatus>("gateway:ddns", fetchGatewayDdns, { refreshInterval: 30_000 });

  const refresh = () => {
    void mutate();
    void tx.mutate();
    void ddns.mutate();
  };

  if (error && !status) {
    return (
      <PageTransition>
        <div className="space-y-6">
          <GatewayHeader title="Gateway" subtitle="WAN, services and resources of the home gateway" onRefresh={refresh} />
          <ErrorState message={`Gateway unreachable: ${error}`} onRetry={refresh} />
        </div>
      </PageTransition>
    );
  }

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader
          title="Gateway"
          subtitle={
            status
              ? `${status.hostname} · panoptikon-gw ${status.version} · up ${formatDuration(status.uptime_secs)}`
              : "WAN, services and resources of the home gateway"
          }
          onRefresh={refresh}
          refreshing={isLoading}
        />

        {status && <PendingTransactionBanner pending={status.pending} onDone={refresh} />}
        {status && <WanAlert status={status} />}
        {error && status && (
          <p className="rounded-md border border-[#fb7185]/30 bg-[#fb7185]/5 px-3 py-2 text-sm text-[#fb7185]">
            Last refresh failed ({error}); showing data from {epochAgo(status.time)}.
          </p>
        )}

        <div className="grid grid-cols-1 gap-5 md:grid-cols-2 xl:grid-cols-3">
          <WanCard status={status} />
          <MonitorCard status={status} history={history} />
          <ThroughputCard status={status} history={history} />
          <SystemCard status={status} />
          <ServicesCard status={status} />
          <ConfigCard status={status} tx={tx.data} txError={tx.error} />
          <DdnsCard ddns={ddns.data} error={ddns.error} />
        </div>
      </div>
    </PageTransition>
  );
}

// ─── Degraded WAN banner ─────────────────────────────────────────────────

function WanAlert({ status }: { status: GatewayStatus }) {
  const health = wanHealth(status.wan);
  if (health === "up" || health === "unknown") return null;
  const m = status.wan.monitor;
  const reasons: string[] = [];
  if (status.wan.unit_state !== "active") reasons.push(`ppp@wan is ${status.wan.unit_state}`);
  if (!status.wan.link_up) reasons.push(`${status.wan.ifname} has no link`);
  if (m?.state && m.state !== "up") {
    reasons.push(`monitor ${m.state}: loss ${m.loss_percent ?? "?"}%, latency ${m.rtt_avg_ms ?? "?"} ms`);
  }
  if (m?.failed_targets) reasons.push(`failed target ${m.failed_targets}`);
  const down = health === "down";
  return (
    <div
      role="alert"
      data-testid="gateway-wan-alert"
      className={
        down
          ? "flex items-start gap-3 rounded-md border border-[#fb7185]/40 bg-[#fb7185]/[0.08] px-4 py-3"
          : "flex items-start gap-3 rounded-md border border-[#fbbf24]/40 bg-[#fbbf24]/[0.07] px-4 py-3"
      }
    >
      <AlertTriangle className={down ? "mt-0.5 h-4 w-4 text-[#fb7185]" : "mt-0.5 h-4 w-4 text-[#fbbf24]"} aria-hidden />
      <div className="text-sm">
        <p className="font-medium text-mesh-text">WAN {down ? "down" : "degraded"}</p>
        <p className="text-mesh-text-dim">{reasons.join(" · ")}</p>
      </div>
    </div>
  );
}

// ─── Cards ───────────────────────────────────────────────────────────────

function WanCard({ status }: { status: GatewayStatus | null }) {
  const now = useNow(5000);
  const wan = status?.wan;
  return (
    <GatewayCard
      title="WAN · PPPoE"
      icon={<Globe className="h-3.5 w-3.5" />}
      testId="gw-card-wan"
      action={wan && <HealthBadge health={wan.unit_state === "active" && wan.link_up ? "up" : "down"} label={wan.unit_state} />}
    >
      {!wan ? (
        <CardSkeleton rows={6} />
      ) : (
        <div>
          <KV label="Interface" value={`${wan.ifname} · ${wan.link_up ? "link up" : "no link"}`} mono />
          <KV label="Public IPv4" value={wan.ipv4 ?? "—"} mono />
          <KV label="Peer" value={wan.peer ?? "—"} mono />
          <KV
            label="Session uptime"
            value={wan.connected_since ? formatDuration(now - wan.connected_since) : "—"}
          />
          <KV label="MTU" value={wan.mtu ?? "—"} mono />
        </div>
      )}
    </GatewayCard>
  );
}

function MonitorCard({ status, history }: { status: GatewayStatus | null; history: WanSample[] }) {
  const m = status?.wan.monitor;
  const rtt = history.map((s) => s.rttMs).filter((v): v is number => v != null);
  const loss = history.map((s) => s.lossPercent).filter((v): v is number => v != null);
  const health = status ? (m?.state ? wanHealth({ ...status.wan, unit_state: "active", link_up: true }) : "unknown") : "unknown";
  return (
    <GatewayCard
      title="WAN monitor"
      icon={<Radar className="h-3.5 w-3.5" />}
      testId="gw-card-monitor"
      action={status && <HealthBadge health={health} label={m?.state ?? "no data"} />}
    >
      {!status ? (
        <CardSkeleton rows={6} />
      ) : !m ? (
        <p className="text-sm text-mesh-text-mute">The WAN monitor has not reported yet.</p>
      ) : (
        <div>
          <div className="mb-2 grid grid-cols-2 gap-3">
            <div>
              <p className="text-[11px] uppercase tracking-wider text-mesh-text-mute">Latency</p>
              <p className="font-mono text-xl text-mesh-text">{m.rtt_avg_ms ?? "—"} ms</p>
              <Sparkline data={rtt} width={120} height={26} strokeClass="stroke-mesh-accent" />
            </div>
            <div>
              <p className="text-[11px] uppercase tracking-wider text-mesh-text-mute">Loss</p>
              <p className={`font-mono text-xl ${(m.loss_percent ?? 0) > 0 ? "text-[#fbbf24]" : "text-mesh-text"}`}>
                {m.loss_percent ?? "—"}%
              </p>
              <Sparkline data={loss} width={120} height={26} strokeClass="stroke-[#fbbf24]" />
            </div>
          </div>
          <KV label="Target" value={[m.monitor_ip, m.secondary_ip].filter(Boolean).join(", ") || "—"} mono />
          <KV
            label="Failed target"
            value={<span className={m.failed_targets ? "text-[#fb7185]" : undefined}>{m.failed_targets || "none"}</span>}
            mono
          />
          <KV label="State since" value={epochAgo(m.since)} />
          {m.pending_state && (
            <KV label="Pending" value={`${m.pending_state} (${m.pending_count ?? 0}/${m.consecutive ?? "?"})`} />
          )}
          <KV label="Checked" value={epochAgo(m.checked_at)} />
        </div>
      )}
    </GatewayCard>
  );
}

function ThroughputCard({ status, history }: { status: GatewayStatus | null; history: WanSample[] }) {
  const last = history[history.length - 1];
  const rx = history.map((s) => s.rxRate).filter((v): v is number => v != null);
  const tx = history.map((s) => s.txRate).filter((v): v is number => v != null);
  return (
    <GatewayCard
      title={`Throughput · ${status?.wan.ifname ?? "WAN"}`}
      icon={<Activity className="h-3.5 w-3.5" />}
      testId="gw-card-throughput"
    >
      {!status ? (
        <CardSkeleton rows={4} />
      ) : (
        <div className="space-y-3">
          <div className="grid grid-cols-2 gap-3">
            <div>
              <p className="flex items-center gap-1 text-[11px] uppercase tracking-wider text-mesh-text-mute">
                <ArrowDown className="h-3 w-3" /> Download
              </p>
              <p className="font-mono text-xl text-mesh-text" data-testid="gw-rx-rate">
                {last?.rxRate != null ? formatRate(last.rxRate) : "measuring…"}
              </p>
              <Sparkline data={rx} width={120} height={26} strokeClass="stroke-mesh-accent" />
            </div>
            <div>
              <p className="flex items-center gap-1 text-[11px] uppercase tracking-wider text-mesh-text-mute">
                <ArrowUp className="h-3 w-3" /> Upload
              </p>
              <p className="font-mono text-xl text-mesh-text" data-testid="gw-tx-rate">
                {last?.txRate != null ? formatRate(last.txRate) : "measuring…"}
              </p>
              <Sparkline data={tx} width={120} height={26} strokeClass="stroke-[#a78bfa]" />
            </div>
          </div>
          <KV label="Received" value={formatBytesShort(status.wan.rx_bytes)} mono />
          <KV label="Sent" value={formatBytesShort(status.wan.tx_bytes)} mono />
          <p className="text-[11px] text-mesh-text-mute">Rates from counter deltas, sampled every 5 s in this browser.</p>
        </div>
      )}
    </GatewayCard>
  );
}

function Meter({ label, used, total, percent }: { label: string; used?: string; total?: string; percent: number | null }) {
  return (
    <div className="space-y-1">
      <div className="flex justify-between text-sm">
        <span className="text-mesh-text-mute">{label}</span>
        <span className="font-mono text-[13px] text-mesh-text">
          {percent == null ? "—" : `${percent.toFixed(0)}%`}
          {used && total ? <span className="text-mesh-text-mute"> · {used} / {total}</span> : null}
        </span>
      </div>
      <Progress value={percent ?? 0} className={percent != null && percent > 90 ? "[&>div]:bg-[#fb7185]" : undefined} />
    </div>
  );
}

function SystemCard({ status }: { status: GatewayStatus | null }) {
  const sys = status?.system;
  const memUsed =
    sys?.mem_total_bytes != null && sys.mem_available_bytes != null ? sys.mem_total_bytes - sys.mem_available_bytes : null;
  const diskUsed =
    sys?.disk_total_bytes != null && sys.disk_available_bytes != null ? sys.disk_total_bytes - sys.disk_available_bytes : null;
  return (
    <GatewayCard title="System" icon={<Cpu className="h-3.5 w-3.5" />} testId="gw-card-system">
      {!sys ? (
        <CardSkeleton rows={5} />
      ) : (
        <div className="space-y-3">
          <Meter label={`CPU (${sys.cpu_count ?? "?"} cores)`} percent={sys.cpu_percent ?? null} />
          <Meter
            label="Memory"
            percent={memUsed != null && sys.mem_total_bytes ? (memUsed / sys.mem_total_bytes) * 100 : null}
            used={formatBytesShort(memUsed)}
            total={formatBytesShort(sys.mem_total_bytes)}
          />
          <Meter
            label="Disk"
            percent={diskUsed != null && sys.disk_total_bytes ? (diskUsed / sys.disk_total_bytes) * 100 : null}
            used={formatBytesShort(diskUsed)}
            total={formatBytesShort(sys.disk_total_bytes)}
          />
          <KV label="Load" value={sys.load?.map((l) => l.toFixed(2)).join("  ") ?? "—"} mono />
        </div>
      )}
    </GatewayCard>
  );
}

function ServicesCard({ status }: { status: GatewayStatus | null }) {
  return (
    <GatewayCard
      title="Services"
      icon={<Server className="h-3.5 w-3.5" />}
      testId="gw-card-services"
      action={
        <Link href="/gateway/services" className="text-xs text-mesh-accent hover:underline">
          Manage
        </Link>
      }
    >
      {!status ? (
        <CardSkeleton rows={6} />
      ) : (
        <ul className="divide-y divide-mesh-border">
          {status.services.map((s) => (
            <li key={s.name} className="flex items-center justify-between py-1.5 text-sm">
              <span className="font-mono text-[13px] text-mesh-text">{s.name}</span>
              <HealthBadge health={serviceHealth(s.active_state)} label={s.active_state} />
            </li>
          ))}
        </ul>
      )}
    </GatewayCard>
  );
}

function ConfigCard({
  status,
  tx,
  txError,
}: {
  status: GatewayStatus | null;
  tx: TransactionList | null;
  txError: string | null;
}) {
  const last = tx?.generations[0];
  return (
    <GatewayCard
      title="Configuration"
      icon={<GitCommitHorizontal className="h-3.5 w-3.5" />}
      testId="gw-card-config"
      action={
        <Link href="/gateway/history" className="text-xs text-mesh-accent hover:underline">
          History
        </Link>
      }
    >
      {!status ? (
        <CardSkeleton rows={4} />
      ) : (
        <div>
          <KV label="Current generation" value={status.generation.current ?? "none"} mono />
          <KV label="ETag" value={status.generation.etag ? status.generation.etag.replace(/"/g, "").slice(0, 12) : "—"} mono />
          <KV
            label="Pending"
            value={status.pending ? `generation ${status.pending.generation}` : "none"}
          />
          {tx ? (
            last ? (
              <>
                <KV label="Last change" value={`${epochAgo(last.created)} · ${last.actor || last.by}`} />
                {hideRedactedLines(last.summary) && (
                  <pre className="mt-2 max-h-24 overflow-hidden whitespace-pre-wrap rounded border border-mesh-border bg-mesh-bg/60 p-2 font-mono text-[11px] text-mesh-text-dim">
                    {hideRedactedLines(last.summary)}
                  </pre>
                )}
              </>
            ) : (
              <KV label="Last change" value="no history" />
            )
          ) : txError ? (
            <KV label="Last change" value={<span className="text-[#fb7185]">unavailable</span>} />
          ) : (
            <CardSkeleton rows={1} />
          )}
        </div>
      )}
    </GatewayCard>
  );
}

function DdnsCard({ ddns, error }: { ddns: DdnsStatus | null; error: string | null }) {
  const outOfSync = ddns?.records.filter((r) => r.in_sync === false).length ?? 0;
  return (
    <GatewayCard
      title="Dynamic DNS"
      icon={<Wifi className="h-3.5 w-3.5" />}
      testId="gw-card-ddns"
      action={
        <Link href="/gateway/ddns" className="text-xs text-mesh-accent hover:underline">
          Details
        </Link>
      }
    >
      {!ddns ? (
        error ? (
          <p className="text-sm text-[#fb7185]">DDNS status unavailable: {error}</p>
        ) : (
          <CardSkeleton rows={3} />
        )
      ) : ddns.records.length === 0 ? (
        <p className="text-sm text-mesh-text-mute">No DDNS record configured.</p>
      ) : (
        <div>
          <KV label="WAN IPv4" value={ddns.wan_ipv4 ?? "—"} mono />
          {ddns.records.map((r) => (
            <div key={r.name} className="flex items-center justify-between gap-2 py-1 text-sm">
              <span className="truncate font-mono text-[13px] text-mesh-text">{r.name}</span>
              <HealthBadge
                health={r.in_sync == null ? "unknown" : r.in_sync ? "up" : "down"}
                label={r.in_sync == null ? (r.proxied ? "proxied" : "unknown") : r.in_sync ? "in sync" : `stale: ${r.resolved ?? "?"}`}
              />
            </div>
          ))}
          {outOfSync > 0 && (
            <p className="mt-1 text-xs text-[#fb7185]">
              {outOfSync} record{outOfSync > 1 ? "s" : ""} point elsewhere than the WAN address.
            </p>
          )}
        </div>
      )}
    </GatewayCard>
  );
}
