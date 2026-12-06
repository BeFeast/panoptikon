"use client";

import { Suspense, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import useSWRInfinite from "swr/infinite";
import { useRouter, useSearchParams } from "next/navigation";
import { ArrowLeft, History as HistoryIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ChangeJsonDiff, useChange } from "@/components/changes";
import { useApiFetch } from "@/hooks/useApiFetch";
import { cn } from "@/lib/utils";
import {
  Callout,
  GatewayApplyDialog,
  GatewayHeader,
  GatewayUnavailable,
  GwCard,
  KeyValues,
  Kpi,
  Pill,
  SkeletonGrid,
  generationTone,
  useCanWrite,
  useGatewayStatus,
} from "@/components/gateway-ops/GatewayUi";
import {
  canonicalJson,
  fmtEpoch,
  gatewayCall,
  gatewayGet,
  submitGatewayChange,
  unifiedDiff,
  type DesiredState,
  type GatewayChange,
  type GatewayChangeList,
  type Generation,
} from "@/lib/gateway-ops";

type Filter = "all" | "confirmed" | "rolled_back" | "failed" | "pending";

interface GenerationDoc {
  generation: Generation;
  state: DesiredState | null;
}

const genKey = (n: number) => `/api/v1/gateway/generations/${n}`;
const fetchGen = (n: number) => gatewayGet<GenerationDoc>(`/generations/${n}`);

export default function GatewayHistoryPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <HistoryView />
    </Suspense>
  );
}

function HistoryView() {
  const params = useSearchParams();
  const gen = Number(params.get("gen")) || null;
  const { data: status } = useGatewayStatus(10_000);
  const { revision } = useChange();
  const { data, error, mutate } = useApiFetch("/api/v1/gateway/generations?limit=100", () => gatewayGet<{ generations: Generation[] }>("/generations?limit=100"), {
    refreshInterval: 30_000,
  });
  useEffect(() => {
    void mutate();
  }, [revision, mutate]);

  if (error && !data) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;
  if (gen) return <GenerationDetail n={gen} list={data?.generations ?? null} current={status?.desired.generation ?? null} />;
  return <HistoryList list={data?.generations ?? null} current={status?.desired.generation ?? null} applied={status?.applied.generation ?? null} />;
}

function HistoryList({ list, current, applied }: { list: Generation[] | null; current: number | null; applied: number | null }) {
  const { data: status } = useGatewayStatus(10_000);
  const router = useRouter();
  const [filter, setFilter] = useState<Filter>("all");
  const [a, setA] = useState<number | null>(null);
  const [b, setB] = useState<number | null>(null);
  const count = (k: Filter) => (list ?? []).filter((g) => g.status === k).length;
  const rows = (list ?? []).filter((g) => filter === "all" || g.status === filter);
  const withState = (list ?? []).filter((g) => g.has_desired_state);

  return (
    <div className="space-y-4" data-testid="gateway-history">
      <GatewayHeader
        title="History"
        status={status}
        sub="Every configuration change is a generation: desired state, rendered files and history share one number. Restore never rewrites history; it creates a new generation."
      />
      {!list ? (
        <SkeletonGrid />
      ) : (
        <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
          <Kpi testId="kpi-current" label="Confirmed" value={current ?? "—"} sub={applied && applied !== current ? `generation ${applied} applied, awaiting confirm` : "current generation"} />
          <Kpi label="Confirmed generations" value={count("confirmed")} sub={`of ${list.length} retained`} />
          <Kpi label="Rolled back" value={count("rolled_back")} sub="by deadline or by an operator" tone={count("rolled_back") ? "warn" : undefined} />
          <Kpi label="Failed" value={count("failed")} tone={count("failed") ? "bad" : undefined} sub="apply or restore failed" />
        </div>
      )}

      <GwCard
        title="Generations"
        testId="history-list"
        flush
        right={
          <div className="flex flex-wrap gap-1" role="group" aria-label="Filter">
            {(["all", "confirmed", "rolled_back", "failed", "pending"] as Filter[])
              .filter((k) => k === "all" || count(k) > 0)
              .map((k) => (
                <button
                  key={k}
                  type="button"
                  aria-pressed={filter === k}
                  data-testid={`history-filter-${k}`}
                  onClick={() => setFilter(k)}
                  className={cn(
                    "rounded-full border px-2.5 py-0.5 text-xs",
                    filter === k ? "border-mesh-accent bg-mesh-accent/15 text-mesh-text" : "border-mesh-border-strong text-mesh-text-dim",
                  )}
                >
                  {k === "all" ? "All" : k.replace("_", " ")} <b>{k === "all" ? list?.length ?? 0 : count(k)}</b>
                </button>
              ))}
          </div>
        }
      >
        {!list ? (
          <Skeleton className="m-4 h-48" />
        ) : rows.length === 0 ? (
          <p className="p-4 text-sm text-mesh-text-mute">Nothing matches.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full min-w-[36rem] text-sm">
              <thead>
                <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                  <th className="px-4 py-2 font-medium">Gen</th>
                  <th className="px-4 py-2 font-medium">When</th>
                  <th className="px-4 py-2 font-medium">Change</th>
                  <th className="px-4 py-2 font-medium">Status</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((g) => (
                  <tr
                    key={g.generation}
                    data-testid="history-row"
                    data-generation={g.generation}
                    onClick={() => router.push(`/gateway/history/?gen=${g.generation}`)}
                    className={cn("cursor-pointer border-b border-mesh-border/60 hover:bg-mesh-surface-1", g.generation === current && "bg-mesh-accent/5")}
                  >
                    <td className="px-4 py-2 font-mono">
                      <Link href={`/gateway/history/?gen=${g.generation}`} onClick={(e) => e.stopPropagation()} className="font-semibold text-mesh-text hover:text-mesh-accent">
                        {g.generation}
                      </Link>
                      {g.generation === current && <div className="text-[11px] text-mesh-accent">current</div>}
                    </td>
                    <td className="whitespace-nowrap px-4 py-2 font-mono text-xs text-mesh-text-dim">{fmtEpoch(g.created_at)}</td>
                    <td className="px-4 py-2 text-mesh-text">
                      {g.summary || (g.restored_from ? `Restore of generation ${g.restored_from}` : `Generation ${g.generation}`)}
                      {g.restored_from && g.summary && <div className="text-xs text-mesh-text-mute">restored from {g.restored_from}</div>}
                      {!g.has_desired_state && <div className="text-xs text-mesh-text-mute">no desired-state document (legacy or local recovery)</div>}
                    </td>
                    <td className="px-4 py-2">
                      <Pill tone={generationTone(g.status)}>{g.status.replace("_", " ")}</Pill>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </GwCard>

      <CompareCard
        options={withState.map((g) => g.generation)}
        a={a ?? withState[1]?.generation ?? null}
        b={b ?? withState[0]?.generation ?? null}
        setA={setA}
        setB={setB}
      />
      <ChangeHistory />
    </div>
  );
}

const changePageKey = (index: number, previous: GatewayChangeList | null) => {
  if (index === 0) return "/changes";
  return previous?.next ? `/changes?before=${encodeURIComponent(previous.next)}` : null;
};

function ChangeHistory() {
  const { revision } = useChange();
  const { data, error, isValidating, mutate, size, setSize } = useSWRInfinite(
    changePageKey,
    gatewayGet<GatewayChangeList>,
    { revalidateFirstPage: false, revalidateOnFocus: false, revalidateOnReconnect: false },
  );
  useEffect(() => {
    void mutate();
  }, [revision, mutate]);

  const changes = data?.flatMap((page) => page.changes) ?? [];
  const next = data?.at(-1)?.next;
  const loadingOlder = isValidating && !!data && size > data.length;

  return (
    <GwCard title="Change history" testId="gateway-change-history" flush>
      {!data && !error && <Skeleton className="m-4 h-24" />}
      {data && changes.length === 0 && <p className="p-4 text-sm text-mesh-text-mute">No recorded changes.</p>}
      {changes.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b border-mesh-border text-left text-xs text-mesh-text-mute">
                <th className="px-4 py-2 font-medium">When</th>
                <th className="px-4 py-2 font-medium">Operation</th>
                <th className="px-4 py-2 font-medium">Generation</th>
                <th className="px-4 py-2 font-medium">Status</th>
              </tr>
            </thead>
            <tbody>
              {changes.map((change) => (
                <tr key={change.id} className="border-b border-mesh-border/60">
                  <td className="whitespace-nowrap px-4 py-2 font-mono text-xs text-mesh-text-dim">{fmtEpoch(change.created_at)}</td>
                  <td className="px-4 py-2 text-mesh-text">{change.operation.replaceAll("_", " ")}</td>
                  <td className="px-4 py-2 font-mono">
                    {change.generation === null ? "—" : (
                      <Link href={`/gateway/history/?gen=${change.generation}`} className="font-semibold text-mesh-text hover:text-mesh-accent">
                        {change.generation}
                      </Link>
                    )}
                  </td>
                  <td className="px-4 py-2">
                    <Pill tone={change.status === "confirmed" ? "ok" : change.status === "failed" ? "bad" : "warn"}>
                      {change.status.replaceAll("_", " ")}
                    </Pill>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {(error || next) && (
        <div className="space-y-2 p-4">
          {error && <Callout tone="bad">{error instanceof Error ? error.message : "Could not load change history."}</Callout>}
          <Button
            variant="outline"
            size="sm"
            disabled={isValidating}
            onClick={() => error ? void mutate() : void setSize(size + 1)}
          >
            {loadingOlder ? "Loading older changes…" : error ? "Retry" : "Load older"}
          </Button>
        </div>
      )}
    </GwCard>
  );
}

function useStateDiff(a: number | null, b: number | null) {
  const left = useApiFetch(a ? genKey(a) : null, () => fetchGen(a!));
  const right = useApiFetch(b ? genKey(b) : null, () => fetchGen(b!));
  const diff = useMemo(() => {
    if (!left.data || !right.data) return null;
    return unifiedDiff(canonicalJson(left.data.state), canonicalJson(right.data.state), `generation ${a}`, `generation ${b}`);
  }, [left.data, right.data, a, b]);
  return { diff, error: left.error ?? right.error };
}

function CompareCard({
  options,
  a,
  b,
  setA,
  setB,
}: {
  options: number[];
  a: number | null;
  b: number | null;
  setA: (n: number) => void;
  setB: (n: number) => void;
}) {
  const { diff, error } = useStateDiff(a, b);
  const sel = "h-8 rounded-md border border-mesh-border-strong bg-mesh-bg px-2 font-mono text-sm text-mesh-text";
  return (
    <GwCard
      title="Compare generations"
      testId="history-compare"
      right={
        options.length >= 2 && (
          <div className="flex items-center gap-2 text-xs text-mesh-text-mute">
            <select data-testid="compare-a" aria-label="From generation" className={sel} value={a ?? ""} onChange={(e) => setA(Number(e.target.value))}>
              {options.map((n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
            →
            <select data-testid="compare-b" aria-label="To generation" className={sel} value={b ?? ""} onChange={(e) => setB(Number(e.target.value))}>
              {options.map((n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          </div>
        )
      }
    >
      {options.length < 2 ? (
        <p className="text-sm text-mesh-text-mute">Two generations with a desired state are needed to compare.</p>
      ) : error ? (
        <p className="text-sm text-status-offline">{error}</p>
      ) : diff === null ? (
        <Skeleton className="h-40" />
      ) : (
        <>
          <ChangeJsonDiff diff={diff} testId="compare-diff" maxHeight="28rem" emptyText="The two generations have the same desired state." />
          <p className="mt-2 text-xs text-mesh-text-mute">Desired state as stored on the Gateway; secrets and protected fields are redacted.</p>
        </>
      )}
    </GwCard>
  );
}

function GenerationDetail({ n, list, current }: { n: number; list: Generation[] | null; current: number | null }) {
  const { data: status } = useGatewayStatus(10_000);
  const { data: doc, error, mutate } = useApiFetch(genKey(n), () => fetchGen(n));
  const { revision, pending } = useChange();
  useEffect(() => {
    void mutate();
  }, [revision, mutate]);
  const g = doc?.generation;
  const { data: change } = useApiFetch(g?.change_id ? `/api/v1/gateway/changes/${g.change_id}` : null, () =>
    gatewayGet<GatewayChange>(`/changes/${encodeURIComponent(g!.change_id!)}`),
  );
  const prev = useMemo(() => (list ?? []).filter((x) => x.generation < n && x.has_desired_state).sort((x, y) => y.generation - x.generation)[0]?.generation ?? null, [list, n]);
  const { diff: prevDiff } = useStateDiff(prev, g?.has_desired_state ? n : null);
  const { allowed, reason } = useCanWrite("restore_generation");
  const [open, setOpen] = useState(false);
  const [restore, setRestore] = useState<{ diff: string; etag: string | null } | null>(null);
  const [restoreError, setRestoreError] = useState<string | null>(null);

  if (error && !doc) return <GatewayUnavailable error={error} onRetry={() => void mutate()} />;

  const blockedWhy = !g
    ? "Loading…"
    : g.generation === current
      ? "This is the current generation."
      : !g.has_desired_state
        ? "This generation has no desired-state document."
        : g.status === "rolled_back" || g.status === "failed"
          ? "This generation was never confirmed: there is nothing to restore."
          : pending
            ? "Another change is pending; confirm or roll it back first."
            : reason;

  const openRestore = async () => {
    setOpen(true);
    setRestore(null);
    setRestoreError(null);
    try {
      const cur = await gatewayCall<DesiredState>("/desired-state");
      setRestore({ etag: cur.etag, diff: unifiedDiff(canonicalJson(cur.data), canonicalJson(doc!.state), `generation ${current ?? "current"} (confirmed)`, `generation ${n}`) });
    } catch (e) {
      setRestoreError(e instanceof Error ? e.message : String(e));
      setRestore({ etag: null, diff: "" });
    }
  };

  return (
    <div className="space-y-4" data-testid="gateway-generation">
      <GatewayHeader
        eyebrow="Gateway · History"
        title={`Generation ${n}`}
        status={status}
        sub={g ? <>{g.summary || "No summary"} · {fmtEpoch(g.created_at)}</> : undefined}
        actions={
          <>
            <Button variant="outline" asChild>
              <Link href="/gateway/history/">
                <ArrowLeft className="h-4 w-4" /> History
              </Link>
            </Button>
            <Button data-testid="restore-generation" disabled={!!blockedWhy || !allowed} title={blockedWhy ?? undefined} onClick={() => void openRestore()}>
              <HistoryIcon className="h-4 w-4" /> Restore this generation…
            </Button>
          </>
        }
      />
      {!g ? (
        <Skeleton className="h-64 w-full" />
      ) : (
        <div className="grid gap-4 xl:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)]">
          <div className="grid content-start gap-4">
            <GwCard title="Generation" testId="generation-meta">
              <KeyValues
                rows={[
                  ["Status", <span key="s" className="inline-flex flex-wrap gap-1.5"><Pill tone={generationTone(g.status)} testId="generation-status">{g.status.replace("_", " ")}</Pill>{g.generation === current && <Pill tone="info">current</Pill>}</span>],
                  ["Created", fmtEpoch(g.created_at)],
                  ["By", change?.actor ?? (change ? change.source.replace("_", " ") : "—")],
                  ["Change", <span key="c" className="font-mono text-xs">{g.change_id ?? "—"}</span>],
                  ["Restored from", g.restored_from ? <Link key="r" className="text-mesh-accent" href={`/gateway/history/?gen=${g.restored_from}`}>generation {g.restored_from}</Link> : "—"],
                  ["ETag", <span key="e" className="break-all font-mono text-xs">{g.etag ?? "—"}</span>],
                ]}
              />
            </GwCard>
            <GwCard title="What restore does">
              <p className="text-sm text-mesh-text-dim">
                Restore creates a <b className="text-mesh-text">new</b> generation with the content of {n}. It goes through the banner with the 5-minute
                confirm window, like any change; history is never rewritten.
              </p>
              {blockedWhy && blockedWhy !== "Loading…" && (
                <p data-testid="restore-blocked" className="mt-2 text-xs text-mesh-text-mute">
                  {blockedWhy}
                </p>
              )}
            </GwCard>
          </div>
          <div className="grid content-start gap-4">
            {change?.rendered_diff ? (
              <GwCard title="Rendered diff of the change" testId="generation-rendered-diff">
                <ChangeJsonDiff diff={change.rendered_diff} maxHeight="24rem" />
              </GwCard>
            ) : null}
            <GwCard title={prev ? `Desired state: generation ${prev} → ${n}` : "Desired state"} testId="generation-state-diff">
              {!g.has_desired_state ? (
                <Callout>No desired-state document is stored for this generation.</Callout>
              ) : !prev ? (
                <p className="text-sm text-mesh-text-mute">No earlier generation with a desired state to compare with.</p>
              ) : prevDiff === null ? (
                <Skeleton className="h-40" />
              ) : (
                <ChangeJsonDiff diff={prevDiff} maxHeight="28rem" testId="generation-diff" emptyText="Same desired state as the previous generation." />
              )}
            </GwCard>
          </div>
        </div>
      )}
      <GatewayApplyDialog
        open={open}
        onOpenChange={setOpen}
        title={`Restore generation ${n}`}
        description={`A new generation with the content of ${n}, based on the confirmed generation ${current ?? "?"}.`}
        diff={restore ? restore.diff : null}
        diffLabel={`Desired state: confirmed → generation ${n}`}
        disabled={!!restoreError || !restore?.etag}
        notes={restoreError ? <p className="text-sm text-status-offline">{restoreError}</p> : null}
        applyLabel="Restore"
        submit={() => submitGatewayChange({ operation: "restore_generation", generation: n }, `Restore generation ${n}`, restore?.etag)}
      />
    </div>
  );
}
