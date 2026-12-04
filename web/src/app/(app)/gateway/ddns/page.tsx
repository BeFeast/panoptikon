"use client";

import { useState } from "react";
import { RefreshCcw } from "lucide-react";
import { toast } from "sonner";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useGatewayTx } from "@/components/gateway/GatewayTxProvider";
import {
  CommandOutput,
  GatewayCard,
  GatewayHeader,
  HealthBadge,
  TableSkeleton,
} from "@/components/gateway/common";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  fetchGatewayDdns,
  forceGatewayDdnsUpdate,
  gatewayErrorMessage,
  GatewayError,
  type CommandResult,
  type DdnsStatus,
} from "@/lib/gateway";

export default function GatewayDdnsPage() {
  const { data, error, isLoading, mutate } = useApiFetch<DdnsStatus>("gateway:ddns", fetchGatewayDdns, {
    refreshInterval: 30_000,
  });
  const { editLock, refresh: refreshPending } = useGatewayTx();
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<CommandResult | null>(null);

  const forceUpdate = async () => {
    if (editLock) return;
    setRunning(true);
    try {
      const r = await forceGatewayDdnsUpdate();
      setResult(r);
      if (r.exit_code === 0 && !r.timed_out) toast.success("DDNS update finished");
      else toast.error(`DDNS update failed (exit ${r.exit_code ?? "timeout"})`);
      void mutate();
    } catch (e) {
      void refreshPending();
      if (e instanceof GatewayError && e.status === 404) toast.error("No DDNS record is configured");
      else toast.error(`DDNS update failed: ${gatewayErrorMessage(e)}`);
    } finally {
      setRunning(false);
    }
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader
          title="Dynamic DNS"
          subtitle="Records the gateway keeps pointed at its WAN address"
          onRefresh={() => void mutate()}
          refreshing={isLoading}
          actions={
            <Button size="sm" onClick={forceUpdate} disabled={running || Boolean(editLock) || !data || data.records.length === 0}>
              <RefreshCcw className={running ? "h-4 w-4 animate-spin motion-reduce:animate-none" : "h-4 w-4"} />
              {running ? "Updating…" : "Force update"}
            </Button>
          }
        />

        {error && !data ? (
          <ErrorState message={`DDNS status unavailable: ${error}`} onRetry={() => void mutate()} />
        ) : (
          <>
            <GatewayCard title="Records" testId="gw-ddns-records">
              {!data ? (
                <TableSkeleton rows={2} />
              ) : data.records.length === 0 ? (
                <p className="text-sm text-mesh-text-mute">
                  No DDNS record is configured. Records are part of the protected desired state (`ddns`) and are set with
                  the gateway CLI.
                </p>
              ) : (
                <>
                  <p className="mb-3 text-sm text-mesh-text-dim">
                    WAN IPv4 <span className="font-mono text-mesh-text">{data.wan_ipv4 ?? "unknown"}</span>
                  </p>
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Record</TableHead>
                        <TableHead>Provider</TableHead>
                        <TableHead>Public DNS value</TableHead>
                        <TableHead>WAN IPv4</TableHead>
                        <TableHead>State</TableHead>
                        <TableHead className="text-right">TTL</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {data.records.map((r) => (
                        <TableRow key={r.name} data-testid={`ddns-row-${r.name}`}>
                          <TableCell className="font-mono text-[13px]">{r.name}</TableCell>
                          <TableCell>
                            {r.provider}
                            {r.proxied && <span className="ml-1 text-xs text-mesh-text-mute">(proxied)</span>}
                          </TableCell>
                          <TableCell className="font-mono text-[13px]">{r.resolved ?? "—"}</TableCell>
                          <TableCell className="font-mono text-[13px]">{data.wan_ipv4 ?? "—"}</TableCell>
                          <TableCell>
                            <HealthBadge
                              health={r.in_sync == null ? "unknown" : r.in_sync ? "up" : "down"}
                              label={
                                r.in_sync == null
                                  ? r.proxied
                                    ? "proxied, not comparable"
                                    : "unresolved"
                                  : r.in_sync
                                    ? "in sync"
                                    : "out of sync"
                              }
                            />
                          </TableCell>
                          <TableCell className="text-right font-mono text-[13px]">{r.ttl}</TableCell>
                        </TableRow>
                      ))}
                    </TableBody>
                  </Table>
                </>
              )}
            </GatewayCard>

            <GatewayCard title="Updater runs" testId="gw-ddns-runs">
              {!data ? (
                <TableSkeleton rows={2} />
              ) : data.runs.length === 0 ? (
                <p className="text-sm text-mesh-text-mute">The updater has not run yet.</p>
              ) : (
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Unit</TableHead>
                      <TableHead>Result</TableHead>
                      <TableHead>Last start</TableHead>
                      <TableHead>Last exit</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {data.runs.map((run) => {
                      const ok = run.result === "success" && (run.exit_status ?? 0) === 0;
                      return (
                        <TableRow key={run.unit}>
                          <TableCell className="font-mono text-[13px]">{run.unit}</TableCell>
                          <TableCell>
                            <HealthBadge
                              health={run.result == null ? "unknown" : ok ? "up" : "down"}
                              label={`${run.result ?? "never"}${run.exit_status ? ` (exit ${run.exit_status})` : ""}`}
                            />
                          </TableCell>
                          <TableCell className="text-sm text-mesh-text-dim">{run.last_start || "—"}</TableCell>
                          <TableCell className="text-sm text-mesh-text-dim">{run.last_exit || "—"}</TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
              )}
            </GatewayCard>

            {result && (
              <GatewayCard title="Last forced update">
                <CommandOutput result={result} testId="gw-ddns-result" />
              </GatewayCard>
            )}
          </>
        )}
      </div>
    </PageTransition>
  );
}
