"use client";

/**
 * XiaomiRouterDesign — Xiaomi wrapper of RouterPage. Every tab shows one part
 * of what the MiWiFi API returns. It has no firewall rules, DHCP leases or
 * interface counters, so there is nothing about them.
 */

import { useCallback, useMemo } from "react";
import { Network } from "lucide-react";
import { useData } from "@/hooks/useData";
import {
  fetchXiaomiStatus,
  fetchXiaomiWanInfo,
  fetchXiaomiLanInfo,
  fetchXiaomiWifiBands,
  fetchXiaomiWifiDevices,
  fetchXiaomiFirmware,
} from "@/lib/api";
import {
  FirmwareSection,
  SystemStats,
  WanInfoSection,
  WifiBandsSection,
  formatSpeed,
} from "@/components/XiaomiRouter";
import XiaomiMeshTopology from "@/components/XiaomiMeshTopology";
import {
  RouterPage,
  type RouterStatRow,
  stateBadge,
} from "@/components/router/RouterPage";
import { Mono, RouterPanel, emptyText } from "@/components/router/RouterPanel";
import type { RouterTab } from "@/components/router/RouterTabs";
import type { RouterHeaderMeta } from "@/components/router/RouterHeader";

const XIAOMI_TABS: RouterTab[] = [
  { id: "system", label: "System" },
  { id: "mesh", label: "Mesh" },
  { id: "wifi", label: "Wi-Fi" },
  { id: "wan", label: "WAN" },
  { id: "lan", label: "LAN" },
];

/** MiWiFi reports a share between 0 and 1. */
function percent(share: number | null | undefined): string {
  return share == null ? "—" : Math.round(share * 100).toString();
}

function WifiTab() {
  const bands = useData(useCallback(() => fetchXiaomiWifiBands(), []));
  const clients = useData(useCallback(() => fetchXiaomiWifiDevices(), []));
  if (!bands.data) {
    return (
      <div className="card t-small" style={{ padding: 24, color: "var(--text-mute)" }}>
        {emptyText(bands, "No Wi-Fi bands.")}
      </div>
    );
  }
  return <WifiBandsSection bands={bands.data} wifiDevices={clients.data ?? []} />;
}

function linkState(status: string | null): boolean | null {
  const value = status?.toLowerCase() ?? "";
  if (value === "up" || value === "1") return true;
  return value === "down" || value === "0" ? false : null;
}

function LanTab() {
  const lan = useData(useCallback(() => fetchXiaomiLanInfo(), []));
  const address = [lan.data?.ip, lan.data?.mask].filter(Boolean).join(" / ");
  return (
    <RouterPanel
      id="lan"
      title="LAN ports"
      label={address || undefined}
      grid="80px 1fr 1fr"
      head={["State", "Port", "Speed"]}
      empty={emptyText(lan, "The router reports no ports.")}
      rows={(lan.data?.ports ?? []).map((p, i) => ({
        key: String(p.port ?? i),
        cells: [
          stateBadge(linkState(p.link_status)),
          `lan${p.port ?? ""}`,
          <Mono key="speed">{p.speed}</Mono>,
        ],
      }))}
    />
  );
}

export default function XiaomiRouterDesign({
  activeTab,
  onTabChange,
}: {
  activeTab: string;
  onTabChange: (id: string) => void;
}) {
  const status = useData(useCallback(() => fetchXiaomiStatus(), []));
  const wan = useData(useCallback(() => fetchXiaomiWanInfo(), []));
  const firmware = useData(useCallback(() => fetchXiaomiFirmware(), []));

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
        v: percent(status.data?.cpu_load),
        u: "%",
        color: "var(--accent-cyan)",
      },
      {
        k: "Memory",
        v: percent(status.data?.mem_usage),
        u: "%",
        color: "var(--accent-violet)",
      },
      {
        k: "Temperature",
        v: status.data?.temperature?.toString() ?? "—",
        u: status.data?.temperature != null ? "°C" : "",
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
      stats={stats}
      tabs={XIAOMI_TABS}
      activeTab={activeTab}
      onTabChange={onTabChange}
      loading={status.loading || wan.loading}
      tabContent={{
        system: status.data?.reachable ? (
          <>
            <SystemStats status={status.data} />
            {firmware.data?.reachable && <FirmwareSection firmware={firmware.data} />}
          </>
        ) : null,
        mesh: <XiaomiMeshTopology />,
        wifi: <WifiTab />,
        wan: wan.data ? <WanInfoSection wan={wan.data} /> : null,
        lan: <LanTab />,
      }}
    />
  );
}
