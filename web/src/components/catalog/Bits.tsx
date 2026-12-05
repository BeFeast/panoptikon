"use client";

import Link from "next/link";
import { ArrowLeft, Info } from "lucide-react";
import { daysSince, SOURCE_LABELS, type CatalogDevice, type CatalogSource } from "@/lib/catalog";
import type { GatewayState } from "./useCatalog";
import s from "./catalog.module.css";

export const cx = (...c: (string | false | null | undefined)[]) => c.filter(Boolean).join(" ");

const SOURCE_TONE: Record<CatalogSource, string> = {
  res: "b-info",
  lease: "b-ok",
  dns: "b-vio",
  scan: "b-off",
  mesh: "b-warn",
};

export function Badge({ tone, children, testId, title }: { tone: string; children: React.ReactNode; testId?: string; title?: string }) {
  return (
    <span className={cx(s.badge, s[tone])} data-testid={testId} title={title}>
      {children}
    </span>
  );
}

export function SourceBadges({ d }: { d: CatalogDevice }) {
  return (
    <span className={s.chips} data-testid="device-sources">
      {d.sources.map((src) => (
        <Badge key={src} tone={SOURCE_TONE[src]}>
          {SOURCE_LABELS[src]}
        </Badge>
      ))}
    </span>
  );
}

export function SeenCell({ d }: { d: CatalogDevice }) {
  if (d.online)
    return (
      <span className={s.nowrap} data-testid="device-online" data-state="online">
        <span className={cx(s.dot, s.dotOk)} />
        online
      </span>
    );
  const days = daysSince(d.lastSeen);
  return (
    <span className={s.nowrap} data-testid="device-online" data-state="offline">
      <span className={cx(s.dot, days !== null && days > 7 ? s.dotBad : s.dotOff)} />
      {days === null ? "offline" : days === 0 ? "today" : `${days} d ago`}
    </span>
  );
}

export function Tags({ tags }: { tags: string[] }) {
  if (!tags.length) return <span className={s.mute}>—</span>;
  return (
    <span>
      {tags.map((t) => (
        <span key={t} className={s.tag}>
          {t}
        </span>
      ))}
    </span>
  );
}

export function PageHead({
  eyebrow,
  back,
  title,
  mono,
  sub,
  acts,
}: {
  eyebrow?: string;
  back?: { href: string; label: string };
  title: string;
  mono?: boolean;
  sub?: React.ReactNode;
  acts?: React.ReactNode;
}) {
  return (
    <div className={s.ph}>
      <div style={{ minWidth: 0 }}>
        {back && (
          <Link href={back.href} className={cx(s.link)} style={{ fontSize: 12, display: "inline-flex", gap: 4, alignItems: "center", marginBottom: 6 }}>
            <ArrowLeft size={13} /> {back.label}
          </Link>
        )}
        {eyebrow && <div className={s.eyebrow}>{eyebrow}</div>}
        <h1 className={s.h1} style={mono ? { fontFamily: "var(--c-mono)", overflowWrap: "anywhere" } : undefined} data-testid="page-title">
          {title}
        </h1>
        {sub && <div className={s.sub}>{sub}</div>}
      </div>
      {acts && <div className={s.acts}>{acts}</div>}
    </div>
  );
}

export function GatewayNotice({ state, error }: { state: GatewayState; error: string | null }) {
  if (state === "ok" || state === "loading") return null;
  return (
    <div className={cx(s.callout, s["callout-warn"])} style={{ marginBottom: 14 }} data-testid="gateway-notice" data-state={state}>
      <Info size={16} style={{ flexShrink: 0, marginTop: 2 }} />
      <div>
        {state === "unavailable" ? (
          <>
            <b>Gateway not connected.</b> The list shows what the Controller knows (scanner, mesh, Ingress). DHCP
            reservations, leases, DNS names and port forwards appear once the Gateway API is configured.
          </>
        ) : (
          <>
            <b>Gateway data could not be read.</b> {error}
          </>
        )}
      </div>
    </div>
  );
}

export function deviceHref(key: string, tab?: string): string {
  return `/network/devices/detail/?id=${encodeURIComponent(key)}${tab ? `&tab=${tab}` : ""}`;
}
