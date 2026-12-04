"use client";

import { useMemo, useState } from "react";
import { ChevronDown, ChevronRight, Globe2, ShieldCheck, ShieldAlert } from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import {
  GatewayCard,
  GatewayHeader,
  TableSkeleton,
  useGatewayStatus,
} from "@/components/gateway/common";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  fetchGatewayLogs,
  fetchGatewayPortForwards,
  fetchGatewayRuleset,
  type LogsResponse,
  type NftRuleset,
  type PortForward,
} from "@/lib/gateway";
import {
  chainGroup,
  nftValue,
  parseRuleset,
  type ChainGroup,
  type ExposedPort,
  type NftRuleView,
} from "@/lib/gateway-utils";

const GROUPS: { key: ChainGroup; title: string; hint: string }[] = [
  { key: "wan-input", title: "Input", hint: "Traffic to the gateway itself" },
  { key: "forward", title: "Forward", hint: "Traffic routed between WAN and LAN" },
  { key: "nat", title: "NAT", hint: "Port forwards (DNAT) and outbound masquerade" },
  { key: "other", title: "Other chains", hint: "" },
];

const VERDICT_STYLE: Record<string, string> = {
  accept: "border-[#4ade80]/25 bg-[#4ade80]/10 text-[#4ade80]",
  drop: "border-[#fb7185]/30 bg-[#fb7185]/10 text-[#fb7185]",
  reject: "border-[#fb7185]/30 bg-[#fb7185]/10 text-[#fb7185]",
  dnat: "border-mesh-accent/35 bg-mesh-accent/15 text-mesh-accent",
  masquerade: "border-[#a78bfa]/30 bg-[#a78bfa]/10 text-[#a78bfa]",
  snat: "border-[#a78bfa]/30 bg-[#a78bfa]/10 text-[#a78bfa]",
};

function forwardKey(protocol: string, port: string | number) {
  return `${protocol.replace("tcp/udp", "tcp,udp").replace("/", ",")}:${port}`;
}

export default function GatewayFirewallPage() {
  const { status } = useGatewayStatus(15_000);
  const wanIf = status?.wan.ifname ?? "ppp0";
  const rs = useApiFetch<{ ruleset: NftRuleset }>("gateway:ruleset", fetchGatewayRuleset, { refreshInterval: 30_000 });
  const fwd = useApiFetch<PortForward[]>("gateway:nat:forwards", fetchGatewayPortForwards);
  const drops = useApiFetch<LogsResponse>("gateway:logs:firewall", () => fetchGatewayLogs("firewall", 50, "1d"), {
    refreshInterval: 30_000,
  });
  const [showRaw, setShowRaw] = useState(false);

  const view = useMemo(() => parseRuleset(rs.data?.ruleset, wanIf), [rs.data, wanIf]);

  const wanInputAccepts = useMemo(
    () =>
      view.chains
        .filter((c) => c.chain.hook === "input")
        .flatMap((c) => c.rules)
        .filter((r) => r.verdict === "accept" && r.text.includes(`iifname ${wanIf}`)),
    [view, wanIf],
  );

  const mismatch = useMemo(() => {
    if (!fwd.data || !rs.data) return [] as string[];
    const loaded = new Set(view.exposed.map((e) => forwardKey(e.protocol, e.port)));
    const desired = new Set(fwd.data.map((f) => forwardKey(f.protocol, f.external_port)));
    const out: string[] = [];
    for (const d of desired) if (!loaded.has(d)) out.push(`${d} is configured but not loaded`);
    for (const l of loaded) if (!desired.has(l)) out.push(`${l} is loaded but not in the desired state`);
    return out;
  }, [fwd.data, rs.data, view.exposed]);

  const refresh = () => {
    void rs.mutate();
    void fwd.mutate();
    void drops.mutate();
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader
          title="Firewall"
          subtitle="Effective nftables ruleset loaded on the gateway (read only)"
          onRefresh={refresh}
          refreshing={rs.isLoading}
        />

        {rs.error && !rs.data ? (
          <ErrorState message={`Ruleset unavailable: ${rs.error}`} onRetry={refresh} />
        ) : (
          <>
            <GatewayCard
              title="Exposed to the internet"
              icon={<Globe2 className="h-3.5 w-3.5" />}
              testId="gw-fw-exposed"
            >
              {!rs.data ? (
                <TableSkeleton rows={3} />
              ) : (
                <div className="space-y-3">
                  <ExposureSummary exposed={view.exposed} wanInputAccepts={wanInputAccepts} wanIf={wanIf} />
                  {view.exposed.length > 0 && <ExposedTable exposed={view.exposed} />}
                  {mismatch.length > 0 && (
                    <ul className="space-y-1 rounded-md border border-[#fbbf24]/40 bg-[#fbbf24]/[0.07] px-3 py-2 text-sm text-[#fbbf24]">
                      {mismatch.map((m) => (
                        <li key={m}>{m}</li>
                      ))}
                    </ul>
                  )}
                </div>
              )}
            </GatewayCard>

            {!rs.data ? (
              <TableSkeleton rows={6} />
            ) : (
              GROUPS.map((g) => {
                const chains = view.chains.filter((c) => chainGroup(c.chain) === g.key);
                if (chains.length === 0) return null;
                return (
                  <section key={g.key} className="space-y-3" data-testid={`gw-fw-group-${g.key}`}>
                    <div>
                      <h2 className="text-sm font-semibold uppercase tracking-[0.14em] text-mesh-text">{g.title}</h2>
                      {g.hint && <p className="text-xs text-mesh-text-mute">{g.hint}</p>}
                    </div>
                    {chains.map(({ chain, rules }) => (
                      <GatewayCard
                        key={`${chain.family}/${chain.table}/${chain.name}`}
                        title={`${chain.family} ${chain.table} · ${chain.name}`}
                        action={
                          <div className="flex gap-2">
                            {chain.hook && <Badge variant="secondary">hook {chain.hook}</Badge>}
                            {chain.policy && (
                              <Badge className={VERDICT_STYLE[chain.policy] ?? undefined} variant="outline">
                                policy {chain.policy}
                              </Badge>
                            )}
                          </div>
                        }
                      >
                        <RulesTable rules={rules} wanIf={wanIf} />
                      </GatewayCard>
                    ))}
                  </section>
                );
              })
            )}

            <GatewayCard title="Recent drops (last 24 h)" icon={<ShieldAlert className="h-3.5 w-3.5" />} testId="gw-fw-drops">
              {!drops.data ? (
                drops.error ? (
                  <p className="text-sm text-mesh-text-mute">Drop log unavailable: {drops.error}</p>
                ) : (
                  <TableSkeleton rows={3} />
                )
              ) : drops.data.lines.length === 0 ? (
                <p className="text-sm text-mesh-text-mute">No dropped packets logged.</p>
              ) : (
                <pre className="max-h-[320px] overflow-auto whitespace-pre-wrap rounded-md border border-mesh-border bg-mesh-bg/70 p-3 font-mono text-[12px] leading-relaxed text-mesh-text-dim">
                  {drops.data.lines
                    .map((l) => `${new Date(l.time_us / 1000).toLocaleString()}  ${l.message}`)
                    .join("\n")}
                </pre>
              )}
            </GatewayCard>

            {rs.data && (
              <GatewayCard title="Raw ruleset (nft -j list ruleset)">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => setShowRaw((v) => !v)}
                  aria-expanded={showRaw}
                  className="border-mesh-border-strong"
                >
                  {showRaw ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
                  {showRaw ? "Hide JSON" : "Show JSON"}
                </Button>
                {showRaw && (
                  <pre
                    data-testid="gw-fw-raw"
                    className="mt-3 max-h-[520px] overflow-auto rounded-md border border-mesh-border bg-mesh-bg/70 p-3 font-mono text-[11px] text-mesh-text-dim"
                  >
                    {JSON.stringify(rs.data.ruleset, null, 2)}
                  </pre>
                )}
              </GatewayCard>
            )}
          </>
        )}
      </div>
    </PageTransition>
  );
}

function ExposureSummary({
  exposed,
  wanInputAccepts,
  wanIf,
}: {
  exposed: ExposedPort[];
  wanInputAccepts: NftRuleView[];
  wanIf: string;
}) {
  const nothingOnGateway = wanInputAccepts.length === 0;
  return (
    <div className="flex items-start gap-3 text-sm">
      <ShieldCheck className={nothingOnGateway ? "mt-0.5 h-4 w-4 text-[#4ade80]" : "mt-0.5 h-4 w-4 text-[#fbbf24]"} />
      <p className="text-mesh-text-dim" data-testid="gw-fw-exposure-summary">
        {exposed.length === 0
          ? "No port is forwarded from the internet."
          : `${exposed.length} port forward${exposed.length > 1 ? "s" : ""} reach the LAN from the internet.`}{" "}
        {nothingOnGateway
          ? `The gateway itself serves nothing on ${wanIf}; everything else from the WAN is dropped.`
          : `The gateway accepts ${wanInputAccepts.length} rule(s) of WAN input: ${wanInputAccepts
              .map((r) => r.comment || r.text)
              .join("; ")}.`}
      </p>
    </div>
  );
}

function ExposedTable({ exposed }: { exposed: ExposedPort[] }) {
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Protocol</TableHead>
          <TableHead>WAN port</TableHead>
          <TableHead>Forwarded to</TableHead>
          <TableHead>Description</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {exposed.map((e, i) => (
          <TableRow key={`${e.protocol}-${e.port}-${i}`} data-testid="gw-fw-exposed-row">
            <TableCell className="font-mono text-[13px] uppercase">{e.protocol}</TableCell>
            <TableCell className="font-mono text-[13px]">{e.port}</TableCell>
            <TableCell className="font-mono text-[13px]">
              {e.target}
              {e.targetPort ? `:${e.targetPort}` : ""}
            </TableCell>
            <TableCell className="text-sm text-mesh-text-dim">{e.comment ?? "—"}</TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}

function RulesTable({ rules, wanIf }: { rules: NftRuleView[]; wanIf: string }) {
  if (rules.length === 0) return <p className="text-sm text-mesh-text-mute">No rules; the policy applies.</p>;
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead className="w-10">#</TableHead>
          <TableHead>Description</TableHead>
          <TableHead>Match</TableHead>
          <TableHead>Action</TableHead>
          <TableHead className="text-right">Packets</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rules.map((r, i) => {
          const fromWan = r.text.includes(`iifname ${wanIf}`);
          return (
            <TableRow key={r.handle ?? i}>
              <TableCell className="font-mono text-[12px] text-mesh-text-mute">{i + 1}</TableCell>
              <TableCell className="text-sm">
                {r.comment ?? <span className="text-mesh-text-mute">—</span>}
                {fromWan && (
                  <Badge variant="outline" className="ml-2 text-[10px]">
                    WAN
                  </Badge>
                )}
              </TableCell>
              <TableCell className="max-w-[520px] font-mono text-[12px] text-mesh-text-dim">
                <span className="break-words">{r.text}</span>
              </TableCell>
              <TableCell>
                {r.verdict ? (
                  <Badge className={VERDICT_STYLE[r.verdict] ?? undefined} variant="secondary">
                    {r.verdict}
                  </Badge>
                ) : (
                  <span className="text-mesh-text-mute">—</span>
                )}
              </TableCell>
              <TableCell className="text-right font-mono text-[12px] text-mesh-text-dim">
                {r.packets != null ? nftValue(r.packets) : "—"}
              </TableCell>
            </TableRow>
          );
        })}
      </TableBody>
    </Table>
  );
}
