"use client";

import { useMemo, useState } from "react";
import Link from "next/link";
import { usePathname, useSearchParams } from "next/navigation";
import { Info } from "lucide-react";
import useSWR from "swr";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageTransition } from "@/components/PageTransition";
import { GatewayApplyDialog, useChange } from "@/components/changes";
import { setAddressParams } from "@/lib/address";
import { sevFromAlert } from "@/lib/alerts";
import { fetchAlertCounts, fetchAlerts, fetchDeviceEvents, type DeviceEvent } from "@/lib/api";
import {
  catalogConflicts,
  catalogOwners,
  hostIpv4Problem,
  hostLabel,
  isDnsLabel,
  mdnsServiceName,
  networkAddressChoices,
  catalogEditsEmpty,
  type CatalogDevice,
} from "@/lib/catalog";
import type { GatewayPlan } from "@/lib/gateway-client";
import type { Alert, AlertCounts } from "@/lib/types";
import { Badge, GatewayNotice, PageHead, SeenCell, SourceBadges, Tags, cx } from "./Bits";
import { catalogEdits, planNetworkChange, saveCatalogFields } from "./actions";
import { useCatalog, type GatewayState } from "./useCatalog";
import s from "./catalog.module.css";

const TABS = ["overview", "network", "services", "alerts", "history"] as const;
type Tab = (typeof TABS)[number];

function fmtTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso.includes("T") || iso.endsWith("Z") ? iso : `${iso.replace(" ", "T")}Z`);
  return Number.isNaN(d.getTime())
    ? iso
    : d.toLocaleString(undefined, { day: "2-digit", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
}

function Card({ title, right, children, testId }: { title: string; right?: React.ReactNode; children: React.ReactNode; testId?: string }) {
  return (
    <section className={s.card} data-testid={testId}>
      <div className={s.hd}>
        <h3>{title}</h3>
        {right && <div className={s.hdR}>{right}</div>}
      </div>
      <div className={s.bd}>{children}</div>
    </section>
  );
}

const ALERT_LIMIT = 200;
const dash = <span className={s.mute}>—</span>;

export function DeviceDetail({ id }: { id: string }) {
  const pathname = usePathname();
  const params = useSearchParams();
  const { catalog, loading, gateway, gatewayError, gatewayWritable, scanFreshMs, reload } = useCatalog();
  const d = catalog.find((x) => x.key === id || x.deviceIds.includes(id)) ?? null;
  const tabParam = params.get("tab");
  const tab: Tab = (TABS as readonly string[]).includes(tabParam ?? "") ? (tabParam as Tab) : "overview";
  const [plan, setPlan] = useState<GatewayPlan | null>(null);
  const { pending } = useChange();

  const setTab = (t: string) => setAddressParams({ tab: t === "overview" ? null : t });

  // A save can give the device a new id. The save may end after another tab was
  // chosen, which stays, or after the operator left this page.
  const followId = (newId: string) => {
    const here = window.location.pathname === pathname && new URLSearchParams(window.location.search).get("id") === id;
    if (here) setAddressParams({ id: newId });
  };

  const deviceId = d?.deviceId;
  const alerts = useSWR(deviceId ? `/api/v1/alerts?device_id=${deviceId}` : null, () => fetchAlerts(ALERT_LIMIT, undefined, undefined, undefined, deviceId));
  // The server counts: the list has only the newest alerts.
  const counts = useSWR(deviceId ? `/api/v1/alerts/counts?device_id=${deviceId}` : null, () => fetchAlertCounts(deviceId));
  // Open problems. INFO alerts ("device online", "new device") are events, not problems.
  const openAlerts = !deviceId ? 0 : counts.data && counts.data.critical + counts.data.warning;

  if (loading) {
    return (
      <div className={s.root} data-testid="device-skeleton">
        <Skeleton className="mb-3 h-4 w-24" />
        <Skeleton className="mb-3 h-8 w-1/3" />
        <Skeleton className="mb-4 h-10 w-96" />
        <div className={s.grid2}>
          <Skeleton className="h-64 w-full" />
          <Skeleton className="h-48 w-full" />
        </div>
      </div>
    );
  }

  if (!d) {
    return (
      <div className={s.root} data-testid="device-missing">
        <PageHead back={{ href: "/network/devices/", label: "Devices" }} title="Device not found" sub="It may have been removed, or its key changed after a save." />
      </div>
    );
  }

  const canReserve = gatewayWritable && !!d.mac && !d.reservation;
  const apply = async (req: Parameters<typeof planNetworkChange>[0]) => {
    try {
      setPlan(await planNetworkChange(req));
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <PageTransition>
      <div className={s.root} data-testid="device-page" data-key={d.key}>
        <PageHead
          back={{ href: "/network/devices/", label: "Devices" }}
          title={d.name}
          mono
          sub={
            <span style={{ display: "inline-flex", flexWrap: "wrap", gap: 6, alignItems: "center" }} data-testid="device-subtitle">
              <span className={s.mono}>{d.ip ?? "no address"}</span>·<span className={s.mono}>{d.mac ?? "no MAC"}</span>·
              <span>{d.vendor ?? (d.randomizedMac ? "private (randomized) MAC" : "unknown vendor")}</span>
              <SourceBadges d={d} />
              {!d.known && <Badge tone="b-warn">new</Badge>}
            </span>
          }
          acts={
            <>
              {!d.known && (d.deviceId || d.mac) && (
                <button
                  type="button"
                  className={s.btn}
                  onClick={async () => {
                    try {
                      await saveCatalogFields(d, { known: true });
                      toast.success("Marked as known");
                      await reload();
                    } catch (e) {
                      toast.error(e instanceof Error ? e.message : String(e));
                    }
                  }}
                >
                  Mark as known
                </button>
              )}
              {canReserve && (
                <button type="button" className={s.btn} onClick={() => setTab("network")} data-testid="reserve-ip-open">
                  Reserve IP…
                </button>
              )}
              {gatewayWritable && d.ip && (
                <button type="button" className={s.btn} onClick={() => setTab("network")}>
                  Add DNS name
                </button>
              )}
              {(d.deviceId || d.mac) && (
                <Link href={`/network/devices/edit/?id=${encodeURIComponent(d.key)}`} className={cx(s.btn, s.pri)} data-testid="edit-device">
                  Edit
                </Link>
              )}
            </>
          }
        />

        <Tabs value={tab} onValueChange={setTab}>
          <TabsList aria-label="Device sections">
            <TabsTrigger value="overview">Overview</TabsTrigger>
            <TabsTrigger value="network">Network</TabsTrigger>
            <TabsTrigger value="services">Services{d.forwards.length + d.ingress.length + d.mdns.length ? ` (${d.forwards.length + d.ingress.length + d.mdns.length})` : ""}</TabsTrigger>
            <TabsTrigger value="alerts">Alerts{openAlerts ? ` (${openAlerts})` : ""}</TabsTrigger>
            <TabsTrigger value="history">History</TabsTrigger>
          </TabsList>
          <TabsContent value="overview" className="mt-4">
            <OverviewTab key={`${d.owner ?? ""}|${d.tags.join(",")}`} d={d} catalog={catalog} openAlerts={openAlerts} onSaved={reload} onFollow={(newId) => newId !== d.key && followId(newId)} />
          </TabsContent>
          <TabsContent value="network" className="mt-4">
            <NetworkTab d={d} scanFreshMs={scanFreshMs} gateway={gateway} writable={gatewayWritable} gatewayError={gatewayError} catalog={catalog} pending={pending !== null} onPlan={apply} />
          </TabsContent>
          <TabsContent value="services" className="mt-4">
            <ServicesTab d={d} />
          </TabsContent>
          <TabsContent value="alerts" className="mt-4">
            <AlertsTab d={d} alerts={alerts.data} counts={counts.data} loading={alerts.isLoading} />
          </TabsContent>
          <TabsContent value="history" className="mt-4">
            <HistoryTab d={d} />
          </TabsContent>
        </Tabs>

        <GatewayApplyDialog plan={plan} onRechecked={setPlan} onOpenChange={(o) => !o && setPlan(null)} />
      </div>
    </PageTransition>
  );
}

function OverviewTab({
  d,
  catalog,
  openAlerts,
  onSaved,
  onFollow,
}: {
  d: CatalogDevice;
  catalog: CatalogDevice[];
  /** Undefined until the server has answered. */
  openAlerts: number | undefined;
  onSaved: () => Promise<void>;
  onFollow: (id: string) => void;
}) {
  const conflicts = catalogConflicts(d);
  const [owner, setOwner] = useState(d.owner ?? "");
  const [tags, setTags] = useState(d.tags.join(", "));
  const [saving, setSaving] = useState(false);
  const owners = useMemo(() => catalogOwners(catalog), [catalog]);
  const editable = !!(d.deviceId || d.mac);
  // What the form started from. A catalog refresh must not move it, or an untouched
  // field would look edited and overwrite a concurrent change made elsewhere.
  const [initial, setInitial] = useState(() => ({ owner: d.owner ?? "", tags: d.tags.join(", ") }));
  const edits = catalogEdits(initial, { owner, tags });
  const dirty = !catalogEditsEmpty(edits);

  const save = async () => {
    setSaving(true);
    try {
      // One PATCH, one server transaction. Tags go as a diff against what the
      // form started from, so a tag added elsewhere meanwhile (bulk Add tag) is kept.
      // Only fields the operator changed go out, so a concurrent edit of the others is kept.
      const newId = await saveCatalogFields(d, edits);
      setInitial({ owner, tags });
      toast.success("Saved to the Controller");
      await onSaved();
      onFollow(newId);
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const names: [string, string | null][] = [
    ["Catalog name", d.names.custom],
    ["DHCP reservation", d.names.reservation],
    ["DHCP client (lease)", d.names.lease],
    ["DNS", d.dns.length ? d.dns.slice(0, 3).join(", ") + (d.dns.length > 3 ? ` +${d.dns.length - 3}` : "") : null],
    ["Scanner / mDNS", d.names.scan],
    ["Mesh", d.names.mesh],
  ];

  return (
    <div className={s.layout}>
      <div className={s.stack}>
        <Card title="Identity" right={<span className={s.mute} style={{ fontSize: 12 }}>merged view</span>} testId="device-identity">
          <dl className={s.kv}>
            <dt>Addresses</dt>
            <dd className={s.mono}>{d.ips.length ? d.ips.join(", ") : dash}</dd>
            <dt>MAC</dt>
            <dd className={s.mono}>{d.mac ?? dash}</dd>
            <dt>Vendor</dt>
            <dd>{d.vendor ?? (d.randomizedMac ? "private (randomized) MAC" : dash)}</dd>
            {names.map(([k, v]) => (
              <Frag key={k} k={k} v={v} />
            ))}
            <dt>Notes</dt>
            <dd>{d.notes ?? dash}</dd>
          </dl>
          {conflicts.length ? (
            <div className={cx(s.callout, s["callout-warn"])} style={{ marginTop: 12 }} data-testid="device-conflicts">
              <Info size={16} style={{ flexShrink: 0, marginTop: 2 }} />
              <div>
                <b>Sources disagree</b>
                <ul style={{ margin: "6px 0 0", paddingLeft: 18 }}>
                  {conflicts.map((c) => (
                    <li key={c}>{c}</li>
                  ))}
                </ul>
              </div>
            </div>
          ) : (
            <div className={cx(s.callout, s["callout-ok"])} style={{ marginTop: 12 }}>
              ✓ <div>All sources agree on this device.</div>
            </div>
          )}
        </Card>
        <Card title="State" testId="device-state">
          <dl className={s.kv}>
            <dt>Status</dt>
            <dd>
              <SeenCell d={d} />
            </dd>
            <dt>First seen</dt>
            <dd>{fmtTime(d.firstSeen)}</dd>
            <dt>Last seen</dt>
            <dd>{fmtTime(d.lastSeen)}</dd>
            {d.lease && (
              <>
                <dt>Lease</dt>
                <dd>{d.lease.expires === 0 ? "infinite" : `expires ${fmtTime(new Date(d.lease.expires * 1000).toISOString())}`}</dd>
              </>
            )}
            <dt>Open alerts</dt>
            <dd>{openAlerts ?? dash}</dd>
          </dl>
        </Card>
      </div>
      <div className={s.side}>
        <Card title="Owner & tags" right={<span className={s.mute} style={{ fontSize: 12 }}>Controller only</span>} testId="owner-tags">
          {editable ? (
            <>
              <div className={s.field}>
                <label className={s.label} htmlFor="dev-owner">
                  Owner
                </label>
                <div className={s.input}>
                  <input id="dev-owner" list="dev-owners" value={owner} onChange={(e) => setOwner(e.target.value)} placeholder="nobody" />
                </div>
                <datalist id="dev-owners">
                  {owners.map((o) => (
                    <option key={o} value={o} />
                  ))}
                </datalist>
              </div>
              <div className={s.field}>
                <label className={s.label} htmlFor="dev-tags">
                  Tags
                </label>
                <div className={s.input}>
                  <input id="dev-tags" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="server, media" />
                </div>
                <div className={s.help}>Comma separated. Saved at once; the Gateway is not touched.</div>
              </div>
              <div style={{ display: "flex", justifyContent: "flex-end" }}>
                <button type="button" className={cx(s.btn, s.pri)} disabled={saving || !dirty} onClick={save} data-testid="save-owner-tags">
                  Save
                </button>
              </div>
            </>
          ) : (
            <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
              This entry has no MAC (a DNS name or an Ingress upstream). Add the device by MAC to give it an owner.
            </p>
          )}
          <div style={{ marginTop: 12 }}>
            <Tags tags={d.tags} />
          </div>
        </Card>
        {!d.known && (
          <div className={cx(s.callout, s["callout-warn"])}>
            <Info size={16} style={{ flexShrink: 0, marginTop: 2 }} />
            <div>
              <b>New device.</b> Give it an owner and mark it known. Nothing is blocked on the network.
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

function Frag({ k, v }: { k: string; v: string | null }) {
  return (
    <>
      <dt>{k}</dt>
      <dd className={v ? s.mono : undefined}>{v ?? dash}</dd>
    </>
  );
}

function mostCommonDomain(catalog: CatalogDevice[]): string {
  const counts = new Map<string, number>();
  for (const d of catalog)
    for (const f of d.dns) {
      const dom = f.split(".").slice(1).join(".");
      if (dom) counts.set(dom, (counts.get(dom) ?? 0) + 1);
    }
  return [...counts.entries()].sort((a, b) => b[1] - a[1])[0]?.[0] ?? "";
}

function NetworkTab({
  d,
  scanFreshMs,
  gateway,
  writable,
  gatewayError,
  catalog,
  pending,
  onPlan,
}: {
  d: CatalogDevice;
  scanFreshMs: number;
  gateway: GatewayState;
  writable: boolean;
  gatewayError: string | null;
  catalog: CatalogDevice[];
  pending: boolean;
  onPlan: (req: Parameters<typeof planNetworkChange>[0]) => Promise<void>;
}) {
  const [customIp, setCustomIp] = useState<string | null>(null);
  const [choosing, setChoosing] = useState<"reserve" | "dns" | null>(null);
  const [chosenIp, setChosenIp] = useState("");
  const [dnsIp, setDnsIp] = useState("");
  const addresses = networkAddressChoices(d, undefined, scanFreshMs);
  const multiple = addresses.length > 1;
  const singleIp = addresses.length === 1 ? addresses[0] : "";
  const ip = customIp ?? singleIp;
  const [hostname, setHostname] = useState(hostLabel(d.name.startsWith("unnamed") ? "" : d.name));
  const [label, setLabel] = useState(hostLabel(d.name.startsWith("unnamed") ? "" : d.name));
  const [domain, setDomain] = useState(() => mostCommonDomain(catalog));
  const [busy, setBusy] = useState(false);
  const gwOk = writable;
  const ipProblem = hostIpv4Problem(ip);
  const reserveError = !d.mac ? "No MAC address to reserve." : !multiple && ipProblem ? ipProblem : hostname && !isDnsLabel(hostname) ? "Hostname: letters, digits and dashes." : null;
  // No current address: the operator types one (a lease conflict shows as a warning on Apply).
  const dnsIpProblem = !addresses.length && dnsIp ? hostIpv4Problem(dnsIp) : null;
  const dnsError = !addresses.length && !dnsIp ? "No current IPv4 address: enter the address to point at." : dnsIpProblem ? dnsIpProblem : !isDnsLabel(label) ? "Name: letters, digits and dashes, e.g. printer-office." : null;

  const review = async (action: "reserve" | "dns", address: string, explicit = false) => {
    if (!explicit && !networkAddressChoices(d, undefined, scanFreshMs).includes(address)) {
      toast.error("This address is no longer current. Choose an address again.");
      setChoosing(null);
      return;
    }
    setChoosing(null);
    setBusy(true);
    try {
      await onPlan({
        key: d.key,
        deviceName: d.name,
        reserve: action === "reserve" ? { mac: d.mac!, ip: address, hostname } : undefined,
        dns: action === "dns" ? { label, domain, ip: address, mac: d.mac } : undefined,
      });
    } finally {
      setBusy(false);
    }
  };

  const selectAddress = (action: "reserve" | "dns") => {
    if (multiple) {
      setChosenIp("");
      setChoosing(action);
    } else if (action === "dns" && !addresses.length) {
      void review("dns", dnsIp, true);
    } else {
      void review(action, action === "reserve" ? ip : singleIp, action === "reserve" && customIp !== null);
    }
  };

  return (
    <>
      <Dialog open={choosing !== null} onOpenChange={(open) => !open && setChoosing(null)}>
        <DialogContent data-testid="catalog-address-dialog">
          <DialogHeader>
            <DialogTitle>Choose an IP address</DialogTitle>
            <DialogDescription>{d.name} has multiple addresses. Select one for {choosing === "reserve" ? "the DHCP reservation" : "the DNS name"}.</DialogDescription>
          </DialogHeader>
          <label htmlFor="catalog-address-choice">IP address</label>
          <select id="catalog-address-choice" className={s.select} value={chosenIp} onChange={(e) => setChosenIp(e.target.value)}>
            <option value="">Select an address</option>
            {addresses.map((address) => <option key={address} value={address}>{address}</option>)}
            {choosing === "reserve" && <option value="custom">Enter another address</option>}
          </select>
          {chosenIp === "custom" && (
            <label className={s.input}>
              <input aria-label="Custom IP address" value={customIp ?? ""} onChange={(e) => setCustomIp(e.target.value.trim())} />
            </label>
          )}
          <DialogFooter>
            <Button variant="outline" onClick={() => setChoosing(null)}>Cancel</Button>
            <Button
              disabled={!choosing || (chosenIp === "custom" ? !!hostIpv4Problem(customIp ?? "") : !addresses.includes(chosenIp))}
              onClick={() => choosing && void review(choosing, chosenIp === "custom" ? customIp! : chosenIp, chosenIp === "custom")}
            >
              Review change
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <GatewayNotice state={gateway} error={gatewayError} />
      <div className={s.grid2}>
        <Card title="DHCP reservation" right={<span className={s.mute} style={{ fontSize: 12 }}>Gateway</span>} testId="device-reservation">
          {d.reservation ? (
            <dl className={s.kv}>
              <dt>MAC</dt>
              <dd className={s.mono}>{d.reservation.mac}</dd>
              <dt>Address</dt>
              <dd className={s.mono}>{d.reservation.ip}</dd>
              <dt>Hostname</dt>
              <dd className={s.mono}>{d.reservation.hostname ?? "—"}</dd>
              <dt>Lease time</dt>
              <dd>{d.reservation.default_lease_secs ? `${d.reservation.default_lease_secs} s` : "scope default"}</dd>
              <dt>Note</dt>
              <dd>{d.reservation.description ?? "—"}</dd>
            </dl>
          ) : (
            <>
              <p className={s.dim} style={{ margin: "0 0 12px", fontSize: 13 }}>
                {d.lease ? "Dynamic address: it can change on the next lease." : d.ip ? "Address set on the device or unknown to the Gateway." : "No address seen."}
              </p>
              {gwOk && d.mac && (
                <>
                  {!multiple && (
                    <div className={s.field}>
                      <label className={s.label} htmlFor="res-ip">Address</label>
                      <div className={s.input}>
                        <input id="res-ip" className={s.mono} value={ip} onChange={(e) => setCustomIp(e.target.value.trim())} />
                      </div>
                    </div>
                  )}
                  <div className={s.field}>
                    <label className={s.label} htmlFor="res-host">
                      Hostname
                    </label>
                    <div className={s.input}>
                      <input id="res-host" className={s.mono} value={hostname} onChange={(e) => setHostname(e.target.value.toLowerCase())} placeholder="printer-office" />
                    </div>
                    <div className={s.help}>Dry run on the Gateway first, then Apply opens the banner with a 5-minute confirm.</div>
                  </div>
                  {reserveError && <p className={s.err}>{reserveError}</p>}
                  <button
                    type="button"
                    className={cx(s.btn, s.pri)}
                    disabled={busy || pending || !!reserveError}
                    onClick={() => selectAddress("reserve")}
                    data-testid="reserve-ip"
                  >
                    Reserve IP…
                  </button>
                </>
              )}
            </>
          )}
        </Card>

        <Card title="Lease" right={<span className={s.mute} style={{ fontSize: 12 }}>Gateway, live</span>} testId="device-lease">
          {d.lease ? (
            <dl className={s.kv}>
              <dt>Client name</dt>
              <dd className={s.mono}>{d.lease.hostname ?? "—"}</dd>
              <dt>Address</dt>
              <dd className={s.mono}>{d.lease.ip}</dd>
              <dt>Expires</dt>
              <dd>{d.lease.expires === 0 ? "infinite" : fmtTime(new Date(d.lease.expires * 1000).toISOString())}</dd>
              <dt>ARP</dt>
              <dd>{d.lease.online ? "complete, same MAC" : "no entry"}</dd>
              <dt>Reserved</dt>
              <dd>{d.lease.reserved ? "yes" : "no"}</dd>
            </dl>
          ) : (
            <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
              No lease from the Gateway.
            </p>
          )}
        </Card>

        <Card title="DNS names" right={<span className={s.mute} style={{ fontSize: 12 }}>Gateway resolver</span>} testId="device-dns">
          {d.dns.length ? (
            <div style={{ marginBottom: 12 }} data-testid="device-dns-names">
              {d.dns.map((n) => (
                <span key={n} className={s.tag}>
                  {n}
                </span>
              ))}
            </div>
          ) : (
            <p className={s.dim} style={{ margin: "0 0 12px", fontSize: 13 }}>
              No host override points here.
            </p>
          )}
          {gwOk && (
            <>
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                <label className={s.input} style={{ flex: "1 1 140px" }}>
                  <input aria-label="DNS name" className={s.mono} value={label} onChange={(e) => setLabel(e.target.value.toLowerCase())} placeholder="name" />
                </label>
                <span className={s.mute}>.</span>
                <label className={s.input} style={{ flex: "1 1 140px" }}>
                  <input aria-label="DNS domain" className={s.mono} value={domain} onChange={(e) => setDomain(e.target.value.toLowerCase())} placeholder="system domain" />
                </label>
                {!addresses.length && (
                  <label className={s.input} style={{ flex: "1 1 140px" }}>
                    <input aria-label="DNS address" className={s.mono} value={dnsIp} onChange={(e) => setDnsIp(e.target.value.trim())} placeholder="IPv4 address" />
                  </label>
                )}
                <button
                  type="button"
                  className={s.btn}
                  disabled={busy || pending || !!dnsError}
                  onClick={() => selectAddress("dns")}
                  data-testid="add-dns"
                >
                  Add DNS name…
                </button>
              </div>
              {dnsError && label && <p className={s.err}>{dnsError}</p>}
              <div className={s.help}>Host override (A record and PTR){singleIp ? ` to ${singleIp}` : !addresses.length && dnsIp && !dnsIpProblem ? ` to ${dnsIp}` : ""}. Gateway change with a 5-minute confirm.</div>
            </>
          )}
        </Card>

        <Card title="Reachable from outside" testId="device-exposure">
          {d.forwards.length ? (
            <table className={s.t}>
              <tbody>
                {d.forwards.map((f) => (
                  <tr key={`${f.protocol}-${f.external_port}`}>
                    <td className={s.mono}>
                      {f.protocol} {f.external_port}
                    </td>
                    <td className={s.mono}>
                      → {f.target}:{f.target_port}
                    </td>
                    <td>{f.description ?? ""}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : (
            <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
              No port forwards to this device.
            </p>
          )}
          <p style={{ margin: "10px 0 0", fontSize: 13 }}>
            {d.ingress.length ? (
              <>
                <b>
                  {d.ingress.length} Ingress host{d.ingress.length > 1 ? "s" : ""}
                </b>{" "}
                proxy to this device. See Services.
              </>
            ) : (
              <span className={s.mute}>No Ingress host proxies here.</span>
            )}
          </p>
        </Card>
      </div>
    </>
  );
}

function ServicesTab({ d }: { d: CatalogDevice }) {
  const empty = !d.forwards.length && !d.ingress.length && !d.mdns.length;
  return (
    <Card title="Services exposed" right={<Link href="/network/services/" className={s.link} style={{ fontSize: 12 }}>All services</Link>} testId="device-services">
      {empty ? (
        <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
          No port forwards, Ingress hosts or advertised mDNS services for this device.
        </p>
      ) : (
        <div className={s.tableWrap}>
          <table className={s.t}>
            <thead>
              <tr>
                <th>Service</th>
                <th>Endpoint</th>
                <th>Exposure</th>
              </tr>
            </thead>
            <tbody>
              {d.forwards.map((f) => (
                <tr key={`fwd-${f.protocol}-${f.external_port}`} data-testid="device-service">
                  <td>
                    <b>{f.description || `${f.protocol.toUpperCase()} ${f.external_port}`}</b>
                    <div className={s.alias}>
                      port forward {f.protocol} {f.external_port}
                    </div>
                  </td>
                  <td className={s.mono}>
                    {f.target}:{f.target_port}
                  </td>
                  <td>
                    <Badge tone="b-bad">Internet · forward</Badge>
                  </td>
                </tr>
              ))}
              {d.ingress.map((h) => (
                <tr key={`ing-${h.id}`} data-testid="device-service">
                  <td>
                    <Link href={`/caddy/host/?id=${encodeURIComponent(h.id)}`} className={cx(s.link, s.mono)}>
                      {h.domain}
                    </Link>
                    <div className={s.alias}>Ingress {h.enabled ? "" : "(disabled)"}</div>
                  </td>
                  <td className={s.mono}>
                    {h.forward_host}:{h.forward_port}
                  </td>
                  <td>
                    <Badge tone="b-info">Ingress</Badge>
                  </td>
                </tr>
              ))}
              {d.mdns.map((t) => (
                <tr key={`mdns-${t}`} data-testid="device-service">
                  <td>
                    <b>{mdnsServiceName(t)}</b>
                    <div className={s.alias}>mDNS {t}</div>
                  </td>
                  <td className={s.mono}>{d.ip ?? "—"}</td>
                  <td>
                    <Badge tone="b-off">LAN only</Badge>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Card>
  );
}

const SEV_TONE: Record<string, string> = { CRITICAL: "b-bad", WARNING: "b-warn", INFO: "b-info" };

function AlertState({ alert: a }: { alert: Alert }) {
  switch (sevFromAlert(a)) {
    case "acknowledged":
      return <span className={s.mute}>acknowledged</span>;
    case "solved":
      return <Badge tone="b-ok">solved</Badge>;
    case "info":
      return a.is_read ? "read" : "unread";
    default:
      return (
        <>
          <b>open</b>
          {a.is_read && ", read"}
        </>
      );
  }
}

function AlertsTab({ d, alerts, counts, loading }: { d: CatalogDevice; alerts: Alert[] | undefined; counts: AlertCounts | undefined; loading: boolean }) {
  if (!d.deviceId) {
    return (
      <Card title="Alerts">
        <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
          The Controller has no record of this device yet, so it has no alerts.
        </p>
      </Card>
    );
  }
  const byType = new Map<string, number>();
  for (const a of alerts ?? []) byType.set(a.type, (byType.get(a.type) ?? 0) + 1);
  const loaded = alerts?.length ?? 0;
  const limited = loaded >= ALERT_LIMIT && counts?.total !== loaded;
  return (
    <Card
      title="Alerts"
      right={
        <span className={s.chips} data-testid="device-alert-groups">
          {limited && (
            <span className={s.mute} style={{ fontSize: 12 }} data-testid="device-alerts-limited">
              {counts ? `${counts.total} total, the` : "The"} list shows the latest {loaded}:
            </span>
          )}
          {[...byType.entries()].map(([t, n]) => (
            <Badge key={t} tone="b-off">
              {t.replace(/_/g, " ")} × {n}
            </Badge>
          ))}
        </span>
      }
      testId="device-alerts"
    >
      {loading ? (
        <Skeleton className="h-24 w-full" />
      ) : !alerts ? (
        <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
          The alerts could not be loaded.
        </p>
      ) : !alerts.length ? (
        <p className={s.dim} style={{ margin: 0, fontSize: 13 }}>
          No alerts for this device.
        </p>
      ) : (
        <div className={s.tableWrap}>
          <table className={s.t}>
            <thead>
              <tr>
                <th>Severity</th>
                <th>Alert</th>
                <th>When</th>
                <th>State</th>
              </tr>
            </thead>
            <tbody>
              {alerts.map((a) => (
                <tr key={a.id} data-testid="device-alert">
                  <td>
                    <Badge tone={a.resolved_at || a.acknowledged_at ? "b-off" : SEV_TONE[a.severity] ?? "b-off"}>{a.severity.toLowerCase()}</Badge>
                  </td>
                  <td>
                    <b>{a.message}</b>
                    <div className={s.alias}>{a.type.replace(/_/g, " ")}</div>
                  </td>
                  <td className={s.nowrap}>{fmtTime(a.created_at)}</td>
                  <td data-testid="device-alert-state">
                    <AlertState alert={a} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Card>
  );
}

function HistoryTab({ d }: { d: CatalogDevice }) {
  const events = useSWR(d.deviceId ? `/api/v1/devices/${d.deviceId}/events?limit=100` : null, () => fetchDeviceEvents(d.deviceId!, 100));
  const rows: { when: string; what: string }[] = (events.data ?? []).map((e: DeviceEvent) => ({ when: e.occurred_at, what: e.event_type === "online" ? "came online" : "went offline" }));
  if (d.firstSeen) rows.push({ when: d.firstSeen, what: "first seen by the scanner" });
  return (
    <Card title="History" right={<Link href="/changes/" className={s.link} style={{ fontSize: 12 }}>All changes</Link>} testId="device-history">
      {events.isLoading ? (
        <Skeleton className="h-24 w-full" />
      ) : (
        <>
          <table className={s.t}>
            <thead>
              <tr>
                <th>When</th>
                <th>What</th>
              </tr>
            </thead>
            <tbody>
              {rows.length ? (
                rows.map((r, i) => (
                  <tr key={`${r.when}-${i}`} data-testid="history-row">
                    <td className={cx(s.mono, s.nowrap)}>{fmtTime(r.when)}</td>
                    <td>{r.what}</td>
                  </tr>
                ))
              ) : (
                <tr>
                  <td colSpan={2} className={s.mute}>
                    No history yet.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
          <p className={s.help} style={{ marginTop: 10 }}>
            {d.reservation ? `Reservation ${d.reservation.ip} on the Gateway. ` : ""}
            {d.dns.length ? `${d.dns.length} DNS name${d.dns.length > 1 ? "s" : ""} on the Gateway. ` : ""}
            Gateway writes are listed with their generation under Changes.
          </p>
        </>
      )}
    </Card>
  );
}
