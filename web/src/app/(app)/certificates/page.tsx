"use client";

import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { ChevronRight, RefreshCw, Search, Shield } from "lucide-react";
import { toast } from "sonner";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { ErrorState } from "@/components/ErrorState";
import {
  fetchCaddyCertificates,
  fetchCaddySettings,
  fetchNpmCertificates,
  probeCaddyCertificates,
  updateCaddySettings,
} from "@/lib/api";
import type { CaddyCertificatesResponse, NpmCertificate } from "@/lib/types";
import { timeAgo } from "@/lib/format";
import {
  EXPIRY_WARN_DAYS,
  coveringGroup,
  expiryTone,
  groupCertificates,
  isPrivateTld,
  matchesFilter,
  matchesQuery,
  namesNotOnCaddy,
  type CertFilter,
  type CertGroup,
  type ServedBy,
  type Tone,
} from "@/lib/cert-groups";
import s from "./certificates.module.css";

const cx = (...c: (string | false | null | undefined)[]) => c.filter(Boolean).join(" ");
const toneClass = (t: Tone) => s[`b-${t}`];

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
function fmtDate(iso: string | null): string {
  if (!iso) return "—";
  // Calendar date as written (NPM sends "YYYY-MM-DD hh:mm:ss" without a zone).
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(iso);
  if (m) return `${m[3]} ${MONTHS[Number(m[2]) - 1]} ${m[1]}`;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 10);
  return `${String(d.getUTCDate()).padStart(2, "0")} ${MONTHS[d.getUTCMonth()]} ${d.getUTCFullYear()}`;
}

function formatInterval(secs: number): string {
  if (secs === 0) return "manual only";
  if (secs % 3600 === 0) return `every ${secs / 3600}h`;
  if (secs % 60 === 0) return `every ${secs / 60}m`;
  return `every ${secs}s`;
}

function daysText(days: number | null): string {
  if (days == null) return "—";
  return days < 0 ? `expired ${-days}d` : `${days}d`;
}

const SERVED: Record<ServedBy, { label: string; tone: string; title: string }> = {
  caddy: { label: "Caddy", tone: "b-info", title: "Presented by the Caddy host for these names" },
  npm: { label: "NPM", tone: "b-vio", title: "Where the names resolve today; matches an NPM certificate" },
  other: { label: "Not Caddy", tone: "b-warn", title: "Where the names resolve today; not the certificate Caddy serves and no NPM match" },
  none: { label: "—", tone: "b-off", title: "No certificate was presented" },
};

const VIA: Record<string, string> = { caddy: "Caddy host", dns: "DNS today" };

function ExpiryCell({ days, notAfter, threshold }: { days: number | null; notAfter: string | null; threshold: number }) {
  if (days == null) return <span className={s.mute}>—</span>;
  return (
    <span className={s.nowrap}>
      {fmtDate(notAfter)}{" "}
      <span className={cx(s.badge, toneClass(expiryTone(days, threshold)))} data-testid="cert-days">
        {daysText(days)}
      </span>
    </span>
  );
}

function GroupRows({
  g,
  open,
  onToggle,
  threshold,
}: {
  g: CertGroup;
  open: boolean;
  onToggle: () => void;
  threshold: number;
}) {
  const served = SERVED[g.servedBy];
  const issuerTone =
    g.issuerKind === "acme" ? "b-ok" : g.issuerKind === "internal" || g.issuerKind === "untrusted" ? "b-warn" : g.issuerKind === "none" ? "b-bad" : "b-off";
  return (
    <>
      <tr
        className={cx(s.groupRow, open && s.groupOpen)}
        data-testid="cert-group"
        data-key={g.key}
        onClick={onToggle}
      >
        <td>
          <button
            type="button"
            style={{ all: "unset", cursor: "pointer", display: "flex", gap: 6, alignItems: "flex-start" }}
            aria-expanded={open}
            aria-label={`${open ? "Collapse" : "Expand"} ${g.subject}`}
            onClick={(e) => {
              e.stopPropagation();
              onToggle();
            }}
          >
            <ChevronRight className={cx(s.caret, open && s.caretOpen)} size={14} />
            <span>
              <span className={s.subject} data-testid="cert-subject">{g.subject}</span>
              {g.key !== "error" && g.sans.length > 1 && (
                <span className={s.alias} style={{ display: "block" }}>
                  {g.sans.filter((n) => n !== g.subject).slice(0, 3).join(", ")}
                  {g.sans.length > 4 ? ` +${g.sans.length - 4}` : ""}
                </span>
              )}
            </span>
          </button>
        </td>
        <td>
          <span className={cx(s.badge, s[issuerTone])} title={g.issuer ?? undefined} data-testid="cert-issuer">
            {g.issuerLabel}
          </span>
        </td>
        <td>
          <span className={cx(s.badge, s[served.tone])} title={served.title} data-testid="cert-served-by">
            {served.label}
          </span>
        </td>
        <td className={s.mono}>
          {g.domains.length}
          {g.errors > 0 && (
            <span className={cx(s.badge, s["b-bad"])} style={{ marginLeft: 6 }} data-testid="cert-error-count">
              {g.errors} err
            </span>
          )}
        </td>
        <td title={g.lastProbedAt ? `Last probed ${timeAgo(g.lastProbedAt)}` : undefined}>
          <ExpiryCell days={g.daysRemaining} notAfter={g.notAfter} threshold={threshold} />
        </td>
      </tr>
      {open &&
        g.hosts.map((h) => (
          <tr key={`${h.domain}-${h.via}`} className={s.hostRow} data-testid="cert-host">
            <td colSpan={3}>
              {h.proxyHostId ? (
                <Link
                  href={`/caddy/host/?id=${encodeURIComponent(h.proxyHostId)}`}
                  className={cx(s.link, s.mono)}
                  data-testid="cert-host-link"
                >
                  {h.domain}
                </Link>
              ) : (
                <span className={s.mono}>{h.domain}</span>
              )}
              {isPrivateTld(h.domain) && (
                <span className={cx(s.badge, s["b-off"])} style={{ marginLeft: 6 }}>private TLD</span>
              )}
              {h.error && <div className={s.err} data-testid="cert-host-error">{h.error}</div>}
            </td>
            <td>
              <span className={cx(s.badge, s["b-off"])} title={h.endpoint ?? undefined}>
                {VIA[h.via] ?? h.via}
              </span>
            </td>
            <td className={cx(s.mute, s.nowrap)} style={{ fontSize: 12 }} colSpan={2}>
              probed {timeAgo(h.probedAt)}
            </td>
          </tr>
        ))}
    </>
  );
}

function AlertsCard({ thresholdDays, intervalSecs, onSaved }: { thresholdDays: number; intervalSecs: number; onSaved: () => void }) {
  const [threshold, setThreshold] = useState<string | null>(null);
  const [interval, setIntervalValue] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    fetchCaddySettings()
      .then((cfg) => {
        setThreshold(cfg.caddy_cert_expiry_threshold_days ?? "");
        setIntervalValue(cfg.caddy_cert_probe_interval_secs ?? "");
      })
      .catch(() => {
        setThreshold("");
        setIntervalValue("");
      });
  }, []);

  async function save() {
    setSaving(true);
    try {
      await updateCaddySettings({
        caddy_cert_expiry_threshold_days: threshold ?? "",
        caddy_cert_probe_interval_secs: interval ?? "",
      });
      toast.success("Expiry alert settings saved");
      onSaved();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Failed to save");
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className={s.card} data-testid="cert-alerts">
      <div className={s.hd}>
        <h3>Expiry alerts</h3>
        <div className={s.hdR}>
          <span className={cx(s.badge, thresholdDays > 0 ? s["b-ok"] : s["b-off"])} data-testid="cert-alerts-state">
            {thresholdDays > 0 ? `on · < ${thresholdDays} d` : "off"}
          </span>
        </div>
      </div>
      <div className={s.bd} style={{ display: "grid", gap: 12 }}>
        {threshold === null ? (
          <Skeleton className="h-16 w-full" />
        ) : (
          <>
            <div>
              <label className={s.label} htmlFor="cert-alert-threshold">Alert when fewer days are left</label>
              <div className={s.input}>
                <input
                  id="cert-alert-threshold"
                  inputMode="numeric"
                  placeholder="14"
                  value={threshold}
                  onChange={(e) => setThreshold(e.target.value)}
                />
                <span className={s.mono}>days</span>
              </div>
              <div className={s.help}>One certificate_expiring alert per name per 24 h. 0 turns alerts off.</div>
            </div>
            <div>
              <label className={s.label} htmlFor="cert-alert-interval">Probe interval</label>
              <div className={s.input}>
                <input
                  id="cert-alert-interval"
                  inputMode="numeric"
                  placeholder="21600"
                  value={interval ?? ""}
                  onChange={(e) => setIntervalValue(e.target.value)}
                />
                <span className={s.mono}>s</span>
              </div>
              <div className={s.help}>Now {formatInterval(intervalSecs)}. 0 = manual only, minimum 300.</div>
            </div>
            <div>
              <button type="button" className={cx(s.btn, s.pri, s.sm)} onClick={save} disabled={saving}>
                {saving ? "Saving…" : "Save"}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}

function NpmCard({ certs, threshold }: { certs: NpmCertificate[]; threshold: number }) {
  const sorted = [...certs].sort((a, b) => (a.expires_on ?? "9").localeCompare(b.expires_on ?? "9"));
  return (
    <div className={s.card} data-testid="cert-npm">
      <div className={s.hd}>
        <h3>NPM certificates (retire with NPM)</h3>
        <div className={s.hdR}>
          <span className={cx(s.badge, s["b-off"])}>{certs.length}</span>
        </div>
      </div>
      {sorted.map((c) => (
        <div key={c.id} className={s.npmRow}>
          <div style={{ minWidth: 0 }}>
            <div className={s.mono} style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
              {c.domain_names.join(", ") || c.nice_name}
            </div>
            <div className={s.alias}>
              #{c.id} · {c.provider === "letsencrypt" ? "Let's Encrypt" : "custom"}
            </div>
          </div>
          <ExpiryCell days={c.days_remaining} notAfter={c.expires_on} threshold={threshold} />
        </div>
      ))}
      <div className={s.foot}>From the NPM API. Caddy takes over each name at cutover.</div>
    </div>
  );
}

function CoverResult({ q, groups }: { q: string; groups: CertGroup[] }) {
  const name = q.trim().toLowerCase();
  if (!name) return <span className={s.mute} style={{ fontSize: 13 }}>Type a name.</span>;
  const g = coveringGroup(groups, name);
  if (g) {
    const ok = g.servedBy === "caddy";
    return (
      <div className={cx(s.callout, ok ? s["callout-ok"] : s["callout-warn"])} data-testid="cert-cover">
        {ok ? "✓" : "!"}
        <div>
          <b className={s.mono}>{g.subject}</b>: {g.issuerLabel}, expires {fmtDate(g.notAfter)} ({daysText(g.daysRemaining)}).{" "}
          Served by {SERVED[g.servedBy].label}.
        </div>
      </div>
    );
  }
  if (isPrivateTld(name)) {
    return (
      <div className={cx(s.callout, s["callout-warn"])} data-testid="cert-cover">
        !<div>Private TLD: no public CA issues for it. Caddy internal CA or HTTP only.</div>
      </div>
    );
  }
  return (
    <div className={cx(s.callout, s["callout-bad"])} data-testid="cert-cover">
      ✕<div>No probed certificate covers <b className={s.mono}>{name}</b>. Check that its zone is in the ACME zones of the Caddy settings.</div>
    </div>
  );
}

const FILTERS: { key: CertFilter; label: string }[] = [
  { key: "all", label: "All" },
  { key: "expiring", label: `Expiring < ${EXPIRY_WARN_DAYS} d` },
  { key: "errors", label: "Errors" },
  { key: "private", label: "Private TLD" },
  { key: "not-caddy", label: "Not on Caddy" },
];

export default function CertificatesPage() {
  const [data, setData] = useState<CaddyCertificatesResponse | null>(null);
  const [npm, setNpm] = useState<NpmCertificate[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [polling, setPolling] = useState(false);
  const [filter, setFilter] = useState<CertFilter>("all");
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState<Set<string>>(new Set(["error"]));
  const pollRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const load = useCallback(async () => {
    try {
      const d = await fetchCaddyCertificates();
      setData(d);
      setError(null);
      return d;
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load certificates");
      return null;
    }
  }, []);

  const startPolling = useCallback(() => {
    setPolling(true);
    if (pollRef.current) clearInterval(pollRef.current);
    pollRef.current = setInterval(async () => {
      const d = await load();
      if (d && !d.probe_running) {
        if (pollRef.current) clearInterval(pollRef.current);
        pollRef.current = null;
        setPolling(false);
      }
    }, 3000);
  }, [load]);

  useEffect(() => {
    load().then((d) => {
      if (d?.probe_running) startPolling();
    });
    // NPM is optional: without it the page shows Caddy only.
    fetchNpmCertificates()
      .then((c) => setNpm(Array.isArray(c) ? c : []))
      .catch(() => setNpm([]));
    return () => {
      if (pollRef.current) clearInterval(pollRef.current);
    };
  }, [load, startPolling]);

  async function probe() {
    try {
      await probeCaddyCertificates();
      toast.success("Probe started");
    } catch (e) {
      const msg = e instanceof Error ? e.message : "";
      if (msg.includes("409")) {
        toast.info("Probe already running");
      } else {
        toast.error(msg || "Failed to start probe");
        return;
      }
    }
    startPolling();
  }

  const running = polling || !!data?.probe_running;
  const threshold = data?.threshold_days ?? 14;
  const groups = useMemo(() => (data ? groupCertificates(data.certificates, npm ?? []) : []), [data, npm]);
  const notOnCaddy = useMemo(() => (data ? namesNotOnCaddy(data.certificates) : []), [data]);
  const real = groups.filter((g) => g.key !== "error");
  const counts = useMemo(() => {
    const c: Record<CertFilter, number> = { all: groups.length, expiring: 0, errors: 0, private: 0, "not-caddy": 0 };
    for (const g of groups) for (const f of FILTERS) if (f.key !== "all" && matchesFilter(g, f.key, threshold)) c[f.key] += 1;
    return c;
  }, [groups, threshold]);
  const visible = groups.filter((g) => matchesFilter(g, filter, threshold) && matchesQuery(g, query));
  const searching = query.trim().length > 0;
  const firstExpiry = real.find((g) => g.daysRemaining != null);
  const hostErrors = data?.certificates.filter((c) => c.error).length ?? 0;
  const acme = real.filter((g) => g.issuerKind === "acme").length;
  const internal = real.filter((g) => g.issuerKind === "internal" || g.issuerKind === "untrusted").length;

  function toggle(key: string) {
    setOpen((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  return (
    <PageTransition>
      <div className={s.root} data-testid="certificates-page">
        <div className={s.ph}>
          <div>
            <div className={s.eyebrow}>Ingress</div>
            <h1 className={s.h1}>Certificates</h1>
            <div className={s.sub}>
              What each name is actually served with: a live TLS handshake per name on the Caddy host and where
              the name resolves today. Caddy picks the certificate by zone; NPM certificates retire with NPM.
            </div>
          </div>
          <div className={s.acts}>
            {data && (
              <span className={s.mute} style={{ fontSize: 12 }} data-testid="cert-probe-status">
                Last probe {data.last_probe_at ? timeAgo(data.last_probe_at) : "never"} ·{" "}
                {formatInterval(data.interval_secs)} · target {data.probe_host}:{data.probe_port}
              </span>
            )}
            <button type="button" className={cx(s.btn, s.pri)} onClick={probe} disabled={running}>
              <RefreshCw size={14} className={running ? s.spin : undefined} />
              {running ? "Probing…" : "Re-probe now"}
            </button>
          </div>
        </div>

        {error && !data ? (
          <ErrorState message={error} onRetry={load} />
        ) : (
          <>
            <div className={s.kpis} data-testid="cert-kpis">
              <div className={cx(s.card, s.kpi)}>
                <div className={s.kpiL}>Certificates</div>
                <div className={s.kpiV}>{data ? real.length : "–"}</div>
                <div className={s.kpiN}>{acme} ACME · {internal} internal / private CA</div>
              </div>
              <div className={cx(s.card, s.kpi)}>
                <div className={s.kpiL}>First expiry</div>
                <div className={s.kpiV}>
                  {firstExpiry ? firstExpiry.daysRemaining : "–"}
                  {firstExpiry && <small>days</small>}
                </div>
                <div className={s.kpiN}>
                  {firstExpiry ? `${firstExpiry.subject}, ${fmtDate(firstExpiry.notAfter)}` : "nothing probed yet"}
                </div>
              </div>
              <div className={cx(s.card, s.kpi)}>
                <div className={s.kpiL}>Probe errors</div>
                <div className={s.kpiV} style={hostErrors ? { color: "var(--c-bad)" } : undefined}>{data ? hostErrors : "–"}</div>
                <div className={s.kpiN}>names without a certificate</div>
              </div>
              <div className={cx(s.card, s.kpi)}>
                <div className={s.kpiL}>Not on Caddy yet</div>
                <div className={s.kpiV}>{data ? notOnCaddy.length : "–"}</div>
                <div className={s.kpiN}>DNS answer differs from the Caddy certificate</div>
              </div>
            </div>

            <div className={s.layout}>
              <div className={s.card}>
                <div className={s.hd}>
                  <h3>Certificates by subject</h3>
                  <div className={s.hdR}>
                    <label className={s.input} style={{ width: 280 }}>
                      <Search size={14} />
                      <input
                        placeholder="Which certificate covers a name"
                        aria-label="Name"
                        value={query}
                        onChange={(e) => setQuery(e.target.value)}
                        data-testid="cert-search"
                      />
                    </label>
                  </div>
                </div>
                <div className={s.bd} style={{ display: "grid", gap: 10, paddingBottom: 10 }}>
                  <div className={s.chips} role="group" aria-label="Filter certificates">
                    {FILTERS.map((f) => (
                      <button
                        key={f.key}
                        type="button"
                        className={cx(s.chip, filter === f.key && s.chipOn)}
                        aria-pressed={filter === f.key}
                        onClick={() => setFilter(f.key)}
                        data-testid={`cert-filter-${f.key}`}
                      >
                        {f.label} <b>{counts[f.key]}</b>
                      </button>
                    ))}
                  </div>
                  {searching && <CoverResult q={query} groups={groups} />}
                </div>
                <div className={s.tableWrap}>
                  <table className={s.t}>
                    <thead>
                      <tr>
                        <th>Subject</th>
                        <th>Issuer</th>
                        <th>Served by</th>
                        <th>Hosts</th>
                        <th>Expires</th>
                      </tr>
                    </thead>
                    <tbody>
                      {!data ? (
                        Array.from({ length: 4 }).map((_, i) => (
                          <tr key={i}>
                            {Array.from({ length: 5 }).map((__, j) => (
                              <td key={j}>
                                <Skeleton className="h-4 w-24" />
                              </td>
                            ))}
                          </tr>
                        ))
                      ) : visible.length === 0 ? (
                        <tr>
                          <td colSpan={5} style={{ padding: "36px 14px", textAlign: "center" }} data-testid="cert-empty">
                            <Shield size={22} className={s.mute} style={{ margin: "0 auto 8px" }} />
                            {groups.length === 0 ? (
                              <>
                                <div>No TLS hosts probed yet.</div>
                                <div className={s.mute} style={{ fontSize: 12, marginTop: 4 }}>
                                  Certificates appear for every TLS proxy host after the next probe.{" "}
                                  <Link href="/caddy/" className={s.link}>Manage proxy hosts</Link>
                                </div>
                              </>
                            ) : (
                              <div className={s.mute}>No certificate matches this filter.</div>
                            )}
                          </td>
                        </tr>
                      ) : (
                        visible.map((g) => (
                          <Fragment key={g.key}>
                            <GroupRows
                              g={g}
                              open={open.has(g.key) || (searching && visible.length <= 3)}
                              onToggle={() => toggle(g.key)}
                              threshold={threshold}
                            />
                          </Fragment>
                        ))
                      )}
                    </tbody>
                  </table>
                </div>
                <div className={s.foot}>
                  Expiry colours: red below the alert threshold ({threshold} d) or expired, amber below {EXPIRY_WARN_DAYS} d.
                  {" "}Served by Caddy = presented by the Caddy host; NPM / Not Caddy = what the name resolves to today.
                </div>
              </div>

              <div className={s.side}>
                {data && (
                  <AlertsCard thresholdDays={data.threshold_days} intervalSecs={data.interval_secs} onSaved={load} />
                )}
                {npm && npm.length > 0 && <NpmCard certs={npm} threshold={threshold} />}
              </div>
            </div>
          </>
        )}
      </div>
    </PageTransition>
  );
}
