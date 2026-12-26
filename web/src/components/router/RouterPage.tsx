"use client";

/**
 * RouterPage — shared frame of the MikroTik, pfSense and Xiaomi pages:
 * header, a row of values, the tabs, and the content of the active tab.
 *
 * The layout follows web/src/components/router/_design-source/router-page.jsx.
 * Its sparklines and its buttons are left out: no endpoint returns the history
 * of a router, and the buttons had no function.
 */

import type { CSSProperties, ReactNode } from "react";
import {
  RouterHeader,
  type RouterHeaderMeta,
} from "@/components/router/RouterHeader";
import { RouterTabs, type RouterTab } from "@/components/router/RouterTabs";
import type { LucideIcon } from "lucide-react";

const TYPE_BADGE: Record<string, [label: string, color: string]> = {
  ethernet: ["ether", "#4ade80"],
  bridge: ["bridge", "var(--accent-cyan)"],
  vlan: ["vlan", "var(--accent-violet)"],
  wireguard: ["wg", "#fbbf24"],
};

export function ifaceTypeBadge(t: string): ReactNode {
  const m = TYPE_BADGE[t] ?? [t, "var(--text-mute)"];
  return (
    <span
      style={{
        display: "inline-block",
        padding: "1px 7px",
        borderRadius: "var(--radius-sm)",
        background: "var(--surface-2)",
        border: "var(--hairline) solid rgba(96,144,212,0.20)",
        color: m[1],
        font: "500 10px var(--font-mono)",
      }}
    >
      {m[0]}
    </span>
  );
}

const ACTION_COLOR: Record<string, string> = {
  accept: "#4ade80",
  drop: "#fb7185",
  fasttrack: "#38bdf8",
  log: "#fbbf24",
  reject: "#fb7185",
};

export function actionBadge(a: string): ReactNode {
  const color = ACTION_COLOR[a];
  return (
    <span
      style={{
        display: "inline-block",
        padding: "1px 7px",
        borderRadius: "var(--radius-sm)",
        background: color ? `${color}1F` : "var(--surface-2)",
        color: color ?? "var(--text-mute)",
        font: "500 10px var(--font-mono)",
      }}
    >
      {a}
    </span>
  );
}

/** Link state; null when the router does not report it. */
export function stateBadge(running: boolean | null): ReactNode {
  if (running === null) return "—";
  const color = running ? "#4ade80" : "#fb7185";
  return (
    <span
      style={{
        display: "inline-block",
        padding: "1px 6px",
        borderRadius: 2,
        background: `${color}1A`,
        border: `var(--hairline) solid ${color}4D`,
        color,
        font: "600 9px var(--font-sans)",
        letterSpacing: "0.06em",
      }}
    >
      {running ? "UP" : "DOWN"}
    </span>
  );
}

export type RouterStatRow = {
  k: string;
  v: string;
  u: string;
  color: string;
};

export type RouterPageProps = {
  headerTitle: string;
  headerConnected: boolean;
  headerIcon?: LucideIcon;
  headerIconColor?: string;
  headerStatusLabel?: string;
  headerMeta?: RouterHeaderMeta[];
  stats: RouterStatRow[];
  tabs: RouterTab[];
  activeTab: string;
  onTabChange?: (id: string) => void;
  /** One entry per tab; null when the router returned nothing for it. */
  tabContent: Record<string, ReactNode>;
  /** Data of the tabs above may still arrive. */
  loading?: boolean;
  /** Short lines below the content. */
  footer?: string[];
};

const PAGE_STYLE: CSSProperties = {
  padding: 18,
  display: "flex",
  flexDirection: "column",
  gap: 12,
};

const STATS_GRID: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(120px, 1fr))",
  gap: 10,
};

export function RouterPage({
  headerTitle,
  headerConnected,
  headerIcon,
  headerIconColor,
  headerStatusLabel,
  headerMeta,
  stats,
  tabs,
  activeTab,
  onTabChange,
  tabContent,
  loading,
  footer,
}: RouterPageProps) {
  return (
    <div style={PAGE_STYLE} data-testid="router-page">
      <RouterHeader
        title={headerTitle}
        connected={headerConnected}
        icon={headerIcon}
        iconColor={headerIconColor}
        statusLabel={headerStatusLabel}
        meta={headerMeta}
      />

      <div style={STATS_GRID}>
        {stats.map((m) => (
          <div key={m.k} className="card" style={{ padding: 14 }}>
            <div className="t-micro">{m.k}</div>
            <div
              style={{
                display: "flex",
                alignItems: "baseline",
                gap: 5,
                marginTop: 4,
              }}
            >
              <span
                className="mono"
                style={{
                  font: "600 22px var(--font-mono)",
                  color: m.color,
                  lineHeight: 1,
                }}
              >
                {m.v}
              </span>
              <span className="t-small mono" style={{ color: "var(--text-mute)" }}>
                {m.u}
              </span>
            </div>
          </div>
        ))}
      </div>

      <RouterTabs tabs={tabs} active={activeTab} onChange={onTabChange} />

      <div
        role="tabpanel"
        data-testid={`router-tabpanel-${activeTab}`}
        style={{ display: "flex", flexDirection: "column", gap: 12 }}
      >
        {tabContent[activeTab] ?? (
          <div className="card t-small" style={{ padding: 24, color: "var(--text-mute)" }}>
            {loading ? "Loading…" : "No data from the router."}
          </div>
        )}
      </div>

      {footer && footer.length > 0 && (
        <div className="card t-small" style={{ padding: 12, color: "var(--text-dim)" }}>
          {footer.join(" · ")}
        </div>
      )}
    </div>
  );
}
