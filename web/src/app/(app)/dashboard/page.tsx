"use client";

/**
 * Overview (`/dashboard`) on the module shell.
 *
 * - Module strip: one tile per registry group with desired / applied /
 *   observed from that module's state endpoint (Gateway `/status` through
 *   the Controller proxy, `/ingress/state`, mesh health, devices, agents).
 * - WAN, DNS, DHCP (Gateway), Ingress hosts by health + certificate expiry,
 *   Wi-Fi mesh nodes, the pending change of the shared change workflow,
 *   "Needs a decision", alerts and the recent changes feed.
 *
 * A module without a backend shows an empty state; nothing is simulated.
 */
import Link from "next/link";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { History } from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { Skeleton } from "@/components/ui/skeleton";
import { useApiFetch } from "@/hooks/useApiFetch";
import { useWsEvent } from "@/lib/ws";
import { cn } from "@/lib/utils";
import {
  fetchAgents,
  fetchCaddyCertificates,
  fetchCaddyOverview,
  fetchCaddyProxyHosts,
  fetchDashboardStats,
  fetchMeshManageState,
  fetchRecentAlerts,
} from "@/lib/api";
import { fetchChanges, fetchIngressState, type Change } from "@/lib/changes";
import type { CaddyProxyHost } from "@/lib/types";
import {
  certSummary,
  checked,
  shapes,
  decisions as deriveDecisions,
  ingressCounts,
  moduleStrip,
  poolUsage,
  probeGateway,
  type DashboardInputs,
  type GatewayReservation,
  type Loaded,
} from "@/lib/dashboard";
import { moduleAvailability, modules } from "@/modules/registry";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";
import { useOptionalChange } from "@/components/changes";
import {
  AlertsCard,
  DecisionsCard,
  DhcpCard,
  DnsCard,
  IngressCard,
  MeshCard,
  ModuleStrip,
  PendingChangeCard,
  RecentChangesCard,
  WanCard,
  fmtDuration,
  type WanSample,
} from "./cards";
import s from "./dashboard.module.css";

/** `undefined` while loading, `null` on error, else the data. */
function loaded<T>(r: { data: T | null; error: string | null }): Loaded<T> {
  if (r.data !== null) return r.data;
  return r.error ? null : undefined;
}

const MAX_SAMPLES = 60;

export default function DashboardPage() {
  const change = useOptionalChange();
  const revision = change?.revision ?? 0;
  const pending = change?.pending ?? null;

  const { data: configuration } = useModuleConfiguration();
  const gatewayR = useApiFetch("dashboard:gateway:status", () => probeGateway("status", shapes.gatewayStatus), {
    refreshInterval: 10_000,
  });
  const gateway = loaded(gatewayR);
  const gwOk = gateway?.state === "ok";
  const gwOpts = { refreshInterval: 60_000 } as const;
  const dnsSettings = loaded(useApiFetch(gwOk ? "dashboard:gateway:dns-settings" : null, () => probeGateway("dns/settings", shapes.dnsSettings), gwOpts));
  const dnsHosts = loaded(useApiFetch(gwOk ? "dashboard:gateway:dns-hosts" : null, () => probeGateway("dns/hosts", shapes.list), gwOpts));
  const dhcpScope = loaded(useApiFetch(gwOk ? "dashboard:gateway:dhcp-scope" : null, () => probeGateway("dhcp/scope", shapes.dhcpScope), gwOpts));
  const leases = loaded(useApiFetch(gwOk ? "dashboard:gateway:dhcp-leases" : null, () => probeGateway("dhcp/leases", shapes.leases), gwOpts));
  const reservations = loaded(useApiFetch(gwOk ? "dashboard:gateway:dhcp-reservations" : null, () => probeGateway("dhcp/reservations", (v): v is GatewayReservation[] => Array.isArray(v)), gwOpts));

  const ingressR = useApiFetch(`dashboard:ingress-state:${revision}`, () => checked(fetchIngressState(), shapes.ingressState, "Ingress state"), { refreshInterval: 30_000, keepPreviousData: true });
  const hostsR = useApiFetch(`dashboard:caddy-hosts:${revision}`, () => checked(fetchCaddyProxyHosts(), (v): v is CaddyProxyHost[] => Array.isArray(v), "hosts"), { refreshInterval: 60_000, keepPreviousData: true });
  const overviewR = useApiFetch("dashboard:caddy-overview", () => checked(fetchCaddyOverview(), shapes.overview, "Caddy overview"), { refreshInterval: 60_000 });
  const certsR = useApiFetch("dashboard:caddy-certificates", () => checked(fetchCaddyCertificates(), shapes.certificates, "certificates"), { refreshInterval: 300_000 });
  const meshR = useApiFetch("dashboard:mesh-state", () => checked(fetchMeshManageState(), shapes.meshState, "mesh state"), { refreshInterval: 60_000 });
  const statsR = useApiFetch("dashboard:stats", () => checked(fetchDashboardStats(), shapes.stats, "stats"), { refreshInterval: 30_000 });
  const agentsR = useApiFetch("dashboard:agents", () => fetchAgents().then((a) => (Array.isArray(a) ? a : [])), { refreshInterval: 60_000 });
  const alertsR = useApiFetch("dashboard:alerts", () => fetchRecentAlerts(5).then((a) => (Array.isArray(a) ? a : [])), { refreshInterval: 30_000 });
  const changesR = useApiFetch(`dashboard:changes:${revision}`, () => checked(fetchChanges({ limit: 12 }), (v): v is Change[] => Array.isArray(v), "changes"), { refreshInterval: 30_000, keepPreviousData: true });

  useWsEvent(["device_online", "device_offline", "new_device", "agent_online", "agent_offline"], () => {
    statsR.mutate();
    agentsR.mutate();
    alertsR.mutate();
  });

  // WAN rate and RTT history, sampled from the Gateway counters while open.
  const prev = useRef<{ t: number; rx: number; tx: number } | null>(null);
  const [samples, setSamples] = useState<WanSample[]>([]);
  const status = gateway?.state === "ok" ? gateway.data : null;
  useEffect(() => {
    if (!status) return;
    const t = status.server_time;
    const rx = status.wan.rx_bytes ?? null;
    const tx = status.wan.tx_bytes ?? null;
    const p = prev.current;
    if (p && t <= p.t) return;
    let rxBps: number | null = null;
    let txBps: number | null = null;
    if (p && rx !== null && tx !== null && rx >= p.rx && tx >= p.tx) {
      rxBps = ((rx - p.rx) * 8) / (t - p.t);
      txBps = ((tx - p.tx) * 8) / (t - p.t);
    }
    prev.current = rx !== null && tx !== null ? { t, rx, tx } : null;
    const rtt = status.wan.monitor?.rtt_avg_ms ?? null;
    if (rxBps === null && rtt === null) return;
    setSamples((xs) => [...xs, { t, rxBps, txBps, rtt }].slice(-MAX_SAMPLES));
  }, [status]);

  const hosts = loaded(hostsR);
  const overview = loaded(overviewR);
  const counts = useMemo(() => {
    if (hosts === undefined) return undefined;
    if (hosts === null) return null;
    // The overview (health checks) is optional: without it hosts count as not checked.
    return ingressCounts(hosts, overview?.hosts ?? []);
  }, [hosts, overview]);
  const certsData = loaded(certsR);
  const certs = useMemo(
    () => (certsData ? certSummary(certsData.certificates, certsData.threshold_days) : certsData),
    [certsData],
  );
  const leaseList = leases?.state === "ok" ? leases.data.leases : null;
  const usage = useMemo(
    () => (dhcpScope?.state === "ok" && leaseList ? poolUsage(dhcpScope.data, leaseList) : null),
    [dhcpScope, leaseList],
  );

  const stats = loaded(statsR);
  const agents = loaded(agentsR);
  const changes = loaded(changesR);
  const inputs: DashboardInputs = {
    configuration,
    gateway,
    reservations: gwOk ? reservations : gateway === undefined ? undefined : null,
    ingress: loaded(ingressR),
    ingressCounts: counts,
    certs,
    mesh: loaded(meshR),
    stats,
    agents,
    pending,
  };
  const tiles = moduleStrip(inputs);
  const decisionItems = deriveDecisions(inputs);
  const decisionsReady = [inputs.gateway, inputs.ingress, inputs.ingressCounts, inputs.mesh, inputs.agents].every((x) => x !== undefined);
  const lastConfirmed = changes === undefined ? undefined : (changes ?? []).find((c) => c.status === "confirmed") ?? null;

  return (
    <PageTransition>
      <div className={s.root} data-testid="dashboard-root">
        <div className={s.ph}>
          <div>
            <div className={s.eyebrow}>Overview</div>
            <h1 className={s.h1} data-testid="dashboard-title">
              Home network
            </h1>
            <div className={s.sub}>
              Every module reports the same three things: desired, applied, observed. Open a tile to go to the module.
            </div>
          </div>
          <div className={s.acts}>
            {status && (
              <span className={s.pill} data-testid="gateway-pill">
                <span aria-hidden className={cn(s.dot, s[`dot-${tiles.find((t) => t.group === "gateway")?.tone ?? "off"}`])} />
                gen {status.desired.generation ?? "—"} · {tiles.find((t) => t.group === "gateway")?.status}
              </span>
            )}
            <Link href="/changes/" className={s.btn}>
              <History className="h-3.5 w-3.5" aria-hidden /> Changes
            </Link>
          </div>
        </div>

        <ModuleStrip tiles={tiles} />

        <div className={s.kpis} data-testid="dashboard-kpis">
          {modules.flatMap((entry) => {
            if (!entry.dashboardTile) return [];
            const available = moduleAvailability(entry, configuration) === "available";
            let label: string = entry.title;
            let value: ReactNode = <Skeleton className="mt-1 h-6 w-20" />;
            let note: ReactNode = null;
            switch (entry.dashboardTile) {
              case "gateway":
                if (gateway !== undefined) {
                  if (status) {
                    value = `gen ${status.desired.generation ?? "—"}`;
                    note = `uptime ${fmtDuration(status.uptime_secs)} · ${status.version}`;
                  } else {
                    const pinMismatch = gateway?.state === "down" && gateway.code === "gateway_server_pin_mismatch";
                    value = (
                      <span style={{ fontSize: 15 }}>
                        {pinMismatch
                          ? "pin mismatch"
                          : gateway?.state === "down"
                            ? "unreachable"
                            : gateway?.state === "absent" && gateway.code === "gateway_misconfigured"
                              ? "misconfigured"
                              : "not configured"}
                      </span>
                    );
                    note = pinMismatch
                      ? "Gateway server certificate key does not match configured SPKI pins"
                      : gateway?.state === "down"
                        ? "Controller cannot reach the Gateway API"
                        : "no Gateway API configured";
                  }
                }
                break;
              case "devices":
                label = "Devices";
                if (stats !== undefined) {
                  value = stats ? (
                    <>
                      {stats.devices_online}
                      <small>/ {stats.devices_total}</small>
                    </>
                  ) : "—";
                  note = "online / known";
                }
                break;
              case "agents":
                if (agents !== undefined) {
                  value = agents ? (
                    <>
                      {agents.filter((a) => a.is_online).length}
                      <small>/ {agents.length}</small>
                    </>
                  ) : "—";
                  note = "online / registered";
                }
                break;
              case "alerts":
                if (stats !== undefined) {
                  value = stats ? stats.alerts_unread : "—";
                  note = "unread";
                }
                break;
            }
            const inner = (
              <>
                <div className={s.kpiL}>{label}</div>
                <div className={s.kpiV}>{value}</div>
                {note && <div className={s.kpiN}>{note}</div>}
              </>
            );
            const props = { className: s.kpi, "data-testid": "dashboard-kpi", "data-kpi": entry.dashboardTile };
            return available && (entry.dashboardTile !== "gateway" || status) ? (
              <Link key={entry.id} href={entry.route} {...props}>
                {inner}
              </Link>
            ) : (
              <div key={entry.id} {...props}>
                {inner}
              </div>
            );
          })}
        </div>

        <div className={s.layout}>
          <div className={s.col}>
            <WanCard probe={gateway} samples={samples} />
            <div className={s.g2}>
              <DnsCard gateway={gateway} settings={dnsSettings} hosts={gwOk ? dnsHosts : undefined} />
              <DhcpCard gateway={gateway} scope={dhcpScope} leases={leases} reservations={reservations} usage={usage} />
            </div>
            <div className={s.g2}>
              <IngressCard state={loaded(ingressR)} counts={counts} certs={certs} />
              <MeshCard mesh={loaded(meshR)} />
            </div>
          </div>
          <div className={s.col}>
            <PendingChangeCard lastConfirmed={lastConfirmed} />
            <DecisionsCard items={decisionItems} ready={decisionsReady} />
            <AlertsCard alerts={loaded(alertsR)} unread={stats === undefined ? undefined : stats?.alerts_unread ?? null} />
            <RecentChangesCard changes={changes} />
          </div>
        </div>
      </div>
    </PageTransition>
  );
}
