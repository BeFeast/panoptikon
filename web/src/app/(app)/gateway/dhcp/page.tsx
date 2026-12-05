"use client";

import { Suspense, useMemo, useState } from "react";
import Link from "next/link";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { useChange } from "@/components/changes";
import { GatewayHeader, Kpi, Pill } from "@/components/gateway-ops/GatewayUi";
import { Chip, EmptyRow, ErrorNote, LinkRow, Panel, QueryTabs, SearchBox, SkeletonRows, STALE_TEXT, StaleNote, TableShell, Th, useBaseline, useGateway, useGenerationInfo, useTab } from "@/components/gateway/GatewayUi";
import { Field, GatewayChangeForm, type LocalCheck } from "@/components/gateway/GatewayChangeForm";
import { sameScope, scopeEdit } from "@/lib/gateway/edits";
import { gwPaths, leaseLeft, reservationHref } from "@/lib/gateway/labels";
import type { DesiredState, DhcpScope, Lease, Reservation } from "@/lib/gateway/types";
import { inRange, inSubnet, ipToInt, isDomainName, isIPv4, normalizeMac, splitList } from "@/lib/gateway/validate";
import { cn } from "@/lib/utils";

const TABS = ["leases", "reservations", "scope"] as const;

export default function GatewayDhcpPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <DhcpPage />
    </Suspense>
  );
}

function DhcpPage() {
  const gw = useGenerationInfo();
  const tab = useTab(TABS);
  const scope = useGateway<DhcpScope>(gwPaths.dhcpScope);
  const reservations = useGateway<Reservation[]>(gwPaths.dhcpReservations);
  const leases = useGateway<{ leases: Lease[] }>(gwPaths.dhcpLeases);
  // The Scope form edits the confirmed state (see useBaseline).
  const desired = useGateway<DesiredState>(tab === "scope" ? gwPaths.desiredState : null);
  const s = scope.data;
  const leaseList = leases.data?.leases ?? null;
  const poolSize = s ? ipToInt(s.range_end) - ipToInt(s.range_start) + 1 : 0;
  const inPool = (ip: string) => !!s && inRange(ip, s.range_start, s.range_end);
  const dynamic = leaseList?.filter((l) => !l.reserved && inPool(l.ip)).length ?? 0;
  const pinned = reservations.data?.filter((r) => inPool(r.ip)).length ?? 0;
  const used = dynamic + pinned;

  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-dhcp">
        <GatewayHeader
          status={gw.status}
          title="DHCP"
          sub={
            s ? (
              <>
                dnsmasq on the Gateway · pool {s.range_start}–{s.range_end} · {reservations.data?.length ?? "…"} reservations{s.domain ? ` · domain ${s.domain}` : ""}
              </>
            ) : scope.error ? (
              "DHCP is not enabled on the Gateway."
            ) : (
              <Skeleton className="h-4 w-96" />
            )
          }
          actions={
            <Button asChild>
              <Link href="/gateway/dhcp/new/" data-testid="add-reservation">
                <Plus className="h-4 w-4" /> Add reservation
              </Link>
            </Button>
          }
        />
        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
          <Kpi
            label="Online now"
            testId="stat-online"
            value={leaseList ? <>{leaseList.filter((l) => l.online).length}<span className="text-base text-mesh-text-mute"> / {leaseList.length}</span></> : "—"}
            sub="leases with a live ARP entry"
          />
          <Kpi label="Reservations" testId="stat-reservations" value={reservations.data?.length ?? "—"} sub={reservations.data ? `${pinned} inside the dynamic pool` : undefined} />
          <div data-testid="stat-pool" className="mesh-card min-w-0 rounded-lg p-4">
            <div className="font-mono text-[10px] font-semibold uppercase tracking-[0.14em] text-mesh-text-mute">Pool used</div>
            <div className="mt-1 text-2xl font-semibold tabular-nums text-mesh-text">
              {s ? used : "—"}
              {s && <span className="text-base text-mesh-text-mute"> / {poolSize}</span>}
            </div>
            <div className="mt-0.5 truncate text-xs text-mesh-text-dim">{s ? `${dynamic} dynamic + ${pinned} reserved in pool` : ""}</div>
            <div className="mt-2 h-1 overflow-hidden rounded bg-mesh-border">
              <div className="h-full bg-status-online" style={{ width: `${poolSize ? Math.min(100, (used / poolSize) * 100) : 0}%` }} />
            </div>
          </div>
          <Kpi
            label="Lease time"
            testId="stat-lease"
            value={s ? (s.default_lease_secs % 3600 === 0 ? `${s.default_lease_secs / 3600} h` : `${s.default_lease_secs} s`) : "—"}
            sub={s ? `${s.default_lease_secs} s${s.max_lease_secs ? `, max ${s.max_lease_secs} s` : ""}` : undefined}
          />
        </div>
        <QueryTabs
          label="Sections"
          active={tab}
          tabs={[
            { id: "leases", label: "Leases", count: leaseList?.length },
            { id: "reservations", label: "Reservations", count: reservations.data?.length },
            { id: "scope", label: "Scope" },
          ]}
        />
        {tab === "leases" && <LeasesTab leases={leaseList} error={leases.error} reservations={reservations.data ?? []} inPool={inPool} />}
        {tab === "reservations" && <ReservationsTab reservations={reservations.data ?? null} error={reservations.error} leases={leaseList ?? []} inPool={inPool} />}
        {tab === "scope" && (desired.data?.dhcp ? <ScopeTab scope={desired.data.dhcp} lan={desired.data.lan} reservations={reservations.data ?? []} /> : scope.error ? <ErrorNote error={scope.error} /> : desired.error ? <ErrorNote error={desired.error} /> : <Skeleton className="h-64 w-full" />)}
      </div>
    </PageTransition>
  );
}

type LeaseFilter = "all" | "online" | "offline" | "dynamic" | "reserved";

function LeasesTab({ leases, error, reservations, inPool }: { leases: Lease[] | null; error: unknown; reservations: Reservation[]; inPool: (ip: string) => boolean }) {
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState<LeaseFilter>("all");
  const needle = q.trim().toLowerCase();
  const list = useMemo(
    () => (leases ?? []).filter((l) => !needle || [l.hostname ?? "", l.ip, l.mac].join(" ").toLowerCase().includes(needle)).sort((a, b) => ipToInt(a.ip) - ipToInt(b.ip)),
    [leases, needle],
  );
  const match = (l: Lease, f: LeaseFilter) => f === "all" || (f === "online" ? l.online : f === "offline" ? !l.online : f === "reserved" ? l.reserved : !l.reserved);
  const shown = list.filter((l) => match(l, filter));
  const n = (f: LeaseFilter) => list.filter((l) => match(l, f)).length;
  const reservedMacs = new Set(reservations.map((r) => normalizeMac(r.mac)));

  return (
    <Panel>
      <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border p-3">
        <div className="w-full md:w-72">
          <SearchBox value={q} onChange={setQ} placeholder="Hostname, IP, MAC" label="Search leases" />
        </div>
        {(["all", "online", "offline", "dynamic", "reserved"] as LeaseFilter[]).map((f) => (
          <Chip key={f} active={filter === f} onClick={() => setFilter(f)} count={n(f)}>
            {f[0].toUpperCase() + f.slice(1)}
          </Chip>
        ))}
        <span className="ml-auto text-xs text-mesh-text-mute">{shown.length} shown</span>
      </div>
      <ErrorNote error={error} className="m-3" />
      <TableShell testId="dhcp-leases">
        <thead>
          <tr>
            <Th>Client</Th>
            <Th>IP</Th>
            <Th>MAC</Th>
            <Th>Expires in</Th>
            <Th>Type</Th>
            <Th className="text-right"> </Th>
          </tr>
        </thead>
        <tbody>
          {leases === null && !error && <SkeletonRows cols={6} />}
          {leases && shown.length === 0 && <EmptyRow cols={6}>No leases.</EmptyRow>}
          {shown.map((l) => {
            const reserved = l.reserved || reservedMacs.has(normalizeMac(l.mac));
            return (
              <tr key={`${l.mac}-${l.ip}`} data-testid={`lease-row-${normalizeMac(l.mac)}`} className="border-t border-mesh-border">
                <td className="px-3 py-2.5">
                  <div className="flex items-center gap-2">
                    <span aria-hidden className={cn("h-2 w-2 rounded-full", l.online ? "bg-status-online" : "bg-mesh-text-mute")} />
                    <span className="font-semibold text-mesh-text">{l.hostname || "(no hostname)"}</span>
                  </div>
                  <div className="ml-4 text-[11px] text-mesh-text-mute">{l.online ? "online" : "offline"}</div>
                </td>
                <td className="px-3 py-2.5 font-mono">{l.ip}</td>
                <td className="px-3 py-2.5 font-mono text-mesh-text-dim">{l.mac}</td>
                <td className="px-3 py-2.5 font-mono text-mesh-text-dim">{l.online || l.expires === 0 ? leaseLeft(l.expires) : "—"}</td>
                <td className="px-3 py-2.5">
                  <div className="flex flex-wrap gap-1">
                    {reserved ? <Pill tone="info">reserved</Pill> : <Pill tone="off">dynamic</Pill>}
                    {reserved && inPool(l.ip) && <Pill tone="warn">pinned in pool</Pill>}
                  </div>
                </td>
                <td className="px-3 py-2.5 text-right">
                  {reserved ? (
                    <Button size="sm" variant="outline" asChild>
                      <Link href={reservationHref(l.mac)}>Open</Link>
                    </Button>
                  ) : (
                    <Button size="sm" variant="outline" asChild>
                      <Link
                        aria-label={`Reserve ${l.ip}`}
                        href={`/gateway/dhcp/new/?${new URLSearchParams({ mac: l.mac, ip: l.ip, hostname: l.hostname ?? "" }).toString()}`}
                      >
                        Reserve
                      </Link>
                    </Button>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </TableShell>
    </Panel>
  );
}

function ReservationsTab({ reservations, error, leases, inPool }: { reservations: Reservation[] | null; error: unknown; leases: Lease[]; inPool: (ip: string) => boolean }) {
  const [q, setQ] = useState("");
  const { pending } = useChange();
  const touched = new Set(pending?.module === "gateway" ? pending.fields.map((f) => f.host.toLowerCase()) : []);
  const needle = q.trim().toLowerCase();
  const byMac = new Map(leases.map((l) => [normalizeMac(l.mac), l]));
  const shown = (reservations ?? [])
    .filter((r) => !needle || [r.hostname ?? "", r.ip, r.mac, r.description ?? ""].join(" ").toLowerCase().includes(needle))
    .sort((a, b) => ipToInt(a.ip) - ipToInt(b.ip));
  return (
    <Panel>
      <div className="border-b border-mesh-border p-3">
        <SearchBox value={q} onChange={setQ} placeholder="Hostname, IP, MAC, description" label="Search reservations" />
      </div>
      <ErrorNote error={error} className="m-3" />
      <TableShell testId="dhcp-reservations">
        <thead>
          <tr>
            <Th>Hostname</Th>
            <Th>IP</Th>
            <Th>MAC</Th>
            <Th>Lease</Th>
            <Th>Description</Th>
          </tr>
        </thead>
        <tbody>
          {reservations === null && !error && <SkeletonRows cols={5} />}
          {reservations && shown.length === 0 && <EmptyRow cols={5}>No reservations.</EmptyRow>}
          {shown.map((r) => {
            const mac = normalizeMac(r.mac);
            const lease = byMac.get(mac);
            return (
              <LinkRow key={mac} href={reservationHref(mac)} testId={`reservation-row-${mac}`} pending={touched.has(mac)}>
                <td className="px-3 py-2.5">
                  <Link href={reservationHref(mac)} className="font-semibold text-mesh-text hover:text-mesh-accent">
                    {r.hostname || "(no hostname)"}
                  </Link>
                  {touched.has(mac) && <div className="mt-1"><Pill tone="warn">awaiting confirm</Pill></div>}
                </td>
                <td className="px-3 py-2.5 font-mono">
                  {r.ip} {inPool(r.ip) && <Pill tone="warn">in pool</Pill>}
                </td>
                <td className="px-3 py-2.5 font-mono text-mesh-text-dim">{mac}</td>
                <td className="px-3 py-2.5 text-xs">
                  {lease ? <span className={lease.online ? "text-status-online" : "text-mesh-text-mute"}>{lease.online ? "online" : "offline"}{lease.ip !== r.ip ? ` · leased ${lease.ip}` : ""}</span> : <span className="text-mesh-text-mute">no lease</span>}
                </td>
                <td className="px-3 py-2.5 text-mesh-text-dim">{r.description || "—"}</td>
              </LinkRow>
            );
          })}
        </tbody>
      </TableShell>
    </Panel>
  );
}

const scopeDraft = (scope: DhcpScope) => ({
  range_start: scope.range_start,
  range_end: scope.range_end,
  default_lease_secs: String(scope.default_lease_secs),
  max_lease_secs: scope.max_lease_secs ? String(scope.max_lease_secs) : "",
  gateway: scope.gateway,
  dns_servers: scope.dns_servers.join(", "),
  domain: scope.domain,
});

function ScopeTab({ scope, lan, reservations }: { scope: DhcpScope; lan: DesiredState["lan"]; reservations: Reservation[] }) {
  const [d, setD] = useState(() => scopeDraft(scope));
  const set = (k: keyof typeof d, v: string) => setD((x) => ({ ...x, [k]: v }));
  const dns = splitList(d.dns_servers);
  const value: DhcpScope = {
    range_start: d.range_start.trim(),
    range_end: d.range_end.trim(),
    default_lease_secs: Number(d.default_lease_secs),
    max_lease_secs: d.max_lease_secs.trim() ? Number(d.max_lease_secs) : null,
    gateway: d.gateway.trim(),
    dns_servers: dns,
    domain: d.domain.trim(),
  };
  const inLan = (ip: string) => isIPv4(ip) && (!lan || inSubnet(ip, lan.address, lan.prefix));
  const rangeOk = inLan(value.range_start) && inLan(value.range_end) && ipToInt(value.range_start) <= ipToInt(value.range_end);
  const pinned = rangeOk ? reservations.filter((r) => inRange(r.ip, value.range_start, value.range_end)) : [];
  const leaseOk = Number.isInteger(value.default_lease_secs) && value.default_lease_secs >= 60 && (value.max_lease_secs == null || (Number.isInteger(value.max_lease_secs) && value.max_lease_secs >= value.default_lease_secs));
  const checks: LocalCheck[] = [
    { key: "range", title: "Pool", state: rangeOk ? "ok" : "bad", detail: rangeOk ? `${ipToInt(value.range_end) - ipToInt(value.range_start) + 1} addresses${lan ? ` in ${lan.address}/${lan.prefix}` : ""}` : "Start and end must be LAN addresses, start ≤ end." },
    ...(pinned.length ? [{ key: "pinned", title: "Reservations inside the pool", state: "warn" as const, detail: `${pinned.length}: ${pinned.slice(0, 4).map((r) => r.hostname || r.ip).join(", ")}. dnsmasq never hands these out dynamically.` }] : []),
    { key: "lease", title: "Lease time", state: leaseOk ? "ok" : "bad", detail: leaseOk ? `${value.default_lease_secs} s` : "At least 60 s; the maximum is not below the default." },
    { key: "router", title: "Router", state: inLan(value.gateway) ? "ok" : "bad", detail: inLan(value.gateway) ? value.gateway : "Must be a LAN address." },
    { key: "dns", title: "DNS servers", state: dns.length && dns.every(isIPv4) ? "ok" : "bad", detail: dns.length && dns.every(isIPv4) ? dns.join(", ") : "Comma separated IPv4 addresses." },
    { key: "domain", title: "Domain", state: !value.domain || isDomainName(value.domain) ? "ok" : "bad", detail: value.domain || "none" },
  ];
  const baseline = useBaseline(scope, value, sameScope, (fresh) => setD(scopeDraft(fresh)));
  const bad = checks.find((c) => c.state === "bad");
  const changed = !sameScope(value, baseline.base);
  const incomplete = baseline.stale ? STALE_TEXT : bad ? `${bad.title}: ${bad.detail}` : !changed ? "No changes." : null;
  const edit = incomplete ? null : scopeEdit(baseline.base, value);

  return (
    <GatewayChangeForm formTitle="Scope" formHint="pool and options for the LAN" checks={checks} edit={edit} incomplete={incomplete} diffHint="dnsmasq" emptyDiff="Change a field to see the diff.">
      {baseline.stale && <StaleNote onReload={baseline.reload} />}
      <div className="grid gap-4 sm:grid-cols-2">
        <Field id="scope-start" label="Pool start">
          <Input id="scope-start" className="font-mono" value={d.range_start} onChange={(e) => set("range_start", e.target.value)} />
        </Field>
        <Field id="scope-end" label="Pool end">
          <Input id="scope-end" className="font-mono" value={d.range_end} onChange={(e) => set("range_end", e.target.value)} />
        </Field>
        <Field id="scope-lease" label="Lease time, s" help="One value for every lease without its own.">
          <Input id="scope-lease" inputMode="numeric" className="font-mono" value={d.default_lease_secs} onChange={(e) => set("default_lease_secs", e.target.value)} />
        </Field>
        <Field id="scope-max-lease" label="Max lease time, s">
          <Input id="scope-max-lease" inputMode="numeric" className="font-mono" placeholder="same as lease time" value={d.max_lease_secs} onChange={(e) => set("max_lease_secs", e.target.value)} />
        </Field>
        <Field id="scope-router" label="Router">
          <Input id="scope-router" className="font-mono" value={d.gateway} onChange={(e) => set("gateway", e.target.value)} />
        </Field>
        <Field id="scope-domain" label="Domain">
          <Input id="scope-domain" className="font-mono" value={d.domain} onChange={(e) => set("domain", e.target.value)} />
        </Field>
      </div>
      <Field id="scope-dns" label="DNS servers" help="Comma separated; usually the Gateway itself.">
        <Input id="scope-dns" className="font-mono" value={d.dns_servers} onChange={(e) => set("dns_servers", e.target.value)} />
      </Field>
    </GatewayChangeForm>
  );
}
