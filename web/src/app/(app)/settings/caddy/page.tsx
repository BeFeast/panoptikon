"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { ArrowLeft, Loader2, RefreshCw, Zap } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { CaddySettingsCard } from "@/components/caddy/CaddySettingsCard";
import { CaddySyncStatusBadge } from "@/components/caddy/CaddySyncStatusBadge";
import { CaddyPlanDialog } from "@/components/caddy/CaddyPlanDialog";
import { fetchCaddyStatus, syncCaddyConfig, testCaddyConnection } from "@/lib/api";
import type { CaddyStatus } from "@/lib/types";

/** Caddy connection, admin gate, ACME / DNS-01 and certificate probe settings. */
export default function CaddySettingsPage() {
  const [status, setStatus] = useState<CaddyStatus | null>(null);
  const [testing, setTesting] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [showPlan, setShowPlan] = useState(false);

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await fetchCaddyStatus());
    } catch {
      // advisory
    }
  }, []);

  useEffect(() => {
    refreshStatus();
  }, [refreshStatus]);

  async function handleTestConnection() {
    setTesting(true);
    try {
      const result = await testCaddyConnection();
      (result.success ? toast.success : toast.error)(result.message);
      refreshStatus();
    } catch {
      toast.error("Failed to test connection");
    } finally {
      setTesting(false);
    }
  }

  async function handleSync() {
    if (status?.managed) {
      setShowPlan(true);
      return;
    }
    setSyncing(true);
    try {
      const r = await syncCaddyConfig();
      if (r.skipped) toast.info("Sync skipped: Caddy is unmanaged");
      else if (r.ok) toast.success(`Caddy config synced (${r.route_count} routes)`);
      else toast.error(`Caddy sync failed: ${r.error}`);
    } catch {
      toast.error("Failed to sync config to Caddy");
    } finally {
      setSyncing(false);
      refreshStatus();
    }
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-col gap-3 md:flex-row md:items-end md:justify-between">
        <div>
          <Link href="/settings" className="inline-flex items-center gap-1.5 text-sm text-mesh-text-dim hover:text-mesh-text">
            <ArrowLeft className="h-4 w-4" />
            Settings
          </Link>
          <h1 className="t-h1 mt-2 text-mesh-text">Caddy settings</h1>
          <p className="mt-1 text-sm text-mesh-text-dim">
            Admin API connection, admin gate, TLS automation and certificate probing for the Ingress module. Hosts live in{" "}
            <Link href="/caddy/" className="text-mesh-accent hover:underline">
              Ingress → Hosts
            </Link>
            .
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {status && <CaddySyncStatusBadge status={status} />}
          <Button variant="outline" size="sm" onClick={handleTestConnection} disabled={testing}>
            {testing ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Zap className="h-3.5 w-3.5" />}
            Test Connection
          </Button>
          <Button variant="outline" size="sm" onClick={handleSync} disabled={syncing}>
            <RefreshCw className={`h-3.5 w-3.5 ${syncing ? "animate-spin" : ""}`} />
            Sync to Caddy
          </Button>
        </div>
      </div>
      <CaddySettingsCard onSaved={refreshStatus} />
      <CaddyPlanDialog open={showPlan} onOpenChange={setShowPlan} onPushed={refreshStatus} />
    </div>
  );
}
