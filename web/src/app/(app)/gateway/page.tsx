"use client";

import { useEffect, useRef, useState } from "react";
import Link from "next/link";
import { GitBranch, RotateCw, Stethoscope } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { useApiFetch } from "@/hooks/useApiFetch";
import { useChange } from "@/components/changes";
import {
  Callout,
  Dot,
  GatewayApplyDialog,
  GatewayHeader,
  GatewayUnavailable,
  GenerationStrip,
  GwCard,
  KeyValues,
  Kpi,
  Meter,
  Pill,
  SkeletonGrid,
  Trend,
  generationTone,
  useCanWrite,
  useGatewayStatus,
} from "@/components/gateway-ops/GatewayUi";
import {
  RESTARTABLE_SERVICES,
  fmtBytes,
  fmtDuration,
  fmtEpoch,
  fmtRate,
  gatewayGet,
  submitGatewayChange,
  type GatewayStatus,
  type Generation,
} from "@/lib/gateway-ops";

const HISTORY = 60;

interface Sample {
  t: number;
  rtt: number | null;
  loss: number | null;
  rx: number | null;
  tx: number | null;
}

/** Keeps the last samples of the polled status (the API serves only the latest round). */
function useSamples(status: GatewayStatus | null) {
  const [samples, setSamples] = useState<Sample[]>([]);
  const last = useRef(0);
  useEffect(() => {
    if (!status || status.stale_since || status.server_time === last.current) return;
    last.current = status.server_time;
    const m = status.wan.monitor;
    setSamples((s) =>
      [
        ...s,
        { t: status.server_time, rtt: m?.rtt_avg_ms ?? null, loss: m?.loss_percent ?? null, rx: status.wan.rx_bytes ?? null, tx: status.wan.tx_bytes ?? null },
      ].slice(-HISTORY - 1),
    );
  }, [status]);
  const rates = samples.slice(1).map((s, i) => {
    const p = samples[i];
    const dt = s.t - p.t;
    const rate = (a: number | null, b: number | null) => (a == null || b == null || dt <= 0 || a < b ? 0 : ((a - b) * 8) / dt);
    return { down: rate(s.rx, p.rx), up: rate(s.tx, p.tx) };
  });
  return { samples, rates };
}

function monitorTone(state: string | undefined): "ok" | "warn" | "bad" | undefined {
  return state === "up" ? "ok" : state === "degraded" ? "warn" : state === "down" ? "bad" : undefined;
}

export default function GatewayOverviewPage() {
  const { data: status, error, mutate } = useGatewayStatus();
  const { revision } = useChange();
  const { data: gens, mutate: mutateGens } = useApiFetch("/api/v1/gateway/generations?limit=4", () =>
    gatewayGet<{ generations: Generation[] }>("/generations?limit=4"),
  );
  useEffect(() => {
    void mutate();
    void mutateGens();
  }, [revision, mutate, mutateGens]);
  const { samples, rates } = useSamples(status);
  const [restart, setRestart] = useState<string | null>(null);

  if (error && !status) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;

  const s = status;
  const m = s?.wan.monitor ?? null;
  const memUsed = s?.system.mem_total_bytes != null && s.system.mem_available_bytes != null ? s.system.mem_total_bytes - s.system.mem_available_bytes : null;
  const diskUsed = s?.system.disk_total_bytes != null && s.system.disk_available_bytes != null ? s.system.disk_total_bytes - s.system.disk_available_bytes : null;
  const session = s?.wan.connected_since ? s.server_time - s.wan.connected_since : null;
  const nowRate = rates.at(-1);

  return (
    <div className="space-y-4" data-testid="gateway-overview">
      <GatewayHeader
        title="Overview"
        status={s}
        sub={s ? <>{s.hostname} · {s.version}. WAN on {s.wan.ifname}.</> : "WAN, monitor, system and services of the Gateway."}
        actions={
          <>
            <Button variant="outline" asChild>
              <Link href="/gateway/diagnostics/">
                <Stethoscope className="h-4 w-4" /> Diagnostics
              </Link>
            </Button>
            <Button variant="outline" asChild>
              <Link href="/gateway/history/">
                <GitBranch className="h-4 w-4" /> History
              </Link>
            </Button>
          </>
        }
      />

      {s?.stale_since && (
        <Callout tone="warn" testId="gateway-stale">
          The Gateway did not answer; showing the last sample from {fmtEpoch(s.server_time)} (stale since {fmtEpoch(s.stale_since)}). Changes are disabled until it answers.
        </Callout>
      )}
      {s && (!s.wan.link_up || m?.state === "down" || m?.state === "degraded") && (
        <Callout tone={m?.state === "degraded" ? "warn" : "bad"} testId="gateway-wan-alert">
          WAN is {s.wan.link_up ? m?.state : "down"}
          {m?.failed_targets ? ` · failed targets ${m.failed_targets}` : ""}.
        </Callout>
      )}

      {!s ? (
        <SkeletonGrid />
      ) : (
        <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
          <Kpi
            testId="kpi-wan"
            label="WAN"
            value={s.wan.link_up ? "up" : "down"}
            tone={s.wan.link_up ? "ok" : "bad"}
            sub={<span className="font-mono">{s.wan.ipv4 ?? "no address"}</span>}
          />
          <Kpi
            testId="kpi-monitor"
            label="WAN monitor"
            value={m ? `${m.loss_percent ?? "—"}% loss · ${m.rtt_avg_ms ?? "—"} ms` : "no data"}
            tone={monitorTone(m?.state)}
            sub={m ? `${m.state ?? "unknown"} since ${fmtEpoch(m.since)}` : "monitor not running"}
          />
          <Kpi testId="kpi-uptime" label="Uptime" value={fmtDuration(s.uptime_secs)} sub={session != null ? `WAN session ${fmtDuration(session)}` : "no WAN session"} />
          <Kpi
            testId="kpi-generation"
            label="Generation"
            value={s.applied.generation ?? s.desired.generation ?? "—"}
            sub={s.pending_change_id ? "awaiting confirm" : `confirmed ${s.desired.generation ?? "—"}`}
          />
        </div>
      )}

      <div className="grid gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
        <div className="grid content-start gap-4">
          <GwCard title="WAN · PPPoE" testId="gateway-wan" right={s && <Pill tone={s.wan.unit_state === "active" ? "ok" : "bad"}>{s.wan.unit_state}</Pill>}>
            {!s ? (
              <Skeleton className="h-40" />
            ) : (
              <KeyValues
                rows={[
                  ["Interface", <span key="i" className="font-mono">{s.wan.ifname}</span>],
                  ["Public IPv4", <span key="ip" data-testid="wan-ipv4" className="font-mono">{s.wan.ipv4 ?? "—"}</span>],
                  ["Peer", <span key="p" className="font-mono">{s.wan.peer ?? "—"}</span>],
                  ["MTU", <span key="m" className="font-mono">{s.wan.mtu ?? "—"}</span>],
                  ["Session", s.wan.connected_since ? `up since ${fmtEpoch(s.wan.connected_since)} · ${fmtDuration(session)}` : "down"],
                  ["Since boot", `RX ${fmtBytes(s.wan.rx_bytes)} · TX ${fmtBytes(s.wan.tx_bytes)}`],
                ]}
              />
            )}
          </GwCard>

          <GwCard title="WAN monitor" testId="gateway-monitor" right={m && <Pill tone={monitorTone(m.state) ?? "off"}>{m.state ?? "unknown"}</Pill>}>
            {!s ? (
              <Skeleton className="h-32" />
            ) : !m ? (
              <p className="text-sm text-mesh-text-mute">The WAN monitor has not reported a round yet.</p>
            ) : (
              <div className="grid gap-3">
                <div className="flex flex-wrap gap-x-5 gap-y-1 text-sm text-mesh-text-dim">
                  <span>
                    loss <b className="text-mesh-text">{m.loss_percent ?? "—"}%</b>
                  </span>
                  <span>
                    RTT avg <b className="text-mesh-text">{m.rtt_avg_ms ?? "—"} ms</b>
                  </span>
                  <span>
                    targets <b className="font-mono text-mesh-text">{[m.monitor_ip || "peer", m.secondary_ip].filter(Boolean).join(", ")}</b>
                  </span>
                  {m.pending_state && (
                    <span>
                      moving to <b className="text-status-warning">{m.pending_state}</b> ({m.pending_count}/{m.consecutive})
                    </span>
                  )}
                </div>
                <Trend
                  testId="monitor-trend"
                  label="WAN latency, ms"
                  series={[{ name: "rtt", className: "stroke-status-online", values: samples.map((x) => x.rtt ?? 0) }]}
                />
                <p className="text-xs text-mesh-text-mute">
                  RTT of the last {samples.length} polls in this tab · last round {fmtEpoch(m.checked_at)} · state changes after {m.consecutive ?? "?"} rounds in a row.
                </p>
              </div>
            )}
          </GwCard>

          <GwCard title="WAN traffic" testId="gateway-traffic">
            <div className="grid gap-2">
              <Trend
                testId="traffic-trend"
                label="WAN traffic, bit/s"
                height={64}
                series={[
                  { name: "down", className: "stroke-mesh-accent", values: rates.map((r) => r.down) },
                  { name: "up", className: "stroke-mesh-primary", values: rates.map((r) => r.up) },
                ]}
              />
              <div className="flex flex-wrap gap-x-5 gap-y-1 text-xs text-mesh-text-mute">
                <span>
                  <span aria-hidden className="mr-1.5 inline-block h-0.5 w-3 bg-mesh-accent align-middle" />
                  download <b data-testid="rate-down" className="text-mesh-text">{fmtRate(nowRate?.down)}</b>
                </span>
                <span>
                  <span aria-hidden className="mr-1.5 inline-block h-0.5 w-3 bg-mesh-primary align-middle" />
                  upload <b className="text-mesh-text">{fmtRate(nowRate?.up)}</b>
                </span>
                <span>from {s?.wan.ifname ?? "WAN"} counters between polls</span>
              </div>
            </div>
          </GwCard>
        </div>

        <div className="grid content-start gap-4">
          <GenerationStrip status={s} />

          <GwCard title="System" testId="gateway-system">
            {!s ? (
              <Skeleton className="h-28" />
            ) : (
              <div className="grid gap-3">
                <Meter
                  label={`CPU · ${s.system.cpu_count ?? "?"} cores`}
                  value={s.system.cpu_percent ?? null}
                  detail={`${s.system.cpu_percent != null ? Math.round(s.system.cpu_percent) : "—"}% · load ${(s.system.load ?? []).map((l) => l.toFixed(2)).join(" ")}`}
                />
                <Meter
                  label="Memory"
                  value={memUsed != null && s.system.mem_total_bytes ? (memUsed / s.system.mem_total_bytes) * 100 : null}
                  detail={`${fmtBytes(memUsed)} / ${fmtBytes(s.system.mem_total_bytes)}`}
                />
                <Meter
                  label="Disk /"
                  value={diskUsed != null && s.system.disk_total_bytes ? (diskUsed / s.system.disk_total_bytes) * 100 : null}
                  detail={`${fmtBytes(diskUsed)} / ${fmtBytes(s.system.disk_total_bytes)}`}
                />
              </div>
            )}
          </GwCard>

          <ServicesCard status={s} onRestart={setRestart} />

          <GwCard
            title="Recent generations"
            testId="gateway-recent-generations"
            right={
              <Button size="sm" variant="ghost" asChild>
                <Link href="/gateway/history/">All</Link>
              </Button>
            }
          >
            {!gens ? (
              <Skeleton className="h-28" />
            ) : gens.generations.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">No generations yet.</p>
            ) : (
              <ul className="grid gap-2">
                {gens.generations.map((g) => (
                  <li key={g.generation} className="grid grid-cols-[3rem_minmax(0,1fr)_auto] items-center gap-2 text-sm">
                    <span className="font-mono text-mesh-text-mute">#{g.generation}</span>
                    <Link href={`/gateway/history/?gen=${g.generation}`} className="truncate text-mesh-text hover:text-mesh-accent">
                      {g.summary || `Generation ${g.generation}`}
                      <span className="block text-xs text-mesh-text-mute">{fmtEpoch(g.created_at)}</span>
                    </Link>
                    <Pill tone={generationTone(g.status)}>{g.status.replace("_", " ")}</Pill>
                  </li>
                ))}
              </ul>
            )}
          </GwCard>
        </div>
      </div>
      <RestartDialog key={restart ?? "none"} service={restart} onClose={() => setRestart(null)} />
    </div>
  );
}

function ServicesCard({ status, onRestart }: { status: GatewayStatus | null; onRestart: (unit: string) => void }) {
  const { allowed, reason } = useCanWrite("restart_service");
  const { pending } = useChange();
  return (
    <GwCard title="Services" testId="gateway-services" right={status && <span className="text-xs text-mesh-text-mute">{status.services.length} units</span>}>
      {!status ? (
        <Skeleton className="h-40" />
      ) : (
        <ul className="grid">
          {status.services.map((svc) => {
            const restartable = (RESTARTABLE_SERVICES as readonly string[]).includes(svc.name);
            return (
              <li key={svc.name} data-testid="gateway-service" data-unit={svc.name} className="grid grid-cols-[minmax(0,1fr)_auto_auto] items-center gap-3 border-b border-dashed border-mesh-border py-1.5 text-sm last:border-0">
                <span className="truncate font-mono text-mesh-text">{svc.name}</span>
                <span className="inline-flex items-center gap-1.5 text-mesh-text-dim">
                  <Dot tone={svc.active_state === "active" ? "ok" : svc.active_state === "activating" ? "warn" : "bad"} />
                  {svc.active_state}
                </span>
                {restartable ? (
                  <Button
                    size="sm"
                    variant="outline"
                    className="h-7"
                    disabled={!allowed || !!pending || !!status.stale_since}
                    title={reason ?? (pending ? "Another change is pending" : `Restart ${svc.name}`)}
                    onClick={() => onRestart(svc.name)}
                  >
                    <RotateCw className="h-3.5 w-3.5" /> Restart
                  </Button>
                ) : (
                  <span className="w-[5.5rem]" />
                )}
              </li>
            );
          })}
        </ul>
      )}
      <p className="mt-2 text-xs text-mesh-text-mute">Restart is a direct command: no new generation and no confirm window.</p>
    </GwCard>
  );
}

function RestartDialog({ service, onClose }: { service: string | null; onClose: () => void }) {
  const [typed, setTyped] = useState("");
  const wan = service === "ppp@wan";
  if (!service) return null;
  return (
    <GatewayApplyDialog
      open
      onOpenChange={(o) => !o && onClose()}
      direct
      title={`Restart ${service}`}
      description="systemctl restart on the Gateway, recorded with your name."
      applyLabel="Restart"
      disabled={wan && typed.trim() !== service}
      submit={() => submitGatewayChange({ operation: "restart_service", service }, `Restart ${service}`)}
    >
      {wan && (
        <div className="grid gap-2">
          <Callout tone="bad">
            <b>The internet goes down for several seconds.</b> PPPoE reconnects and the public address may change; every LAN client reconnects.
          </Callout>
          <label htmlFor="gw-typed" className="text-sm text-mesh-text-dim">
            Type <span className="font-mono text-mesh-text">{service}</span> to continue
          </label>
          <Input id="gw-typed" data-testid="restart-typed" className="font-mono" autoComplete="off" value={typed} onChange={(e) => setTyped(e.target.value)} />
        </div>
      )}
    </GatewayApplyDialog>
  );
}
