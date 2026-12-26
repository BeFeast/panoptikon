"use client";

/**
 * MikrotikRouterDesign — vendor wrapper around the literal-port RouterPage.
 *
 * Every tab shows one part of the router and changes nothing. The older
 * <MikrotikRouter />, which also edits, opens with `?legacy=1`.
 *
 * Token substitutions per task brief are applied inside RouterPage; this
 * wrapper only emits prop data and is colour-free.
 */

import { useCallback, useMemo, type ReactNode } from "react";
import { Router as RouterIcon } from "lucide-react";
import { useData } from "@/hooks/useData";
import {
  fetchMikrotikStatus,
  fetchMikrotikInterfaces,
  fetchMikrotikFirewall,
  fetchMikrotikDhcpLeases,
  fetchMikrotikDns,
  fetchMikrotikRoutes,
  fetchMikrotikVlans,
  fetchMikrotikWireguard,
} from "@/lib/api";
import {
  DnsPanel,
  RoutesTable,
  SystemTab,
  WireGuardPanel,
} from "@/components/MikrotikRouter";
import {
  RouterPage,
  type RouterStatRow,
  actionBadge,
  ifaceTypeBadge,
  stateBadge,
} from "@/components/router/RouterPage";
import { Mono, RouterPanel, emptyText } from "@/components/router/RouterPanel";
import type { RouterTab } from "@/components/router/RouterTabs";
import type { RouterHeaderMeta } from "@/components/router/RouterHeader";
import type {
  MikrotikDhcpLease,
  MikrotikFirewall,
  MikrotikInterface,
} from "@/lib/types";

const MIKROTIK_TABS: RouterTab[] = [
  { id: "system", label: "System" },
  { id: "interfaces", label: "Interfaces" },
  { id: "vlans", label: "VLANs" },
  { id: "routes", label: "Routes" },
  { id: "dhcp", label: "DHCP" },
  { id: "firewall", label: "Firewall" },
  { id: "nat", label: "NAT" },
  { id: "dns", label: "DNS" },
  { id: "wireguard", label: "WireGuard" },
];

function parseBytesString(value: string | null | undefined): number | null {
  // RouterOS reports byte counters as numeric strings. Convert to GB.
  if (!value) return null;
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  return n / 1_000_000_000;
}

/** Sum of the counters that are there, null when there is none. */
function sumCounters(values: (number | null)[]): number | null {
  const known = values.filter((v) => v !== null);
  return known.length > 0 ? known.reduce((a, b) => a + b, 0) : null;
}

function ifaceTypeFromOs(t: string | null | undefined): string {
  if (!t) return "—";
  const lower = t.toLowerCase();
  if (lower.includes("bridge")) return "bridge";
  if (lower.includes("vlan")) return "vlan";
  if (lower.includes("wg") || lower.includes("wireguard")) return "wireguard";
  return lower.startsWith("eth") ? "ethernet" : lower;
}

type Source<T> = { data: T | null; loading: boolean; error: string | null };

function InterfacesPanel({ source }: { source: Source<MikrotikInterface[]> }) {
  const list = source.data ?? [];
  const running = list.filter((it) => it.running).length;
  const gb = (value: string | null) => parseBytesString(value)?.toFixed(1);
  return (
    <RouterPanel
      id="interfaces"
      title="Interfaces"
      label={list.length > 0 ? `${list.length} total · ${running} running · ${list.length - running} down` : undefined}
      grid="60px 1.4fr 90px 1.2fr 1.4fr 60px 70px 70px"
      head={["State", "Interface", "Type", "IP / comment", "MAC", "MTU", "RX GB", "TX GB"]}
      empty={emptyText(source, "No interfaces.")}
      rows={list.map((it) => ({
        key: it.name,
        dim: it.disabled,
        cells: [
          stateBadge(it.running),
          it.name,
          ifaceTypeBadge(ifaceTypeFromOs(it.iface_type)),
          <Mono key="ip">
            {[it.ip_address, it.comment].filter(Boolean).join(" · ") || undefined}
          </Mono>,
          <Mono key="mac">{it.mac}</Mono>,
          <Mono key="mtu">{it.mtu}</Mono>,
          <Mono key="rx">{gb(it.rx_bytes)}</Mono>,
          <Mono key="tx">{gb(it.tx_bytes)}</Mono>,
        ],
      }))}
    />
  );
}

function ruleCount(rules: { disabled: boolean }[]): string {
  const disabled = rules.filter((r) => r.disabled).length;
  return `${rules.length} ${rules.length === 1 ? "rule" : "rules"} · ${disabled} disabled`;
}

function FirewallPanel({ source }: { source: Source<MikrotikFirewall> }) {
  const rules = source.data?.filter_rules ?? [];
  return (
    <RouterPanel
      id="firewall"
      title="Firewall rules"
      label={rules.length > 0 ? ruleCount(rules) : undefined}
      grid="30px 80px 90px 1fr 1fr 1.4fr 80px"
      head={["#", "Chain", "Action", "Source", "Destination", "Comment", "Packets"]}
      empty={emptyText(source, "No firewall rules.")}
      rows={rules.map((r, i) => ({
        key: r.id ?? String(i),
        dim: r.disabled,
        cells: [
          <Mono key="i">{i}</Mono>,
          <Mono key="chain">{r.chain}</Mono>,
          actionBadge((r.action ?? "accept").toLowerCase()),
          <Mono key="src">{r.src_address ?? "any"}</Mono>,
          <Mono key="dst">{r.dst_address ?? "any"}</Mono>,
          r.comment,
          <Mono key="packets">{r.packets}</Mono>,
        ],
      }))}
    />
  );
}

function NatPanel({ source }: { source: Source<MikrotikFirewall> }) {
  const rules = source.data?.nat_rules ?? [];
  const target = (address: string | null, port: string | null) =>
    [address, port].filter(Boolean).join(":") || undefined;
  return (
    <RouterPanel
      id="nat"
      title="NAT rules"
      label={rules.length > 0 ? ruleCount(rules) : undefined}
      grid="30px 80px 100px 70px 1fr 1fr 1.4fr"
      head={["#", "Chain", "Action", "Protocol", "Destination", "To", "Comment"]}
      empty={emptyText(source, "No NAT rules.")}
      rows={rules.map((r, i) => ({
        key: r.id ?? String(i),
        dim: r.disabled,
        cells: [
          <Mono key="i">{i}</Mono>,
          <Mono key="chain">{r.chain}</Mono>,
          actionBadge((r.action ?? "accept").toLowerCase()),
          <Mono key="protocol">{r.protocol ?? "any"}</Mono>,
          <Mono key="dst">{target(r.dst_address, r.dst_port) ?? "any"}</Mono>,
          <Mono key="to">{target(r.to_addresses, r.to_ports)}</Mono>,
          r.comment,
        ],
      }))}
    />
  );
}

function DhcpPanel({ source }: { source: Source<MikrotikDhcpLease[]> }) {
  const leases = source.data ?? [];
  return (
    <RouterPanel
      id="dhcp"
      title="DHCP leases"
      label={leases.length > 0 ? `${leases.length} · ${leases.filter((l) => !l.dynamic).length} static` : undefined}
      grid="1fr 1.2fr 1.2fr 1fr 90px"
      head={["Address", "Name", "MAC", "Server", "Expires"]}
      empty={emptyText(source, "No leases.")}
      rows={leases.map((l) => ({
        key: `${l.address}-${l.mac_address}`,
        cells: [
          <Mono key="address">{l.address}</Mono>,
          l.host_name ?? "—",
          <Mono key="mac">{l.mac_address}</Mono>,
          <Mono key="server">{l.server}</Mono>,
          <Mono key="expires">{l.dynamic ? l.expires_after : "static"}</Mono>,
        ],
      }))}
    />
  );
}

// The tabs below load their data when they are opened.

function VlansPanel() {
  const source = useData(useCallback(() => fetchMikrotikVlans(), []));
  return (
    <RouterPanel
      id="vlans"
      title="VLANs"
      grid="80px 1fr 1fr 80px"
      head={["VLAN ID", "Name", "Interface", "MTU"]}
      empty={emptyText(source, "No VLANs.")}
      rows={(source.data ?? []).map((v, i) => ({
        key: v.id ?? String(i),
        cells: [
          <Mono key="id">{v.vlan_id}</Mono>,
          v.name ?? "—",
          <Mono key="interface">{v.interface}</Mono>,
          <Mono key="mtu">{v.mtu}</Mono>,
        ],
      }))}
    />
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="card" style={{ padding: 14 }}>
      <h3 className="t-h3" style={{ marginBottom: 10 }}>
        {title}
      </h3>
      {children}
    </div>
  );
}

function RoutesSection() {
  const source = useData(useCallback(() => fetchMikrotikRoutes(), []));
  return (
    <Section title="Routes">
      <RoutesTable data={source.data} loading={source.loading} error={source.error} />
    </Section>
  );
}

function DnsSection() {
  const source = useData(useCallback(() => fetchMikrotikDns(), []));
  return (
    <Section title="DNS">
      <DnsPanel data={source.data} loading={source.loading} error={source.error} />
    </Section>
  );
}

function WireguardSection() {
  const source = useData(useCallback(() => fetchMikrotikWireguard(), []));
  return (
    <Section title="WireGuard">
      <WireGuardPanel data={source.data} loading={source.loading} error={source.error} />
    </Section>
  );
}

export default function MikrotikRouterDesign({
  activeTab,
  onTabChange,
}: {
  activeTab: string;
  onTabChange: (id: string) => void;
}) {
  const status = useData(useCallback(() => fetchMikrotikStatus(), []));
  const interfaces = useData(useCallback(() => fetchMikrotikInterfaces(), []));
  const firewall = useData(useCallback(() => fetchMikrotikFirewall(), []));
  const dhcp = useData(useCallback(() => fetchMikrotikDhcpLeases(), []));

  const headerMeta: RouterHeaderMeta[] = useMemo(() => {
    const meta: RouterHeaderMeta[] = [];
    if (status.data?.version) meta.push({ label: `RouterOS ${status.data.version}` });
    if (status.data?.board_name) meta.push({ label: status.data.board_name });
    if (status.data?.architecture)
      meta.push({ label: status.data.architecture });
    if (status.data?.uptime)
      meta.push({ label: `uptime ${status.data.uptime}` });
    return meta;
  }, [status.data]);

  const stats: RouterStatRow[] = useMemo(() => {
    const total = status.data?.total_memory;
    const free = status.data?.free_memory;
    const mem = total && free ? Math.round((Number(total) - Number(free)) / 1_000_000) : null;
    const rx = sumCounters((interfaces.data ?? []).map((it) => parseBytesString(it.rx_bytes)));
    const tx = sumCounters((interfaces.data ?? []).map((it) => parseBytesString(it.tx_bytes)));
    const rules = firewall.data
      ? firewall.data.filter_rules.length + firewall.data.nat_rules.length
      : null;

    return [
      {
        k: "CPU",
        v: status.data?.cpu_load ?? "—",
        u: "%",
        color: "var(--accent-cyan)",
      },
      {
        k: "Memory",
        v: mem?.toString() ?? "—",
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
        k: "RX · all interfaces",
        v: rx?.toFixed(0) ?? "—",
        u: "GB",
        color: "#38bdf8",
      },
      {
        k: "TX · all interfaces",
        v: tx?.toFixed(0) ?? "—",
        u: "GB",
        color: "var(--accent-violet)",
      },
      {
        k: "Rules",
        v: rules?.toString() ?? "—",
        u: "FW",
        color: "var(--text)",
      },
    ];
  }, [status.data, interfaces.data, firewall.data]);

  const connected = !!status.data?.reachable;
  const title = status.data?.board_name
    ? `MikroTik · ${status.data.board_name}`
    : "MikroTik Router";

  return (
    <RouterPage
      headerTitle={title}
      headerConnected={connected}
      headerStatusLabel={status.loading && !status.data ? "CHECKING" : undefined}
      headerIcon={RouterIcon}
      headerMeta={headerMeta}
      stats={stats}
      tabs={MIKROTIK_TABS}
      activeTab={activeTab}
      onTabChange={onTabChange}
      loading={status.loading}
      tabContent={{
        system: status.data?.reachable ? <SystemTab status={status.data} /> : null,
        interfaces: <InterfacesPanel source={interfaces} />,
        vlans: <VlansPanel />,
        routes: <RoutesSection />,
        dhcp: <DhcpPanel source={dhcp} />,
        firewall: <FirewallPanel source={firewall} />,
        nat: <NatPanel source={firewall} />,
        dns: <DnsSection />,
        wireguard: <WireguardSection />,
      }}
      footer={[
        connected ? "Live RouterOS state" : "RouterOS state not available",
        ...(status.data?.platform ? [`platform · ${status.data.platform}`] : []),
      ]}
    />
  );
}
