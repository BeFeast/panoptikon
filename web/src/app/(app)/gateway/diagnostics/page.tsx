"use client";

import { useMemo, useState, type FormEvent } from "react";
import { RefreshCw, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { useApiFetch } from "@/hooks/useApiFetch";
import { useHashTab } from "@/hooks/useHashTab";
import { cn } from "@/lib/utils";
import {
  Bars,
  Callout,
  GatewayHeader,
  GatewayUnavailable,
  GwCard,
  Kpi,
  Pill,
  TabBar,
  useGatewayAccess,
  useGatewayCapabilities,
  useGatewayStatus,
} from "@/components/gateway-ops/GatewayUi";
import {
  gatewayCall,
  gatewayErrorText,
  gatewayGet,
  type ArpEntry,
  type CommandResult,
  type Conntrack,
  type DnsAnswer,
} from "@/lib/gateway-ops";

type Tab = "ping" | "trace" | "dns" | "arp" | "conntrack";

const ALL_TABS: { id: Tab; label: string; op: string }[] = [
  { id: "ping", label: "Ping", op: "diagPing" },
  { id: "trace", label: "Traceroute", op: "diagTraceroute" },
  { id: "dns", label: "DNS lookup", op: "diagDns" },
  { id: "arp", label: "ARP", op: "getArp" },
  { id: "conntrack", label: "Conntrack", op: "getConntrack" },
];

/** IPv4 address or DNS name, as the contract's DiagHost allows. */
const hostOk = (s: string) => /^(?!-)[A-Za-z0-9.-]{1,253}$/.test(s.trim());

const fieldCls = "grid gap-1 text-xs text-mesh-text-mute";

export default function GatewayDiagnosticsPage() {
  const { data: status } = useGatewayStatus(15_000);
  const { ops, data: caps, error } = useGatewayCapabilities();
  const { data: access } = useGatewayAccess();
  const tabs = useMemo(() => ALL_TABS.filter((t) => ops.has(t.op)), [ops]);
  const [tab, setTab] = useHashTab<Tab>("ping", ALL_TABS.map((t) => t.id));
  const active = tabs.find((t) => t.id === tab) ?? tabs[0];
  const canRun = !!access?.can_write;

  if (error && !caps) return <GatewayUnavailable error={error} />;

  return (
    <div className="space-y-4" data-testid="gateway-diagnostics">
      <GatewayHeader title="Diagnostics" status={status} sub="Read-only probes that run on the Gateway itself. Nothing here changes the configuration." />
      {!caps ? (
        <Skeleton className="h-64 w-full" />
      ) : tabs.length === 0 ? (
        <Callout>The Gateway advertises no diagnostics.</Callout>
      ) : (
        <>
          <TabBar<Tab> label="Diagnostics" value={active.id} onChange={setTab} tabs={tabs.map(({ id, label }) => ({ id, label }))} />
          {!canRun && (active.id === "ping" || active.id === "trace" || active.id === "dns") && (
            <Callout tone="warn" testId="diag-readonly">
              Probes need the operator or admin role; your role ({access?.role ?? "read-only"}) may only read.
            </Callout>
          )}
          {active.id === "ping" && <PingTab canRun={canRun} />}
          {active.id === "trace" && <TraceTab canRun={canRun} />}
          {active.id === "dns" && <DnsTab canRun={canRun} />}
          {active.id === "arp" && <ArpTab />}
          {active.id === "conntrack" && <ConntrackTab />}
        </>
      )}
    </div>
  );
}

function Terminal({ result, placeholder, running }: { result: CommandResult | null; placeholder: string; running: boolean }) {
  return (
    <div className="grid gap-1.5">
      <pre
        data-testid="diag-output"
        aria-live="polite"
        className="max-h-[28rem] min-h-[8rem] overflow-auto whitespace-pre-wrap rounded-md border border-mesh-border bg-mesh-bg p-3 font-mono text-xs text-mesh-text-dim"
      >
        {running ? "Running on the Gateway…" : result ? result.output || "(no output)" : placeholder}
      </pre>
      {result && (
        <div className="flex flex-wrap gap-2 text-xs text-mesh-text-mute">
          <span className="font-mono">{result.command.join(" ")}</span>
          <span>·</span>
          {result.timed_out ? <Pill tone="warn">timed out</Pill> : <Pill tone={result.exit_code === 0 ? "ok" : "bad"}>exit {result.exit_code ?? "?"}</Pill>}
        </div>
      )}
    </div>
  );
}

function useProbe<T>() {
  const [result, setResult] = useState<T | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (path: string, body: unknown) => {
    setRunning(true);
    setError(null);
    try {
      setResult((await gatewayCall<T>(path, { method: "POST", body })).data);
    } catch (e) {
      setError(gatewayErrorText(e));
      setResult(null);
    } finally {
      setRunning(false);
    }
  };
  return { result, running, error, run };
}

function PingTab({ canRun }: { canRun: boolean }) {
  const [host, setHost] = useState("1.1.1.1");
  const [count, setCount] = useState(4);
  const p = useProbe<CommandResult>();
  const valid = hostOk(host);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (valid) void p.run("/diag/ping", { host: host.trim(), count });
  };
  return (
    <GwCard title="Ping from the Gateway" testId="diag-ping">
      <form onSubmit={submit} className="mb-3 flex flex-wrap items-end gap-3">
        <label className={fieldCls}>
          Host or IPv4
          <Input data-testid="diag-host" className="w-64 font-mono" value={host} onChange={(e) => setHost(e.target.value)} aria-invalid={!valid} />
        </label>
        <label className={fieldCls}>
          Count
          <select data-testid="diag-count" className="h-9 rounded-md border border-mesh-border-strong bg-mesh-bg px-2 text-sm text-mesh-text" value={count} onChange={(e) => setCount(Number(e.target.value))}>
            {[1, 4, 10].map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </select>
        </label>
        <Button type="submit" data-testid="diag-run" disabled={!canRun || !valid || p.running}>
          {p.running ? "Running…" : "Run"}
        </Button>
      </form>
      {p.error && <p className="mb-2 text-sm text-status-offline">{p.error}</p>}
      <Terminal result={p.result} running={p.running} placeholder="ping -n -c COUNT -W 2 HOST, 20 s limit. Output appears here." />
    </GwCard>
  );
}

function TraceTab({ canRun }: { canRun: boolean }) {
  const [host, setHost] = useState("1.1.1.1");
  const [hops, setHops] = useState(20);
  const p = useProbe<CommandResult>();
  const valid = hostOk(host);
  return (
    <GwCard title="Traceroute" testId="diag-trace">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) void p.run("/diag/traceroute", { host: host.trim(), max_hops: hops });
        }}
        className="mb-3 flex flex-wrap items-end gap-3"
      >
        <label className={fieldCls}>
          Host or IPv4
          <Input data-testid="diag-host" className="w-64 font-mono" value={host} onChange={(e) => setHost(e.target.value)} aria-invalid={!valid} />
        </label>
        <label className={fieldCls}>
          Max hops
          <Input type="number" min={1} max={30} className="w-24 font-mono" value={hops} onChange={(e) => setHops(Math.max(1, Math.min(30, Number(e.target.value) || 1)))} />
        </label>
        <Button type="submit" data-testid="diag-run" disabled={!canRun || !valid || p.running}>
          {p.running ? "Running…" : "Run"}
        </Button>
      </form>
      {p.error && <p className="mb-2 text-sm text-status-offline">{p.error}</p>}
      <Terminal result={p.result} running={p.running} placeholder="traceroute -n -q 1 -w 2, up to 60 s. Hops appear here." />
    </GwCard>
  );
}

const DNS_TYPES = ["A", "AAAA", "CNAME", "MX", "NS", "PTR", "SOA", "TXT"];

function DnsTab({ canRun }: { canRun: boolean }) {
  const [name, setName] = useState("example.com");
  const [type, setType] = useState("A");
  const [server, setServer] = useState("local");
  const p = useProbe<DnsAnswer>();
  const valid = name.trim().length > 0 && name.trim().length <= 253 && (server === "local" || /^\d{1,3}(\.\d{1,3}){3}$/.test(server.trim()));
  const a = p.result;
  return (
    <GwCard title="DNS lookup" testId="diag-dns">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) void p.run("/diag/dns", { name: name.trim(), type, server: server.trim() || "local" });
        }}
        className="mb-3 flex flex-wrap items-end gap-3"
      >
        <label className={fieldCls}>
          Name (or IPv4 for PTR)
          <Input data-testid="diag-name" className="w-64 font-mono" value={name} onChange={(e) => setName(e.target.value)} />
        </label>
        <label className={fieldCls}>
          Type
          <select data-testid="diag-type" className="h-9 rounded-md border border-mesh-border-strong bg-mesh-bg px-2 text-sm text-mesh-text" value={type} onChange={(e) => setType(e.target.value)}>
            {DNS_TYPES.map((t) => (
              <option key={t}>{t}</option>
            ))}
          </select>
        </label>
        <label className={fieldCls}>
          Server
          <Input className="w-40 font-mono" value={server} onChange={(e) => setServer(e.target.value)} placeholder="local" />
        </label>
        <Button type="submit" data-testid="diag-run" disabled={!canRun || !valid || p.running}>
          <Search className="h-4 w-4" /> {p.running ? "Resolving…" : "Resolve"}
        </Button>
      </form>
      {p.error && <p className="mb-2 text-sm text-status-offline">{p.error}</p>}
      {!a ? (
        <p className="text-sm text-mesh-text-mute">
          {p.running ? "Resolving on the Gateway…" : "One UDP query from the Gateway, by default to its own resolver (local)."}
        </p>
      ) : (
        <div className="grid gap-2" data-testid="dns-answer">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <Pill tone={a.rcode === "NOERROR" ? (a.answers.length ? "ok" : "warn") : "bad"}>{a.rcode}</Pill>
            <span className="text-mesh-text-dim">
              {a.name} {a.type} via <span className="font-mono">{a.server}</span> · {a.elapsed_ms} ms{a.authoritative ? " · authoritative" : ""}
              {a.truncated ? " · truncated" : ""}
            </span>
          </div>
          {a.answers.length === 0 ? (
            <p className="text-sm text-mesh-text-mute">No answer records.</p>
          ) : (
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                  <th className="py-1.5 pr-3 font-medium">Name</th>
                  <th className="py-1.5 pr-3 font-medium">Type</th>
                  <th className="py-1.5 pr-3 font-medium">TTL</th>
                  <th className="py-1.5 font-medium">Data</th>
                </tr>
              </thead>
              <tbody>
                {a.answers.map((r, i) => (
                  <tr key={i} data-testid="dns-record" className="border-b border-mesh-border/60 font-mono text-xs">
                    <td className="py-1.5 pr-3">{r.name}</td>
                    <td className="py-1.5 pr-3">{r.type}</td>
                    <td className="py-1.5 pr-3">{r.ttl}</td>
                    <td className="break-all py-1.5">{r.data}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      )}
    </GwCard>
  );
}

function ArpTab() {
  const { data, error, mutate, isLoading } = useApiFetch("/api/v1/gateway/arp", () => gatewayGet<{ entries: ArpEntry[] }>("/arp"), { refreshInterval: 15_000 });
  const [q, setQ] = useState("");
  const rows = (data?.entries ?? []).filter((r) => !q || `${r.ip} ${r.mac} ${r.device}`.toLowerCase().includes(q.trim().toLowerCase()));
  return (
    <GwCard
      title="ARP / neighbours"
      testId="diag-arp"
      right={
        <Button size="sm" variant="ghost" onClick={() => void mutate()}>
          <RefreshCw className={cn("h-4 w-4", isLoading && "animate-spin")} /> Refresh
        </Button>
      }
      flush
    >
      <div className="flex flex-wrap items-center gap-3 border-b border-mesh-border px-4 py-2">
        <Input data-testid="arp-filter" className="w-64" placeholder="Filter: IP, MAC, interface" value={q} onChange={(e) => setQ(e.target.value)} aria-label="Filter ARP entries" />
        <span className="text-xs text-mesh-text-mute">{data ? `${rows.length} of ${data.entries.length} entries` : ""}</span>
      </div>
      {error && !data ? (
        <p className="p-4 text-sm text-status-offline">{error}</p>
      ) : !data ? (
        <Skeleton className="m-4 h-32" />
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[30rem] text-sm">
            <thead>
              <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                <th className="px-4 py-2 font-medium">IP</th>
                <th className="px-4 py-2 font-medium">MAC</th>
                <th className="px-4 py-2 font-medium">Interface</th>
                <th className="px-4 py-2 font-medium">State</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={`${r.ip}-${r.device}`} data-testid="arp-entry" className="border-b border-mesh-border/60 font-mono text-xs">
                  <td className="px-4 py-1.5">{r.ip}</td>
                  <td className="px-4 py-1.5">{r.mac}</td>
                  <td className="px-4 py-1.5">{r.device}</td>
                  <td className="px-4 py-1.5">{r.complete ? <Pill tone="ok">complete</Pill> : <Pill tone="warn">incomplete</Pill>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </GwCard>
  );
}

function ConntrackTab() {
  const { data, error, mutate, isLoading } = useApiFetch("/api/v1/gateway/conntrack?top=10", () => gatewayGet<Conntrack>("/conntrack?top=10"), { refreshInterval: 10_000 });
  if (error && !data) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;
  if (!data) return <Skeleton className="h-64 w-full" />;
  const entries = (o?: Record<string, number>) => Object.entries(o ?? {}).sort((a, b) => b[1] - a[1]);
  const pct = data.max ? (data.count / data.max) * 100 : 0;
  return (
    <div className="grid gap-4" data-testid="diag-conntrack">
      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
        <Kpi testId="ct-count" label="Connections" value={data.count.toLocaleString("en-US")} sub={`of ${data.max.toLocaleString("en-US")} max · ${pct.toFixed(1)}%`} tone={pct > 80 ? "bad" : pct > 60 ? "warn" : undefined} />
        {entries(data.by_protocol)
          .slice(0, 3)
          .map(([k, v]) => (
            <Kpi key={k} label={k.toUpperCase()} value={v.toLocaleString("en-US")} sub="tracked" />
          ))}
      </div>
      <div className="grid gap-4 lg:grid-cols-2">
        <GwCard
          title="By state"
          right={
            <Button size="sm" variant="ghost" onClick={() => void mutate()}>
              <RefreshCw className={cn("h-4 w-4", isLoading && "animate-spin")} /> Refresh
            </Button>
          }
        >
          <Bars testId="ct-states" rows={entries(data.by_state)} />
        </GwCard>
        <GwCard title="Top sources">
          <Bars testId="ct-sources" rows={(data.top_sources ?? []).map((t) => [t.ip, t.connections])} />
        </GwCard>
        <GwCard title="Top destinations">
          <Bars testId="ct-destinations" rows={(data.top_destinations ?? []).map((t) => [t.ip, t.connections])} />
        </GwCard>
      </div>
    </div>
  );
}
