"use client";

import { useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { ScrollText } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { useChange } from "@/components/changes";
import { useApiFetch } from "@/hooks/useApiFetch";
import { useHashTab } from "@/hooks/useHashTab";
import { cn } from "@/lib/utils";
import {
  Callout,
  GatewayApplyDialog,
  GatewayHeader,
  GatewayUnavailable,
  GwCard,
  Kpi,
  Pill,
  SkeletonGrid,
  TabBar,
  useCanWrite,
  useGatewayCapabilities,
  useGatewayStatus,
} from "@/components/gateway-ops/GatewayUi";
import {
  canonicalJson,
  checkGatewayState,
  LEGACY_PLAN_NOTE,
  gatewayErrorText,
  gatewayCall,
  gatewayGet,
  submitGatewayChange,
  unifiedDiff,
  type DesiredState,
  type DryRunResult,
  type PortForward,
  type Ruleset,
} from "@/lib/gateway-ops";
import { chainSection, parseRuleset, wanExposure, type NftChain } from "@/lib/nft";

const TABS = ["ruleset", "exposure", "custom", "logging", "raw"] as const;
type Tab = (typeof TABS)[number];

const SECTION_LABEL: Record<ReturnType<typeof chainSection>, string> = {
  input: "Input · traffic to the Gateway itself",
  forward: "Forward · traffic through the Gateway",
  nat: "NAT · address translation",
  output: "Output · traffic from the Gateway",
  other: "Other chains",
};

function verdictTone(v: string | null): "ok" | "bad" | "info" | "off" {
  if (!v) return "off";
  if (v === "accept") return "ok";
  if (v.startsWith("drop") || v.startsWith("reject")) return "bad";
  return "info";
}

export default function GatewayFirewallPage() {
  const { data: status } = useGatewayStatus(15_000);
  const { revision } = useChange();
  const { ops } = useGatewayCapabilities();
  const { data, error, mutate } = useApiFetch("/api/v1/gateway/firewall/ruleset", () => gatewayGet<Ruleset>("/firewall/ruleset"), {
    refreshInterval: 30_000,
  });
  const { data: forwards } = useApiFetch(ops.has("listPortForwards") ? "/api/v1/gateway/nat/forwards" : null, () =>
    gatewayGet<PortForward[] | { forwards: PortForward[] }>("/nat/forwards"),
  );
  const desired = useApiFetch(ops.has("getDesiredState") ? "/api/v1/gateway/desired-state" : null, () => gatewayCall<DesiredState>("/desired-state"), {
    revalidateOnFocus: true,
    shouldRetryOnError: false,
  });
  useEffect(() => {
    void mutate();
    void desired.mutate();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revision]);
  const [tab, setTab] = useHashTab<Tab>("ruleset", [...TABS]);
  const parsed = useMemo(() => (data ? parseRuleset(data.ruleset) : null), [data]);
  const exposure = useMemo(() => (parsed && status ? wanExposure(parsed, status.wan.ifname) : null), [parsed, status]);
  const desiredForwards = forwards ? (Array.isArray(forwards) ? forwards : forwards.forwards ?? []) : null;
  const logDrops = desired.data?.data.firewall?.log_drops;

  if (error && !data) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;

  return (
    <div className="space-y-4" data-testid="gateway-firewall">
      <GatewayHeader
        title="Firewall"
        status={status}
        sub="The nftables ruleset loaded on the Gateway right now, in plain rows, and what the internet can reach."
        actions={
          <Button variant="outline" asChild>
            <Link href="/gateway/logs/?unit=firewall">
              <ScrollText className="h-4 w-4" /> Firewall log
            </Link>
          </Button>
        }
      />
      {!parsed || !exposure ? (
        <SkeletonGrid />
      ) : (
        <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
          <Kpi testId="kpi-input-policy" label="Input policy" value={exposure.inputPolicy ?? "accept"} tone={exposure.inputPolicy === "drop" ? "ok" : "warn"} sub="traffic to the Gateway" />
          <Kpi
            testId="kpi-wan-input"
            label="WAN input accepted"
            value={exposure.inputAccepts.length}
            tone={exposure.inputAccepts.length ? "warn" : "ok"}
            sub={exposure.inputAccepts.length ? "rules let WAN reach the Gateway" : "the Gateway serves nothing to WAN"}
          />
          <Kpi testId="kpi-forwards" label="Port forwards loaded" value={exposure.forwards.length} sub="DNAT from WAN" />
          <Kpi testId="kpi-log-drops" label="Log WAN drops" value={logDrops === undefined ? "—" : logDrops ? "on" : "off"} sub='prefix "pgw-drop "' />
        </div>
      )}

      <TabBar<Tab>
        label="Firewall views"
        value={tab}
        onChange={setTab}
        tabs={[
          { id: "ruleset", label: "Effective ruleset", count: parsed?.chains.reduce((n, c) => n + c.rules.length, 0) },
          { id: "exposure", label: "WAN exposure", count: exposure?.forwards.length },
          { id: "custom", label: "Custom rules & aliases" },
          { id: "logging", label: "Logging" },
          { id: "raw", label: "Raw JSON" },
        ]}
      />

      {error && (
        <p role="alert" data-testid="firewall-refetch-error" className="rounded-md border border-status-offline/40 bg-status-offline/10 px-3 py-2 text-sm text-mesh-text">
          {gatewayErrorText(error)}
        </p>
      )}
      {!parsed ? (
        <Skeleton className="h-80 w-full" />
      ) : tab === "ruleset" ? (
        <RulesetView chains={parsed.chains} />
      ) : tab === "exposure" ? (
        <ExposureView exposure={exposure} desired={desiredForwards} wanIf={status?.wan.ifname ?? "WAN"} />
      ) : tab === "custom" ? (
        <CustomView sets={parsed.sets} />
      ) : tab === "logging" ? (
        <LoggingView desired={desired.error ? null : desired.data} error={desired.error} canRead={ops.has("getDesiredState")} />
      ) : (
        <GwCard title="nft -j list ruleset" testId="firewall-raw">
          <pre className="max-h-[36rem] overflow-auto rounded-md border border-mesh-border bg-mesh-bg p-3 font-mono text-[11px] text-mesh-text-dim">{JSON.stringify(data?.ruleset, null, 2)}</pre>
        </GwCard>
      )}
    </div>
  );
}

function RulesetView({ chains }: { chains: NftChain[] }) {
  const sections = (["input", "forward", "nat", "output", "other"] as const)
    .map((sec) => ({ sec, chains: chains.filter((c) => chainSection(c) === sec) }))
    .filter((s) => s.chains.length);
  return (
    <GwCard title="Loaded ruleset" testId="firewall-ruleset" right={<span className="text-xs text-mesh-text-mute">read-only · change it through port forwards and settings</span>} flush>
      <div className="overflow-x-auto">
        <table className="w-full min-w-[40rem] text-sm">
          <thead>
            <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
              <th className="px-4 py-2 font-medium">Chain</th>
              <th className="px-4 py-2 font-medium">Rule</th>
              <th className="px-4 py-2 font-medium">Verdict</th>
              <th className="hidden px-4 py-2 text-right font-medium md:table-cell">Packets</th>
            </tr>
          </thead>
          <tbody>
            {sections.map(({ sec, chains: cs }) => (
              <SectionRows key={sec} label={SECTION_LABEL[sec]} chains={cs} />
            ))}
          </tbody>
        </table>
      </div>
    </GwCard>
  );
}

function SectionRows({ label, chains }: { label: string; chains: NftChain[] }) {
  return (
    <>
      <tr className="bg-mesh-surface-1">
        <td colSpan={4} className="px-4 py-1.5 font-mono text-[11px] font-semibold uppercase tracking-[0.12em] text-mesh-text-mute">
          {label}
        </td>
      </tr>
      {chains.map((c) => (
        <ChainRows key={`${c.family}/${c.table}/${c.name}`} chain={c} />
      ))}
    </>
  );
}

function ChainRows({ chain }: { chain: NftChain }) {
  return (
    <>
      {chain.rules.map((r, i) => (
        <tr key={r.handle ?? i} data-testid="firewall-rule" data-chain={chain.name} className="border-b border-mesh-border/60 align-top">
          <td className="whitespace-nowrap px-4 py-2 font-mono text-xs text-mesh-text-mute">
            {chain.family} {chain.table} {chain.name}
          </td>
          <td className="px-4 py-2">
            <span className="break-all font-mono text-xs text-mesh-text">{r.text || "(any)"}</span>
            {r.comment && <div className="text-xs text-mesh-text-dim">{r.comment}</div>}
          </td>
          <td className="px-4 py-2">
            <Pill tone={verdictTone(r.verdict)}>{r.verdict ?? "continue"}</Pill>
          </td>
          <td className="hidden px-4 py-2 text-right font-mono text-xs text-mesh-text-dim md:table-cell">{r.packets?.toLocaleString("en-US") ?? ""}</td>
        </tr>
      ))}
      {chain.policy && (
        <tr data-testid="firewall-policy" data-chain={chain.name} className="border-b border-mesh-border/60">
          <td className="whitespace-nowrap px-4 py-2 font-mono text-xs text-mesh-text-mute">
            {chain.family} {chain.table} {chain.name}
          </td>
          <td className="px-4 py-2 text-xs text-mesh-text-dim">
            policy · anything not matched above
            {chain.hook ? ` (hook ${chain.hook})` : ""}
          </td>
          <td className="px-4 py-2">
            <Pill tone={verdictTone(chain.policy)}>{chain.policy}</Pill>
          </td>
          <td className="hidden md:table-cell" />
        </tr>
      )}
    </>
  );
}

function ExposureView({
  exposure,
  desired,
  wanIf,
}: {
  exposure: ReturnType<typeof wanExposure> | null;
  desired: PortForward[] | null;
  wanIf: string;
}) {
  if (!exposure) return <Skeleton className="h-60 w-full" />;
  const key = (proto: string, port: string | number) => `${proto}/${port}`;
  const desiredKeys = new Set((desired ?? []).flatMap((f) => (f.protocol === "tcp/udp" ? [key("tcp", f.external_port), key("udp", f.external_port)] : [key(f.protocol, f.external_port)])));
  const loadedKeys = new Set(exposure.forwards.flatMap((f) => f.protocol.split("/").map((p) => key(p, f.port))));
  const missing = (desired ?? []).filter((f) => !(f.protocol === "tcp/udp" ? ["tcp", "udp"] : [f.protocol]).every((p) => loadedKeys.has(key(p, f.external_port))));
  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
      <GwCard title={`Reachable from the internet on ${wanIf}`} testId="firewall-exposure" flush>
        {exposure.forwards.length === 0 ? (
          <p className="p-4 text-sm text-mesh-text-mute">No port forwards are loaded: nothing on the LAN is reachable from WAN.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full min-w-[32rem] text-sm">
              <thead>
                <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                  <th className="px-4 py-2 font-medium">Protocol / port</th>
                  <th className="px-4 py-2 font-medium">Goes to</th>
                  <th className="px-4 py-2 font-medium">Desired</th>
                  <th className="hidden px-4 py-2 text-right font-medium md:table-cell">Packets</th>
                </tr>
              </thead>
              <tbody>
                {exposure.forwards.map((f, i) => {
                  const inDesired = desired === null ? null : f.protocol.split("/").every((p) => desiredKeys.has(key(p, f.port)));
                  return (
                    <tr key={i} data-testid="exposed-forward" className="border-b border-mesh-border/60">
                      <td className="px-4 py-2 font-mono">
                        {f.protocol} {f.port}
                        {f.comment && <div className="font-sans text-xs text-mesh-text-dim">{f.comment}</div>}
                      </td>
                      <td className="px-4 py-2 font-mono">{f.target}</td>
                      <td className="px-4 py-2">
                        {inDesired === null ? <span className="text-xs text-mesh-text-mute">—</span> : inDesired ? <Pill tone="ok">in desired state</Pill> : <Pill tone="bad">not in desired state</Pill>}
                      </td>
                      <td className="hidden px-4 py-2 text-right font-mono text-xs text-mesh-text-dim md:table-cell">{f.packets?.toLocaleString("en-US") ?? ""}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </GwCard>
      <div className="grid content-start gap-4">
        <GwCard title="The Gateway itself" testId="firewall-wan-input">
          {exposure.inputAccepts.length === 0 ? (
            <p className="text-sm text-mesh-text-dim">
              WAN input policy <b className="text-mesh-text">{exposure.inputPolicy ?? "accept"}</b>; only replies to connections the Gateway opened come back. It answers nothing on {wanIf}.
            </p>
          ) : (
            <ul className="grid gap-1.5 text-sm">
              {exposure.inputAccepts.map((r, i) => (
                <li key={i} className="font-mono text-xs text-status-warning">
                  {r.text} accept
                </li>
              ))}
            </ul>
          )}
        </GwCard>
        {missing.length > 0 && (
          <Callout tone="bad" testId="firewall-missing-forwards">
            {missing.length} desired {missing.length === 1 ? "forward is" : "forwards are"} not in the loaded ruleset:{" "}
            <span className="font-mono">{missing.map((f) => `${f.protocol} ${f.external_port}`).join(", ")}</span>.
          </Callout>
        )}
        <p className="text-xs text-mesh-text-mute">
          Port forwards are edited on the Port forwards page; this view checks the loaded rules against them.
        </p>
      </div>
    </div>
  );
}

function CustomView({ sets }: { sets: ReturnType<typeof parseRuleset>["sets"] }) {
  return (
    <div className="grid gap-4 xl:grid-cols-2">
      <Callout tone="info" testId="firewall-custom-unsupported">
        <b>Read-only: custom rules and aliases are not part of Gateway API v1.1.</b> The desired state has no firewall rule list yet, so there is
        nothing to add, reorder or edit here. The ruleset is rendered from port forwards, NAT and the firewall settings.
      </Callout>
      <GwCard title="Named sets in the loaded ruleset" testId="firewall-sets">
        {sets.length === 0 ? (
          <p className="text-sm text-mesh-text-mute">The ruleset defines no named sets.</p>
        ) : (
          <ul className="grid gap-2 text-sm">
            {sets.map((s) => (
              <li key={`${s.table}/${s.name}`}>
                <span className="font-mono text-mesh-text">@{s.name}</span> <span className="text-xs text-mesh-text-mute">{s.family} {s.table} · {s.type}</span>
                <div className="font-mono text-xs text-mesh-text-dim">{s.elements.join(", ") || "empty"}</div>
              </li>
            ))}
          </ul>
        )}
      </GwCard>
    </div>
  );
}

function LoggingView({ desired, error, canRead }: { desired: { data: DesiredState; etag: string | null } | null; error: unknown; canRead: boolean }) {
  const { allowed, reason } = useCanWrite("apply_desired_state");
  const { pending } = useChange();
  const [open, setOpen] = useState(false);
  const [plan, setPlan] = useState<{ state: DesiredState; etag: string; diff: string; dry: DryRunResult } | null>(null);
  const [planError, setPlanError] = useState<string | null>(null);
  const on = desired?.data.firewall?.log_drops ?? null;
  const check = async (snapshot: NonNullable<typeof desired>, target: boolean) => {
    if (!snapshot.etag || !snapshot.data.firewall) throw new Error("The Gateway did not return a firewall snapshot.");
    const state: DesiredState = { ...snapshot.data, firewall: { ...snapshot.data.firewall, log_drops: target } };
    const dry = await checkGatewayState(state, snapshot.etag);
    if (!dry.valid) setPlanError(dry.errors.join(" ") || "The Gateway rejected the state.");
    setPlan({
      state,
      etag: snapshot.etag,
      dry,
      diff: dry.rendered_diff || dry.state_diff || unifiedDiff(canonicalJson(snapshot.data), canonicalJson(state), "confirmed", "proposed"),
    });
    return dry.valid;
  };
  const prepare = async () => {
    if (error || !desired || on === null) return;
    setPlan(null);
    setPlanError(null);
    setOpen(true);
    try {
      await check(desired, !on);
    } catch (e) {
      setPlanError(gatewayErrorText(e));
    }
  };
  return (
    <div className="grid gap-4 xl:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
      <GwCard title="Log dropped WAN traffic" testId="firewall-logging">
        {!canRead ? (
          <p className="text-sm text-mesh-text-mute">The Gateway does not expose its desired state; the setting cannot be shown.</p>
        ) : error ? (
          <p role="alert" data-testid="firewall-logging-error" className="rounded-md border border-status-offline/40 bg-status-offline/10 px-3 py-2 text-sm text-mesh-text">
            {gatewayErrorText(error)}
          </p>
        ) : !desired ? (
          <Skeleton className="h-16" />
        ) : (
          <div className="grid gap-3">
            <div className="flex items-center justify-between gap-4">
              <div>
                <div className="text-sm text-mesh-text">Log drops on WAN (input and forward)</div>
                <div className="text-xs text-mesh-text-mute">
                  kernel log with prefix <span className="font-mono">pgw-drop</span>, rate-limited so a scan cannot fill the disk
                </div>
              </div>
              <Switch
                data-testid="log-drops-toggle"
                checked={!!on}
                disabled={!allowed || !!pending || !!error || on === null}
                title={reason ?? undefined}
                onCheckedChange={() => void prepare()}
                aria-label="Log dropped WAN traffic"
              />
            </div>
            {reason && <p className="text-xs text-mesh-text-mute">{reason}</p>}
          </div>
        )}
      </GwCard>
      <GwCard title="Where it goes">
        <p className="text-sm text-mesh-text-dim">
          Gateway → Logs → <b className="text-mesh-text">firewall</b> reads the kernel lines with the <span className="font-mono">pgw-drop</span> prefix. Nothing leaves the Gateway.
        </p>
        <Button size="sm" variant="outline" className="mt-3" asChild>
          <Link href="/gateway/logs/?unit=firewall">Open firewall log</Link>
        </Button>
      </GwCard>
      <GatewayApplyDialog
        open={open}
        onOpenChange={setOpen}
        title={`Firewall: ${on ? "stop logging" : "log"} dropped WAN traffic`}
        description={`firewall.log_drops ${on ? "on → off" : "off → on"}`}
        diff={plan ? plan.diff : null}
        diffLabel="Rendered diff (dry run)"
        disabled={!!planError || !plan}
        notes={
          <>
            {planError && <p className={cn("text-sm text-status-offline")}>{planError}</p>}
            {plan && !plan.dry.plan_digest && <p className="text-xs text-mesh-text-dim">{LEGACY_PLAN_NOTE}</p>}
          </>
        }
        onPlanChanged={async () => {
          const target = plan!.state.firewall!.log_drops!;
          setPlan(null);
          setPlanError(null);
          const snapshot = await gatewayCall<DesiredState>("/desired-state");
          if (Boolean(snapshot.data.firewall?.log_drops) === target) {
            throw new Error("The Gateway already has the requested setting.");
          }
          return check(snapshot, target);
        }}
        submit={() => submitGatewayChange(
          { operation: "apply_desired_state", state: plan!.state, plan_digest: plan!.dry.plan_digest },
          `Firewall: ${plan!.state.firewall?.log_drops ? "log" : "stop logging"} dropped WAN traffic`,
          plan!.etag,
        )}
      />
    </div>
  );
}
