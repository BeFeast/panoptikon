"use client";

import { Suspense, useMemo, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { toast } from "sonner";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { PageTransition } from "@/components/PageTransition";
import { GatewayApplyDialog } from "@/components/changes";
import { GatewayNotice, PageHead, cx, deviceHref } from "@/components/catalog/Bits";
import { catalogEdits, createCatalogDevice, planNetworkChange, saveCatalogFields } from "@/components/catalog/actions";
import { useCatalog } from "@/components/catalog/useCatalog";
import s from "@/components/catalog/catalog.module.css";
import { catalogOwners, hostLabel, isDnsLabel, isIpv4, isMac, isRandomizedMac, normMac, splitTags, type CatalogDevice } from "@/lib/catalog";
import type { GatewayPlan } from "@/lib/gateway-client";

export default function EditDevicePage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <EditRoute />
    </Suspense>
  );
}

function EditRoute() {
  const id = useSearchParams().get("id");
  const { catalog, loading } = useCatalog();
  if (!id) return <DeviceForm key="new" device={null} />;
  if (loading) return <Skeleton className="h-64 w-full" data-testid="edit-skeleton" />;
  const d = catalog.find((x) => x.key === id || x.deviceId === id) ?? null;
  if (!d) {
    return (
      <div className={s.root}>
        <PageHead back={{ href: "/network/devices/", label: "Devices" }} title="Device not found" />
      </div>
    );
  }
  return <DeviceForm key={d.key} device={d} />;
}

type Check = ["ok" | "warn" | "bad" | "na", string, string];

function Field({ id, label, help, children }: { id: string; label: string; help?: string; children: React.ReactNode }) {
  return (
    <div className={s.field}>
      <label className={s.label} htmlFor={id}>
        {label}
      </label>
      {children}
      {help && <div className={s.help}>{help}</div>}
    </div>
  );
}

function DeviceForm({ device }: { device: CatalogDevice | null }) {
  const router = useRouter();
  const { catalog, gateway, gatewayError, gatewayWritable, reload } = useCatalog();
  const isNew = device === null;
  const [name, setName] = useState(device?.names.custom ?? "");
  const [mac, setMac] = useState("");
  const [ip, setIp] = useState("");
  const [owner, setOwner] = useState(device?.owner ?? "");
  const [tags, setTags] = useState(device?.tags.join(", ") ?? "");
  const [notes, setNotes] = useState(device?.notes ?? "");
  const [known, setKnown] = useState(device?.known ?? true);
  // What the form started from (a later catalog refresh must not move the baseline).
  const [initial] = useState(() => ({
    name: device?.names.custom ?? "",
    owner: device?.owner ?? "",
    notes: device?.notes ?? "",
    known: device?.known ?? true,
    tags: device?.tags.join(", ") ?? "",
  }));
  const [reserveWanted, setReserve] = useState(false);
  const [dnsWanted, setDns] = useState(false);
  const [saving, setSaving] = useState(false);
  const [plan, setPlan] = useState<GatewayPlan | null>(null);
  const [createdKey, setCreatedKey] = useState<string | null>(null);
  const owners = useMemo(() => catalogOwners(catalog), [catalog]);
  const gwOk = gatewayWritable;

  const reserve = reserveWanted && gwOk;
  const dns = dnsWanted && gwOk;

  const picks = useMemo(() => catalog.filter((d) => d.lease && !d.reservation && d.mac && !d.deviceId).slice(0, 6), [catalog]);
  const label = hostLabel(name);
  const nmac = normMac(mac);

  const checks: Check[] = useMemo(() => {
    if (!isNew) return [];
    const c: Check[] = [];
    c.push(!name.trim() ? ["bad", "Name", "required"] : !isDnsLabel(label) ? ["bad", "Name", "use letters, digits and dashes"] : catalog.some((d) => d.name.toLowerCase() === name.trim().toLowerCase()) ? ["warn", "Name", `${name.trim()} is already used in the catalog`] : ["ok", "Name", `${label} is free`]);
    if (!isMac(mac)) c.push(["bad", "MAC", "format aa:bb:cc:dd:ee:ff"]);
    else {
      const dup = catalog.find((d) => d.mac === nmac);
      c.push(dup?.deviceId ? ["bad", "MAC", `already in the catalog as ${dup.name}`] : dup ? ["ok", "MAC", `seen on the Gateway${dup.lease ? ` with lease ${dup.lease.ip}` : ""}`] : ["warn", "MAC", "not seen on the LAN yet"]);
      if (isRandomizedMac(nmac)) c.push(["warn", "Private MAC", "randomized MAC: phones change it per network unless private address is off"]);
    }
    if (ip || reserve || dns) {
      if (!isIpv4(ip)) c.push(["bad", "Address", "enter an IPv4 address"]);
      else {
        const holder = catalog.find((d) => d.ips.includes(ip) && d.mac !== nmac);
        const reservedFor = catalog.find((d) => d.reservation?.ip === ip && d.mac !== nmac);
        c.push(reservedFor ? ["bad", "Address", `${ip} is reserved for ${reservedFor.name}`] : holder ? ["warn", "Address", `${ip} is in use by ${holder.name}`] : ["ok", "Address", `${ip} is free in the catalog`]);
      }
    }
    c.push(reserve || dns ? ["ok", "Gateway", `dry run of ${[reserve && "dnsmasq", dns && "unbound"].filter(Boolean).join(" + ")} before Apply`] : ["na", "Gateway", gwOk ? "nothing on the Gateway: Controller only" : "Gateway not connected: Controller only"]);
    return c;
  }, [isNew, name, label, mac, nmac, ip, reserve, dns, catalog, gwOk]);

  const blocked = checks.some((c) => c[0] === "bad");

  async function onSave() {
    setSaving(true);
    try {
      if (device) {
        // Only changed fields, tags as a diff: a concurrent owner or tag change elsewhere survives.
        const id = await saveCatalogFields(device, catalogEdits(initial, { name, owner, notes, known, tags }));
        toast.success("Saved to the Controller");
        await reload();
        router.push(deviceHref(device.deviceId ? device.key : id));
        return;
      }
      const id = await createCatalogDevice({ name, mac, ip, owner, tags: splitTags(tags), notes });
      setCreatedKey(id);
      await reload();
      if (reserve || dns) {
        try {
          setPlan(
            await planNetworkChange({
              key: id,
              deviceName: label,
              reserve: reserve ? { mac: nmac!, ip, hostname: label } : undefined,
              dns: dns ? { label, domain: "", ip, mac: nmac } : undefined,
            }),
          );
          toast.success(`Added ${name.trim()} to the Controller; review the Gateway change`);
          return;
        } catch (e) {
          toast.error(`Added to the Controller, but the Gateway change failed: ${e instanceof Error ? e.message : String(e)}`);
        }
      } else {
        toast.success(`Added ${name.trim()}`);
      }
      router.push(deviceHref(id));
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  return (
    <PageTransition>
      <div className={s.root} data-testid="device-form">
        <PageHead
          back={device ? { href: deviceHref(device.key), label: device.name } : { href: "/network/devices/", label: "Devices" }}
          title={device ? `Edit ${device.name}` : "Add device"}
          sub={
            isNew
              ? "Owner, tags and notes stay in the Controller. A reservation or a DNS name is a Gateway change with a 5-minute confirm."
              : "Catalog fields, saved in the Controller at once. Network fields (reservation, DNS names) are on the Network tab and go through the Gateway change workflow."
          }
        />
        {isNew && <GatewayNotice state={gateway} error={gatewayError} />}
        <div className={s.layout}>
          <section className={s.card}>
            <div className={s.hd}>
              <h3>Device</h3>
            </div>
            <div className={s.bd}>
              <Field id="nd-name" label="Name" help={isNew ? "Becomes the DHCP hostname and the DNS name." : "Shown instead of the discovered names."}>
                <div className={s.input}>
                  <input id="nd-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="printer-office" />
                </div>
              </Field>
              {isNew && (
                <>
                  <Field id="nd-mac" label="MAC">
                    <div className={s.input}>
                      <input id="nd-mac" className={s.mono} value={mac} onChange={(e) => setMac(e.target.value)} placeholder="aa:bb:cc:dd:ee:ff" />
                    </div>
                    {picks.length > 0 && (
                      <div className={s.chips} style={{ marginTop: 8 }} aria-label="Online without a reservation">
                        {picks.map((p) => (
                          <button
                            key={p.key}
                            type="button"
                            className={s.chip}
                            onClick={() => {
                              setMac(p.mac!);
                              setIp(p.lease!.ip);
                              if (!name) setName(hostLabel(p.names.lease ?? ""));
                            }}
                          >
                            {p.names.lease ?? "unnamed"} <b>{p.lease!.ip}</b>
                          </button>
                        ))}
                      </div>
                    )}
                  </Field>
                  <Field id="nd-ip" label="Address" help="Optional unless you reserve it or add a DNS name.">
                    <div className={s.input}>
                      <input id="nd-ip" className={s.mono} value={ip} onChange={(e) => setIp(e.target.value.trim())} placeholder="192.0.2.50" />
                    </div>
                  </Field>
                </>
              )}
              <div className={s.grid2}>
                <Field id="nd-owner" label="Owner">
                  <div className={s.input}>
                    <input id="nd-owner" list="nd-owners" value={owner} onChange={(e) => setOwner(e.target.value)} placeholder="nobody" />
                  </div>
                  <datalist id="nd-owners">
                    {owners.map((o) => (
                      <option key={o} value={o} />
                    ))}
                  </datalist>
                </Field>
                <Field id="nd-tags" label="Tags" help="Comma separated.">
                  <div className={s.input}>
                    <input id="nd-tags" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="media, kids" />
                  </div>
                </Field>
              </div>
              <Field id="nd-notes" label="Notes">
                <textarea id="nd-notes" className={s.textarea} value={notes} onChange={(e) => setNotes(e.target.value)} />
              </Field>
              {!isNew && (
                <div className={s.field} style={{ display: "flex", gap: 10, alignItems: "center" }}>
                  <Switch id="nd-known" checked={known} onCheckedChange={setKnown} aria-label="Known device" />
                  <label htmlFor="nd-known" style={{ fontSize: 13 }}>
                    Known device (not listed under New / unknown)
                  </label>
                </div>
              )}
              {isNew && (
                <>
                  <div className={s.field} style={{ display: "flex", gap: 10, alignItems: "center" }}>
                    <Switch id="nd-reserve" checked={reserve} disabled={!gwOk} onCheckedChange={setReserve} aria-label="Reserve the address on the Gateway" />
                    <label htmlFor="nd-reserve" style={{ fontSize: 13 }}>
                      Reserve the address on the Gateway <span className={s.mute}>(DHCP reservation)</span>
                    </label>
                  </div>
                  <div className={s.field} style={{ display: "flex", gap: 10, alignItems: "center" }}>
                    <Switch id="nd-dns" checked={dns} disabled={!gwOk} onCheckedChange={setDns} aria-label="Add a DNS name on the Gateway" />
                    <label htmlFor="nd-dns" style={{ fontSize: 13 }}>
                      Add a DNS name <span className={s.mute}>({label || "name"}.&lt;system domain&gt;)</span>
                    </label>
                  </div>
                </>
              )}
              <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
                <Link href={device ? deviceHref(device.key) : "/network/devices/"} className={s.btn}>
                  Cancel
                </Link>
                <button type="button" className={cx(s.btn, s.pri)} disabled={saving || blocked || (isNew && !!createdKey)} onClick={onSave} data-testid="save-device">
                  {isNew ? (reserve || dns ? "Add and review Gateway change…" : "Add device") : "Save"}
                </button>
              </div>
            </div>
          </section>
          <div className={s.side}>
            {!device ? (
              <section className={s.card} data-testid="device-checks">
                <div className={s.hd}>
                  <h3>Checks</h3>
                  <div className={s.hdR}>
                    <span className={s.mute} style={{ fontSize: 12 }}>live</span>
                  </div>
                </div>
                <div className={s.bd}>
                  {checks.map(([state, k, v]) => (
                    <div key={k} className={s.check} data-state={state}>
                      <span className={s.checkMark} style={{ color: state === "ok" ? "var(--c-ok)" : state === "warn" ? "var(--c-warn)" : state === "bad" ? "var(--c-bad)" : "var(--c-mute)" }}>
                        {state === "ok" ? "✓" : state === "na" ? "–" : "!"}
                      </span>
                      <div>
                        <b>{k}</b> <span className={s.dim}>{v}</span>
                      </div>
                    </div>
                  ))}
                </div>
              </section>
            ) : (
              <section className={s.card}>
                <div className={s.hd}>
                  <h3>Network</h3>
                </div>
                <div className={s.bd} style={{ fontSize: 13 }}>
                  <p style={{ margin: "0 0 10px" }}>
                    {device.reservation ? `Reserved ${device.reservation.ip}` : "No reservation"} · {device.dns.length} DNS name{device.dns.length === 1 ? "" : "s"}
                  </p>
                  <Link href={deviceHref(device.key, "network")} className={s.link}>
                    Change on the Network tab →
                  </Link>
                </div>
              </section>
            )}
          </div>
        </div>
        <GatewayApplyDialog
          plan={plan}
          onRechecked={setPlan}
          onOpenChange={(o) => {
            if (!o) {
              setPlan(null);
              if (createdKey) router.push(deviceHref(createdKey));
            }
          }}
        />
      </div>
    </PageTransition>
  );
}
