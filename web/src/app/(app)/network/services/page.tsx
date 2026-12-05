"use client";

import { Suspense, useMemo } from "react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { MonitorSmartphone } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { Badge, GatewayNotice, PageHead, cx, deviceHref } from "@/components/catalog/Bits";
import { useCatalog } from "@/components/catalog/useCatalog";
import s from "@/components/catalog/catalog.module.css";
import { EXPOSURE_LABELS, buildServices, type Exposure } from "@/lib/catalog";

type ServiceFilter = "all" | "public" | Exposure;

const FILTERS: [ServiceFilter, string][] = [
  ["all", "All"],
  ["public", "From the internet"],
  ["public-forward", "Port forwards"],
  ["public-ingress", "Public Ingress"],
  ["lan", "LAN only"],
];

const TONE: Record<Exposure, string> = { "public-forward": "b-bad", "public-ingress": "b-warn", lan: "b-off" };

export default function ServicesCatalogPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <ServicesCatalog />
    </Suspense>
  );
}

function ServicesCatalog() {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const { catalog, forwards, ingress, loading, gateway, gatewayError } = useCatalog();
  const services = useMemo(() => buildServices(catalog, forwards, ingress), [catalog, forwards, ingress]);
  const raw = params.get("exposure") as ServiceFilter | null;
  const filter: ServiceFilter = FILTERS.some(([k]) => k === raw) ? raw! : "all";
  const match = (f: ServiceFilter, e: Exposure) => f === "all" || (f === "public" ? e !== "lan" : e === f);
  const list = services.filter((x) => match(filter, x.exposure));
  const count = (f: ServiceFilter) => services.filter((x) => match(f, x.exposure)).length;

  return (
    <PageTransition>
      <div className={s.root} data-testid="catalog-services">
        <PageHead
          eyebrow="Network · inventory"
          title="Services"
          sub="What runs where and who can reach it: port forwards on the Gateway, Ingress hosts by their upstream, and services devices advertise over mDNS. One row per endpoint."
          acts={
            <Link href="/network/devices/" className={s.btn}>
              <MonitorSmartphone size={14} /> Devices
            </Link>
          }
        />
        <GatewayNotice state={gateway} error={gatewayError} />
        <div className={s.kpis}>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>Services</div>
            <div className={s.kpiV}>{loading ? "–" : services.length}</div>
            <div className={s.kpiN}>in this catalog</div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>Port forwards</div>
            <div className={s.kpiV}>{gateway === "ok" ? count("public-forward") : "–"}</div>
            <div className={s.kpiN}>{gateway === "ok" ? "reachable from the internet" : "Gateway not connected"}</div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>Public Ingress</div>
            <div className={s.kpiV}>{loading ? "–" : count("public-ingress")}</div>
            <div className={s.kpiN}>hosts on public names</div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>LAN only</div>
            <div className={s.kpiV}>{loading ? "–" : count("lan")}</div>
            <div className={s.kpiN}>private names and mDNS</div>
          </div>
        </div>
        <div className={s.card}>
          <div className={s.toolbar} role="group" aria-label="Exposure">
            {FILTERS.map(([k, l]) => (
              <button
                key={k}
                type="button"
                className={cx(s.chip, filter === k && s.chipOn)}
                aria-pressed={filter === k}
                data-testid={`svc-chip-${k}`}
                onClick={() => router.replace(k === "all" ? pathname : `${pathname}?exposure=${k}`, { scroll: false })}
              >
                {l} <b>{loading ? "–" : count(k)}</b>
              </button>
            ))}
          </div>
          <div className={s.tableWrap}>
            <table className={s.t} data-testid="services-table">
              <thead>
                <tr>
                  <th>Service</th>
                  <th>Endpoint</th>
                  <th className={s.hideSm}>Device</th>
                  <th>Exposure</th>
                </tr>
              </thead>
              <tbody>
                {loading ? (
                  Array.from({ length: 4 }, (_, i) => (
                    <tr key={i}>
                      <td colSpan={4}>
                        <Skeleton className="h-6 w-full" />
                      </td>
                    </tr>
                  ))
                ) : list.length === 0 ? (
                  <tr>
                    <td colSpan={4}>
                      <div className={s.empty}>No services with this exposure.</div>
                    </td>
                  </tr>
                ) : (
                  list.map((x) => (
                    <tr key={x.key} data-testid="service-row" data-exposure={x.exposure}>
                      <td>
                        {x.ingressId ? (
                          <Link href={`/caddy/host/?id=${encodeURIComponent(x.ingressId)}`} className={cx(s.link, s.mono)} data-testid="service-ingress-link">
                            {x.name}
                          </Link>
                        ) : (
                          <b>{x.name}</b>
                        )}
                        {!x.enabled && (
                          <>
                            {" "}
                            <Badge tone="b-off">disabled</Badge>
                          </>
                        )}
                        {x.restricted && (
                          <>
                            {" "}
                            <Badge tone="b-info" title="An Ingress access list restricts who may connect">
                              access list
                            </Badge>
                          </>
                        )}
                        <div className={s.alias}>{x.via}</div>
                      </td>
                      <td className={s.mono}>{x.endpoint}</td>
                      <td className={s.hideSm}>
                        {x.deviceKey ? (
                          <Link href={deviceHref(x.deviceKey)} className={s.link}>
                            {x.deviceName}
                          </Link>
                        ) : (
                          <span className={s.mute}>—</span>
                        )}
                      </td>
                      <td>
                        <Badge tone={TONE[x.exposure]}>{EXPOSURE_LABELS[x.exposure]}</Badge>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </PageTransition>
  );
}
