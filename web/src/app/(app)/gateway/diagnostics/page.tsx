"use client";

import { useMemo, useState, type FormEvent } from "react";
import { Play } from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import {
  CommandOutput,
  GatewayCard,
  GatewayHeader,
  HealthBadge,
  KV,
  TableSkeleton,
} from "@/components/gateway/common";
import { useApiFetch } from "@/hooks/useApiFetch";
import {
  DNS_TYPES,
  fetchGatewayArp,
  fetchGatewayConntrack,
  gatewayErrorMessage,
  runGatewayDnsLookup,
  runGatewayPing,
  runGatewayTraceroute,
  type ArpEntry,
  type CommandResult,
  type Conntrack,
  type DnsAnswer,
} from "@/lib/gateway";

/** Same rule as the contract's `DiagHost`: IPv4 or a DNS name, no leading `-`. */
const HOST_RE = /^(?!-)[A-Za-z0-9.-]{1,253}$/;

function RunningSkeleton() {
  return (
    <div className="space-y-2" aria-hidden data-testid="diag-running">
      <Skeleton className="h-5 w-48" />
      <Skeleton className="h-32 w-full" />
    </div>
  );
}

function ErrorLine({ message }: { message: string }) {
  return (
    <p role="alert" className="rounded-md border border-[#fb7185]/30 bg-[#fb7185]/5 px-3 py-2 text-sm text-[#fb7185]">
      {message}
    </p>
  );
}

function CommandTool({
  idPrefix,
  hostLabel,
  numberLabel,
  numberDefault,
  numberMax,
  run,
  buttonLabel,
}: {
  idPrefix: string;
  hostLabel: string;
  numberLabel: string;
  numberDefault: number;
  numberMax: number;
  run: (host: string, n: number) => Promise<CommandResult>;
  buttonLabel: string;
}) {
  const [host, setHost] = useState("");
  const [n, setN] = useState(String(numberDefault));
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<CommandResult | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const h = host.trim();
    if (!HOST_RE.test(h)) {
      setErr("Enter an IPv4 address or a DNS name (letters, digits, '-', '.').");
      return;
    }
    const count = Math.min(numberMax, Math.max(1, Number.parseInt(n, 10) || numberDefault));
    setBusy(true);
    setErr(null);
    setResult(null);
    try {
      setResult(await run(h, count));
    } catch (e2) {
      setErr(gatewayErrorMessage(e2));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-4">
      <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
        <div className="min-w-[240px] flex-1 space-y-1">
          <Label htmlFor={`${idPrefix}-host`}>{hostLabel}</Label>
          <Input
            id={`${idPrefix}-host`}
            value={host}
            onChange={(e) => setHost(e.target.value)}
            placeholder="1.1.1.1 or example.com"
            autoComplete="off"
          />
        </div>
        <div className="w-28 space-y-1">
          <Label htmlFor={`${idPrefix}-n`}>{numberLabel}</Label>
          <Input
            id={`${idPrefix}-n`}
            type="number"
            min={1}
            max={numberMax}
            value={n}
            onChange={(e) => setN(e.target.value)}
          />
        </div>
        <Button type="submit" disabled={busy || !host.trim()}>
          <Play className="h-4 w-4" /> {busy ? "Running…" : buttonLabel}
        </Button>
      </form>
      {err && <ErrorLine message={err} />}
      {busy && <RunningSkeleton />}
      {result && <CommandOutput result={result} testId={`${idPrefix}-result`} />}
    </div>
  );
}

function DnsTool() {
  const [name, setName] = useState("");
  const [type, setType] = useState<string>("A");
  const [server, setServer] = useState("local");
  const [busy, setBusy] = useState(false);
  const [answer, setAnswer] = useState<DnsAnswer | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr(null);
    setAnswer(null);
    try {
      setAnswer(await runGatewayDnsLookup(name.trim(), type, server.trim() || "local"));
    } catch (e2) {
      setErr(gatewayErrorMessage(e2));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-4">
      <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
        <div className="min-w-[240px] flex-1 space-y-1">
          <Label htmlFor="dns-name">Name or IPv4 (PTR)</Label>
          <Input id="dns-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="example.com" autoComplete="off" />
        </div>
        <div className="w-32 space-y-1">
          <Label>Type</Label>
          <Select value={type} onValueChange={setType}>
            <SelectTrigger aria-label="Record type">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {DNS_TYPES.map((t) => (
                <SelectItem key={t} value={t}>
                  {t}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <div className="w-44 space-y-1">
          <Label htmlFor="dns-server">Server</Label>
          <Input id="dns-server" value={server} onChange={(e) => setServer(e.target.value)} placeholder="local" />
        </div>
        <Button type="submit" disabled={busy || !name.trim()}>
          <Play className="h-4 w-4" /> {busy ? "Querying…" : "Look up"}
        </Button>
      </form>
      {err && <ErrorLine message={err} />}
      {busy && <RunningSkeleton />}
      {answer && (
        <div className="space-y-3" data-testid="dns-result">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <HealthBadge health={answer.rcode === "NOERROR" ? "up" : "down"} label={answer.rcode} />
            <span className="text-mesh-text-dim">
              {answer.name} {answer.type} @ {answer.server} · {answer.elapsed_ms} ms
              {answer.authoritative ? " · authoritative" : ""}
              {answer.truncated ? " · truncated" : ""}
            </span>
          </div>
          {answer.answers.length === 0 ? (
            <p className="text-sm text-mesh-text-mute">No answer records.</p>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Name</TableHead>
                  <TableHead>Type</TableHead>
                  <TableHead className="text-right">TTL</TableHead>
                  <TableHead>Data</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {answer.answers.map((a, i) => (
                  <TableRow key={i}>
                    <TableCell className="font-mono text-[13px]">{a.name}</TableCell>
                    <TableCell>{a.type}</TableCell>
                    <TableCell className="text-right font-mono text-[13px]">{a.ttl}</TableCell>
                    <TableCell className="font-mono text-[13px]">{a.data}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </div>
      )}
    </div>
  );
}

function ArpTable({ active }: { active: boolean }) {
  const { data, error, mutate } = useApiFetch<{ entries: ArpEntry[] }>(active ? "gateway:arp" : null, fetchGatewayArp, {
    refreshInterval: 15_000,
  });
  const [filter, setFilter] = useState("");
  const rows = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const list = [...(data?.entries ?? [])].sort((a, b) =>
      a.ip.split(".").map((p) => p.padStart(3, "0")).join(".").localeCompare(b.ip.split(".").map((p) => p.padStart(3, "0")).join(".")),
    );
    return q ? list.filter((e) => e.ip.includes(q) || e.mac.toLowerCase().includes(q) || e.device.includes(q)) : list;
  }, [data, filter]);
  if (error && !data) return <ErrorLine message={`ARP table unavailable: ${error}`} />;
  if (!data) return <TableSkeleton rows={6} />;
  return (
    <div className="space-y-3">
      <div className="flex items-center gap-3">
        <Input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Filter by IP, MAC or interface"
          className="max-w-xs"
          aria-label="Filter ARP entries"
        />
        <span className="text-sm text-mesh-text-mute">{rows.length} entries</span>
        <Button variant="ghost" size="sm" onClick={() => void mutate()} className="ml-auto text-mesh-text-dim">
          Refresh
        </Button>
      </div>
      <Table data-testid="arp-table">
        <TableHeader>
          <TableRow>
            <TableHead>IP</TableHead>
            <TableHead>MAC</TableHead>
            <TableHead>Interface</TableHead>
            <TableHead>State</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((e) => (
            <TableRow key={`${e.ip}-${e.device}`}>
              <TableCell className="font-mono text-[13px]">{e.ip}</TableCell>
              <TableCell className="font-mono text-[13px]">{e.mac}</TableCell>
              <TableCell className="font-mono text-[13px]">{e.device}</TableCell>
              <TableCell>
                <HealthBadge health={e.complete ? "up" : "unknown"} label={e.complete ? "complete" : "incomplete"} />
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function CountList({ title, counts }: { title: string; counts?: Record<string, number> }) {
  const entries = Object.entries(counts ?? {}).sort((a, b) => b[1] - a[1]);
  return (
    <GatewayCard title={title}>
      {entries.length === 0 ? (
        <p className="text-sm text-mesh-text-mute">—</p>
      ) : (
        entries.map(([k, v]) => <KV key={k} label={k} value={v} mono />)
      )}
    </GatewayCard>
  );
}

function ConntrackSummary({ active }: { active: boolean }) {
  const { data, error } = useApiFetch<Conntrack>(active ? "gateway:conntrack" : null, () => fetchGatewayConntrack(10), {
    refreshInterval: 10_000,
  });
  if (error && !data) return <ErrorLine message={`Connection tracking unavailable: ${error}`} />;
  if (!data) return <TableSkeleton rows={4} />;
  const pct = data.max ? (data.count / data.max) * 100 : 0;
  return (
    <div className="space-y-4" data-testid="conntrack-summary">
      <p className="text-sm text-mesh-text-dim">
        <span className="font-mono text-2xl text-mesh-text">{data.count.toLocaleString()}</span> tracked connections of{" "}
        {data.max.toLocaleString()} ({pct.toFixed(1)}%)
      </p>
      <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-4">
        <CountList title="By protocol" counts={data.by_protocol} />
        <CountList title="By state" counts={data.by_state} />
        <GatewayCard title="Top sources">
          {(data.top_sources ?? []).map((t) => (
            <KV key={t.ip} label={t.ip} value={t.connections} mono />
          ))}
        </GatewayCard>
        <GatewayCard title="Top destinations">
          {(data.top_destinations ?? []).map((t) => (
            <KV key={t.ip} label={t.ip} value={t.connections} mono />
          ))}
        </GatewayCard>
      </div>
    </div>
  );
}

export default function GatewayDiagnosticsPage() {
  const [tab, setTab] = useState("ping");
  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayHeader title="Diagnostics" subtitle="Run network tools on the gateway itself" />
        <Tabs value={tab} onValueChange={setTab}>
          <TabsList>
            <TabsTrigger value="ping">Ping</TabsTrigger>
            <TabsTrigger value="traceroute">Traceroute</TabsTrigger>
            <TabsTrigger value="dns">DNS lookup</TabsTrigger>
            <TabsTrigger value="arp">ARP table</TabsTrigger>
            <TabsTrigger value="conntrack">Connections</TabsTrigger>
          </TabsList>
          <TabsContent value="ping" className="mt-4">
            <GatewayCard title="Ping">
              <CommandTool
                idPrefix="ping"
                hostLabel="Host"
                numberLabel="Count"
                numberDefault={4}
                numberMax={10}
                run={runGatewayPing}
                buttonLabel="Ping"
              />
            </GatewayCard>
          </TabsContent>
          <TabsContent value="traceroute" className="mt-4">
            <GatewayCard title="Traceroute">
              <CommandTool
                idPrefix="traceroute"
                hostLabel="Host"
                numberLabel="Max hops"
                numberDefault={20}
                numberMax={30}
                run={runGatewayTraceroute}
                buttonLabel="Trace"
              />
            </GatewayCard>
          </TabsContent>
          <TabsContent value="dns" className="mt-4">
            <GatewayCard title="DNS lookup">
              <DnsTool />
            </GatewayCard>
          </TabsContent>
          <TabsContent value="arp" className="mt-4">
            <GatewayCard title="ARP table">
              <ArpTable active={tab === "arp"} />
            </GatewayCard>
          </TabsContent>
          <TabsContent value="conntrack" className="mt-4">
            <ConntrackSummary active={tab === "conntrack"} />
          </TabsContent>
        </Tabs>
      </div>
    </PageTransition>
  );
}
