"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { Activity, ExternalLink, Info, MoreHorizontal, Plus, Search } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { EmptyState } from "@/components/EmptyState";
import { CaddyPlanDialog } from "@/components/caddy/CaddyPlanDialog";
import { NpmImportDialog } from "@/components/caddy/NpmImportDialog";
import { HostBadges } from "@/components/caddy/HostCells";
import { ApplyChangeDialog, useChange } from "@/components/changes";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { ModuleStateCard } from "@/components/ingress/ModuleStateCard";
import { moduleRoute } from "@/modules/registry";
import {
  VERDICT_LABEL,
  formatDay,
  isPrivateName,
  laneVerdict,
  tlsSubject,
  upstreamDown,
  upstreamUrl,
  zoneOf,
  type Verdict,
} from "@/components/ingress/hostState";
import {
  fetchCaddyAccessLists,
  fetchCaddyOverview,
  fetchCaddyProxyHosts,
  refreshCaddyHealth,
} from "@/lib/api";
import {
  fetchIngressState,
  planIngressChange,
  type ChangePlan,
  type IngressOp,
  type IngressState,
} from "@/lib/changes";
import type { CaddyAccessList, CaddyOverview, CaddyOverviewHost, CaddyProxyHost } from "@/lib/types";
import { cn } from "@/lib/utils";

type Chip = "all" | "ready" | "broken" | "fail" | "disabled" | "review";
const ANY = "any";

const CHIPS: { key: Chip; label: string }[] = [
  { key: "all", label: "All" },
  { key: "ready", label: "Ready for Caddy" },
  { key: "broken", label: "Broken on NPM too" },
  { key: "fail", label: "FAIL" },
  { key: "disabled", label: "Disabled" },
  { key: "review", label: "Review" },
];

const VERDICT_TONE: Record<Verdict, string> = {
  pass: "bg-status-online/15 text-status-online",
  fail: "bg-status-warning/15 text-status-warning",
  broken: "bg-status-offline/15 text-status-offline",
  disabled: "bg-mesh-surface-3 text-mesh-text-mute",
  unchecked: "bg-mesh-surface-3 text-mesh-text-dim",
};

function isTyping(e: KeyboardEvent) {
  const t = e.target as HTMLElement | null;
  return !!t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT" || t.isContentEditable);
}

function matchesChip(chip: Chip, h: CaddyProxyHost, o: CaddyOverviewHost | undefined): boolean {
  switch (chip) {
    case "all":
      return true;
    case "ready":
      return laneVerdict(h, o) === "pass";
    case "broken":
      return h.enabled && upstreamDown(h, o);
    case "fail":
      return laneVerdict(h, o) === "fail";
    case "disabled":
      return !h.enabled;
    case "review":
      return h.needs_review;
  }
}

function Select({
  id,
  label,
  value,
  onChange,
  options,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (v: string) => void;
  options: [string, string][];
}) {
  return (
    <select
      id={id}
      aria-label={label}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className="h-9 min-w-0 rounded-md border border-mesh-border-strong bg-mesh-bg px-3 text-sm text-mesh-text focus:border-mesh-accent focus:outline-none"
    >
      {options.map(([v, l]) => (
        <option key={v} value={v}>
          {l}
        </option>
      ))}
    </select>
  );
}

function HealthCell({ h, o }: { h: CaddyProxyHost; o: CaddyOverviewHost | undefined }) {
  if (!h.enabled) {
    return (
      <div data-testid="health-cell" data-state="disabled">
        <span className="inline-flex items-center gap-1.5 text-sm text-mesh-text-dim">
          <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-mesh-text-mute" />
          disabled
        </span>
        <div className="font-mono text-[11px] text-mesh-text-mute">disabled in Panoptikon</div>
      </div>
    );
  }
  if (h.kind === "redirect") {
    return (
      <div data-testid="health-cell" data-state="redirect">
        <span className="inline-flex items-center gap-1.5 text-sm text-mesh-text">
          <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-status-online" />
          {h.redirect_code}
        </span>
        <div className="truncate font-mono text-[11px] text-mesh-text-mute">→ {h.redirect_to}</div>
      </div>
    );
  }
  const up = o?.last_check?.upstream ?? o?.health;
  if (!up) {
    return (
      <span data-testid="health-cell" data-state="unknown" className="text-sm text-mesh-text-mute">
        not checked
      </span>
    );
  }
  const http = o?.last_check?.upstream_http;
  return (
    <div data-testid="health-cell" data-state={up.reachable ? "up" : "down"} title={up.error ?? `checked ${up.checked_at}`}>
      <span className="inline-flex items-center gap-1.5 text-sm text-mesh-text">
        <span aria-hidden className={cn("h-1.5 w-1.5 rounded-full", up.reachable ? "bg-status-online" : "bg-status-offline")} />
        {up.reachable ? (http?.status ? String(http.status) : "up") : "upstream down"}
      </span>
      <div className="font-mono text-[11px] text-mesh-text-mute">
        {up.reachable ? `${up.latency_ms ?? 0} ms` : (up.error ?? "no connection").slice(0, 40)}
      </div>
    </div>
  );
}

function LaneCell({ h, o }: { h: CaddyProxyHost; o: CaddyOverviewHost | undefined }) {
  const v = laneVerdict(h, o);
  return (
    <div data-testid="lane-cell" data-verdict={v}>
      <span className={cn("inline-block rounded px-1.5 py-0.5 font-mono text-[11px] font-semibold", VERDICT_TONE[v])}>
        {VERDICT_LABEL[v]}
      </span>
      {o?.lane_name && <div className="mt-0.5 break-all font-mono text-[11px] text-mesh-text-mute">{o.lane_name}</div>}
    </div>
  );
}

function TlsCell({ h, o, loadedAt }: { h: CaddyProxyHost; o: CaddyOverviewHost | undefined; loadedAt: number }) {
  if (!h.tls_enabled) {
    return (
      <div data-testid="tls-cell" data-state="http">
        <div className="text-sm text-mesh-text">HTTP</div>
        <div className="font-mono text-[11px] text-mesh-text-mute">{isPrivateName(h.domain) ? "private TLD" : "no TLS"}</div>
      </div>
    );
  }
  const cert = o?.cert;
  const tone =
    cert?.status === "ok" ? "text-mesh-text-mute" : cert?.status === "expiring" ? "text-status-warning" : "text-status-offline";
  const expiry =
    cert?.days_remaining !== null && cert?.days_remaining !== undefined
      ? formatDay(new Date(loadedAt + cert.days_remaining * 86_400_000).toISOString())
      : null;
  return (
    <div data-testid="tls-cell" data-state={cert?.status ?? "unprobed"}>
      <div className="font-mono text-sm text-mesh-text">{tlsSubject(h.domain)}</div>
      <div className={cn("font-mono text-[11px]", cert ? tone : "text-mesh-text-mute")} title={cert?.error ?? cert?.issuer ?? ""}>
        {cert
          ? cert.status === "error"
            ? "probe error"
            : `${cert.via === "dns" ? "live" : "Caddy"} until ${expiry} · ${cert.days_remaining}d`
          : "not probed yet"}
      </div>
    </div>
  );
}

function ServedByCell({ o }: { o: CaddyOverviewHost | undefined }) {
  const s = o?.served_by?.state;
  const label = s === "caddy" ? "Caddy" : s === "npm" ? "NPM" : s === "other" ? "other" : s === "unresolved" ? "no DNS" : "—";
  return (
    <span
      data-testid="served-cell"
      data-state={s ?? "unknown"}
      title={o?.served_by?.ips.join(", ")}
      className={cn(
        "inline-block rounded border px-1.5 py-0.5 font-mono text-[11px]",
        s === "caddy" ? "border-status-online/40 text-status-online" : "border-mesh-border-strong text-mesh-text-dim",
      )}
    >
      {label}
    </span>
  );
}

export default function IngressHostsPage() {
  const router = useRouter();
  const { pending, revision } = useChange();
  const write = useWriteAccess("Ingress");
  const canWrite = write.allowed;
  const denied = write.reason ?? undefined;
  const [hosts, setHosts] = useState<CaddyProxyHost[] | null>(null);
  const [overview, setOverview] = useState<CaddyOverview | null>(null);
  const [state, setState] = useState<IngressState | null>(null);
  const [acls, setAcls] = useState<CaddyAccessList[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loadedAt, setLoadedAt] = useState(0);
  const [search, setSearch] = useState("");
  const [chip, setChip] = useState<Chip>("all");
  const [zone, setZone] = useState(ANY);
  const [served, setServed] = useState(ANY);
  const [tlsAccess, setTlsAccess] = useState(ANY);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [refreshing, setRefreshing] = useState(false);
  const [showPlan, setShowPlan] = useState(false);
  const [showImport, setShowImport] = useState(false);
  const [apply, setApply] = useState<{ op: IngressOp; plan: ChangePlan } | null>(null);
  const [planning, setPlanning] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);

  const load = useCallback(async () => {
    try {
      const [h, o, l] = await Promise.all([fetchCaddyProxyHosts(), fetchCaddyOverview(), fetchCaddyAccessLists().catch(() => [])]);
      setHosts(h);
      setOverview(o);
      setAcls(l);
      setLoadedAt(Date.now());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setHosts((prev) => prev ?? []);
    }
    fetchIngressState().then(setState).catch(() => {});
  }, []);

  // Reload on every change transition (apply, confirm, rollback, timer).
  useEffect(() => {
    load();
  }, [load, revision]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (isTyping(e) || e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key === "/") {
        e.preventDefault();
        searchRef.current?.focus();
      } else if (e.key === "n" && canWrite) {
        e.preventDefault();
        router.push(`${moduleRoute("caddy-add-host")}/`);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [router, canWrite]);

  const byId = useMemo(() => new Map((overview?.hosts ?? []).map((o) => [o.id, o])), [overview]);
  const aclName = useMemo(() => new Map(acls.map((a) => [a.id, a.name])), [acls]);
  const pendingIds = useMemo(
    () => new Set(pending?.module === "ingress" ? pending.host_ids : []),
    [pending],
  );

  const zones = useMemo(
    () => Array.from(new Set((hosts ?? []).map((h) => zoneOf(h.domain)))).sort(),
    [hosts],
  );

  const counts = useMemo(() => {
    const c: Record<Chip, number> = { all: 0, ready: 0, broken: 0, fail: 0, disabled: 0, review: 0 };
    for (const h of hosts ?? []) for (const k of CHIPS) if (matchesChip(k.key, h, byId.get(h.id))) c[k.key] += 1;
    return c;
  }, [hosts, byId]);

  const deadHosts = useMemo(
    () => (hosts ?? []).filter((h) => h.enabled && upstreamDown(h, byId.get(h.id))),
    [hosts, byId],
  );

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase().replace(/^#/, "");
    return (hosts ?? []).filter((h) => {
      const o = byId.get(h.id);
      if (!matchesChip(chip, h, o)) return false;
      if (zone !== ANY && zoneOf(h.domain) !== zone) return false;
      if (served !== ANY && (o?.served_by?.state ?? "unknown") !== served) return false;
      if (tlsAccess === "tls" && !h.tls_enabled) return false;
      if (tlsAccess === "http" && h.tls_enabled) return false;
      if (tlsAccess === "expiring" && !(o?.cert && o.cert.status !== "ok")) return false;
      if (tlsAccess === "acl" && !h.access_list_id) return false;
      if (tlsAccess === "public" && h.access_list_id) return false;
      if (!q) return true;
      return [h.domain, ...h.aliases, upstreamUrl(h), h.forward_host, String(h.npm_id ?? ""), ...h.tags, o?.lane_name ?? ""]
        .some((s) => s.toLowerCase().includes(q));
    });
  }, [hosts, byId, chip, zone, served, tlsAccess, search]);

  const visibleSelected = filtered.filter((h) => selected.has(h.id));
  const allVisibleSelected = filtered.length > 0 && visibleSelected.length === filtered.length;

  const toggleOne = (id: string) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const planChange = async (op: IngressOp) => {
    setPlanning(true);
    try {
      const plan = await planIngressChange(op);
      if (plan.fields.length === 0) {
        toast.info("Nothing to change: the selected hosts are already in that state.");
        return;
      }
      setApply({ op, plan });
    } catch (e) {
      toast.error((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    } finally {
      setPlanning(false);
    }
  };

  const bulk = (kind: "enable" | "disable" | "delete", ids: string[]) =>
    planChange(kind === "delete" ? { op: "delete", ids } : { op: "toggle", ids, enabled: kind === "enable" });

  const refreshHealth = async () => {
    setRefreshing(true);
    try {
      await refreshCaddyHealth();
      await load();
      toast.success("Upstreams re-checked");
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Re-check failed");
    } finally {
      setRefreshing(false);
    }
  };

  const proxyCount = (hosts ?? []).filter((h) => h.kind === "proxy").length;
  const redirectCount = (hosts ?? []).filter((h) => h.kind === "redirect").length;
  const enabledCount = (hosts ?? []).filter((h) => h.enabled).length;
  const readyCount = counts.ready;

  return (
    <div className="space-y-4" data-testid="ingress-hosts">
      <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
        <div className="min-w-0">
          <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">
            Ingress · reverse proxy
          </div>
          <h1 className="t-h1 mt-1 text-mesh-text">Hosts</h1>
          <p className="mt-1 text-sm text-mesh-text-dim" data-testid="hosts-subtitle">
            {hosts === null ? (
              <Skeleton className="h-4 w-96" />
            ) : (
              <>
                {hosts.length} hosts ({proxyCount} proxy, {redirectCount} redirect).{" "}
                {overview?.npm_ip ? `LAN is served by NPM ${overview.npm_ip}; ` : ""}
                Caddy{overview?.caddy_ip ? ` ${overview.caddy_ip}` : ""} is ready for {readyCount} of {enabledCount} enabled.
              </>
            )}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" aria-label="More actions">
                <MoreHorizontal className="h-4 w-4" />
                More
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem disabled={!canWrite} onSelect={() => setShowPlan(true)}>Plan &amp; sync to Caddy…</DropdownMenuItem>
              <DropdownMenuItem disabled={!canWrite} onSelect={refreshHealth}>Re-check all upstreams</DropdownMenuItem>
              <DropdownMenuItem disabled={!canWrite} onSelect={() => setShowImport(true)}>Import from NPM…</DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuItem onSelect={() => router.push("/caddy/access-lists/")}>Access lists</DropdownMenuItem>
              <DropdownMenuItem onSelect={() => router.push("/settings/caddy/")}>Caddy settings</DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
          {canWrite ? (
            <Button asChild>
              <Link href={`${moduleRoute("caddy-add-host")}/`} title="New host (n)">
                <Plus className="h-4 w-4" />
                Add host
              </Link>
            </Button>
          ) : (
            <Button disabled title={denied}>
              <Plus className="h-4 w-4" />
              Add host
            </Button>
          )}
        </div>
      </div>

      <div className={cn("grid gap-4", deadHosts.length > 0 && "xl:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]")}>
        <ModuleStateCard state={state} />
        {deadHosts.length > 0 && (
          <section
            data-testid="dead-hosts-callout"
            className="rounded-lg border border-status-warning/50 bg-status-warning/10 p-4"
          >
            <div className="flex gap-2.5">
              <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-text" />
              <div className="min-w-0 text-sm text-mesh-text">
                <p className="font-semibold">
                  {deadHosts.length} host{deadHosts.length === 1 ? "" : "s"} answer neither through NPM nor through Caddy.
                </p>
                <p className="mt-0.5 text-mesh-text-dim">
                  Their upstream does not accept connections, so both proxies return an error.
                </p>
                <div className="mt-3 flex flex-wrap gap-2">
                  <Button size="sm" variant="outline" onClick={() => setChip("broken")}>
                    Show {deadHosts.length}
                  </Button>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={!canWrite || planning || pending !== null} title={denied}
                    onClick={() => bulk("disable", deadHosts.map((h) => h.id))}
                  >
                    Disable all {deadHosts.length}…
                  </Button>
                </div>
              </div>
            </div>
          </section>
        )}
      </div>

      <section className="mesh-card rounded-lg">
        <div className="grid gap-2 border-b border-mesh-border p-3 md:grid-cols-[minmax(0,2fr)_repeat(3,minmax(0,1fr))]">
          <label className="relative block">
            <Search aria-hidden className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
            <input
              ref={searchRef}
              type="search"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Domain, upstream, #id… ( / )"
              aria-label="Search hosts"
              className="h-9 w-full rounded-md border border-mesh-border-strong bg-mesh-bg pl-9 pr-3 text-sm text-mesh-text placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none"
            />
          </label>
          <Select
            id="filter-zone"
            label="Zone"
            value={zone}
            onChange={setZone}
            options={[[ANY, "All zones"], ...zones.map((z): [string, string] => [z, z])]}
          />
          <Select
            id="filter-served"
            label="Served by"
            value={served}
            onChange={setServed}
            options={[
              [ANY, "Served by: any"],
              ["npm", "Served by: NPM"],
              ["caddy", "Served by: Caddy"],
              ["other", "Served by: other"],
              ["unresolved", "Served by: no DNS"],
              ["unknown", "Served by: not checked"],
            ]}
          />
          <Select
            id="filter-tls"
            label="TLS and access"
            value={tlsAccess}
            onChange={setTlsAccess}
            options={[
              [ANY, "TLS & access: any"],
              ["tls", "TLS on"],
              ["http", "HTTP only"],
              ["expiring", "Certificate issue"],
              ["acl", "Access list"],
              ["public", "Public"],
            ]}
          />
        </div>
        <div className="flex flex-wrap items-center gap-2 border-b border-mesh-border px-3 py-2.5">
          {CHIPS.map((c) => (
            <button
              key={c.key}
              type="button"
              data-testid={`chip-${c.key}`}
              aria-pressed={chip === c.key}
              onClick={() => setChip(c.key)}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[13px] transition-colors",
                chip === c.key
                  ? "border-mesh-accent bg-mesh-primary-soft text-mesh-text"
                  : "border-mesh-border-strong text-mesh-text-dim hover:border-mesh-accent/60",
              )}
            >
              {c.label}
              <b className="font-mono text-[11px]">{counts[c.key]}</b>
            </button>
          ))}
          <span className="ml-auto text-[13px] text-mesh-text-mute" data-testid="shown-count">
            {filtered.length} of {hosts?.length ?? 0} shown
          </span>
        </div>

        {selected.size > 0 && (
          <div data-testid="bulk-bar" className="flex flex-wrap items-center gap-2 border-b border-mesh-border bg-mesh-surface-2/60 px-3 py-2">
            <span className="text-sm text-mesh-text">{selected.size} selected</span>
            <Button size="sm" variant="outline" disabled={!canWrite || planning || pending !== null} title={denied} onClick={() => bulk("enable", [...selected])}>
              Enable
            </Button>
            <Button size="sm" variant="outline" disabled={!canWrite || planning || pending !== null} title={denied} onClick={() => bulk("disable", [...selected])}>
              Disable
            </Button>
            <Button
              size="sm"
              variant="outline"
              className="text-status-offline"
              disabled={!canWrite || planning || pending !== null} title={denied}
              onClick={() => bulk("delete", [...selected])}
            >
              Delete
            </Button>
            <Button size="sm" variant="ghost" onClick={() => setSelected(new Set())}>
              Clear
            </Button>
            {pending && <span className="text-xs text-status-warning">A change is pending: confirm or roll it back first.</span>}
          </div>
        )}

        {error && (
          <p role="alert" className="border-b border-mesh-border px-4 py-2 text-sm text-status-offline">
            {error}
          </p>
        )}

        <div className="overflow-x-auto">
          <table className="w-full min-w-[980px] text-left" data-testid="hosts-table">
            <thead>
              <tr className="border-b border-mesh-border font-mono text-[10px] uppercase tracking-[0.14em] text-mesh-text-mute">
                <th className="w-10 px-3 py-3">
                  <input
                    type="checkbox"
                    aria-label="Select all shown"
                    checked={allVisibleSelected}
                    onChange={() =>
                      setSelected((prev) => {
                        const next = new Set(prev);
                        if (allVisibleSelected) filtered.forEach((h) => next.delete(h.id));
                        else filtered.forEach((h) => next.add(h.id));
                        return next;
                      })
                    }
                    className="h-4 w-4 accent-[color:var(--accent-cyan)]"
                  />
                </th>
                <th className="px-3 py-3 font-semibold">Domain</th>
                <th className="px-3 py-3 font-semibold">Upstream</th>
                <th className="px-3 py-3 font-semibold">Health</th>
                <th className="px-3 py-3 font-semibold">Lane</th>
                <th className="px-3 py-3 font-semibold">TLS</th>
                <th className="px-3 py-3 font-semibold">Access</th>
                <th className="px-3 py-3 font-semibold">Served by</th>
              </tr>
            </thead>
            <tbody>
              {hosts === null &&
                Array.from({ length: 6 }).map((_, i) => (
                  <tr key={i} className="border-b border-mesh-border">
                    <td colSpan={8} className="px-3 py-3">
                      <Skeleton className="h-8 w-full" />
                    </td>
                  </tr>
                ))}
              {filtered.map((h) => {
                const o = byId.get(h.id);
                const isPending = pendingIds.has(h.id);
                return (
                  <tr
                    key={h.id}
                    data-testid="host-row"
                    data-host-id={h.id}
                    data-enabled={h.enabled}
                    onClick={(e) => {
                      if ((e.target as HTMLElement).closest("a,button,input,label")) return;
                      router.push(`/caddy/host/?id=${encodeURIComponent(h.id)}`);
                    }}
                    className={cn(
                      "cursor-pointer border-b border-mesh-border align-top transition-colors hover:bg-mesh-surface-2/50",
                      selected.has(h.id) && "bg-mesh-primary-soft",
                      !h.enabled && "opacity-80",
                    )}
                  >
                    <td className="px-3 py-3">
                      <input
                        type="checkbox"
                        aria-label={`Select ${h.domain}`}
                        checked={selected.has(h.id)}
                        onChange={() => toggleOne(h.id)}
                        className="mt-1 h-4 w-4 accent-[color:var(--accent-cyan)]"
                      />
                    </td>
                    <td className="px-3 py-3">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <Link
                          href={`/caddy/host/?id=${encodeURIComponent(h.id)}`}
                          className="font-mono text-sm font-semibold text-mesh-text hover:text-mesh-accent"
                          data-testid="host-link"
                        >
                          {h.domain}
                        </Link>
                        <a
                          href={`${h.tls_enabled ? "https" : "http"}://${h.domain}`}
                          target="_blank"
                          rel="noopener noreferrer"
                          aria-label={`Open ${h.domain}`}
                          title={`Open ${h.domain} in a new tab`}
                          className="text-mesh-text-mute hover:text-mesh-accent"
                        >
                          <ExternalLink className="h-3.5 w-3.5" />
                        </a>
                        {isPending && (
                          <span
                            data-testid="row-pending"
                            className="rounded bg-status-warning/15 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-status-warning"
                          >
                            awaiting confirm
                          </span>
                        )}
                      </div>
                      <div className="mt-0.5 font-mono text-[11px] text-mesh-text-mute">
                        {h.npm_id ? `#${h.npm_id}` : h.source === "manual" ? "manual" : h.source}
                        {h.aliases.length > 0 && ` · ${h.aliases.slice(0, 2).join(", ")}${h.aliases.length > 2 ? " …" : ""}`}
                      </div>
                      <div className="mt-1">
                        <HostBadges host={h} />
                      </div>
                    </td>
                    <td className="px-3 py-3 font-mono text-[13px] text-mesh-text">
                      <span className="break-all">{upstreamUrl(h)}</span>
                    </td>
                    <td className="px-3 py-3">
                      <HealthCell h={h} o={o} />
                    </td>
                    <td className="px-3 py-3">
                      <LaneCell h={h} o={o} />
                    </td>
                    <td className="px-3 py-3">
                      <TlsCell h={h} o={o} loadedAt={loadedAt} />
                    </td>
                    <td className="px-3 py-3 text-sm text-mesh-text" data-testid="access-cell">
                      {h.access_list_id ? (aclName.get(h.access_list_id) ?? "access list") : "public"}
                    </td>
                    <td className="px-3 py-3">
                      <ServedByCell o={o} />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        {hosts !== null && hosts.length === 0 && !error && (
          <EmptyState
            icon={Activity}
            title="No hosts yet"
            description="Add a host or import the proxy hosts from NPM."
          />
        )}
        {hosts !== null && hosts.length > 0 && filtered.length === 0 && (
          <p className="px-4 py-6 text-center text-sm text-mesh-text-mute">No host matches these filters.</p>
        )}
      </section>

      <div className="flex justify-end">
        <Button variant="ghost" size="sm" onClick={refreshHealth} disabled={!canWrite || refreshing} title={denied}>
          <Activity className={cn("h-3.5 w-3.5", refreshing && "animate-pulse")} />
          Re-check all upstreams
        </Button>
      </div>

      <ApplyChangeDialog
        open={apply !== null}
        onOpenChange={(o) => !o && setApply(null)}
        plan={apply?.plan ?? null}
        request={apply?.op ?? null}
        subtitle={apply ? `${apply.plan.fields.length} host${apply.plan.fields.length === 1 ? "" : "s"} · ${apply.plan.summary}` : undefined}
        onApplied={() => setSelected(new Set())}
      />
      <NpmImportDialog open={showImport} onOpenChange={setShowImport} onImported={load} />
      <CaddyPlanDialog open={showPlan} onOpenChange={setShowPlan} onPushed={load} />
    </div>
  );
}
