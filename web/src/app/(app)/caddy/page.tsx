"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useRouter } from "next/navigation";
import Link from "next/link";
import {
  Activity,
  CheckCircle,
  AlertCircle,
  Copy,
  Globe,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Stethoscope,
  Trash2,
  Zap,
} from "lucide-react";
import { toast } from "sonner";
import { Card, CardContent } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Switch } from "@/components/ui/switch";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { PageTransition } from "@/components/PageTransition";
import { moduleRoute } from "@/modules/registry";
import { HelpTooltip } from "@/components/HelpTooltip";
import { EmptyState } from "@/components/EmptyState";
import {
  bulkCaddyHosts,
  checkCaddyHost,
  deleteCaddyProxyHost,
  fetchCaddyOverview,
  fetchCaddyProxyHosts,
  fetchCaddyStatus,
  refreshCaddyHealth,
  syncCaddyConfig,
  testCaddyConnection,
  toggleCaddyProxyHost,
} from "@/lib/api";
import type { CaddyOverview, CaddyProxyHost, CaddyStatus } from "@/lib/types";
import { CaddySettingsCard } from "@/components/caddy/CaddySettingsCard";
import { CaddySyncStatusBadge } from "@/components/caddy/CaddySyncStatusBadge";
import { CaddyPlanDialog } from "@/components/caddy/CaddyPlanDialog";
import { NpmImportDialog } from "@/components/caddy/NpmImportDialog";
import { AccessListsPanel } from "@/components/caddy/AccessListsPanel";
import {
  CertCell,
  HealthCell,
  HostBadges,
  ServedByCell,
  certState,
  healthState,
} from "@/components/caddy/HostCells";

type Quick = "all" | "enabled" | "disabled" | "caddy" | "npm" | "down" | "cert" | "review";
type SortKey = "domain" | "upstream" | "latency" | "cert" | "updated";

const ANY = "any";

function isTyping(e: KeyboardEvent) {
  const t = e.target as HTMLElement | null;
  return (
    !!t &&
    (t.tagName === "INPUT" ||
      t.tagName === "TEXTAREA" ||
      t.isContentEditable ||
      t.getAttribute("role") === "combobox")
  );
}

const QUICK: { key: Quick; label: string }[] = [
  { key: "all", label: "All" },
  { key: "enabled", label: "Enabled" },
  { key: "disabled", label: "Disabled" },
  { key: "caddy", label: "On Caddy" },
  { key: "npm", label: "On NPM" },
  { key: "down", label: "Upstream down" },
  { key: "cert", label: "Cert issues" },
  { key: "review", label: "Needs review" },
];

export default function CaddyPage() {
  const router = useRouter();
  const [hosts, setHosts] = useState<CaddyProxyHost[] | null>(null);
  const [overview, setOverview] = useState<CaddyOverview | null>(null);
  const [caddyStatus, setCaddyStatus] = useState<CaddyStatus | null>(null);
  const [search, setSearch] = useState("");
  const [quick, setQuick] = useState<Quick>("all");
  const [servedFilter, setServedFilter] = useState(ANY);
  const [healthFilter, setHealthFilter] = useState(ANY);
  const [certFilter, setCertFilter] = useState(ANY);
  const [sourceFilter, setSourceFilter] = useState(ANY);
  const [tagFilter, setTagFilter] = useState(ANY);
  const [sort, setSort] = useState<SortKey>("domain");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [pendingDelete, setPendingDelete] = useState<CaddyProxyHost[] | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [checking, setChecking] = useState<Set<string>>(new Set());
  const [showPlan, setShowPlan] = useState(false);
  const [showImport, setShowImport] = useState(false);
  const [tab, setTab] = useState("hosts");
  const searchRef = useRef<HTMLInputElement>(null);

  const refreshStatus = useCallback(async () => {
    try {
      setCaddyStatus(await fetchCaddyStatus());
    } catch {
      // advisory
    }
  }, []);

  const loadOverview = useCallback(async () => {
    try {
      setOverview(await fetchCaddyOverview());
    } catch {
      // live columns are advisory
    }
  }, []);

  const load = useCallback(async () => {
    try {
      setHosts(await fetchCaddyProxyHosts());
    } catch {
      toast.error("Failed to load proxy hosts");
    }
    loadOverview();
    refreshStatus();
  }, [loadOverview, refreshStatus]);

  useEffect(() => {
    load();
    const interval = setInterval(load, 30_000);
    return () => clearInterval(interval);
  }, [load]);

  // Keyboard: "/" focuses search, "n" opens a new host.
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.metaKey || e.ctrlKey || e.altKey || isTyping(e)) return;
      if (e.key === "/") {
        e.preventDefault();
        setTab("hosts");
        setTimeout(() => searchRef.current?.focus(), 0);
      } else if (e.key === "n") {
        e.preventDefault();
        router.push(`${moduleRoute("caddy-add-host")}/`);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [router]);

  const ov = useMemo(() => {
    const m = new Map<string, CaddyOverview["hosts"][number]>();
    overview?.hosts.forEach((h) => m.set(h.id, h));
    return m;
  }, [overview]);

  const allTags = useMemo(() => {
    const s = new Set<string>();
    hosts?.forEach((h) => h.tags.forEach((t) => s.add(t)));
    return [...s].sort();
  }, [hosts]);

  const counts = useMemo(() => {
    const c: Record<Quick, number> = { all: 0, enabled: 0, disabled: 0, caddy: 0, npm: 0, down: 0, cert: 0, review: 0 };
    hosts?.forEach((h) => {
      const o = ov.get(h.id);
      c.all++;
      if (h.enabled) c.enabled++;
      else c.disabled++;
      if (o?.served_by?.state === "caddy") c.caddy++;
      if (o?.served_by?.state === "npm") c.npm++;
      if (healthState(o?.health) === "down") c.down++;
      const cs = certState(o, h);
      if (cs === "expiring" || cs === "expired" || cs === "error") c.cert++;
      if (h.needs_review) c.review++;
    });
    return c;
  }, [hosts, ov]);

  const filtered = useMemo(() => {
    if (!hosts) return null;
    const q = search.trim().toLowerCase();
    const out = hosts.filter((h) => {
      const o = ov.get(h.id);
      if (q) {
        const hay = [h.domain, ...h.aliases, `${h.forward_host}:${h.forward_port}`, h.redirect_to ?? "", ...h.tags, h.notes ?? ""]
          .join(" ")
          .toLowerCase();
        if (!hay.includes(q)) return false;
      }
      const hs = healthState(o?.health);
      const cs = certState(o, h);
      if (quick === "enabled" && !h.enabled) return false;
      if (quick === "disabled" && h.enabled) return false;
      if (quick === "caddy" && o?.served_by?.state !== "caddy") return false;
      if (quick === "npm" && o?.served_by?.state !== "npm") return false;
      if (quick === "down" && hs !== "down") return false;
      if (quick === "cert" && !["expiring", "expired", "error"].includes(cs)) return false;
      if (quick === "review" && !h.needs_review) return false;
      if (servedFilter !== ANY && (o?.served_by?.state ?? "unknown") !== servedFilter) return false;
      if (healthFilter !== ANY && hs !== healthFilter) return false;
      if (certFilter !== ANY && cs !== certFilter) return false;
      if (sourceFilter !== ANY && h.source !== sourceFilter) return false;
      if (tagFilter !== ANY && !h.tags.includes(tagFilter)) return false;
      return true;
    });
    const latency = (h: CaddyProxyHost) => ov.get(h.id)?.health?.latency_ms ?? Number.MAX_SAFE_INTEGER;
    const certDays = (h: CaddyProxyHost) => ov.get(h.id)?.cert?.days_remaining ?? Number.MAX_SAFE_INTEGER;
    out.sort((a, b) => {
      switch (sort) {
        case "upstream":
          return `${a.forward_host}:${a.forward_port}`.localeCompare(`${b.forward_host}:${b.forward_port}`);
        case "latency":
          return latency(a) - latency(b);
        case "cert":
          return certDays(a) - certDays(b);
        case "updated":
          return b.updated_at.localeCompare(a.updated_at);
        default:
          return a.domain.localeCompare(b.domain);
      }
    });
    return out;
  }, [hosts, ov, search, quick, servedFilter, healthFilter, certFilter, sourceFilter, tagFilter, sort]);

  const visibleIds = filtered?.map((h) => h.id) ?? [];
  const allSelected = visibleIds.length > 0 && visibleIds.every((id) => selected.has(id));

  function toggleSelect(id: string) {
    setSelected((prev) => {
      const n = new Set(prev);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });
  }

  async function handleToggle(host: CaddyProxyHost) {
    try {
      const updated = await toggleCaddyProxyHost(host.id, !host.enabled);
      setHosts((prev) => prev?.map((h) => (h.id === updated.id ? updated : h)) ?? null);
      toast.success(`${host.domain} ${updated.enabled ? "enabled" : "disabled"}`);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : "Failed to toggle proxy host");
    } finally {
      refreshStatus();
    }
  }

  async function handleCheck(host: CaddyProxyHost) {
    setChecking((s) => new Set(s).add(host.id));
    try {
      const r = await checkCaddyHost(host.id);
      const caddyPart = r.via_caddy
        ? r.caddy_ready
          ? "Caddy ready"
          : `Caddy not ready${r.via_caddy.error ? `: ${r.via_caddy.error}` : r.via_caddy.status ? ` (HTTP ${r.via_caddy.status})` : ""}`
        : null;
      const parts = [
        r.upstream.reachable ? `upstream ${r.upstream.latency_ms} ms` : `upstream down (${r.upstream.error})`,
        caddyPart,
        `served by ${r.served_by.state}`,
      ].filter(Boolean);
      (r.upstream.reachable ? toast.success : toast.error)(`${host.domain}: ${parts.join(" · ")}`);
      loadOverview();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Check failed");
    } finally {
      setChecking((s) => {
        const n = new Set(s);
        n.delete(host.id);
        return n;
      });
    }
  }

  async function handleBulk(action: "enable" | "disable" | "delete", ids = [...selected]) {
    try {
      const res = await bulkCaddyHosts(ids, action);
      const failed = res.filter((r) => !r.ok);
      if (failed.length) {
        toast.error(`${failed.length} of ${ids.length} failed: ${failed[0].error ?? ""}`);
      } else {
        toast.success(`${action === "enable" ? "Enabled" : action === "disable" ? "Disabled" : "Deleted"} ${ids.length} hosts`);
      }
      setSelected(new Set());
      load();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Bulk action failed");
    }
  }

  async function handleDelete() {
    if (!pendingDelete) return;
    try {
      if (pendingDelete.length === 1) {
        await deleteCaddyProxyHost(pendingDelete[0].id);
        toast.success(`Deleted ${pendingDelete[0].domain}`);
        setHosts((prev) => prev?.filter((h) => h.id !== pendingDelete[0].id) ?? null);
      } else {
        await handleBulk("delete", pendingDelete.map((h) => h.id));
      }
    } catch {
      toast.error("Failed to delete proxy host");
    } finally {
      setPendingDelete(null);
      refreshStatus();
    }
  }

  async function handleSync() {
    if (caddyStatus?.managed) {
      setShowPlan(true);
      return;
    }
    setSyncing(true);
    try {
      const r = await syncCaddyConfig();
      if (r.skipped) toast.info("Sync skipped: Caddy is unmanaged");
      else if (r.ok) toast.success(`Caddy config synced (${r.route_count} routes)`);
      else toast.error(`Caddy sync failed: ${r.error}`);
    } catch {
      toast.error("Failed to sync config to Caddy");
    } finally {
      setSyncing(false);
      refreshStatus();
    }
  }

  async function handleTestConnection() {
    setTesting(true);
    try {
      const result = await testCaddyConnection();
      (result.success ? toast.success : toast.error)(result.message);
      refreshStatus();
    } catch {
      toast.error("Failed to test connection");
    } finally {
      setTesting(false);
    }
  }

  async function handleRefreshHealth() {
    setRefreshing(true);
    try {
      await refreshCaddyHealth();
      await loadOverview();
    } catch {
      toast.error("Re-check failed");
    } finally {
      setRefreshing(false);
    }
  }

  return (
    <PageTransition>
      <div className="mx-auto max-w-7xl space-y-6 py-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <h1 className="t-h1 text-white">Caddy Reverse Proxy</h1>
            <HelpTooltip text="Every host Caddy serves, with live upstream health, the certificate users get, and where the name is served today (NPM or Caddy). Shortcuts: / search, n new host." />
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {caddyStatus && <CaddySyncStatusBadge status={caddyStatus} />}
            {caddyStatus && (
              <Badge
                variant="outline"
                className={caddyStatus.reachable ? "border-[#4ade80]/30 text-[#4ade80]" : "border-[#fb7185]/30 text-[#fb7185]"}
              >
                {caddyStatus.reachable ? <CheckCircle className="mr-1 h-3 w-3" /> : <AlertCircle className="mr-1 h-3 w-3" />}
                {caddyStatus.reachable ? "Connected" : "Unreachable"}
              </Badge>
            )}
            <Button variant="outline" size="sm" onClick={handleTestConnection} disabled={testing}>
              {testing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <Zap className="mr-1.5 h-3.5 w-3.5" />}
              Test Connection
            </Button>
            <Button variant="outline" size="sm" onClick={handleSync} disabled={syncing}>
              {syncing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="mr-1.5 h-3.5 w-3.5" />}
              Sync to Caddy
            </Button>
            <Button variant="outline" size="sm" onClick={() => setShowImport(true)}>
              Import from NPM
            </Button>
            <Button size="sm" asChild>
              <Link href={`${moduleRoute("caddy-add-host")}/`} title="New host (n)">
                <Plus className="mr-1.5 h-3.5 w-3.5" />
                Add Host
              </Link>
            </Button>
          </div>
        </div>

        <Tabs value={tab} onValueChange={setTab}>
          <TabsList>
            <TabsTrigger value="hosts">Hosts</TabsTrigger>
            <TabsTrigger value="access">Access lists</TabsTrigger>
            <TabsTrigger value="settings">Settings</TabsTrigger>
          </TabsList>

          <TabsContent value="hosts" className="space-y-4 pt-4">
            <div className="flex flex-wrap gap-2" data-testid="quick-filters">
              {QUICK.map((q) => (
                <button
                  key={q.key}
                  type="button"
                  data-testid={`quick-${q.key}`}
                  onClick={() => setQuick(q.key)}
                  className={`rounded-md border px-2.5 py-1 text-xs transition-colors ${
                    quick === q.key
                      ? "border-mesh-primary/60 bg-mesh-primary/10 text-white"
                      : "border-mesh-border-strong text-mesh-text-dim hover:text-white"
                  }`}
                >
                  {q.label} <span className="tabular-nums text-mesh-text-mute">{counts[q.key]}</span>
                </button>
              ))}
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <div className="relative min-w-[16rem] flex-1">
                <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
                <Input
                  ref={searchRef}
                  placeholder="Filter by domain or upstream..."
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  className="pl-10"
                  aria-label="Search hosts"
                />
              </div>
              <FilterSelect id="filter-served" value={servedFilter} onChange={setServedFilter} label="Served by"
                options={[["caddy", "Caddy"], ["npm", "NPM"], ["other", "Other"], ["unresolved", "No DNS"]]} />
              <FilterSelect id="filter-health" value={healthFilter} onChange={setHealthFilter} label="Health"
                options={[["up", "Up"], ["down", "Down"], ["unknown", "Unknown"]]} />
              <FilterSelect id="filter-cert" value={certFilter} onChange={setCertFilter} label="Certificate"
                options={[["ok", "Valid"], ["expiring", "Expiring"], ["expired", "Expired"], ["error", "Error"], ["none", "HTTP / none"]]} />
              <FilterSelect id="filter-source" value={sourceFilter} onChange={setSourceFilter} label="Source"
                options={[["manual", "Manual"], ["npm-import", "NPM import"]]} />
              {allTags.length > 0 && (
                <FilterSelect id="filter-tag" value={tagFilter} onChange={setTagFilter} label="Tag"
                  options={allTags.map((t) => [t, t])} />
              )}
              <Select value={sort} onValueChange={(v) => setSort(v as SortKey)}>
                <SelectTrigger id="sort-hosts" className="h-9 w-40" aria-label="Sort">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="domain">Sort: domain</SelectItem>
                  <SelectItem value="upstream">Sort: upstream</SelectItem>
                  <SelectItem value="latency">Sort: latency</SelectItem>
                  <SelectItem value="cert">Sort: cert expiry</SelectItem>
                  <SelectItem value="updated">Sort: last change</SelectItem>
                </SelectContent>
              </Select>
              <Button variant="ghost" size="sm" onClick={handleRefreshHealth} disabled={refreshing} title="Re-check every upstream now">
                <Activity className={`mr-1.5 h-3.5 w-3.5 ${refreshing ? "animate-pulse" : ""}`} />
                Re-check all
              </Button>
            </div>

            {selected.size > 0 && (
              <div className="mesh-card-2 flex flex-wrap items-center gap-2 rounded-md px-3 py-2" data-testid="bulk-bar">
                <span className="text-xs text-mesh-text">{selected.size} selected</span>
                <Button size="sm" variant="outline" onClick={() => handleBulk("enable")}>Enable</Button>
                <Button size="sm" variant="outline" onClick={() => handleBulk("disable")}>Disable</Button>
                <Button size="sm" variant="outline" onClick={() => hosts?.filter((h) => selected.has(h.id)).forEach(handleCheck)}>
                  Check
                </Button>
                <Button size="sm" variant="outline" className="text-[#fb7185]"
                  onClick={() => setPendingDelete(hosts?.filter((h) => selected.has(h.id)) ?? [])}>
                  Delete
                </Button>
                <Button size="sm" variant="ghost" onClick={() => setSelected(new Set())}>Clear</Button>
              </div>
            )}

            <Card>
              <CardContent className="p-0">
                <Table>
                  <TableHeader>
                    <TableRow className="border-mesh-border-strong hover:bg-transparent">
                      <TableHead className="w-8">
                        <input
                          type="checkbox"
                          aria-label="Select all"
                          checked={allSelected}
                          onChange={() => setSelected(allSelected ? new Set() : new Set(visibleIds))}
                        />
                      </TableHead>
                      <TableHead className="text-mesh-text-dim">Domain</TableHead>
                      <TableHead className="text-mesh-text-dim">Upstream</TableHead>
                      <TableHead className="text-mesh-text-dim">Health</TableHead>
                      <TableHead className="text-mesh-text-dim">TLS</TableHead>
                      <TableHead className="text-mesh-text-dim">Served by</TableHead>
                      <TableHead className="text-mesh-text-dim">Status</TableHead>
                      <TableHead className="text-right text-mesh-text-dim">Actions</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {filtered === null ? (
                      Array.from({ length: 4 }).map((_, i) => (
                        <TableRow key={i} className="border-mesh-border-strong">
                          {Array.from({ length: 8 }).map((__, j) => (
                            <TableCell key={j}>
                              <Skeleton className="h-4 w-20 bg-mesh-surface-1" />
                            </TableCell>
                          ))}
                        </TableRow>
                      ))
                    ) : filtered.length === 0 ? (
                      <TableRow className="border-mesh-border-strong hover:bg-transparent">
                        <TableCell colSpan={8} className="py-12 text-center">
                          {hosts && hosts.length > 0 ? (
                            <span className="text-mesh-text-mute">No hosts match your filter.</span>
                          ) : (
                            <EmptyState
                              icon={Globe}
                              title="No proxy hosts configured yet"
                              description="Add a host or import everything from Nginx Proxy Manager."
                            />
                          )}
                        </TableCell>
                      </TableRow>
                    ) : (
                      filtered.map((host) => {
                        const o = ov.get(host.id);
                        return (
                          <TableRow key={host.id} data-testid="host-row" className="border-mesh-border-strong hover:bg-mesh-surface-2/55">
                            <TableCell>
                              <input
                                type="checkbox"
                                aria-label={`Select ${host.domain}`}
                                checked={selected.has(host.id)}
                                onChange={() => toggleSelect(host.id)}
                              />
                            </TableCell>
                            <TableCell className="max-w-[22rem] font-medium text-white">
                              <a
                                href={`https://${host.domain}`}
                                target="_blank"
                                rel="noopener noreferrer"
                                className="text-mesh-primary hover:underline"
                              >
                                {host.domain}
                              </a>
                              <div className="mt-0.5">
                                <HostBadges host={host} />
                              </div>
                            </TableCell>
                            <TableCell className="text-xs text-mesh-text-dim">
                              {host.kind === "redirect"
                                ? `→ ${host.redirect_to}`
                                : `${host.forward_scheme}://${host.forward_host}:${host.forward_port}`}
                            </TableCell>
                            <TableCell>
                              {host.kind === "redirect" ? (
                                <span className="text-xs text-mesh-text-mute">—</span>
                              ) : (
                                <HealthCell health={o?.health} />
                              )}
                            </TableCell>
                            <TableCell>
                              <CertCell o={o} host={host} />
                            </TableCell>
                            <TableCell>
                              <ServedByCell o={o} host={host} />
                            </TableCell>
                            <TableCell>
                              <Switch checked={host.enabled} onCheckedChange={() => handleToggle(host)} aria-label={`Enable ${host.domain}`} />
                            </TableCell>
                            <TableCell className="text-right">
                              <div className="flex justify-end gap-1">
                                <Button variant="ghost" size="sm" title="Edit" aria-label={`Edit ${host.domain}`}
                                  className="h-8 w-8 p-0 text-mesh-text-dim hover:text-white"
                                  onClick={() => router.push(`/caddy/host/?id=${host.id}`)}>
                                  <Pencil className="h-3.5 w-3.5" />
                                </Button>
                                <Button variant="ghost" size="sm" title="Check upstream and Caddy path" aria-label={`Check ${host.domain}`}
                                  className="h-8 w-8 p-0 text-mesh-text-dim hover:text-white"
                                  disabled={checking.has(host.id)} onClick={() => handleCheck(host)}>
                                  {checking.has(host.id) ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Stethoscope className="h-3.5 w-3.5" />}
                                </Button>
                                <Button variant="ghost" size="sm" title="Clone" aria-label={`Clone ${host.domain}`}
                                  className="h-8 w-8 p-0 text-mesh-text-dim hover:text-white"
                                  onClick={() => router.push(`/caddy/host/?clone=${host.id}`)}>
                                  <Copy className="h-3.5 w-3.5" />
                                </Button>
                                <Button variant="ghost" size="sm" title="Delete" aria-label={`Delete ${host.domain}`}
                                  className="h-8 w-8 p-0 text-mesh-text-dim hover:text-[#fb7185]"
                                  onClick={() => setPendingDelete([host])}>
                                  <Trash2 className="h-3.5 w-3.5" />
                                </Button>
                              </div>
                            </TableCell>
                          </TableRow>
                        );
                      })
                    )}
                  </TableBody>
                </Table>
              </CardContent>
            </Card>
          </TabsContent>

          <TabsContent value="access" className="pt-4">
            <AccessListsPanel />
          </TabsContent>

          <TabsContent value="settings" className="pt-4">
            <CaddySettingsCard onSaved={refreshStatus} />
          </TabsContent>
        </Tabs>

        <NpmImportDialog open={showImport} onOpenChange={setShowImport} onImported={load} />
        <CaddyPlanDialog open={showPlan} onOpenChange={setShowPlan} onPushed={load} />

        <AlertDialog open={pendingDelete !== null} onOpenChange={(open) => !open && setPendingDelete(null)}>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle className="text-white">Delete Proxy Host</AlertDialogTitle>
              <AlertDialogDescription>
                {pendingDelete?.length === 1 ? (
                  <>
                    Are you sure you want to delete{" "}
                    <span className="font-medium text-white">{pendingDelete[0].domain}</span>?
                  </>
                ) : (
                  <>Delete {pendingDelete?.length} hosts?</>
                )}{" "}
                The definition stays in the change history and can be restored.
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>Cancel</AlertDialogCancel>
              <AlertDialogAction onClick={handleDelete} className="bg-[#fb7185] text-white hover:bg-[#fb7185]">
                Delete
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </div>
    </PageTransition>
  );
}

function FilterSelect({
  id,
  value,
  onChange,
  label,
  options,
}: {
  id: string;
  value: string;
  onChange: (v: string) => void;
  label: string;
  options: string[][];
}) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger id={id} className="h-9 w-40" aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ANY}>{label}: any</SelectItem>
        {options.map(([v, l]) => (
          <SelectItem key={v} value={v}>
            {label}: {l}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
