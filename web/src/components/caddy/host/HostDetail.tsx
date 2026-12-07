"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { ArrowLeft, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageTransition } from "@/components/PageTransition";
import { AccessLogPanel } from "@/components/caddy/AccessLogPanel";
import { ApplyChangeDialog, useChange } from "@/components/changes";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { planIngressChange, type ChangePlan, type IngressChangeRequest, type IngressOp } from "@/lib/changes";
import {
  checkCaddyHost,
  fetchCaddyAccessLists,
  fetchCaddyHostHistory,
  fetchCaddyHostRoute,
  fetchCaddyOverview,
  fetchCaddyProxyHost,
  fetchCaddySettings,
  fetchCaddyUpstreamCandidates,
} from "@/lib/api";
import {
  hostToRequest,
  type CaddyAccessList,
  type CaddyHostRevision,
  type CaddyOverview,
  type CaddyProxyHost,
  type CaddyRouteView,
  type CaddyUpstreamCandidate,
} from "@/lib/types";
import { HostEditTab } from "./HostEditTab";
import { HostHistoryTab } from "./HostHistoryTab";
import { HostOverviewTab, VerdictBadge, hostVerdict } from "./HostOverviewTab";
import { formFromHost, splitList, type HostForm } from "./host-form";

/**
 * Automation hook: a confirm window (seconds) for changes started from this
 * page, read from localStorage. Lets E2E cover auto-rollback without waiting
 * two minutes; the server clamps it to 5..600 s. Unset in normal use.
 */
const E2E_WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
function confirmWindowOverride(): number | undefined {
  try {
    const n = Number(localStorage.getItem(E2E_WINDOW_KEY));
    return Number.isFinite(n) && n > 0 ? n : undefined;
  } catch {
    return undefined;
  }
}

/** Undo of a revision as a normal change: the definition before it. */
function undoOp(id: string, rev: CaddyHostRevision): IngressOp | null {
  const before = rev.before;
  if (!before) return null;
  if (/enable|disable|toggle/.test(rev.action)) return { op: "toggle", ids: [id], enabled: before.enabled };
  return { op: "update", id, host: { ...hostToRequest(before), needs_review: before.needs_review } };
}

interface PendingApply {
  plan: ChangePlan;
  request: IngressChangeRequest;
  subtitle: string;
}

const TABS = ["overview", "edit", "logs", "history"] as const;
type Tab = (typeof TABS)[number];

/** Host page for an existing Ingress host: Overview, Edit, Access log, History. */
export function HostDetail({ id }: { id: string }) {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const tabParam = params.get("tab");
  const tab: Tab = (TABS as readonly string[]).includes(tabParam ?? "") ? (tabParam as Tab) : "overview";

  const [host, setHost] = useState<CaddyProxyHost | null>(null);
  const [missing, setMissing] = useState(false);
  const [draft, setDraft] = useState<HostForm | null>(null);
  const [overview, setOverview] = useState<CaddyOverview | null>(null);
  const [route, setRoute] = useState<CaddyRouteView | null | undefined>(undefined);
  const [history, setHistory] = useState<CaddyHostRevision[] | null>(null);
  const [acls, setAcls] = useState<CaddyAccessList[]>([]);
  const [candidates, setCandidates] = useState<CaddyUpstreamCandidate[]>([]);
  const [zones, setZones] = useState<string[]>([]);
  const [checking, setChecking] = useState(false);
  const [planning, setPlanning] = useState(false);
  const [applyReq, setApplyReq] = useState<PendingApply | null>(null);
  const { pending, revision } = useChange();
  const write = useWriteAccess("Ingress");
  const denied = write.reason ?? undefined;
  const busy = planning || pending !== null;
  // The stored definition the draft started from: a refresh replaces an
  // untouched draft but never discards edits in progress.
  const baseRef = useRef<string>("");

  const setTab = (t: string) => {
    const q = new URLSearchParams(params.toString());
    if (t === "overview") q.delete("tab");
    else q.set("tab", t);
    router.replace(`${pathname}?${q.toString()}`, { scroll: false });
  };

  const loadHistory = useCallback(() => {
    fetchCaddyHostHistory(id).then(setHistory).catch(() => setHistory([]));
  }, [id]);
  const loadRoute = useCallback(() => {
    fetchCaddyHostRoute(id).then(setRoute).catch(() => setRoute(null));
  }, [id]);
  const loadOverview = useCallback(() => {
    fetchCaddyOverview().then(setOverview).catch(() => undefined);
  }, []);

  useEffect(() => {
    fetchCaddyProxyHost(id)
      .then((h) => {
        const f = formFromHost(h);
        baseRef.current = JSON.stringify(f);
        setHost(h);
        setDraft(f);
      })
      .catch(() => setMissing(true));
    fetchCaddyAccessLists().then(setAcls).catch(() => undefined);
    fetchCaddyUpstreamCandidates().then(setCandidates).catch(() => undefined);
    fetchCaddySettings()
      .then((s) => setZones(splitList(s.caddy_acme_zones)))
      .catch(() => undefined);
    loadOverview();
    loadRoute();
    loadHistory();
  }, [id, loadHistory, loadRoute, loadOverview]);

  /** Re-read everything a change can affect. `force` also resets an edited draft. */
  const refresh = useCallback(
    async (force: boolean) => {
      try {
        const h = await fetchCaddyProxyHost(id);
        const f = formFromHost(h);
        // Compare against the base the draft started from: the updater runs
        // later, after baseRef already points at the new definition.
        const prevBase = baseRef.current;
        baseRef.current = JSON.stringify(f);
        setHost(h);
        setDraft((d) => (force || !d || JSON.stringify(d) === prevBase ? f : d));
      } catch {
        setMissing(true);
      }
      loadRoute();
      loadHistory();
      loadOverview();
    },
    [id, loadRoute, loadHistory, loadOverview],
  );

  // Every change transition (apply, confirm, rollback — also from another
  // tab or the server timer) can alter this host: re-read it.
  const firstRevision = useRef(revision);
  useEffect(() => {
    if (revision === firstRevision.current) return;
    refresh(false);
  }, [revision, refresh]);

  /** Dry-run the op, then open the shared Apply dialog with the server plan. */
  async function startChange(op: IngressOp, subtitle: string) {
    setPlanning(true);
    try {
      const plan = await planIngressChange(op);
      const secs = confirmWindowOverride();
      setApplyReq({ plan, request: secs ? { ...op, confirm_timeout_secs: secs } : op, subtitle });
    } catch (e) {
      toast.error((e instanceof Error ? e.message : "Plan failed").replace(/^API error \d+: /, ""));
    } finally {
      setPlanning(false);
    }
  }

  function onApply(body: ReturnType<typeof hostToRequest>, fieldCount: number) {
    const label = host?.npm_id ? `#${host.npm_id} · ` : "";
    return startChange({ op: "update", id, host: body }, `${label}${fieldCount} ${fieldCount === 1 ? "field" : "fields"}`);
  }

  function onUndo(rev: CaddyHostRevision) {
    const op = undoOp(id, rev);
    if (!op) return;
    startChange(op, `undo #${rev.id} (${rev.action}): back to the definition before it`);
  }

  function onToggle() {
    if (!host) return;
    startChange({ op: "toggle", ids: [id], enabled: !host.enabled }, host.enabled ? "stop serving this name" : "serve this name again");
  }

  async function testNow() {
    setChecking(true);
    try {
      const c = await checkCaddyHost(id);
      setOverview((o) =>
        o ? { ...o, hosts: o.hosts.map((x) => (x.id === id ? { ...x, last_check: c, served_by: c.served_by, health: c.upstream } : x)) } : o,
      );
      toast.success(c.caddy_ready ? `${c.domain}: Caddy answers` : `${c.domain}: Caddy is not ready`);
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Check failed");
    } finally {
      setChecking(false);
    }
  }

  if (missing) {
    return (
      <div className="mx-auto max-w-6xl space-y-3 py-8" data-testid="host-missing">
        <p className="text-sm text-mesh-text">Host not found.</p>
        <Button asChild variant="outline" size="sm">
          <Link href="/caddy/">Back to hosts</Link>
        </Button>
      </div>
    );
  }

  if (!host || !draft) {
    return (
      <div className="mx-auto max-w-6xl space-y-4 py-8" data-testid="host-skeleton">
        <Skeleton className="h-4 w-24 bg-mesh-surface-1" />
        <Skeleton className="h-8 w-1/3 bg-mesh-surface-1" />
        <Skeleton className="h-10 w-80 bg-mesh-surface-1" />
        <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]">
          <Skeleton className="h-64 w-full bg-mesh-surface-1" />
          <Skeleton className="h-40 w-full bg-mesh-surface-1" />
        </div>
      </div>
    );
  }

  const ops = overview?.hosts.find((h) => h.id === id);
  const verdict = hostVerdict(host, ops?.last_check);
  const hostPending = pending?.module === "ingress" && pending.host_ids.includes(id);

  return (
    <PageTransition>
      <div className="mx-auto max-w-6xl space-y-5 py-8">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <div className="min-w-0 space-y-1">
            <Link href="/caddy/" className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-mesh-text" aria-label="Back to hosts">
              <ArrowLeft className="h-3.5 w-3.5" /> Hosts
            </Link>
            <h1 className="break-all font-mono text-2xl font-semibold text-mesh-text" data-testid="host-title">
              {host.domain}
            </h1>
            <div className="flex flex-wrap items-center gap-1.5 text-xs text-mesh-text-dim" data-testid="host-subtitle">
              {host.npm_id && <span>#{host.npm_id} ·</span>}
              <span>{host.kind}</span>
              {host.aliases.length > 0 && <span>· aliases: {host.aliases.join(", ")}</span>}
              <span data-testid="host-enabled" data-state={host.enabled ? "enabled" : "disabled"}>
                · {host.enabled ? "enabled" : "disabled"} ·
              </span>
              <VerdictBadge verdict={verdict} />
              {host.needs_review && (
                <Badge variant="outline" className="border-mesh-warn/40 px-1.5 py-0 text-[10px] text-mesh-warn">
                  review
                </Badge>
              )}
              {hostPending && (
                <Badge
                  variant="outline"
                  data-testid="host-pending"
                  className="border-status-warning/40 bg-status-warning/15 px-1.5 py-0 font-mono text-[10px] text-status-warning"
                >
                  awaiting confirm
                </Badge>
              )}
            </div>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" size="sm" onClick={testNow} disabled={checking || !write.allowed} title={denied}>
              {checking && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
              Test now
            </Button>
            {write.allowed ? (
              <Button variant="outline" size="sm" asChild>
                <Link href={`/caddy/host/?clone=${host.id}`}>Clone</Link>
              </Button>
            ) : (
              <Button variant="outline" size="sm" disabled title={denied}>
                Clone
              </Button>
            )}
            <Button variant="outline" size="sm" onClick={onToggle} disabled={busy || !write.allowed} title={denied} data-testid="host-toggle">
              {host.enabled ? "Disable" : "Enable"}
            </Button>
            <Button size="sm" onClick={() => setTab("edit")}>
              Edit
            </Button>
          </div>
        </div>

        <Tabs value={tab} onValueChange={setTab}>
          <TabsList aria-label="Host sections">
            <TabsTrigger value="overview">Overview</TabsTrigger>
            <TabsTrigger value="edit">Edit</TabsTrigger>
            <TabsTrigger value="logs">Access log</TabsTrigger>
            <TabsTrigger value="history">History</TabsTrigger>
          </TabsList>
          <TabsContent value="overview" className="mt-4">
            <HostOverviewTab
              host={host}
              overview={overview}
              ops={ops}
              route={route}
              history={history}
              acls={acls}
              pending={hostPending}
              onEdit={() => setTab("edit")}
              onHistory={() => setTab("history")}
            />
          </TabsContent>
          <TabsContent value="edit" className="mt-4">
            <HostEditTab
              host={host}
              draft={draft}
              setDraft={setDraft}
              route={route}
              acls={acls}
              candidates={candidates}
              zones={zones}
              busy={busy}
              onApply={onApply}
            />
          </TabsContent>
          <TabsContent value="logs" className="mt-4">
            <AccessLogPanel hostId={id} lineLimit={200} detailed />
          </TabsContent>
          <TabsContent value="history" className="mt-4">
            <HostHistoryTab history={history} busy={busy || !write.allowed} disabledReason={denied} onUndo={onUndo} />
          </TabsContent>
        </Tabs>
      </div>
      <ApplyChangeDialog
        open={applyReq !== null}
        onOpenChange={(o) => !o && setApplyReq(null)}
        plan={applyReq?.plan ?? null}
        request={applyReq?.request ?? null}
        subtitle={applyReq?.subtitle}
        onApplied={() => {
          setApplyReq(null);
          refresh(true);
        }}
      />
    </PageTransition>
  );
}
