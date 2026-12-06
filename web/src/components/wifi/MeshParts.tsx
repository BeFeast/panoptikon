"use client";

import { cn } from "@/lib/utils";
import type { MeshManagedNode } from "@/lib/types";
import type { NodeHealth } from "./mesh";

const PILL = "inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[11px] font-semibold";

export function RoleBadge({ node }: { node: MeshManagedNode }) {
  return (
    <span
      data-testid="node-role"
      className={cn(
        PILL,
        node.is_primary
          ? "border-mesh-accent/40 bg-mesh-accent/10 text-mesh-accent"
          : "border-mesh-border-strong text-mesh-text-dim",
      )}
    >
      {node.is_primary ? "primary" : "satellite"}
    </span>
  );
}

const HEALTH: Record<NodeHealth, { label: (n: MeshManagedNode) => string; cls: string }> = {
  ok: { label: () => "in sync", cls: "border-mesh-ok/40 bg-mesh-ok/10 text-mesh-ok" },
  drift: {
    label: (n) => `${n.drift.length} drift`,
    cls: "border-mesh-warn/40 bg-mesh-warn/10 text-mesh-warn",
  },
  pending: { label: () => "awaiting confirm", cls: "border-mesh-warn/40 bg-mesh-warn/10 text-mesh-warn" },
  down: { label: (n) => (n.class === "alive" ? "API down" : "unreachable"), cls: "border-mesh-bad/40 bg-mesh-bad/10 text-mesh-bad" },
  unknown: { label: () => "not polled", cls: "border-mesh-border-strong text-mesh-text-mute" },
};

export function HealthBadge({ node, health }: { node: MeshManagedNode; health: NodeHealth }) {
  const h = HEALTH[health];
  return (
    <span data-testid="node-health" data-health={health} className={cn(PILL, h.cls)}>
      {h.label(node)}
    </span>
  );
}

export function HealthDot({ health }: { health: NodeHealth }) {
  return (
    <span
      aria-hidden
      className={cn(
        "h-2 w-2 shrink-0 rounded-full",
        health === "ok" ? "bg-mesh-ok" : health === "down" ? "bg-mesh-bad" : health === "unknown" ? "bg-mesh-text-mute" : "bg-mesh-warn",
      )}
    />
  );
}

export function BackhaulBadge({ node }: { node: MeshManagedNode }) {
  const b = node.backhaul;
  const label = node.is_primary ? "wired uplink" : b === "wired" ? "wired backhaul" : b ? `${b} backhaul` : "backhaul unknown";
  const cls = node.is_primary
    ? "border-mesh-accent/40 bg-mesh-accent/10 text-mesh-accent"
    : b === "wired"
      ? "border-mesh-ok/40 bg-mesh-ok/10 text-mesh-ok"
      : b
        ? "border-mesh-warn/40 bg-mesh-warn/10 text-mesh-warn"
        : "border-mesh-border-strong text-mesh-text-mute";
  return <span className={cn(PILL, cls)}>{label}</span>;
}

/**
 * Login budget of one node: today's logins against the daily limit, the
 * rolling hour against its cap, and, with `need`, whether an action fits.
 */
export function LoginBudget({ node, need, testId = "login-budget" }: { node: MeshManagedNode; need?: number; testId?: string }) {
  const b = node.login_budget;
  const pct = b.limit > 0 ? Math.min(100, (b.used / b.limit) * 100) : 100;
  const tone = pct > 80 ? "bg-mesh-bad" : pct > 55 ? "bg-mesh-warn" : "bg-mesh-ok";
  const enough = need === undefined || b.remaining >= need;
  return (
    <div data-testid={testId} data-enough={enough ? "yes" : "no"} className="text-xs">
      <div className="flex items-baseline justify-between gap-2 text-mesh-text-dim">
        <span>Login budget</span>
        <span className="font-mono text-mesh-text" data-testid={`${testId}-used`}>
          {b.used} / {b.limit} today
        </span>
      </div>
      <div
        className="mt-1 h-1.5 overflow-hidden rounded bg-mesh-surface-3"
        role="meter"
        aria-label="Logins used today"
        aria-valuemin={0}
        aria-valuemax={b.limit}
        aria-valuenow={b.used}
      >
        <div className={cn("h-full", tone)} style={{ width: `${pct}%` }} />
      </div>
      <div className="mt-1 flex flex-wrap justify-between gap-x-3 text-mesh-text-mute">
        <span>{b.remaining} left today · resets 00:00 UTC</span>
        {b.hourly_limit !== undefined && (
          <span>
            last hour: {b.hourly_used ?? "?"} / {b.hourly_limit}
          </span>
        )}
      </div>
      {need !== undefined && (
        <p data-testid={`${testId}-need`} className={cn("mt-1", enough ? "text-mesh-text-dim" : "font-medium text-mesh-bad")}>
          {enough
            ? `This action may use up to ${need} logins; ${b.remaining - need} left after it.`
            : `Needs ${need} logins, only ${b.remaining} left today. Blocked until the budget resets at 00:00 UTC.`}
        </p>
      )}
    </div>
  );
}

export function Card({
  title,
  right,
  children,
  className,
  testId,
}: {
  title?: React.ReactNode;
  right?: React.ReactNode;
  children: React.ReactNode;
  className?: string;
  testId?: string;
}) {
  return (
    <section data-testid={testId} className={cn("mesh-card min-w-0 rounded-lg", className)}>
      {title && (
        <header className="flex items-center justify-between gap-2 border-b border-mesh-border px-4 py-3">
          <h2 className="text-[15px] font-semibold text-mesh-text">{title}</h2>
          {right && <div className="flex items-center gap-2">{right}</div>}
        </header>
      )}
      <div className="p-4">{children}</div>
    </section>
  );
}

export function Kpi({ label, value, sub, testId }: { label: string; value: React.ReactNode; sub?: string; testId?: string }) {
  return (
    <div data-testid={testId} className="mesh-card min-w-0 rounded-lg p-4">
      <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">{label}</div>
      <div className="mt-1 text-2xl font-semibold text-mesh-text">{value}</div>
      {sub && <div className="mt-0.5 truncate text-xs text-mesh-text-mute" title={sub}>{sub}</div>}
    </div>
  );
}

export function Callout({
  tone,
  children,
  testId,
}: {
  tone: "warn" | "ok" | "bad" | "info";
  children: React.ReactNode;
  testId?: string;
}) {
  const cls = {
    warn: "border-mesh-warn/50 bg-mesh-warn/10",
    ok: "border-mesh-ok/40 bg-mesh-ok/10",
    bad: "border-mesh-bad/50 bg-mesh-bad/10",
    info: "border-mesh-accent/40 bg-mesh-accent/10",
  }[tone];
  return (
    <div data-testid={testId} className={cn("rounded-lg border p-3 text-sm text-mesh-text", cls)}>
      {children}
    </div>
  );
}
