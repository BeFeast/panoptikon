import {
  Activity, ArrowRightLeft, Bell, Box, Cable, Cloud, Cpu, FileArchive, Filter, Flame,
  Gauge, GitBranch, Globe, History, KeyRound, Layers, LayoutDashboard, Lock, MonitorSmartphone, Network, Plus, Radar, Route, Router,
  ScrollText, Search, Server, Settings, Share2, Shield, Stethoscope, Wifi, Workflow,
  type LucideIcon,
} from "lucide-react";

export const LAB_SETTINGS_ROUTE = "/settings/advanced";

export const navGroups = [
  { key: "overview", label: "Overview" },
  { key: "gateway", label: "Gateway" },
  { key: "gateway-services", label: "Gateway services" },
  { key: "ingress", label: "Ingress" },
  { key: "wifi", label: "Wi-Fi" },
  { key: "network", label: "Network" },
  { key: "fleet", label: "Fleet" },
  { key: "lab", label: "Lab" },
  { key: "settings", label: "Settings" },
] as const;

type NavGroup = (typeof navGroups)[number]["key"];
type Backend = "controller" | "gateway" | "caddy" | "npm" | "cloudflare" | "xiaomi" | "mikrotik" | "pfsense" | "netflow" | "unbound" | "tailscale";
type DashboardTile = "gateway" | "devices" | "agents" | "alerts";

export interface Module {
  id: string;
  title: string;
  route: `/${string}`;
  icon: LucideIcon;
  backend: Backend;
  dashboardTile?: DashboardTile;
  menu?: false;
  exact?: boolean;
  capability?: "gateway" | `gateway:${string}`;
}

type ModuleEntry = Module & (
  | { status: "current"; group: Exclude<NavGroup, "lab"> }
  | { status: "lab"; group: "lab" }
);

export interface ModuleConfiguration {
  ui_lab_enabled: boolean;
  capabilities: string[];
}

export const modules: readonly ModuleEntry[] = [
  { id: "dashboard", title: "Dashboard", route: "/dashboard", icon: LayoutDashboard, group: "overview", backend: "controller", status: "current" },
  { id: "alerts", title: "Alerts", route: "/alerts", icon: Bell, group: "overview", backend: "controller", status: "current", dashboardTile: "alerts" },
  { id: "changes", title: "Changes", route: "/changes", icon: History, group: "overview", backend: "controller", status: "current" },

  // The Controller must advertise the capability when each Gateway route is shipped.
  { id: "gateway", title: "Gateway", route: "/gateway", icon: Router, group: "gateway", backend: "gateway", status: "current", capability: "gateway", exact: true, dashboardTile: "gateway" },
  { id: "gateway-dns", title: "DNS", route: "/gateway/dns", icon: Globe, group: "gateway", backend: "gateway", status: "current", capability: "gateway:dns" },
  { id: "gateway-dhcp", title: "DHCP", route: "/gateway/dhcp", icon: Network, group: "gateway", backend: "gateway", status: "current", capability: "gateway:dhcp" },
  { id: "gateway-port-forwards", title: "Port forwards", route: "/gateway/port-forwards", icon: ArrowRightLeft, group: "gateway", backend: "gateway", status: "current", capability: "gateway:port-forwards" },
  { id: "gateway-firewall", title: "Firewall", route: "/gateway/firewall", icon: Flame, group: "gateway", backend: "gateway", status: "current", capability: "gateway:firewall" },
  { id: "gateway-ddns", title: "DDNS", route: "/gateway/ddns", icon: Cloud, group: "gateway", backend: "gateway", status: "current", capability: "gateway:ddns" },
  { id: "gateway-diagnostics", title: "Diagnostics", route: "/gateway/diagnostics", icon: Stethoscope, group: "gateway", backend: "gateway", status: "current", capability: "gateway:diagnostics" },
  { id: "gateway-logs", title: "Logs", route: "/gateway/logs", icon: ScrollText, group: "gateway", backend: "gateway", status: "current", capability: "gateway:logs" },
  { id: "gateway-history", title: "History", route: "/gateway/history", icon: GitBranch, group: "gateway", backend: "gateway", status: "current", capability: "gateway:history" },

  // Gateway services (owner decision 2026-12-04): each appears once the
  // Gateway API advertises it and the Controller publishes the capability.
  { id: "gateway-dns-filtering", title: "DNS filtering", route: "/gateway/dns-filtering", icon: Filter, group: "gateway-services", backend: "gateway", status: "current", capability: "gateway:dns-filtering" },
  { id: "gateway-vpn", title: "VPN", route: "/gateway/vpn", icon: KeyRound, group: "gateway-services", backend: "gateway", status: "current", capability: "gateway:vpn" },
  { id: "gateway-multi-wan", title: "Multi-WAN", route: "/gateway/multi-wan", icon: Route, group: "gateway-services", backend: "gateway", status: "current", capability: "gateway:multi-wan" },
  { id: "gateway-interfaces", title: "VLAN & IPv6", route: "/gateway/interfaces", icon: Layers, group: "gateway-services", backend: "gateway", status: "current", capability: "gateway:interfaces" },
  { id: "gateway-shaper", title: "Traffic shaper", route: "/gateway/shaper", icon: Gauge, group: "gateway-services", backend: "gateway", status: "current", capability: "gateway:shaper" },

  { id: "caddy", title: "Hosts", route: "/caddy", icon: Globe, group: "ingress", backend: "caddy", status: "current" },
  { id: "caddy-add-host", title: "Add host", route: "/caddy/new", icon: Plus, group: "ingress", backend: "caddy", status: "current", menu: false },
  { id: "caddy-host", title: "Host", route: "/caddy/host", icon: Globe, group: "ingress", backend: "caddy", status: "current", menu: false },
  { id: "caddy-access-lists", title: "Access lists", route: "/caddy/access-lists", icon: Shield, group: "ingress", backend: "caddy", status: "current" },
  { id: "certificates", title: "Certificates", route: "/certificates", icon: Shield, group: "ingress", backend: "controller", status: "current" },
  { id: "ingress-access-logs", title: "Access logs", route: "/ingress/access-logs", icon: ScrollText, group: "ingress", backend: "caddy", status: "current" },
  { id: "ingress-cutover", title: "Cutover", route: "/ingress/cutover", icon: ArrowRightLeft, group: "ingress", backend: "caddy", status: "current" },
  { id: "cloudflare-tunnel", title: "Cloudflare tunnel", route: "/cloudflare-tunnel", icon: Cloud, group: "ingress", backend: "cloudflare", status: "current" },
  { id: "npm", title: "NPM", route: "/npm", icon: Server, group: "ingress", backend: "npm", status: "current" },
  { id: "wifi", title: "Mesh", route: "/wifi", icon: Wifi, group: "wifi", backend: "xiaomi", status: "current", exact: true },
  { id: "wifi-node", title: "Mesh node", route: "/wifi/node", icon: Wifi, group: "wifi", backend: "xiaomi", status: "current", menu: false },
  { id: "wifi-topology", title: "Mesh topology", route: "/wifi/topology", icon: Share2, group: "wifi", backend: "xiaomi", status: "current" },
  { id: "mesh-health", title: "Mesh health", route: "/mesh/health", icon: Activity, group: "wifi", backend: "xiaomi", status: "current" },
  { id: "mesh", title: "Mesh client map", route: "/mesh", icon: Network, group: "wifi", backend: "xiaomi", status: "current", exact: true, menu: false },
  { id: "xiaomi", title: "Xiaomi", route: "/router/xiaomi", icon: Router, group: "wifi", backend: "xiaomi", status: "current", menu: false },

  { id: "network-devices", title: "Devices", route: "/network/devices", icon: MonitorSmartphone, group: "network", backend: "controller", status: "current" },
  { id: "network-device", title: "Device", route: "/network/devices/detail", icon: MonitorSmartphone, group: "network", backend: "controller", status: "current", menu: false },
  { id: "network-device-edit", title: "Edit device", route: "/network/devices/edit", icon: MonitorSmartphone, group: "network", backend: "controller", status: "current", menu: false },
  { id: "network-services", title: "Services", route: "/network/services", icon: Share2, group: "network", backend: "controller", status: "current" },
  // Scanner view of the same devices (cards, scans, wake): the catalog above is the list of record.
  { id: "devices", title: "Scanner", route: "/devices", icon: Radar, group: "network", backend: "controller", status: "current", dashboardTile: "devices" },
  { id: "assets", title: "Assets", route: "/assets", icon: Box, group: "network", backend: "controller", status: "current" },
  { id: "topology", title: "Topology", route: "/topology", icon: Network, group: "network", backend: "controller", status: "current" },
  { id: "agents", title: "Agents", route: "/agents", icon: Cpu, group: "fleet", backend: "controller", status: "current", dashboardTile: "agents" },
  { id: "ssh-hosts", title: "SSH hosts", route: "/ssh-hosts", icon: Workflow, group: "fleet", backend: "controller", status: "current" },

  { id: "router", title: "Lab router", route: "/router", icon: Router, group: "lab", backend: "controller", status: "lab", menu: false, exact: true },
  { id: "mikrotik", title: "MikroTik", route: "/router/mikrotik", icon: Router, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "pfsense", title: "pfSense", route: "/router/pfsense", icon: Shield, group: "lab", backend: "pfsense", status: "lab" },
  { id: "qos", title: "QoS", route: "/qos", icon: Gauge, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "nat", title: "NAT", route: "/nat", icon: ArrowRightLeft, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "vpn", title: "VPN status", route: "/vpn-status", icon: Shield, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "ddns", title: "DDNS", route: "/ddns", icon: Globe, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "traffic", title: "Traffic", route: "/traffic", icon: Activity, group: "lab", backend: "netflow", status: "lab" },
  { id: "services", title: "Services", route: "/services", icon: Share2, group: "lab", backend: "mikrotik", status: "lab" },
  { id: "dns-logs", title: "DNS logs", route: "/dns-logs", icon: ScrollText, group: "lab", backend: "controller", status: "lab" },
  { id: "dns-queries", title: "DNS queries", route: "/dns-queries", icon: Search, group: "lab", backend: "controller", status: "lab" },
  { id: "audit-log", title: "Audit log", route: "/audit-log", icon: ScrollText, group: "lab", backend: "controller", status: "lab" },

  { id: "mikrotik-settings", title: "MikroTik settings", route: "/settings/router", icon: Router, group: "lab", backend: "mikrotik", status: "lab", menu: false },
  { id: "pfsense-settings", title: "pfSense settings", route: "/settings/pfsense", icon: Shield, group: "lab", backend: "pfsense", status: "lab", menu: false },
  { id: "dns-settings", title: "Controller DNS resolver", route: "/settings/dns", icon: Globe, group: "lab", backend: "unbound", status: "lab", menu: false },
  { id: "dns-security", title: "DNS security", route: "/settings/dns-security", icon: Lock, group: "lab", backend: "unbound", status: "lab", menu: false },
  { id: "dns-blocklists", title: "DNS blocklists", route: "/settings/dns-blocklists", icon: Shield, group: "lab", backend: "unbound", status: "lab", menu: false },
  { id: "audit-settings", title: "Audit log", route: "/settings/audit-log", icon: ScrollText, group: "lab", backend: "controller", status: "lab", menu: false },
  { id: "config-backup", title: "Config backup", route: "/settings/config-backup", icon: FileArchive, group: "lab", backend: "controller", status: "lab", menu: false },
  { id: "tailscale", title: "Tailscale", route: "/settings/tailscale", icon: Cable, group: "lab", backend: "tailscale", status: "lab", menu: false },
  { id: "settings", title: "Settings", route: "/settings", icon: Settings, group: "settings", backend: "controller", status: "current" },
];

/** Route of a registered module; pages link through this instead of hard-coding paths. */
export function moduleRoute(id: string): `/${string}` {
  const entry = modules.find((m) => m.id === id);
  if (!entry) throw new Error(`unknown module ${id}`);
  return entry.route;
}

function routeMatches(pathname: string, entry: Module): boolean {
  return pathname === entry.route || (!entry.exact && pathname.startsWith(`${entry.route}/`));
}

/** Active = the path is under the entry and no more specific menu entry owns it. */
export function isModuleActive(path: string, entry: Module): boolean {
  const pathname = path.replace(/\/$/, "");
  if (!routeMatches(pathname, entry)) return false;
  return !modules.some(
    (other) =>
      other !== entry &&
      other.menu !== false &&
      other.route.length > entry.route.length &&
      routeMatches(pathname, other),
  );
}

export function moduleForPath(pathname: string): ModuleEntry | undefined {
  return modules.find((entry) => entry.route === pathname.replace(/\/$/, ""))
    ?? modules.find((entry) => isModuleActive(pathname, entry));
}

export function moduleAvailability(entry: ModuleEntry, configuration: ModuleConfiguration | null) {
  if (entry.status === "lab" && !configuration?.ui_lab_enabled) return "lab-disabled";
  if (entry.capability && !configuration?.capabilities.includes(entry.capability)) return "unconfigured";
  return "available";
}

export function getNavigation(configuration: ModuleConfiguration | null) {
  return navGroups.map((group) => ({
    ...group,
    items: modules.filter((entry) =>
      entry.group === group.key && entry.menu !== false && moduleAvailability(entry, configuration) === "available",
    ),
  })).filter(({ items }) => items.length > 0);
}

/** Labels for path segments below a module route (e.g. /settings/email). */
const SEGMENT_LABELS: Record<string, string> = {
  "alert-rules": "Alert rules",
  "config-backup": "Config backup",
  detail: "Detail",
  email: "Email",
  health: "Health",
  password: "Password",
  retention: "Retention",
  scanner: "Scanner",
  snmp: "SNMP",
  speedtest: "Speed test",
  users: "Users",
  webhook: "Webhook",
  "xiaomi-mesh": "Xiaomi mesh",
  advanced: "Advanced",
  caddy: "Caddy",
  npm: "NPM",
  // Gateway add and detail pages
  new: "Add",
  record: "Record",
  reservation: "Reservation",
  rule: "Forward",
};

function segmentLabel(seg: string): string {
  return SEGMENT_LABELS[seg] ?? seg.replace(/-/g, " ").replace(/^./, (c) => c.toUpperCase());
}

/**
 * Top-bar trail for a path: section › page from the registry
 * ("Ingress › Hosts", "Ingress › Add host"), then any segments below the
 * module route. Hidden (menu: false) pages resolve by their exact route.
 */
export function breadcrumbForPath(path: string): string[] {
  const pathname = path.replace(/\/$/, "") || "/";
  const entry = moduleForPath(pathname);
  if (!entry) {
    return pathname.split("/").filter(Boolean).map(segmentLabel);
  }
  const group = navGroups.find((g) => g.key === entry.group)?.label;
  const trail = group && group !== entry.title ? [group, entry.title] : [entry.title];
  const rest = pathname.slice(entry.route.length).split("/").filter(Boolean);
  return [...trail, ...rest.map(segmentLabel)];
}
