"use client";

/** Add / edit a port forward, and add an outbound static-port mapping. */

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useChange } from "@/components/changes";
import { useGateway } from "./GatewayUi";
import { Field, GatewayChangeForm, Segmented, type LocalCheck } from "./GatewayChangeForm";
import { forwardEdit, outboundEdit, outboundId } from "@/lib/gateway/edits";
import { basedOn, type DesiredSnapshot } from "@/lib/gateway/changes";
import { gwPaths } from "@/lib/gateway/labels";
import type { DesiredState, ForwardProtocol, OutboundMapping, PortForward, Reservation } from "@/lib/gateway/types";
import { forwardId, inSubnet, ipToInt, isIPv4, outboundShadowWarnings, validatePortForward } from "@/lib/gateway/validate";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const PROTOCOLS: { value: ForwardProtocol; label: string }[] = [
  { value: "tcp", label: "TCP" },
  { value: "udp", label: "UDP" },
  { value: "tcp/udp", label: "TCP + UDP" },
];

interface Draft {
  protocol: ForwardProtocol;
  external_port: string;
  target: string;
  target_port: string;
  description: string;
}

const draftOf = (f: PortForward | null, prefill?: Partial<Draft>): Draft =>
  f
    ? { protocol: f.protocol, external_port: String(f.external_port), target: f.target, target_port: String(f.target_port), description: f.description ?? "" }
    : { protocol: "tcp", external_port: "", target: "", target_port: "", description: "", ...prefill };

/** `view`: the snapshot `original` was read from; an edit of an existing entry is planned on it (`basedOn`). */
export function ForwardForm({ original, prefill, view }: { original: PortForward | null; prefill?: Partial<Draft>; view?: DesiredSnapshot | null }) {
  const router = useRouter();
  const [d, setD] = useState<Draft>(() => draftOf(original, prefill));
  const set = <K extends keyof Draft>(k: K, v: Draft[K]) => setD((x) => ({ ...x, [k]: v }));
  const forwards = useGateway<PortForward[]>(gwPaths.natForwards).data ?? [];
  const lan = useGateway<DesiredState>(gwPaths.desiredState).data?.lan ?? null;
  const { data: modules } = useModuleConfiguration();
  const reservations = useGateway<Reservation[]>(modules?.capabilities.includes("gateway:dhcp") ? gwPaths.dhcpReservations : null).data ?? [];

  const targetPort = d.target_port.trim() || d.external_port.trim();
  const { errors, warnings } = validatePortForward(
    { protocol: d.protocol, external_port: d.external_port.trim(), target: d.target.trim(), target_port: targetPort },
    forwards,
    original ? forwardId(original) : null,
    lan,
  );
  const value: PortForward = {
    protocol: d.protocol,
    external_port: Number(d.external_port),
    target: d.target.trim(),
    target_port: Number(targetPort),
    filter: original?.filter ?? "pass",
    description: d.description.trim() || null,
  };
  const reserved = reservations.find((r) => r.ip === value.target);
  const checks: LocalCheck[] = [
    { key: "port", title: "WAN port", state: errors.external_port ? "bad" : d.external_port ? "ok" : "idle", detail: errors.external_port ?? `${value.protocol.toUpperCase()} ${value.external_port} is free` },
    {
      key: "target",
      title: "Target",
      state: errors.target || errors.target_port ? "bad" : warnings.target ? "warn" : d.target ? "ok" : "idle",
      detail: errors.target ?? errors.target_port ?? warnings.target ?? `${value.target}:${value.target_port}${lan ? ` in ${lan.address}/${lan.prefix}` : ""}`,
    },
  ];
  if (isIPv4(value.target) && !errors.target) {
    checks.push(
      reserved
        ? { key: "known", title: "Target known", state: "ok", detail: `${value.target} = ${reserved.hostname || reserved.mac} (DHCP reservation)` }
        : { key: "known", title: "Target address", state: "warn", detail: `${value.target} has no DHCP reservation: if it changes, the forward points elsewhere.` },
    );
  }
  checks.push({ key: "exposure", title: "Exposure", state: "warn", detail: `Anyone on the internet can reach ${value.target || "the target"}:${value.target_port || "?"} through WAN port ${value.external_port || "?"}.` });

  const bad = checks.find((c) => c.state === "bad");
  const incomplete = !d.external_port ? "Enter a WAN port." : !d.target ? "Enter the target address." : bad ? `${bad.title}: ${bad.detail}` : null;
  const unchanged = !!original && JSON.stringify(d) === JSON.stringify(draftOf(original));
  const edit = incomplete || unchanged ? null : forwardEdit(original ? "replace" : "create", original ?? undefined, value);

  const valueId = forwardId(value);
  const { outcome } = useChange();
  const [own, setOwn] = useState<string | null>(null);
  useEffect(() => {
    if (!own || outcome?.id !== own || outcome.status !== "confirmed") return;
    if (!original || forwardId(original) !== valueId) router.push(`/gateway/port-forwards/rule/?id=${encodeURIComponent(valueId)}`);
  }, [own, outcome, original, valueId, router]);

  const picks = [...reservations].sort((a, b) => ipToInt(a.ip) - ipToInt(b.ip)).slice(0, 10);

  return (
    <GatewayChangeForm
      formTitle={original ? "Edit forward" : "New forward"}
      formHint="one form, no tabs"
      checks={checks}
      edit={original ? basedOn(edit, view) : edit}
      incomplete={unchanged ? "No changes." : incomplete}
      diffHint="nftables"
      emptyDiff={original ? "Change a field to see the diff." : "Enter a WAN port and a target."}
      onApplied={setOwn}
    >
      <div className="space-y-1.5">
        <span className="text-xs text-mesh-text-dim">Protocol</span>
        <div>
          <Segmented label="Protocol" value={d.protocol} onChange={(v) => set("protocol", v)} options={PROTOCOLS} />
        </div>
      </div>
      <div className="grid gap-4 sm:grid-cols-2">
        <Field id="pf-wan-port" label="WAN port" error={d.external_port ? errors.external_port : null} help="On the public address of the Gateway.">
          <Input id="pf-wan-port" inputMode="numeric" className="font-mono" value={d.external_port} onChange={(e) => set("external_port", e.target.value)} placeholder="443" />
        </Field>
        <Field id="pf-target-port" label="Target port" error={d.target_port ? errors.target_port : null}>
          <Input id="pf-target-port" inputMode="numeric" className="font-mono" value={d.target_port} onChange={(e) => set("target_port", e.target.value)} placeholder="same as WAN port" />
        </Field>
      </div>
      <Field id="pf-target" label="Target (LAN address)" error={d.target ? errors.target : null} warning={warnings.target} help="Pick a reserved host so the address cannot change.">
        <Input id="pf-target" className="font-mono" autoComplete="off" value={d.target} onChange={(e) => set("target", e.target.value)} placeholder={lan?.address ?? ""} />
      </Field>
      {picks.length > 0 && (
        <div className="flex flex-wrap gap-1.5" aria-label="Reserved hosts">
          {picks.map((r) => (
            <button
              key={r.mac}
              type="button"
              onClick={() => set("target", r.ip)}
              className="rounded-full border border-mesh-border-strong px-2.5 py-1 text-xs text-mesh-text-dim hover:border-mesh-accent hover:text-mesh-text"
            >
              <span className="font-mono">{r.ip}</span> {r.hostname}
            </button>
          ))}
        </div>
      )}
      <Field id="pf-description" label="Description">
        <Input id="pf-description" value={d.description} onChange={(e) => set("description", e.target.value)} placeholder="what it serves" />
      </Field>
    </GatewayChangeForm>
  );
}

export function OutboundForm() {
  const router = useRouter();
  const [d, setD] = useState({ source: "", protocol: "udp" as ForwardProtocol | "any", source_port: "", description: "" });
  const set = (k: keyof typeof d, v: string) => setD((x) => ({ ...x, [k]: v }));
  const outbound = useGateway<{ outbound_mode: string; mappings: OutboundMapping[] }>(gwPaths.natOutbound).data;
  const lan = useGateway<DesiredState>(gwPaths.desiredState).data?.lan ?? null;
  const source = d.source.includes("/") ? d.source.trim() : d.source.trim() ? `${d.source.trim()}/32` : "";
  const [ip, prefix] = source.split("/");
  const sourceOk = isIPv4(ip ?? "") && Number(prefix) >= 0 && Number(prefix) <= 32 && (!lan || inSubnet(ip, lan.address, lan.prefix));
  const port = d.source_port.trim();
  const portOk = !port || (Number.isInteger(Number(port)) && Number(port) >= 1 && Number(port) <= 65535);
  const value: OutboundMapping = {
    source,
    protocol: d.protocol === "any" ? null : d.protocol,
    source_port: port ? Number(port) : null,
    static_port: true,
    description: d.description.trim() || null,
  };
  const dup = outbound?.mappings.some((m) => outboundId(m) === outboundId(value));
  // New mappings go last and the first matching mapping wins: when earlier
  // mappings without static port match all of this traffic, it keeps no
  // static port. A warning, as on the Gateway (Apply asks to acknowledge it).
  const after = outbound ? [...outbound.mappings, value] : [];
  const shadow = !dup && sourceOk && outbound ? outboundShadowWarnings(outbound.mappings, after).find(([i]) => i === after.length - 1) : undefined;
  const shadowText = shadow ? `Earlier mappings without static port (${shadow[1].map((k) => outboundId(after[k])).join(", ")}) match this traffic first, so it keeps no static port.` : null;
  const checks: LocalCheck[] = [
    { key: "source", title: "Source", state: !d.source ? "idle" : sourceOk ? "ok" : "bad", detail: sourceOk ? `${source} inside the LAN` : "An address or CIDR inside the LAN." },
    { key: "port", title: "Source port", state: portOk ? "ok" : "bad", detail: portOk ? (port ? `${port} keeps its port on the way out` : "every port of this source keeps its number") : "Port 1–65535." },
    { key: "duplicate", title: "Duplicate", state: dup ? "bad" : "ok", detail: dup ? "This mapping already exists." : "no other mapping for this source" },
    {
      key: "shadow",
      title: "Earlier mappings",
      state: shadowText ? "warn" : "ok",
      detail: shadowText ?? "no earlier mapping without static port matches this traffic first",
    },
    ...(outbound?.outbound_mode === "automatic" ? [{ key: "mode", title: "Outbound mode", state: "warn" as const, detail: "Switches from automatic to hybrid: automatic NAT stays for everything else." }] : []),
  ];
  const bad = checks.find((c) => c.state === "bad");
  const incomplete = !d.source ? "Enter the source address." : bad ? `${bad.title}: ${bad.detail}` : null;
  const edit = incomplete ? null : outboundEdit("create", undefined, value);
  const { outcome } = useChange();
  const [own, setOwn] = useState<string | null>(null);
  useEffect(() => {
    if (own && outcome?.id === own && outcome.status === "confirmed") router.push("/gateway/port-forwards/?tab=outbound");
  }, [own, outcome, router]);

  return (
    <GatewayChangeForm
      formTitle="New static-port mapping"
      formHint="outbound NAT"
      checks={checks}
      edit={edit}
      incomplete={incomplete}
      diffHint="nftables"
      emptyDiff="Enter a source."
      onApplied={setOwn}
    >
      <Field
        id="ob-source"
        label="Source (LAN address or CIDR)"
        help="Outgoing traffic from here keeps its source port (games, VoIP, WireGuard behind NAT)."
        warning={shadowText}
      >
        <Input id="ob-source" className="font-mono" value={d.source} onChange={(e) => set("source", e.target.value)} placeholder={lan?.address ?? ""} />
      </Field>
      <div className="space-y-1.5">
        <span className="text-xs text-mesh-text-dim">Protocol</span>
        <div>
          <Segmented label="Protocol" value={d.protocol} onChange={(v) => set("protocol", v)} options={[...PROTOCOLS, { value: "any" as const, label: "Any" }]} />
        </div>
      </div>
      <Field id="ob-port" label="Source port (optional)" error={portOk ? null : "Port 1–65535."}>
        <Input id="ob-port" inputMode="numeric" className="font-mono" value={d.source_port} onChange={(e) => set("source_port", e.target.value)} placeholder="any" />
      </Field>
      <div className="flex items-center justify-between gap-3">
        <div>
          <span className="text-sm text-mesh-text">Static port</span>
          <p className="text-[11px] text-mesh-text-mute">The point of this mapping; always on.</p>
        </div>
        <Switch checked disabled aria-label="Static port" />
      </div>
      <Field id="ob-description" label="Description">
        <Input id="ob-description" value={d.description} onChange={(e) => set("description", e.target.value)} placeholder="what needs it" />
      </Field>
    </GatewayChangeForm>
  );
}
