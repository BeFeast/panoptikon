"use client";

import { useCallback, useEffect, useMemo } from "react";
import useSWR from "swr";
import { useOptionalChange } from "@/components/changes";
import { fetchCaddyProxyHosts, fetchDevices, fetchSettings, fetchXiaomiWifiDevices } from "@/lib/api";
import { buildCatalog, scannerFreshMs, type CatalogDevice } from "@/lib/catalog";
import {
  fetchGwForwards,
  fetchGwHosts,
  fetchGwLeases,
  fetchGwReservations,
  isGatewayUnavailable,
  type GwPortForward,
} from "@/lib/gateway-client";
import type { CaddyProxyHost } from "@/lib/types";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

export const CATALOG_KEYS = {
  devices: "/api/v1/devices",
  leases: "/api/v1/gateway/dhcp/leases",
  reservations: "/api/v1/gateway/dhcp/reservations",
  hosts: "/api/v1/gateway/dns/hosts",
  forwards: "/api/v1/gateway/nat/forwards",
  mesh: "/api/v1/xiaomi/wifi-devices",
  ingress: "/api/v1/caddy/proxy-hosts",
  settings: "/api/v1/settings",
} as const;

/** Optional sources: a missing integration is not an error for the catalog. */
const OPTIONAL = { shouldRetryOnError: false, revalidateOnReconnect: false } as const;

export type GatewayState = "loading" | "ok" | "unavailable" | "error";

export interface CatalogData {
  catalog: CatalogDevice[];
  forwards: GwPortForward[];
  ingress: CaddyProxyHost[];
  loading: boolean;
  error: string | null;
  gateway: GatewayState;
  gatewayError: string | null;
  /** The Controller may submit Gateway changes (capability `gateway:write`). */
  gatewayWritable: boolean;
  meshAvailable: boolean;
  /** How long a scanner IP counts as current (from the scan interval setting). */
  scanFreshMs: number;
  reload: () => Promise<void>;
}

export function useCatalog(): CatalogData {
  const devices = useSWR(CATALOG_KEYS.devices, fetchDevices);
  const leases = useSWR(CATALOG_KEYS.leases, fetchGwLeases, OPTIONAL);
  const reservations = useSWR(CATALOG_KEYS.reservations, fetchGwReservations, OPTIONAL);
  const hosts = useSWR(CATALOG_KEYS.hosts, fetchGwHosts, OPTIONAL);
  const forwards = useSWR(CATALOG_KEYS.forwards, fetchGwForwards, OPTIONAL);
  const mesh = useSWR(CATALOG_KEYS.mesh, fetchXiaomiWifiDevices, OPTIONAL);
  const ingress = useSWR(CATALOG_KEYS.ingress, fetchCaddyProxyHosts, OPTIONAL);
  const settings = useSWR(CATALOG_KEYS.settings, fetchSettings, OPTIONAL);
  const scanIntervalSeconds = settings.data?.scan_interval_seconds ?? null;
  const { data: modules } = useModuleConfiguration();

  const reload = useCallback(async () => {
    await Promise.all([devices, leases, reservations, hosts, forwards, mesh, ingress].map((s) => s.mutate()));
  }, [devices, leases, reservations, hosts, forwards, mesh, ingress]);

  // Re-read after every change transition (a confirmed reservation shows up).
  const change = useOptionalChange();
  const revision = change?.revision ?? 0;
  useEffect(() => {
    if (revision > 0) void reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revision]);

  const catalog = useMemo(
    () =>
      devices.data
        ? buildCatalog({
            devices: devices.data,
            leases: leases.data,
            reservations: reservations.data,
            hosts: hosts.data,
            forwards: forwards.data,
            mesh: mesh.data,
            ingress: ingress.data,
            scanIntervalSeconds,
          })
        : [],
    [devices.data, leases.data, reservations.data, hosts.data, forwards.data, mesh.data, ingress.data, scanIntervalSeconds],
  );

  const gwSources = [leases, reservations, hosts, forwards];
  const gwError = gwSources.map((s) => s.error).find(Boolean) as unknown;
  const gateway: GatewayState = gwSources.some((s) => s.data !== undefined)
    ? "ok"
    : gwError
      ? isGatewayUnavailable(gwError)
        ? "unavailable"
        : "error"
      : "loading";

  return {
    catalog,
    forwards: forwards.data ?? [],
    ingress: ingress.data ?? [],
    loading: !devices.data && !devices.error,
    error: devices.error ? (devices.error instanceof Error ? devices.error.message : String(devices.error)) : null,
    gateway,
    gatewayError: gwError instanceof Error ? gwError.message : null,
    gatewayWritable: gateway === "ok" && (modules?.capabilities.includes("gateway:write") ?? false),
    meshAvailable: mesh.data !== undefined,
    scanFreshMs: scannerFreshMs(scanIntervalSeconds),
    reload,
  };
}
