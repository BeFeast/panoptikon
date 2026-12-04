"use client";

import { useState } from "react";
import { RotateCw } from "lucide-react";
import { toast } from "sonner";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { useGatewayTx } from "@/components/gateway/GatewayTxProvider";
import {
  CommandOutput,
  GatewayCard,
  GatewayHeader,
  HealthBadge,
  TableSkeleton,
  useGatewayStatus,
} from "@/components/gateway/common";
import {
  gatewayErrorMessage,
  GatewayError,
  restartGatewayService,
  RESTARTABLE_SERVICES,
  type CommandResult,
  type RestartableService,
} from "@/lib/gateway";
import { serviceHealth } from "@/lib/gateway-utils";

const DESCRIPTIONS: Record<string, string> = {
  "ppp@wan": "PPPoE WAN session",
  unbound: "DNS resolver",
  dnsmasq: "DHCP server",
  chrony: "NTP server",
  "systemd-resolved": "Local stub resolver",
  nftables: "Firewall and NAT (reloaded by an apply)",
  "panoptikon-gw-api": "Gateway management API",
  "panoptikon-gw-wan-monitor.timer": "WAN monitor",
  "panoptikon-gw-ddns.timer": "DDNS updater",
};

const RESTART_WARNINGS: Partial<Record<RestartableService, string>> = {
  "ppp@wan": "The internet connection drops for a few seconds while PPPoE reconnects; the public IPv4 may change.",
  unbound: "LAN name resolution pauses for a moment.",
  dnsmasq: "DHCP pauses for a moment; existing leases stay valid.",
};

const isRestartable = (name: string): name is RestartableService =>
  (RESTARTABLE_SERVICES as readonly string[]).includes(name);

export default function GatewayServicesPage() {
  const { status, error, isLoading, mutate } = useGatewayStatus(5000);
  const { editLock, refresh: refreshPending } = useGatewayTx();
  const [target, setTarget] = useState<RestartableService | null>(null);
  const [busy, setBusy] = useState(false);
  const [last, setLast] = useState<{ name: string; result: CommandResult } | null>(null);

  const restart = async () => {
    if (!target || editLock) return;
    setBusy(true);
    try {
      const result = await restartGatewayService(target);
      setLast({ name: target, result });
      if (result.exit_code === 0 && !result.timed_out) toast.success(`${target} restarted`);
      else toast.error(`${target} restart failed (exit ${result.exit_code ?? "timeout"})`);
    } catch (e) {
      void refreshPending();
      if (e instanceof GatewayError && e.status === 409) {
        toast.error("A configuration change is pending; confirm or roll it back first");
      } else {
        toast.error(`Restart failed: ${gatewayErrorMessage(e)}`);
      }
    } finally {
      setBusy(false);
      setTarget(null);
      void mutate();
    }
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader
          title="Gateway services"
          subtitle="systemd units of the gateway; restart the ones the API allows"
          onRefresh={() => void mutate()}
          refreshing={isLoading}
        />

        {error && !status ? (
          <ErrorState message={`Gateway unreachable: ${error}`} onRetry={() => void mutate()} />
        ) : (
          <GatewayCard title="Services" testId="gw-services">
            {!status ? (
              <TableSkeleton rows={6} />
            ) : (
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>Unit</TableHead>
                    <TableHead>Role</TableHead>
                    <TableHead>State</TableHead>
                    <TableHead className="text-right">Action</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {status.services.map((s) => (
                    <TableRow key={s.name} data-testid={`gw-service-${s.name}`}>
                      <TableCell className="font-mono text-[13px]">{s.name}</TableCell>
                      <TableCell className="text-sm text-mesh-text-dim">{DESCRIPTIONS[s.name] ?? "—"}</TableCell>
                      <TableCell>
                        <HealthBadge health={serviceHealth(s.active_state)} label={s.active_state} />
                      </TableCell>
                      <TableCell className="text-right">
                        {isRestartable(s.name) ? (
                          <Button
                            size="sm"
                            variant="outline"
                            className="border-mesh-border-strong"
                            onClick={() => setTarget(s.name as RestartableService)}
                            disabled={busy || Boolean(editLock)}
                            aria-label={`Restart ${s.name}`}
                          >
                            <RotateCw className="h-4 w-4" /> Restart
                          </Button>
                        ) : (
                          <span className="text-xs text-mesh-text-mute">managed by apply</span>
                        )}
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            )}
          </GatewayCard>
        )}

        {last && (
          <GatewayCard title={`Last restart · ${last.name}`}>
            <CommandOutput result={last.result} testId="gw-restart-result" />
          </GatewayCard>
        )}
      </div>

      <AlertDialog open={!!target} onOpenChange={(open) => !open && !busy && setTarget(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Restart {target}?</AlertDialogTitle>
            <AlertDialogDescription>
              {(target && RESTART_WARNINGS[target]) ?? "The service restarts now."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={(e) => {
                e.preventDefault();
                void restart();
              }}
              disabled={busy || Boolean(editLock)}
            >
              {busy ? "Restarting…" : "Restart"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </PageTransition>
  );
}
