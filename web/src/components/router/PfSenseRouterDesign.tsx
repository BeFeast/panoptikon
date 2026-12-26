"use client";

/**
 * PfSenseRouterDesign — pfSense vendor wrapper for the literal-port
 * RouterPage. The page header, stats grid, tab strip and footer come from
 * the literal design recipe, while each tab's panel content is provided by
 * the dedicated `pfsense/tabs/*` components so hash sub-routes (`#system`,
 * `#interfaces`, `#firewall`, `#dhcp`, `#dns`, `#services`, `#routing`,
 * `#config`) render the matching pfSense section in place.
 */

import { useCallback, useMemo } from "react";
import { Shield, RefreshCcw, Save, TerminalSquare } from "lucide-react";
import { useData } from "@/hooks/useData";
import {
  fetchPfsenseStatus,
  fetchPfsenseInterfaces,
  fetchPfsenseFirewallRules,
  fetchPfsenseDhcpLeases,
} from "@/lib/api";
import {
  RouterPage,
  type RouterInterfaceRow,
  type RouterStatRow,
  DEFAULT_ROUTER_FOOTER_ACTIONS,
} from "@/components/router/RouterPage";
import type { RouterTab } from "@/components/router/RouterTabs";
import type { RouterHeaderMeta } from "@/components/router/RouterHeader";
import { SystemTab } from "@/components/pfsense/tabs/SystemTab";
import { InterfacesTab } from "@/components/pfsense/tabs/InterfacesTab";
import { FirewallTab } from "@/components/pfsense/tabs/FirewallTab";
import { DhcpTab } from "@/components/pfsense/tabs/DhcpTab";
import { DnsTab } from "@/components/pfsense/tabs/DnsTab";
import { ServicesTab } from "@/components/pfsense/tabs/ServicesTab";
import { RoutingTab } from "@/components/pfsense/tabs/RoutingTab";
import { ConfigTab } from "@/components/pfsense/tabs/ConfigTab";

const PFSENSE_TABS: RouterTab[] = [
  { id: "system", label: "System" },
  { id: "interfaces", label: "Interfaces" },
  { id: "firewall", label: "Firewall" },
  { id: "dhcp", label: "DHCP" },
  { id: "dns", label: "DNS" },
  { id: "services", label: "Services" },
  { id: "routing", label: "Routing" },
  { id: "config", label: "Config" },
];

const HEADER_ACTIONS = [
  { label: "Reload", icon: RefreshCcw },
  { label: "Backup", icon: Save },
  { label: "Open shell", icon: TerminalSquare, primary: true },
];

function ifaceTypeFromPfsense(t: string | null | undefined): string {
  if (!t) return "—";
  const lower = t.toLowerCase();
  if (lower.includes("bridge")) return "bridge";
  if (lower.includes("vlan")) return "vlan";
  if (lower.includes("wg") || lower.includes("wireguard")) return "wireguard";
  return lower.startsWith("eth") ? "ethernet" : lower;
}

export default function PfSenseRouterDesign({
  activeTab,
  onTabChange,
}: {
  activeTab: string;
  onTabChange: (id: string) => void;
}) {
  const status = useData(useCallback(() => fetchPfsenseStatus(), []));
  const interfaces = useData(useCallback(() => fetchPfsenseInterfaces(), []));
  const rules = useData(useCallback(() => fetchPfsenseFirewallRules(), []));
  const leases = useData(useCallback(() => fetchPfsenseDhcpLeases(), []));

  const headerMeta: RouterHeaderMeta[] = useMemo(() => {
    const meta: RouterHeaderMeta[] = [];
    if (status.data?.version) meta.push({ label: `pfSense ${status.data.version}` });
    if (status.data?.platform) meta.push({ label: status.data.platform });
    if (status.data?.hostname) meta.push({ label: status.data.hostname });
    if (status.data?.uptime)
      meta.push({ label: `uptime ${status.data.uptime}` });
    return meta;
  }, [status.data]);

  const stats: RouterStatRow[] = useMemo(() => {
    const memUsed = status.data?.memory_used;

    return [
      {
        k: "CPU",
        v: status.data?.cpu_usage?.toString() ?? "—",
        u: "%",
        color: "var(--accent-cyan)",
      },
      {
        k: "Memory",
        v: memUsed != null ? Math.round(memUsed / (1024 * 1024)).toString() : "—",
        u: "MB",
        color: "var(--accent-violet)",
      },
      {
        k: "Uptime",
        v: status.data?.uptime ?? "—",
        u: "",
        color: "#fbbf24",
      },
      {
        k: "Interfaces",
        v: interfaces.data?.length.toString() ?? "—",
        u: "",
        color: "#38bdf8",
      },
      {
        k: "Rules",
        v: rules.data?.length.toString() ?? "—",
        u: "FW",
        color: "var(--accent-violet)",
      },
      {
        k: "Leases",
        v: leases.data?.length.toString() ?? "—",
        u: "DHCP",
        color: "var(--text)",
      },
    ];
  }, [status.data, interfaces.data, rules.data, leases.data]);

  const ifaceRows: RouterInterfaceRow[] = useMemo(() => {
    return (interfaces.data ?? []).map((it) => ({
      name: it.descr ?? it.name,
      type: ifaceTypeFromPfsense(it.iface_type),
      running: (it.status ?? "").toLowerCase() === "up",
      ip: it.ip_address ?? "—",
      role: it.descr ?? it.name,
      mac: it.mac ?? "—",
      mtu: it.mtu != null ? String(it.mtu) : "—",
      rx: null, // pfSense API does not expose per-interface byte counters
      tx: null,
    }));
  }, [interfaces.data]);

  const totalIfaces = ifaceRows.length;
  const runningIfaces = ifaceRows.filter((r) => r.running).length;
  const downIfaces = ifaceRows.filter((r) => r.running === false).length;

  const connected = !!status.data?.reachable;
  const title = status.data?.hostname
    ? `pfSense · ${status.data.hostname}`
    : "pfSense Firewall";

  // Per-tab content. Each hash subroute (`#system`, `#interfaces`, etc.) maps
  // to one of these nodes. RouterPage renders only the entry matching
  // `activeTab` below the tabs strip, so direct URL load + tab clicks +
  // browser back/forward all swap the panel in place.
  const tabContent = useMemo(
    () => ({
      system: status.data ? <SystemTab status={status.data} /> : null,
      interfaces: <InterfacesTab />,
      firewall: <FirewallTab />,
      dhcp: <DhcpTab />,
      dns: <DnsTab />,
      services: <ServicesTab />,
      routing: <RoutingTab />,
      config: <ConfigTab />,
    }),
    [status.data],
  );

  return (
    <RouterPage
      headerTitle={title}
      headerConnected={connected}
      headerStatusLabel={status.loading && !status.data ? "CHECKING" : undefined}
      headerIcon={Shield}
      headerIconColor="#2563eb"
      headerMeta={headerMeta}
      headerActions={HEADER_ACTIONS}
      stats={stats}
      tabs={PFSENSE_TABS}
      activeTab={activeTab}
      onTabChange={onTabChange}
      interfaces={ifaceRows}
      interfacesTotalsLabel={
        totalIfaces > 0
          ? `${totalIfaces} total · ${runningIfaces} up · ${downIfaces} down`
          : interfaces.loading
            ? "loading…"
            : "no data"
      }
      interfacesEmpty={interfaces.loading ? "Loading…" : undefined}
      tabContent={tabContent}
      footer={{
        snapshotLabel: connected ? "Live pfSense state" : "pfSense state not available",
        driftLabel: status.data?.domain
          ? `domain · ${status.data.domain}`
          : undefined,
        actions: DEFAULT_ROUTER_FOOTER_ACTIONS,
      }}
    />
  );
}
