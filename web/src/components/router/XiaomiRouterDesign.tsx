"use client";

/**
 * XiaomiRouterDesign — Xiaomi vendor wrapper for the literal-port
 * RouterPage. Xiaomi MiWiFi exposes neither pf-style firewall rules nor
 * DHCP leases via the public API, so the firewall + DHCP panels are
 * suppressed (the design source's `firewall` and `dhcp` slots become
 * optional in RouterPage). The interfaces table is populated from the
 * mesh topology (root + child node uplinks), preserving the design's
 * Interfaces panel chrome.
 */

import { useCallback, useMemo } from "react";
import { Network, RefreshCcw, Save } from "lucide-react";
import { useData } from "@/hooks/useData";
import {
  fetchXiaomiStatus,
  fetchXiaomiTopology,
  fetchXiaomiWanInfo,
  fetchXiaomiLanInfo,
} from "@/lib/api";
import { formatBytes } from "@/lib/format";
import { meshNodeLabel } from "@/lib/mesh-labels";
import {
  RouterPage,
  type RouterInterfaceRow,
  type RouterStatRow,
} from "@/components/router/RouterPage";
import type { RouterTab } from "@/components/router/RouterTabs";
import type { RouterHeaderMeta } from "@/components/router/RouterHeader";

const XIAOMI_TABS: RouterTab[] = [
  { id: "system", label: "System" },
  { id: "mesh", label: "Mesh" },
  { id: "wifi", label: "Wi-Fi" },
  { id: "wan", label: "WAN" },
  { id: "lan", label: "LAN" },
  { id: "devices", label: "Devices" },
];

/** MiWiFi reports bytes per second as a numeric string. */
function formatSpeed(value: string | null | undefined): string {
  const n = value ? Number(value) : NaN;
  return Number.isFinite(n) ? `${formatBytes(n)}/s` : "—";
}

const HEADER_ACTIONS = [
  { label: "Refresh", icon: RefreshCcw },
  { label: "Backup", icon: Save },
];

export default function XiaomiRouterDesign({
  activeTab,
  onTabChange,
}: {
  activeTab: string;
  onTabChange: (id: string) => void;
}) {
  const status = useData(useCallback(() => fetchXiaomiStatus(), []));
  const topology = useData(useCallback(() => fetchXiaomiTopology(), []));
  const wan = useData(useCallback(() => fetchXiaomiWanInfo(), []));
  const lan = useData(useCallback(() => fetchXiaomiLanInfo(), []));

  const headerMeta: RouterHeaderMeta[] = useMemo(() => {
    const meta: RouterHeaderMeta[] = [];
    if (status.data?.devices_online != null)
      meta.push({ label: `${status.data.devices_online} devices online` });
    if (wan.data?.wan_type) meta.push({ label: `WAN ${wan.data.wan_type}` });
    if (wan.data?.ip) meta.push({ label: wan.data.ip });
    if (status.data?.uptime)
      meta.push({ label: `uptime ${status.data.uptime}` });
    return meta;
  }, [status.data, wan.data]);

  const stats: RouterStatRow[] = useMemo(() => {
    const totalCount = status.data?.devices_total ?? 0;

    return [
      {
        k: "CPU",
        v: status.data?.cpu_load?.toString() ?? "—",
        u: "%",
        color: "var(--accent-cyan)",
      },
      {
        k: "Memory",
        v: status.data?.mem_usage?.toString() ?? "—",
        u: "%",
        color: "var(--accent-violet)",
      },
      {
        k: "Temperature",
        v: status.data?.temperature?.toString() ?? "—",
        u: "°C",
        color: "#fbbf24",
      },
      {
        k: "Devices online",
        v: status.data?.devices_online?.toString() ?? "—",
        u: totalCount > 0 ? `of ${totalCount}` : "",
        color: "#38bdf8",
      },
      {
        k: "WAN · RX",
        v: formatSpeed(status.data?.wan_download),
        u: "",
        color: "var(--accent-violet)",
      },
      {
        k: "WAN · TX",
        v: formatSpeed(status.data?.wan_upload),
        u: "",
        color: "var(--text)",
      },
    ];
  }, [status.data]);

  const ifaceRows: RouterInterfaceRow[] = useMemo(() => {
    const rows: RouterInterfaceRow[] = [];
    if (lan.data) {
      rows.push({
        name: "lan",
        type: "bridge",
        running: null,
        ip: lan.data.ip ?? "—",
        role: "LAN",
        mac: "—",
        mtu: "—",
        rx: null,
        tx: null,
      });
      for (const port of lan.data.ports ?? []) {
        rows.push({
          name: `lan${port.port ?? ""}`,
          type: "ethernet",
          running: (port.link_status ?? "").toLowerCase() === "up",
          ip: "—",
          role: port.speed ?? "—",
          mac: "—",
          mtu: "—",
          rx: null,
          tx: null,
        });
      }
    }
    if (wan.data) {
      rows.unshift({
        name: "wan",
        type: "ethernet",
        running: null,
        ip: wan.data.ip ?? "—",
        role: "WAN",
        mac: "—",
        mtu: "—",
        rx: null,
        tx: null,
      });
    }
    for (const node of topology.data?.nodes ?? []) {
      rows.push({
        name: meshNodeLabel(node),
        type: "mesh",
        running: !!node.online,
        ip: node.ip ?? "—",
        role: node.hardware ?? node.model ?? "—",
        mac: node.mac ?? "—",
        mtu: "—",
        rx: null,
        tx: null,
      });
    }
    return rows;
  }, [lan.data, wan.data, topology.data]);

  const totalIfaces = ifaceRows.length;
  const runningIfaces = ifaceRows.filter((r) => r.running).length;
  const downIfaces = ifaceRows.filter((r) => r.running === false).length;

  const connected = !!status.data?.reachable;
  const title = "Xiaomi Mesh";

  return (
    <RouterPage
      headerTitle={title}
      headerConnected={connected}
      headerStatusLabel={status.loading && !status.data ? "CHECKING" : undefined}
      headerIcon={Network}
      headerIconColor="#fbbf24"
      headerMeta={headerMeta}
      headerActions={HEADER_ACTIONS}
      stats={stats}
      tabs={XIAOMI_TABS}
      activeTab={activeTab}
      onTabChange={onTabChange}
      interfaces={ifaceRows}
      interfacesTotalsLabel={
        totalIfaces > 0
          ? `${totalIfaces} total · ${runningIfaces} up · ${downIfaces} down`
          : topology.loading || lan.loading || wan.loading
            ? "loading…"
            : "no data"
      }
      interfacesEmpty={
        topology.loading || lan.loading || wan.loading ? "Loading…" : undefined
      }
      // Xiaomi has no firewall / DHCP panels in the API surface.
      // The design source's `firewall` and `dhcp` slots stay collapsed.
    />
  );
}
