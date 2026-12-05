"use client";

import Link from "next/link";
import { useEffect, useMemo, useState, type CSSProperties, type ReactNode } from "react";
import {
  AlertTriangle,
  Cable,
  Eye,
  FileText,
  Lock,
  Network,
  Plug,
  Search,
  ServerCog,
  SlidersHorizontal,
  User as UserIcon,
} from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { ShortcutKey } from "@/components/ShortcutKey";
import { LAB_SETTINGS_ROUTE, moduleAvailability, modules } from "@/modules/registry";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";
import {
  fetchAlertRules,
  fetchCaddyStatus,
  fetchCloudflareTunnelStatus,
  fetchDbSize,
  fetchSettings,
  fetchUsers,
} from "@/lib/api";
import type {
  AlertRule,
  CaddyStatus,
  CloudflareTunnelStatus,
  DbSizeData,
  SettingsData,
  User,
} from "@/lib/types";

// ── Status tone vocabulary (matches design source) ──────────────────────

type Status = "online" | "warning" | "offline" | "inactive";

// Map literal hex values from tokens.css mesh direction:
//   --status-online:  #4ade80
//   --status-warning: #fbbf24
//   --status-offline: #fb7185
//   --text-mute:      #5d7799
// These are the runbook-mandated inline fallback when --status-* / --primary
// / --border would clash with shadcn HSL aliases.
const STATUS_COLOR: Record<Status, string> = {
  online: "#4ade80",
  warning: "#fbbf24",
  offline: "#fb7185",
  inactive: "#5d7799",
};

const STATUS_PIP_SHADOW: Record<Status, string> = {
  online: "0 0 0 2px rgba(74,222,128,0.18)",
  warning: "0 0 0 2px rgba(245,158,11,0.18)",
  offline: "0 0 0 2px rgba(244,63,94,0.18)",
  inactive: "0 0 0 0 rgba(0,0,0,0)",
};

type TileItem = {
  id: string;
  icon: ReactNode;
  name: string;
  desc: string;
  meta: string;
  status: Status;
  href: string;
};

type TileGroup = {
  label: string;
  accent: string;
  items: TileItem[];
};

const SETTINGS_GROUPS: TileGroup[] = [
  {
    label: "Wi-Fi",
    accent: "var(--accent-cyan)",
    items: [
      { id: "mesh-cfg", icon: <Network size={15} />, name: "Xiaomi mesh", desc: "Configure mesh credentials and monitoring.", href: "/settings/xiaomi-mesh", meta: "", status: "inactive" },
    ],
  },
  {
    label: "Ingress",
    accent: "var(--accent-cyan)",
    items: [
      { id: "tunnel", icon: <Cable size={15} />, name: "Cloudflare tunnel", desc: "Configure tunnel credentials.", href: "/settings/cloudflare-tunnel", meta: "", status: "inactive" },
      { id: "caddy", icon: <ServerCog size={15} />, name: "Caddy proxy", desc: "Caddy admin API, admin gate and TLS automation.", href: "/settings/caddy", meta: "", status: "inactive" },
    ],
  },
  {
    label: "Security",
    accent: "var(--accent-violet)",
    items: [
      { id: "gateway-api", icon: <Lock size={15} />, name: "Gateway API", desc: "Configure the Gateway connection and server key pins.", href: "/settings/gateway", meta: "", status: "inactive" },
      { id: "password", icon: <Lock size={15} />, name: "Password", desc: "Change your login password.", href: "/settings/password", meta: "", status: "inactive" },
      { id: "sessions", icon: <Eye size={15} />, name: "Users", desc: "Manage user accounts and roles.", href: "/settings/users", meta: "", status: "inactive" },
    ],
  },
  {
    label: "Telemetry",
    accent: "#4ade80",
    items: [
      { id: "scanner", icon: <UserIcon size={15} />, name: "Network scanner", desc: "Configure device discovery and enrichment.", href: "/settings/scanner", meta: "", status: "inactive" },
      { id: "retention", icon: <FileText size={15} />, name: "Data retention", desc: "Configure retention and database maintenance.", href: "/settings/retention", meta: "", status: "inactive" },
      { id: "snmp", icon: <Plug size={15} />, name: "SNMP management", desc: "Configure SNMP scanning.", href: "/settings/snmp", meta: "", status: "inactive" },
    ],
  },
  {
    label: "Notifications",
    accent: "#fbbf24",
    items: [
      { id: "alert-rules", icon: <AlertTriangle size={15} />, name: "Alert rules", desc: "Configure when alerts are generated.", href: "/settings/alert-rules", meta: "", status: "inactive" },
      { id: "email", icon: <Plug size={15} />, name: "Email", desc: "Configure SMTP alert delivery.", href: "/settings/email", meta: "", status: "inactive" },
      { id: "webhooks", icon: <Plug size={15} />, name: "Webhooks", desc: "Configure webhook alert delivery.", href: "/settings/webhook", meta: "", status: "inactive" },
    ],
  },
  {
    label: "Advanced",
    accent: "var(--text-mute)",
    items: [
      { id: "advanced", icon: <SlidersHorizontal size={15} />, name: "Lab settings", desc: "Show legacy integrations and experimental tools.", href: LAB_SETTINGS_ROUTE, meta: "", status: "inactive" },
    ],
  },
];

type DirectoryState = {
  settings: SettingsData | null;
  caddy: CaddyStatus | null;
  cloudflare: CloudflareTunnelStatus | null;
  alertRules: AlertRule[] | null;
  users: User[] | null;
  dbSize: DbSizeData | null;
};

const emptyState: DirectoryState = {
  settings: null,
  caddy: null,
  cloudflare: null,
  alertRules: null,
  users: null,
  dbSize: null,
};

function settledValue<T>(result: PromiseSettledResult<T>): T | null {
  return result.status === "fulfilled" ? result.value : null;
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

function applyLive(item: TileItem, state: DirectoryState): TileItem {
  const { settings } = state;
  switch (item.id) {
    case "mesh-cfg": {
      if (!settings) return item;
      const configured = settings.xiaomi_mesh_enabled && settings.xiaomi_mesh_password_set;
      return { ...item, meta: configured ? "configured" : "unconfigured" };
    }
    case "tunnel": {
      if (!settings) return item;
      if (state.cloudflare?.connected) {
        return {
          ...item,
          desc: `${state.cloudflare.tunnel_name ?? state.cloudflare.tunnel_id ?? "tunnel"} · active`,
          meta: "connected",
          status: "online",
        };
      }
      const configured = Boolean(
        settings.cloudflare_api_token_set &&
          settings.cloudflare_account_id &&
          settings.cloudflare_tunnel_id,
      );
      return configured
        ? { ...item, desc: "Tunnel credentials saved.", meta: "configured" }
        : { ...item, desc: "Add token, account, tunnel id", meta: "unconfigured", status: "inactive" };
    }
    case "caddy": {
      if (state.caddy?.reachable) {
        return { ...item, desc: "Admin API reachable · auto TLS", meta: "connected", status: "online" };
      }
      if (state.caddy?.configured) {
        return { ...item, desc: "Admin API unreachable", meta: "error", status: "offline" };
      }
      return state.caddy ? { ...item, meta: "unconfigured" } : item;
    }
    case "alert-rules": {
      if (!state.alertRules) return item;
      const total = state.alertRules.length;
      const enabled = state.alertRules.filter((rule) => rule.enabled).length;
      return {
        ...item,
        desc: `${total} rules · ${enabled} active`,
        meta: `${total} rules · ${enabled} active`,
        status: enabled > 0 ? "online" : total > 0 ? "warning" : "inactive",
      };
    }
    case "email": {
      if (!settings) return item;
      return settings.smtp_host && settings.smtp_to_email
        ? { ...item, meta: "configured" }
        : { ...item, desc: "Add SMTP host and recipient", meta: "unconfigured", status: "warning" };
    }
    case "webhooks": {
      if (!settings) return item;
      return settings.webhook_url
        ? { ...item, meta: "configured" }
        : { ...item, desc: "Add delivery URL", meta: "unconfigured", status: "warning" };
    }
    case "sessions": {
      if (!state.users) return item;
      const admins = state.users.filter((u) => u.role === "admin").length;
      return {
        ...item,
        desc: `${state.users.length} users · ${admins} admins`,
        meta: `${state.users.length} accounts`,
      };
    }
    case "retention": {
      if (!state.dbSize && !settings) return item;
      const dbDesc = state.dbSize ? `DB ${formatBytes(state.dbSize.size_bytes)}` : "";
      const retentionDesc = settings ? `Alerts retained for ${settings.retention_alerts_days ?? 30} days` : "";
      return {
        ...item,
        desc: [retentionDesc, dbDesc].filter(Boolean).join(" · ") || item.desc,
        meta: "",
      };
    }
    default:
      return item;
  }
}

// ── Tile (literal port of SettingsTile from settings.jsx) ───────────────

function SettingsTile({ item, accent }: { item: TileItem; accent: string }) {
  const statusColor = STATUS_COLOR[item.status];
  const pipShadow = STATUS_PIP_SHADOW[item.status];

  return (
    <Link
      href={item.href}
      className="mesh-card block"
      style={{
        padding: 14,
        cursor: "pointer",
        display: "flex",
        alignItems: "flex-start",
        gap: 12,
        position: "relative",
        textDecoration: "none",
        color: "inherit",
      }}
      data-testid="settings-tile"
      data-tile-id={item.id}
    >
      {/* Status pip top-right (settings.jsx L83-90) */}
      {item.status !== "inactive" && (
        <span
          aria-hidden
          style={{
            position: "absolute",
            top: 10,
            right: 10,
            width: 6,
            height: 6,
            borderRadius: "50%",
            background: statusColor,
            boxShadow: pipShadow,
          }}
        />
      )}

      {/* Icon box (settings.jsx L92-103) */}
      <div
        style={{
          flex: "0 0 32px",
          width: 32,
          height: 32,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          background: "var(--surface-2)",
          // var(--border) → literal #2563eb-clear rgba per token table
          border: "var(--hairline) solid rgba(96,144,212,0.20)",
          borderRadius: "var(--radius-sm)",
          color: accent,
        }}
      >
        {item.icon}
      </div>

      {/* Text column (settings.jsx L105-111) */}
      <div style={{ flex: 1, minWidth: 0 }}>
        <div
          style={{
            display: "flex",
            alignItems: "baseline",
            gap: 8,
            marginBottom: 2,
          }}
        >
          <span
            style={{
              font: "600 13px var(--font-sans)",
              color: "var(--text)",
            }}
          >
            {item.name}
          </span>
        </div>
        <div
          className="t-small"
          style={{
            color: "var(--text-dim)",
            lineHeight: 1.4,
            marginBottom: 6,
          }}
        >
          {item.desc}
        </div>
        <div
          className="mono"
          style={{
            font: "500 10.5px var(--font-mono)",
            color: "var(--text-mute)",
          }}
        >
          {item.meta}
        </div>
      </div>
    </Link>
  );
}

// ── Quick filter pill (literal port of settings.jsx L146-165) ───────────

type QuickFilter = {
  label: string;
  count: number;
  color?: string;
};

function QuickFilterPill({ filter }: { filter: QuickFilter }) {
  const borderColor = filter.color ?? "rgba(96,144,212,0.20)";
  return (
    <span
      style={{
        display: "inline-flex",
        alignItems: "center",
        gap: 5,
        padding: "3px 9px",
        background: "var(--surface-2)",
        border: `var(--hairline) solid ${borderColor}`,
        borderRadius: "var(--radius-sm)",
        font: "500 11px var(--font-sans)",
        color: filter.color ?? "var(--text-dim)",
        cursor: "pointer",
      }}
    >
      {filter.label}
      <span className="mono" style={{ fontSize: 10, color: "var(--text-mute)" }}>
        {filter.count}
      </span>
    </span>
  );
}

// ── Page (literal port of Settings() from settings.jsx) ─────────────────

export default function SettingsPage() {
  const [state, setState] = useState<DirectoryState>(emptyState);
  const { data: moduleConfiguration } = useModuleConfiguration();

  useEffect(() => {
    let cancelled = false;
    async function load() {
      const [
        settings,
        caddy,
        cloudflare,
        alertRules,
        users,
        dbSize,
      ] = await Promise.allSettled([
        fetchSettings(),
        fetchCaddyStatus(),
        fetchCloudflareTunnelStatus(),
        fetchAlertRules(),
        fetchUsers(),
        fetchDbSize(),
      ]);
      if (cancelled) return;
      setState({
        settings: settledValue(settings),
        caddy: settledValue(caddy),
        cloudflare: settledValue(cloudflare),
        alertRules: settledValue(alertRules),
        users: settledValue(users),
        dbSize: settledValue(dbSize),
      });
    }
    load();
    return () => {
      cancelled = true;
    };
  }, []);

  const groups = useMemo(() => {
    const groups = SETTINGS_GROUPS.map((group) => ({
      ...group,
      items: group.items.map((item) => applyLive(item, state)),
    }));
    const labItems = modules.flatMap((entry): TileItem[] =>
      entry.status === "lab" && entry.route.startsWith("/settings/") &&
      moduleAvailability(entry, moduleConfiguration) === "available"
        ? [{ id: entry.id, name: entry.title, href: entry.route, icon: <entry.icon size={15} />, desc: "", meta: "", status: "inactive" }]
        : [],
    );
    if (labItems.length) {
      groups.push({ label: "Lab", accent: "#fbbf24", items: labItems });
    }
    return groups;
  }, [moduleConfiguration, state]);

  const allItems = groups.flatMap((group) => group.items);
  const needsAttention = allItems.filter((item) => item.status === "warning" || item.status === "offline").length;
  const connected = allItems.filter((item) => item.meta === "connected").length;
  const filters: QuickFilter[] = [
    { label: "Needs attention", count: needsAttention, color: "#fbbf24" },
    { label: "Connected services", count: connected },
  ];

  const containerStyle: CSSProperties = {
    padding: 18,
    display: "flex",
    flexDirection: "column",
    gap: 14,
  };

  return (
    <PageTransition>
      <div style={containerStyle} data-testid="settings-landing">
        {/* Header — literal port of settings.jsx L119-132 */}
        <div
          style={{
            display: "flex",
            alignItems: "flex-end",
            justifyContent: "space-between",
            flexWrap: "wrap",
            gap: 12,
          }}
        >
          <div>
            <div className="t-micro">Configuration</div>
            <h1 className="t-display" style={{ margin: "4px 0 6px" }}>
              Settings
            </h1>
            <div
              className="t-small mono"
              style={{ color: "var(--text-mute)" }}
              data-testid="settings-summary"
            >
              {allItems.length} items · {groups.length} groups{" "}
              <span style={{ color: "var(--text-faint)" }}>·</span>{" "}
              {needsAttention} need attention
            </div>
          </div>
        </div>

        {/* Search card — literal port of settings.jsx L135-167 */}
        <div className="mesh-card" style={{ padding: 0 }}>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              gap: 12,
              padding: "10px 14px",
            }}
          >
            <Search size={14} color="var(--text-mute)" />
            <input
              placeholder="search settings · e.g. 'expiring cert' 'dns' 'backup'"
              aria-label="Search settings"
              data-testid="settings-search"
              style={{
                flex: 1,
                background: "transparent",
                border: 0,
                outline: "none",
                color: "var(--text)",
                font: "400 13px var(--font-sans)",
              }}
            />
            <kbd
              className="mono"
              style={{
                font: "500 10px var(--font-mono)",
                color: "var(--text-mute)",
                padding: "1px 5px",
                background: "var(--surface-2)",
                borderRadius: 3,
                // var(--border) → literal rgba per token table
                border: "var(--hairline) solid rgba(96,144,212,0.20)",
              }}
            >
              <ShortcutKey actionKey="k" />
            </kbd>
          </div>
          <div
            style={{
              // var(--border) → literal rgba per token table
              borderTop: "var(--hairline) solid rgba(96,144,212,0.20)",
              padding: "8px 14px",
              display: "flex",
              alignItems: "center",
              gap: 6,
              flexWrap: "wrap",
            }}
          >
            <span className="t-micro">Quick filters</span>
            {filters.map((f) => (
              <QuickFilterPill key={f.label} filter={f} />
            ))}
          </div>
        </div>

        {/* Groups — literal port of settings.jsx L170-181 */}
        {groups.map((g) => (
          <div
            key={g.label}
            data-testid={`settings-section-${g.label
              .toLowerCase()
              .replace(/[^a-z0-9]+/g, "-")
              .replace(/(^-|-$)/g, "")}`}
          >
            <div
              style={{
                display: "flex",
                alignItems: "baseline",
                gap: 10,
                marginBottom: 8,
              }}
            >
              <span
                aria-hidden
                style={{
                  width: 3,
                  height: 12,
                  background: g.accent,
                  alignSelf: "center",
                }}
              />
              <h3 className="t-h3" style={{ margin: 0 }}>
                {g.label}
              </h3>
              <span
                className="mono"
                style={{
                  font: "500 11px var(--font-mono)",
                  color: "var(--text-mute)",
                }}
              >
                {g.items.length} items
              </span>
            </div>
            <div
              style={{
                display: "grid",
                gridTemplateColumns: "repeat(3, 1fr)",
                gap: 10,
              }}
              className="settings-tile-grid"
            >
              {g.items.map((it) => (
                <SettingsTile key={it.id} item={it} accent={g.accent} />
              ))}
            </div>
          </div>
        ))}

        {/* Footer — literal port of settings.jsx L184-196 */}
        <div
          data-testid="settings-footer"
          style={{
            marginTop: 6,
            padding: "12px 14px",
            background: "var(--surface-1)",
            // var(--border) → literal rgba per token table; design uses dashed
            border: "var(--hairline) dashed rgba(96,144,212,0.20)",
            borderRadius: "var(--radius)",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            flexWrap: "wrap",
            gap: 8,
            font: "400 11px var(--font-mono)",
            color: "var(--text-mute)",
          }}
        >
          <span>
            Tip · <ShortcutKey actionKey="k" /> from anywhere to search across settings, devices, alerts,
            and runbooks.
          </span>
        </div>
      </div>
    </PageTransition>
  );
}
