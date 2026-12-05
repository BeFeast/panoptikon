"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { RefreshCw, ScrollText } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useChange } from "@/components/changes";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  Callout,
  GatewayApplyDialog,
  GatewayHeader,
  GatewayUnavailable,
  GwCard,
  KeyValues,
  Kpi,
  Pill,
  SkeletonGrid,
  useCanWrite,
  useGatewayStatus,
} from "@/components/gateway-ops/GatewayUi";
import { gatewayGet, submitGatewayChange, type DdnsStatus } from "@/lib/gateway-ops";

function syncPill(r: DdnsStatus["records"][number]) {
  if (r.in_sync === true) return <Pill tone="ok">in sync</Pill>;
  if (r.in_sync === false) return <Pill tone="bad">out of sync</Pill>;
  return <Pill tone="off">{r.proxied ? "proxied" : "unknown"}</Pill>;
}

export default function GatewayDdnsPage() {
  const { data: status } = useGatewayStatus(15_000);
  const { revision } = useChange();
  const { data, error, mutate } = useApiFetch("/api/v1/gateway/ddns", () => gatewayGet<DdnsStatus>("/ddns"), { refreshInterval: 15_000 });
  useEffect(() => {
    void mutate();
  }, [revision, mutate]);
  const { allowed, reason } = useCanWrite("update_ddns");
  const { pending } = useChange();
  const [open, setOpen] = useState(false);

  if (error && !data) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;
  const names = data?.records.map((r) => r.name).join(", ") || "the DDNS records";
  const outOfSync = data?.records.filter((r) => r.in_sync === false).length ?? 0;

  return (
    <div className="space-y-4" data-testid="gateway-ddns">
      <GatewayHeader
        title="DDNS"
        status={status}
        sub="Keeps the public A record pointing at the WAN address. The Gateway updates it on every PPPoE ip-up and by a timer."
        actions={
          <Button
            data-testid="ddns-force"
            disabled={!allowed || !!pending || !data}
            title={reason ?? (pending ? "Another change is pending" : undefined)}
            onClick={() => setOpen(true)}
          >
            <RefreshCw className="h-4 w-4" /> Force update
          </Button>
        }
      />
      {!data ? (
        <SkeletonGrid count={3} />
      ) : (
        <div className="grid gap-3 sm:grid-cols-3">
          <Kpi testId="kpi-ddns-wan" label="WAN IPv4" value={<span className="font-mono">{data.wan_ipv4 ?? "—"}</span>} sub={status ? `${status.wan.ifname}, current session` : undefined} />
          <Kpi testId="kpi-ddns-records" label="Records" value={data.records.length} sub={data.records.map((r) => r.provider).filter((v, i, a) => a.indexOf(v) === i).join(", ") || "none configured"} />
          <Kpi
            testId="kpi-ddns-state"
            label="State"
            value={data.records.length === 0 ? "—" : outOfSync ? `${outOfSync} out of sync` : "in sync"}
            tone={data.records.length === 0 ? undefined : outOfSync ? "bad" : "ok"}
            sub="public resolver answer vs WAN address"
          />
        </div>
      )}
      <div className="grid gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
        <div className="grid content-start gap-4">
          <GwCard title="Records" testId="ddns-records" flush>
            {!data ? (
              <Skeleton className="m-4 h-24" />
            ) : data.records.length === 0 ? (
              <p className="p-4 text-sm text-mesh-text-mute">No DDNS records in the desired state.</p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full min-w-[34rem] text-sm">
                  <thead>
                    <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                      <th className="px-4 py-2 font-medium">Name</th>
                      <th className="px-4 py-2 font-medium">Provider</th>
                      <th className="hidden px-4 py-2 font-medium md:table-cell">TTL</th>
                      <th className="hidden px-4 py-2 font-medium md:table-cell">Proxied</th>
                      <th className="px-4 py-2 font-medium">Resolved</th>
                      <th className="px-4 py-2 font-medium">Sync</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.records.map((r) => (
                      <tr key={r.name} data-testid="ddns-record" className="border-b border-mesh-border/60">
                        <td className="px-4 py-2 font-mono font-semibold text-mesh-text">{r.name}</td>
                        <td className="px-4 py-2 text-mesh-text-dim">
                          {r.provider}
                          <div className="text-xs text-mesh-text-mute">API token on the Gateway, never shown</div>
                        </td>
                        <td className="hidden px-4 py-2 font-mono md:table-cell">{r.ttl}</td>
                        <td className="hidden px-4 py-2 md:table-cell">{r.proxied ? "yes" : "no"}</td>
                        <td className="px-4 py-2 font-mono">{r.resolved ?? "—"}</td>
                        <td className="px-4 py-2">{syncPill(r)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </GwCard>
          <GwCard
            title="Updater runs"
            testId="ddns-runs"
            right={
              <Button size="sm" variant="ghost" asChild>
                <Link href="/gateway/logs/?unit=panoptikon-gw-ddns">
                  <ScrollText className="h-4 w-4" /> Log
                </Link>
              </Button>
            }
            flush
          >
            {!data ? (
              <Skeleton className="m-4 h-24" />
            ) : data.runs.length === 0 ? (
              <p className="p-4 text-sm text-mesh-text-mute">No runs recorded.</p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full min-w-[34rem] text-sm">
                  <thead>
                    <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                      <th className="px-4 py-2 font-medium">Unit</th>
                      <th className="px-4 py-2 font-medium">Last start</th>
                      <th className="px-4 py-2 font-medium">Result</th>
                      <th className="hidden px-4 py-2 font-medium md:table-cell">State</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.runs.map((r) => (
                      <tr key={r.unit} data-testid="ddns-run" className="border-b border-mesh-border/60">
                        <td className="px-4 py-2 font-mono text-xs">{r.unit}</td>
                        <td className="px-4 py-2 font-mono text-xs text-mesh-text-dim">{r.last_start ?? "never"}</td>
                        <td className="px-4 py-2">
                          {r.result ? <Pill tone={r.result === "success" ? "ok" : "bad"}>{r.result}</Pill> : <span className="text-mesh-text-mute">—</span>}
                          {r.exit_status != null && <span className="ml-2 text-xs text-mesh-text-mute">exit {r.exit_status}</span>}
                        </td>
                        <td className="hidden px-4 py-2 text-mesh-text-dim md:table-cell">{r.active_state ?? "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </GwCard>
        </div>
        <div className="grid content-start gap-4">
          <GwCard title="How it updates">
            <KeyValues
              rows={[
                ["On WAN up", "a PPPoE ip-up hook runs the updater after every session start"],
                ["Timer", <span key="t" className="font-mono">panoptikon-gw-ddns.timer</span>],
                ["Force update", "one run of panoptikon-gw-ddns-force now; a direct command"],
                ["Check", "a public resolver's answer compared with the WAN address"],
              ]}
            />
          </GwCard>
          <Callout tone="warn" testId="ddns-protected">
            <b>Records are protected in contract v1.1.</b> The API refuses changes to <span className="font-mono">ddns</span>, so records cannot be
            added or edited here; only Force update works.
          </Callout>
          {reason && data && <p className="text-xs text-mesh-text-mute">{reason}</p>}
        </div>
      </div>
      <GatewayApplyDialog
        open={open}
        onOpenChange={setOpen}
        direct
        title={`Force DDNS update: ${names}`}
        description="Runs the DDNS updater once on the Gateway. The record changes only when it differs from the WAN address."
        applyLabel="Run now"
        submit={() => submitGatewayChange({ operation: "update_ddns" }, `Force DDNS update: ${names}`)}
      />
    </div>
  );
}
