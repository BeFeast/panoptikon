"use client";

import { Suspense, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { Box, Plus, Search } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import { Badge, GatewayNotice, PageHead, SeenCell, SourceBadges, Tags, cx, deviceHref } from "@/components/catalog/Bits";
import { addCatalogTag, ensureDevice, patchCatalogFields } from "@/components/catalog/actions";
import { useCatalog } from "@/components/catalog/useCatalog";
import s from "@/components/catalog/catalog.module.css";
import {
  FILTER_LABELS,
  SOURCE_LABELS,
  catalogOwners,
  catalogTags,
  filterCatalog,
  matchesFilter,
  type CatalogDevice,
  type CatalogFilter,
  type CatalogSource,
} from "@/lib/catalog";

interface BulkResult {
  key: string;
  name: string;
  error: string | null;
}

const FILTERS = Object.keys(FILTER_LABELS) as CatalogFilter[];

// A Gateway-only row gains a Controller ID when its first write creates a record.
const selectionKey = (d: CatalogDevice) => d.mac ? `mac:${d.mac}` : d.key;

export default function DevicesCatalogPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <DevicesCatalog />
    </Suspense>
  );
}

function DevicesCatalog() {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const { catalog, loading, error, gateway, gatewayError, reload } = useCatalog();
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [bulkOwner, setBulkOwner] = useState("");
  const [bulkTag, setBulkTag] = useState("");
  const [saving, setSaving] = useState(false);
  const [bulkResults, setBulkResults] = useState<BulkResult[]>([]);

  // Filters live in state (fast consecutive edits never read a stale URL);
  // the URL mirrors them for shareable links and reloads.
  const [query, setQuery] = useState(() => ({
    q: params.get("q") ?? "",
    f: FILTERS.includes(params.get("f") as CatalogFilter) ? (params.get("f") as string) : "all",
    owner: params.get("owner") ?? "",
    tag: params.get("tag") ?? "",
    src: params.get("src") ?? "",
  }));
  const { q, owner, tag } = query;
  const filter = query.f as CatalogFilter;
  const source = query.src as CatalogSource | "";
  const setParam = (k: keyof typeof query, v: string) => setQuery((prev) => ({ ...prev, [k]: v }));
  const resetFilters = () => setQuery({ q: "", f: "all", owner: "", tag: "", src: "" });

  useEffect(() => {
    const next = new URLSearchParams();
    for (const [k, v] of Object.entries(query)) if (v && !(k === "f" && v === "all")) next.set(k, v);
    const qs = next.toString();
    if (qs !== window.location.search.replace(/^\?/, "")) router.replace(`${pathname}${qs ? `?${qs}` : ""}`, { scroll: false });
  }, [query, pathname, router]);

  const list = useMemo(() => filterCatalog(catalog, { q, filter, owner, tag, source }), [catalog, q, filter, owner, tag, source]);
  const counts = useMemo(() => Object.fromEntries(FILTERS.map((f) => [f, catalog.filter((d) => matchesFilter(d, f)).length])) as Record<CatalogFilter, number>, [catalog]);
  const owners = useMemo(() => catalogOwners(catalog), [catalog]);
  const tags = useMemo(() => catalogTags(catalog), [catalog]);
  const online = counts.online ?? 0;
  const res = catalog.filter((d) => d.reservation).length;
  const leases = catalog.filter((d) => d.lease).length;
  const dns = catalog.reduce((n, d) => n + d.dns.length, 0);

  const toggle = (key: string) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });

  async function bulk(write: (id: string) => Promise<void>) {
    const rows = catalog.filter((d) => selected.has(selectionKey(d)));
    if (!rows.length || saving) return;
    setSaving(true);
    setBulkResults([]);
    const results: BulkResult[] = [];
    try {
      for (const d of rows) {
        const key = selectionKey(d);
        try {
          await write(await ensureDevice(d));
          results.push({ key, name: d.name, error: null });
        } catch (e) {
          results.push({ key, name: d.name, error: e instanceof Error ? e.message : String(e) });
        }
      }
      setBulkResults(results);
      setSelected(new Set(results.filter((r) => r.error !== null).map((r) => r.key)));
      await reload();
    } finally {
      setSaving(false);
    }
  }

  return (
    <PageTransition>
      <div className={s.root} data-testid="catalog-devices">
        <PageHead
          eyebrow="Network · inventory"
          title="Devices"
          sub="One list from every source: Gateway reservations and leases, DNS names, the scanner and the mesh. Network fields are written to the Gateway; owner, tags and notes stay in the Controller."
          acts={
            <>
              <Link href="/network/services/" className={s.btn}>
                <Box size={14} /> Services
              </Link>
              <Link href="/network/devices/edit/" className={cx(s.btn, s.pri)} data-testid="add-device">
                <Plus size={14} /> Add device
              </Link>
            </>
          }
        />
        <GatewayNotice state={gateway} error={gatewayError} />

        <div className={s.kpis} data-testid="catalog-kpis">
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>Devices</div>
            <div className={s.kpiV}>
              {loading ? "–" : catalog.length} <small>/ {online} online</small>
            </div>
            <div className={s.kpiN}>merged from every source</div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>Gateway</div>
            <div className={s.kpiV}>
              {gateway === "ok" ? res : "–"} <small>res</small>
            </div>
            <div className={s.kpiN}>{gateway === "ok" ? `${leases} leases · ${dns} DNS names` : "not connected"}</div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>No owner</div>
            <div className={s.kpiV}>{loading ? "–" : counts.noowner}</div>
            <div className={s.kpiN}>
              <button type="button" className={cx(s.btn, s.sm)} onClick={() => setParam("f", "noowner")}>
                Show
              </button>
            </div>
          </div>
          <div className={cx(s.card, s.kpi)}>
            <div className={s.kpiL}>New / unknown</div>
            <div className={s.kpiV}>{loading ? "–" : counts.new}</div>
            <div className={s.kpiN}>
              <button type="button" className={cx(s.btn, s.sm)} onClick={() => setParam("f", "new")}>
                Review
              </button>
            </div>
          </div>
        </div>

        {error && !catalog.length ? (
          <ErrorState message={error} onRetry={() => void reload()} />
        ) : (
          <div className={s.card}>
            <div className={s.toolbar}>
              <label className={s.input} style={{ flex: "1 1 240px" }}>
                <Search size={14} />
                <input
                  aria-label="Search devices"
                  placeholder="Name, IP, MAC, owner, tag…"
                  value={q}
                  onChange={(e) => setParam("q", e.target.value)}
                  data-testid="catalog-search"
                />
              </label>
              <select aria-label="Owner" className={s.select} value={owner} onChange={(e) => setParam("owner", e.target.value)} data-testid="filter-owner">
                <option value="">Any owner</option>
                <option value="-">No owner</option>
                {owners.map((o) => (
                  <option key={o} value={o}>
                    {o}
                  </option>
                ))}
              </select>
              <select aria-label="Tag" className={s.select} value={tag} onChange={(e) => setParam("tag", e.target.value)} data-testid="filter-tag">
                <option value="">Any tag</option>
                {tags.map((t) => (
                  <option key={t} value={t}>
                    {t}
                  </option>
                ))}
              </select>
              <select aria-label="Source" className={s.select} value={source} onChange={(e) => setParam("src", e.target.value)} data-testid="filter-source">
                <option value="">Any source</option>
                {(Object.keys(SOURCE_LABELS) as CatalogSource[]).map((k) => (
                  <option key={k} value={k}>
                    {SOURCE_LABELS[k]}
                  </option>
                ))}
              </select>
              <span className={s.mute} style={{ fontSize: 12 }} data-testid="catalog-count">
                {list.length} of {catalog.length} shown
              </span>
            </div>
            <div className={s.toolbar} role="group" aria-label="Quick filters">
              {FILTERS.map((f) => (
                <button
                  key={f}
                  type="button"
                  className={cx(s.chip, filter === f && s.chipOn)}
                  aria-pressed={filter === f}
                  onClick={() => setParam("f", f)}
                  data-testid={`chip-${f}`}
                >
                  {FILTER_LABELS[f]} <b>{loading ? "–" : counts[f]}</b>
                </button>
              ))}
            </div>
            <div className={s.tableWrap}>
              <table className={s.t} data-testid="catalog-table">
                <thead>
                  <tr>
                    <th style={{ width: 28 }} />
                    <th>Device</th>
                    <th>IP</th>
                    <th className={s.hideSm}>MAC</th>
                    <th className={s.hideSm}>Sources</th>
                    <th>Owner</th>
                    <th className={s.hideSm}>Tags</th>
                    <th>Seen</th>
                  </tr>
                </thead>
                <tbody>
                  {loading ? (
                    Array.from({ length: 6 }, (_, i) => (
                      <tr key={i}>
                        <td colSpan={8}>
                          <Skeleton className="h-6 w-full" />
                        </td>
                      </tr>
                    ))
                  ) : list.length === 0 ? (
                    <tr>
                      <td colSpan={8}>
                        <div className={s.empty} data-testid="catalog-empty">
                          {catalog.length === 0 ? "No devices yet. The scanner adds them as it sees them, or add one by hand." : "Nothing matches."}{" "}
                          {catalog.length > 0 && (
                            <button type="button" className={cx(s.btn, s.sm)} onClick={resetFilters}>
                              Reset filters
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ) : (
                    list.map((d) => (
                      <tr
                        key={d.key}
                        className={cx(s.row, selected.has(selectionKey(d)) && s.rowSel)}
                        data-testid="catalog-row"
                        data-key={d.key}
                        onClick={() => router.push(deviceHref(d.key))}
                      >
                        <td onClick={(e) => e.stopPropagation()}>
                          <input
                            type="checkbox"
                            checked={selected.has(selectionKey(d))}
                            disabled={saving || (!d.deviceId && !d.mac)}
                            onChange={() => toggle(selectionKey(d))}
                            aria-label={`Select ${d.name}`}
                          />
                        </td>
                        <td>
                          <Link href={deviceHref(d.key)} className={s.name} style={{ color: "inherit", textDecoration: "none" }} onClick={(e) => e.stopPropagation()} data-testid="catalog-name">
                            {d.name}
                          </Link>{" "}
                          {!d.known && <Badge tone="b-warn">new</Badge>}
                          <div className={s.alias}>{(d.notes ?? d.vendor ?? (d.randomizedMac ? "private (randomized) MAC" : "")).slice(0, 70)}</div>
                        </td>
                        <td className={s.mono}>
                          {d.ip ?? "—"}
                          {d.ips.length > 1 && <div className={s.alias}>+{d.ips.length - 1} more</div>}
                          {d.ipConflicts.length > 0 && <Badge tone="b-warn">IP conflict</Badge>}
                        </td>
                        <td className={cx(s.mono, s.hideSm)}>{d.mac ?? "—"}</td>
                        <td className={s.hideSm}>
                          <SourceBadges d={d} />
                        </td>
                        <td data-testid="catalog-owner">{d.owner ?? <span className={s.mute}>—</span>}</td>
                        <td className={s.hideSm} data-testid="catalog-tags">
                          <Tags tags={d.tags} />
                        </td>
                        <td>
                          <SeenCell d={d} />
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </div>
        )}

        {bulkResults.length > 0 && (
          <section className={s.card} aria-label="Bulk action results" data-testid="catalog-bulk-results">
            <div className={s.hd}><h3>Bulk action results</h3></div>
            <div className={s.bd}>
              <ul>
                {bulkResults.map((result) => (
                  <li key={result.key}>
                    <b>{result.name}</b>{" "}
                    {result.error !== null ? <span className={s.err}>Failed. {result.error}</span> : "Saved"}
                  </li>
                ))}
              </ul>
            </div>
          </section>
        )}

        {selected.size > 0 && (
          <div className={s.bulk} data-testid="catalog-bulk">
            <b>{selected.size}</b> <span className={s.dim}>selected</span>
            <label className={s.input} style={{ width: 150 }}>
              <input aria-label="Owner for selected" placeholder="owner" list="catalog-owners" value={bulkOwner} onChange={(e) => setBulkOwner(e.target.value)} />
            </label>
            <datalist id="catalog-owners">
              {owners.map((o) => (
                <option key={o} value={o} />
              ))}
            </datalist>
            <button type="button" className={cx(s.btn, s.sm)} disabled={saving || !bulkOwner.trim()} onClick={() => void bulk((id) => patchCatalogFields(id, { owner: bulkOwner }))}>
              Set owner
            </button>
            <label className={s.input} style={{ width: 120 }}>
              <input aria-label="Tag for selected" placeholder="tag" value={bulkTag} onChange={(e) => setBulkTag(e.target.value)} />
            </label>
            <button
              type="button"
              className={cx(s.btn, s.sm)}
              disabled={saving || !bulkTag.trim()}
              onClick={() => void bulk((id) => addCatalogTag(id, bulkTag))}
            >
              Add tag
            </button>
            <button type="button" className={cx(s.btn, s.sm)} disabled={saving} onClick={() => void bulk((id) => patchCatalogFields(id, { known: true }))}>
              Mark known
            </button>
            <button type="button" className={cx(s.btn, s.sm)} disabled={saving} onClick={() => setSelected(new Set())}>
              Clear
            </button>
          </div>
        )}
      </div>
    </PageTransition>
  );
}
