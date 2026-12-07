"use client";

/** Add / edit a DHCP reservation (MAC → fixed IP). */

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { Input } from "@/components/ui/input";
import { useChange } from "@/components/changes";
import { useGateway } from "./GatewayUi";
import { Field, GatewayChangeForm, type LocalCheck } from "./GatewayChangeForm";
import { reservationEdit } from "@/lib/gateway/edits";
import { basedOn, type DesiredSnapshot } from "@/lib/gateway/changes";
import { gwPaths, reservationHref } from "@/lib/gateway/labels";
import type { DesiredState, DhcpScope, Lease, Reservation } from "@/lib/gateway/types";
import { isMac, leaseActive, normalizeMac, validateReservation } from "@/lib/gateway/validate";

interface Draft {
  mac: string;
  ip: string;
  hostname: string;
  description: string;
}

const draftOf = (r: Reservation | null, prefill?: Partial<Draft>): Draft =>
  r
    ? { mac: r.mac, ip: r.ip, hostname: r.hostname ?? "", description: r.description ?? "" }
    : { mac: "", ip: "", hostname: "", description: "", ...prefill };

/** `view`: the snapshot `original` was read from; an edit of an existing entry is planned on it (`basedOn`). */
export function ReservationForm({ original, prefill, view }: { original: Reservation | null; prefill?: Partial<Draft>; view?: DesiredSnapshot | null }) {
  const router = useRouter();
  const [d, setD] = useState<Draft>(() => draftOf(original, prefill));
  const set = <K extends keyof Draft>(k: K, v: Draft[K]) => setD((x) => ({ ...x, [k]: v }));
  const reservations = useGateway<Reservation[]>(gwPaths.dhcpReservations).data ?? [];
  const scope = useGateway<DhcpScope>(gwPaths.dhcpScope).data ?? null;
  const leases = useGateway<{ leases: Lease[] }>(gwPaths.dhcpLeases).data?.leases ?? [];
  const lan = useGateway<DesiredState>(gwPaths.desiredState).data?.lan ?? null;

  const value: Reservation = {
    ...(original ?? {}),
    mac: isMac(d.mac) ? normalizeMac(d.mac) : d.mac.trim(),
    ip: d.ip.trim(),
    hostname: d.hostname.trim() || null,
    description: d.description.trim() || null,
  };
  // The entry this form just applied shows up in the list while its change is
  // pending (and after Confirm, until the page moves on). It is not a
  // duplicate of itself: leave it out while the draft still matches it.
  const [submitted, setSubmitted] = useState<Reservation | null>(null);
  const sameAsSubmitted = !!submitted && normalizeMac(submitted.mac) === normalizeMac(value.mac) && submitted.ip === value.ip;
  const others = sameAsSubmitted ? reservations.filter((r) => !(normalizeMac(r.mac) === normalizeMac(submitted.mac) && r.ip === submitted.ip)) : reservations;
  const { errors, warnings } = validateReservation(value, others, original ? original.mac : null, lan, scope);
  // An active lease of another client on this address: dnsmasq would hand
  // one address to two clients until that lease ends. A warning (the Gateway
  // dry run reports it too and Apply asks to acknowledge it), shown for a new
  // or moved reservation; the confirm window is the safety net.
  const lease = leases.find((l) => l.ip === value.ip && normalizeMac(l.mac) !== normalizeMac(value.mac) && leaseActive(l));
  const moved = !original || original.ip !== value.ip || normalizeMac(original.mac) !== normalizeMac(value.mac);
  const leaseWarning = lease && moved ? `${lease.ip} is leased to ${lease.hostname || lease.mac}${lease.online ? " (online)" : ""}. Both clients may get this address until that lease ends.` : null;
  const ownLease = leases.find((l) => normalizeMac(l.mac) === normalizeMac(value.mac));

  const checks: LocalCheck[] = [
    { key: "mac", title: "MAC address", state: errors.mac ? "bad" : value.mac ? "ok" : "idle", detail: errors.mac ?? (ownLease ? `${value.mac} has a lease: ${ownLease.ip}${ownLease.hostname ? ` (${ownLease.hostname})` : ""}` : `${value.mac}: no current lease`) },
    {
      key: "ip",
      title: "Address",
      state: errors.ip ? "bad" : warnings.ip ? "warn" : value.ip ? "ok" : "idle",
      detail: errors.ip ?? warnings.ip ?? (lan ? `${value.ip} is in ${lan.address}/${lan.prefix}, outside the dynamic pool` : value.ip),
    },
  ];
  if (lease) {
    checks.push({
      key: "conflict",
      title: "Address in use",
      state: "warn",
      detail: leaseWarning ?? `${lease.ip} is leased to ${lease.hostname || lease.mac}${lease.online ? " (online)" : ""}.`,
    });
  }
  if (errors.hostname) checks.push({ key: "hostname", title: "Hostname", state: "bad", detail: errors.hostname });

  const bad = checks.find((c) => c.state === "bad");
  const incomplete = !value.mac ? "Enter a MAC address." : !value.ip ? "Enter an IP address." : bad ? `${bad.title}: ${bad.detail}` : null;
  const unchanged = !!original && JSON.stringify(d) === JSON.stringify(draftOf(original));
  const edit = incomplete || unchanged ? null : reservationEdit(original ? "replace" : "create", original ?? undefined, value);

  const { outcome } = useChange();
  const [own, setOwn] = useState<string | null>(null);
  useEffect(() => {
    if (!own || outcome?.id !== own || outcome.status !== "confirmed") return;
    if (!original || normalizeMac(original.mac) !== normalizeMac(value.mac)) router.push(reservationHref(value.mac));
  }, [own, outcome, original, value.mac, router]);

  return (
    <GatewayChangeForm
      formTitle={original ? "Edit reservation" : "New reservation"}
      formHint="dnsmasq · one MAC, one address"
      checks={checks}
      edit={original ? basedOn(edit, view) : edit}
      incomplete={unchanged ? "No changes." : incomplete}
      diffHint="dnsmasq"
      emptyDiff={original ? "Change a field to see the diff." : "Enter a MAC and an address."}
      onApplied={(id) => {
        setOwn(id);
        setSubmitted(value);
      }}
    >
      <Field id="res-mac" label="MAC address" error={d.mac ? errors.mac : null} help="Six hex pairs, e.g. 02:00:00:aa:bb:cc.">
        <Input id="res-mac" className="font-mono" autoComplete="off" spellCheck={false} value={d.mac} onChange={(e) => set("mac", e.target.value)} placeholder="02:00:00:aa:bb:cc" />
      </Field>
      <Field
        id="res-ip"
        label="IP address"
        error={d.ip ? errors.ip : null}
        warning={leaseWarning ?? warnings.ip}
        help={scope ? `Dynamic pool ${scope.range_start}–${scope.range_end}; pick an address outside it.` : undefined}
      >
        <Input id="res-ip" className="font-mono" autoComplete="off" spellCheck={false} value={d.ip} onChange={(e) => set("ip", e.target.value)} placeholder={lan?.address ?? ""} />
      </Field>
      <Field id="res-hostname" label="Hostname" error={errors.hostname} help="One label; also registered in DNS when the resolver registers static mappings.">
        <Input id="res-hostname" className="font-mono" autoComplete="off" spellCheck={false} value={d.hostname} onChange={(e) => set("hostname", e.target.value)} placeholder="nas" />
      </Field>
      <Field id="res-description" label="Description">
        <Input id="res-description" value={d.description} onChange={(e) => set("description", e.target.value)} placeholder="what it is" />
      </Field>
    </GatewayChangeForm>
  );
}
