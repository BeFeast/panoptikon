"use client";

import { useEffect, useMemo, useState } from "react";
import { BookmarkPlus, Network } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableEmptyRow, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageTransition } from "@/components/PageTransition";
import { useHashTab } from "@/hooks/useHashTab";
import {
  AddButton,
  DeleteDialog,
  EditSheet,
  Field,
  FormError,
  GatewayLoadError,
  GatewayPageHeader,
  GuardedButton,
  RowActions,
  SaveFooter,
  SearchBox,
  SortHead,
  StagedChangesPanel,
  TableSkeletonRows,
  useGw,
  useLan,
  useResourceEditor,
  useTableView,
} from "@/components/gateway/GatewayUi";
import { gwPaths } from "@/lib/gateway/api";
import type { DhcpScope, Lease, Reservation } from "@/lib/gateway/types";
import { normalizeMac, validateReservation, type FieldErrors, type LanInfo } from "@/lib/gateway/validate";
import { cn } from "@/lib/utils";

type DhcpTab = "reservations" | "leases";
const TAB_CLASS = "rounded-lg px-4 data-[state=active]:bg-mesh-surface-1 data-[state=active]:text-mesh-text";

function formatSecs(s: number | null | undefined): string {
  if (!s) return "—";
  if (s % 86400 === 0) return `${s / 86400} d`;
  if (s % 3600 === 0) return `${s / 3600} h`;
  if (s % 60 === 0) return `${s / 60} min`;
  return `${s} s`;
}

export default function GatewayDhcpPage() {
  const [tab, setTab] = useHashTab<DhcpTab>("reservations", ["reservations", "leases"]);
  const scope = useGw<DhcpScope>(gwPaths.dhcpScope);
  const reservations = useGw<Reservation[]>(gwPaths.dhcpReservations);
  const leases = useGw<{ leases: Lease[] }>(gwPaths.dhcpLeases, 15_000);
  const lan = useLan();
  const editor = useResourceEditor<Reservation>("reservation", (r) => normalizeMac(r.mac));

  const reserveLease = (l: Lease) => {
    editor.openCreate({ mac: l.mac, ip: l.ip, hostname: l.hostname ?? "" });
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayPageHeader
          icon={Network}
          title="DHCP Server"
          subtitle="Static reservations and live leases of the gateway's LAN DHCP server."
          help="Every save is applied at once and rolled back automatically unless you confirm it in the banner."
          onRefresh={() => {
            void scope.mutate();
            void reservations.mutate();
            void leases.mutate();
          }}
        />
        <ScopeCard scope={scope.data} error={scope.error} lan={lan} />
        <StagedChangesPanel />
        <Tabs value={tab} onValueChange={setTab}>
          <TabsList className="mesh-card h-auto p-1">
            <TabsTrigger value="reservations" className={TAB_CLASS}>
              Reservations{reservations.data ? ` (${reservations.data.length})` : ""}
            </TabsTrigger>
            <TabsTrigger value="leases" className={TAB_CLASS}>
              Leases{leases.data ? ` (${leases.data.leases.length})` : ""}
            </TabsTrigger>
          </TabsList>
          <TabsContent value="reservations" className="mt-4">
            <ReservationsSection
              data={reservations.data}
              error={reservations.error}
              retry={() => void reservations.mutate()}
              editor={editor}
              leases={leases.data?.leases}
            />
          </TabsContent>
          <TabsContent value="leases" className="mt-4">
            <LeasesSection data={leases.data?.leases} error={leases.error} retry={() => void leases.mutate()} onReserve={reserveLease} />
          </TabsContent>
        </Tabs>
        <ReservationSheet editor={editor} existing={reservations.data ?? []} lan={lan} scope={scope.data ?? null} />
      </div>
    </PageTransition>
  );
}

function ScopeCard({ scope, error, lan }: { scope?: DhcpScope; error?: unknown; lan: LanInfo | null }) {
  if (error) {
    return (
      <Card className="p-4">
        <p className="t-small text-mesh-text-dim">Scope unavailable: {error instanceof Error ? error.message : String(error)}</p>
      </Card>
    );
  }
  const items: [string, React.ReactNode][] = scope
    ? [
        ["Subnet", lan ? `${lan.address}/${lan.prefix}` : "—"],
        ["Dynamic range", `${scope.range_start} – ${scope.range_end}`],
        ["Gateway", scope.gateway],
        ["DNS servers", scope.dns_servers.join(", ") || "—"],
        ["Domain", scope.domain],
        ["Lease time", `${formatSecs(scope.default_lease_secs)}${scope.max_lease_secs ? ` (max ${formatSecs(scope.max_lease_secs)})` : ""}`],
      ]
    : [];
  return (
    <Card data-testid="dhcp-scope">
      <CardHeader className="pb-2">
        <CardTitle className="t-h3">Scope</CardTitle>
        <CardDescription className="t-small">Read-only here; change it with the gateway CLI for now.</CardDescription>
      </CardHeader>
      <CardContent>
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-6">
          {scope
            ? items.map(([k, v]) => (
                <div key={k}>
                  <div className="t-micro">{k}</div>
                  <div className="mono mt-1 text-sm text-mesh-text">{v}</div>
                </div>
              ))
            : Array.from({ length: 6 }).map((_, i) => <Skeleton key={i} className="h-10 bg-mesh-surface-1" />)}
        </div>
      </CardContent>
    </Card>
  );
}

type ResSort = "ip" | "mac" | "hostname" | "description";

function ReservationsSection({
  data,
  error,
  retry,
  editor,
  leases,
}: {
  data?: Reservation[];
  error?: unknown;
  retry: () => void;
  editor: ReturnType<typeof useResourceEditor<Reservation>>;
  leases?: Lease[];
}) {
  const [deleting, setDeleting] = useState<Reservation | null>(null);
  const online = useMemo(() => new Set((leases ?? []).filter((l) => l.online).map((l) => normalizeMac(l.mac))), [leases]);
  const view = useTableView<Reservation, ResSort>(
    data,
    (r) => [r.ip, r.mac, r.hostname ?? "", r.description ?? ""].join(" "),
    (r, k) => r[k],
    { key: "ip", dir: "asc" },
  );

  if (error) return <GatewayLoadError error={error} onRetry={retry} />;

  return (
    <Card className="overflow-hidden">
      <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
        <div>
          <CardTitle className="t-h3">Static reservations</CardTitle>
          <CardDescription className="t-small">Fixed addresses by MAC (pfSense static mappings).</CardDescription>
        </div>
        <div className="flex items-center gap-2">
          <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter reservations…" />
          <AddButton label="Add reservation" testId="add-reservation" onClick={() => editor.openCreate()} />
        </div>
      </CardHeader>
      <CardContent className="p-0">
        <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="reservations-table">
          <TableHeader>
            <TableRow className="border-mesh-border-strong hover:bg-transparent">
              <SortHead label="IP address" sortKey="ip" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="MAC address" sortKey="mac" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Hostname" sortKey="hostname" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Description" sortKey="description" sort={view.sort} onToggle={view.toggle} />
              <TableHead className="t-micro text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {!view.rows ? (
              <TableSkeletonRows cols={5} />
            ) : view.rows.length === 0 ? (
              <TableEmptyRow colSpan={5} title={view.query ? "No matching reservations" : "No reservations"} description="Reserve an address from the Leases tab or add one." />
            ) : (
              view.rows.map((r) => {
                const mac = normalizeMac(r.mac);
                return (
                  <TableRow key={mac} data-testid={`reservation-row-${mac}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                    <TableCell className="mono text-mesh-text">
                      <span className="inline-flex items-center gap-2">
                        <span
                          className={cn("h-1.5 w-1.5 rounded-full", online.has(mac) ? "bg-status-online" : "bg-mesh-text-faint")}
                          title={online.has(mac) ? "Online" : "Not seen"}
                        />
                        {r.ip}
                      </span>
                    </TableCell>
                    <TableCell className="mono text-mesh-text-dim">{mac}</TableCell>
                    <TableCell className="text-mesh-text">{r.hostname || "—"}</TableCell>
                    <TableCell className="text-mesh-text-dim">
                      {r.description || "—"}
                      {r.from_overlay && (
                        <Badge variant="outline" className="ml-2 border-mesh-border text-[10px] text-mesh-text-mute">
                          overlay
                        </Badge>
                      )}
                    </TableCell>
                    <TableCell>
                      <RowActions label={r.hostname || mac} onEdit={() => editor.openEdit(r)} onDelete={() => setDeleting(r)} />
                    </TableCell>
                  </TableRow>
                );
              })
            )}
          </TableBody>
        </Table>
      </CardContent>
      <DeleteDialog
        target={deleting ? normalizeMac(deleting.mac) : null}
        title="Delete reservation?"
        description={
          <>
            <span className="mono">{deleting?.ip}</span> is no longer reserved for <span className="mono">{deleting?.mac}</span>; the device gets a pool
            address at its next renewal.
          </>
        }
        onCancel={() => setDeleting(null)}
        onDelete={(staged) => {
          const d = deleting;
          setDeleting(null);
          if (d) void editor.remove(d, staged);
        }}
      />
    </Card>
  );
}

type LeaseSort = "ip" | "mac" | "hostname" | "expires" | "online";

function formatExpires(epoch: number): string {
  if (epoch === 0) return "never";
  const d = new Date(epoch * 1000);
  const mins = Math.round((epoch * 1000 - Date.now()) / 60000);
  const rel = mins <= 0 ? "expired" : mins < 60 ? `in ${mins} min` : `in ${Math.round(mins / 60)} h`;
  return `${d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })} (${rel})`;
}

function LeasesSection({ data, error, retry, onReserve }: { data?: Lease[]; error?: unknown; retry: () => void; onReserve: (l: Lease) => void }) {
  const [onlineOnly, setOnlineOnly] = useState(false);
  const items = useMemo(() => (data && onlineOnly ? data.filter((l) => l.online) : data), [data, onlineOnly]);
  const view = useTableView<Lease, LeaseSort>(
    items,
    (l) => [l.ip, l.mac, l.hostname ?? "", l.client_id ?? ""].join(" "),
    (l, k) => (k === "online" ? (l.online ? 0 : 1) : k === "expires" ? (l.expires === 0 ? Number.MAX_SAFE_INTEGER : l.expires) : l[k]),
    { key: "ip", dir: "asc" },
  );

  if (error) return <GatewayLoadError error={error} onRetry={retry} />;

  return (
    <Card className="overflow-hidden">
      <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
        <div>
          <CardTitle className="t-h3">Leases</CardTitle>
          <CardDescription className="t-small">Current dnsmasq leases; online = seen in the gateway ARP table. Refreshes every 15 s.</CardDescription>
        </div>
        <div className="flex items-center gap-2">
          <label className="t-small flex items-center gap-1.5 whitespace-nowrap text-mesh-text-dim">
            <input type="checkbox" checked={onlineOnly} onChange={(e) => setOnlineOnly(e.target.checked)} className="accent-mesh-accent" />
            Online only
          </label>
          <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter leases…" />
        </div>
      </CardHeader>
      <CardContent className="p-0">
        <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="leases-table">
          <TableHeader>
            <TableRow className="border-mesh-border-strong hover:bg-transparent">
              <SortHead label="IP address" sortKey="ip" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="MAC address" sortKey="mac" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Hostname" sortKey="hostname" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Expires" sortKey="expires" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Status" sortKey="online" sort={view.sort} onToggle={view.toggle} />
              <TableHead className="t-micro text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {!view.rows ? (
              <TableSkeletonRows cols={6} />
            ) : view.rows.length === 0 ? (
              <TableEmptyRow colSpan={6} title={view.query || onlineOnly ? "No matching leases" : "No active leases"} />
            ) : (
              view.rows.map((l) => {
                const mac = normalizeMac(l.mac);
                return (
                  <TableRow key={`${mac}-${l.ip}`} data-testid={`lease-row-${mac}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                    <TableCell className="mono text-mesh-text">{l.ip}</TableCell>
                    <TableCell className="mono text-mesh-text-dim">{mac}</TableCell>
                    <TableCell className="text-mesh-text">{l.hostname || "—"}</TableCell>
                    <TableCell className="text-mesh-text-dim">{formatExpires(l.expires)}</TableCell>
                    <TableCell>
                      <span className={cn("inline-flex items-center gap-1.5 text-xs", l.online ? "text-status-online" : "text-mesh-text-mute")}>
                        <span className={cn("h-1.5 w-1.5 rounded-full", l.online ? "bg-status-online" : "bg-mesh-text-faint")} />
                        {l.online ? "Online" : "Offline"}
                      </span>
                    </TableCell>
                    <TableCell className="text-right">
                      {l.reserved ? (
                        <Badge variant="outline" className="border-mesh-border text-[11px] text-mesh-accent">
                          Reserved
                        </Badge>
                      ) : (
                        <GuardedButton className="btn-sm" ariaLabel={`Reserve ${l.ip}`} onClick={() => onReserve(l)}>
                          <BookmarkPlus className="h-3 w-3" />
                          Reserve this
                        </GuardedButton>
                      )}
                    </TableCell>
                  </TableRow>
                );
              })
            )}
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  );
}

function ReservationSheet({
  editor,
  existing,
  lan,
  scope,
}: {
  editor: ReturnType<typeof useResourceEditor<Reservation>>;
  existing: Reservation[];
  lan: LanInfo | null;
  scope: DhcpScope | null;
}) {
  const [mac, setMac] = useState("");
  const [ip, setIp] = useState("");
  const [hostname, setHostname] = useState("");
  const [description, setDescription] = useState("");
  const [touched, setTouched] = useState(false);

  useEffect(() => {
    if (!editor.open) return;
    const src = editor.original ?? editor.prefill ?? {};
    setMac(src.mac ? normalizeMac(src.mac) : "");
    setIp(src.ip ?? "");
    setHostname(src.hostname ?? "");
    setDescription(src.description ?? "");
    setTouched(false);
  }, [editor.open, editor.original, editor.prefill]);

  const value: Reservation = {
    ...(editor.original ?? {}),
    mac: normalizeMac(mac),
    ip: ip.trim(),
    hostname: hostname.trim() || null,
    description: description.trim() || null,
  };
  const { errors, warnings } = validateReservation(value, existing, editor.original ? editor.original.mac : null, lan, scope);
  const shown: FieldErrors = touched ? errors : {};
  // Warnings (inside the dynamic range) are shown while typing.
  const go = (staged: boolean) => {
    setTouched(true);
    if (Object.keys(errors).length) return;
    void editor.submit(value, staged);
  };

  return (
    <EditSheet
      open={editor.open}
      onOpenChange={(o) => !o && editor.close()}
      title={editor.mode === "create" ? (editor.prefill ? "Reserve this address" : "Add reservation") : "Edit reservation"}
      description={editor.prefill ? "Pre-filled from the lease; adjust the IP or hostname if needed." : undefined}
      testId="reservation-sheet"
    >
      <Field id="res-mac" label="MAC address" error={shown.mac}>
        <Input id="res-mac" value={mac} onChange={(e) => setMac(e.target.value)} placeholder="02:00:00:aa:bb:cc" aria-invalid={!!shown.mac} />
      </Field>
      <Field
        id="res-ip"
        label="IP address"
        error={shown.ip}
        warning={warnings.ip}
        hint={lan ? `Inside ${lan.address}/${lan.prefix}${scope ? `, outside ${scope.range_start}–${scope.range_end} preferred` : ""}.` : undefined}
      >
        <Input id="res-ip" value={ip} onChange={(e) => setIp(e.target.value)} placeholder="192.0.2.50" aria-invalid={!!shown.ip} />
      </Field>
      <Field id="res-hostname" label="Hostname" error={shown.hostname} hint="Registered in DNS when static-mapping registration is on.">
        <Input id="res-hostname" value={hostname} onChange={(e) => setHostname(e.target.value)} placeholder="printer" aria-invalid={!!shown.hostname} />
      </Field>
      <Field id="res-description" label="Description">
        <Input id="res-description" value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      <FormError error={editor.error} />
      <SaveFooter saving={editor.saving} onCancel={editor.close} onSave={() => go(false)} onStage={() => go(true)} />
    </EditSheet>
  );
}
