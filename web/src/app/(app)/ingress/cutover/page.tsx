"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { Check, Circle, Info, Lock, Play, TriangleAlert, X } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ChangeJsonDiff, useChange } from "@/components/changes";
import { VERDICT_LABEL } from "@/components/ingress/hostState";
import { cn } from "@/lib/utils";
import { fetchCutoverPlan, simulateCutover, type CutoverPlan } from "@/lib/ingress";

const STAY_GROUPS: { reason: CutoverPlan["stays_on_npm"][number]["reason"]; label: string }[] = [
  { reason: "lane_fail", label: "FAIL through Caddy" },
  { reason: "unchecked", label: "Not checked yet" },
  { reason: "no_caddy_route", label: "NPM hosts without a Caddy route" },
  { reason: "dns_record", label: "DNS records without a Caddy route" },
];

const VERDICT_TONE: Record<string, string> = {
  pass: "text-status-online",
  fail: "text-status-warning",
  broken: "text-status-offline",
  disabled: "text-mesh-text-mute",
  unchecked: "text-mesh-text-mute",
};

function Card({ title, children, testId, className }: { title: string; children: React.ReactNode; testId?: string; className?: string }) {
  return (
    <section className={cn("mesh-card rounded-lg", className)} data-testid={testId}>
      <h2 className="border-b border-mesh-border px-4 py-3 text-sm font-semibold text-mesh-text">{title}</h2>
      <div className="p-4">{children}</div>
    </section>
  );
}

function ReadinessIcon({ state }: { state: CutoverPlan["readiness"][number]["state"] }) {
  const cls = "mt-0.5 h-4 w-4 shrink-0";
  if (state === "ok") return <Check aria-hidden className={cn(cls, "text-status-online")} />;
  if (state === "warn") return <TriangleAlert aria-hidden className={cn(cls, "text-status-warning")} />;
  if (state === "blocked") return <X aria-hidden className={cn(cls, "text-status-offline")} />;
  return <Circle aria-hidden className={cn(cls, "text-mesh-text-mute")} />;
}

/**
 * Ingress → Cutover: the read-only plan for moving LAN DNS from NPM to
 * Caddy. The switch itself is a manual, owner-approved step; "Simulate"
 * walks the shared change banner in a dry run and never touches DNS.
 */
export default function IngressCutoverPage() {
  const { pending, track, busy } = useChange();
  const [plan, setPlan] = useState<CutoverPlan | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  const load = useCallback(async () => {
    try {
      setPlan(await fetchCutoverPlan());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load the cutover plan");
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function simulate() {
    setStarting(true);
    try {
      track(await simulateCutover());
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Simulation failed");
    } finally {
      setStarting(false);
    }
  }

  const c = plan?.counts;
  const barTotal = c ? c.ready + c.fail + c.broken + c.unchecked : 0;
  const segments = c
    ? [
        { key: "ready", n: c.ready, cls: "bg-status-online", label: "ready" },
        { key: "broken", n: c.broken, cls: "bg-status-offline", label: "dead on NPM too" },
        { key: "fail", n: c.fail, cls: "bg-status-warning", label: "FAIL" },
        { key: "unchecked", n: c.unchecked, cls: "bg-mesh-text-mute", label: "not checked" },
      ]
    : [];

  return (
    <div className="space-y-4" data-testid="ingress-cutover">
      <div className="flex flex-col gap-3 lg:flex-row lg:items-end lg:justify-between">
        <div className="min-w-0">
          <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Ingress</div>
          <h1 className="t-h1 mt-1 text-mesh-text">LAN cutover: NPM → Caddy</h1>
          <p className="mt-1 max-w-3xl text-sm text-mesh-text-dim">
            Same change mechanism as hosts: diff, apply, countdown, confirm or roll back. The target here is LAN DNS,
            not Caddy.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            variant="outline"
            onClick={simulate}
            disabled={!plan || !!pending || busy || starting}
            data-testid="simulate-cutover"
            title={pending ? "Another change is pending: confirm or roll it back first" : "Dry run through the change banner"}
          >
            <Play className="h-4 w-4" />
            Simulate
          </Button>
          <Button variant="outline" disabled data-testid="run-cutover" title="The DNS switch is a manual, owner-approved step">
            <Lock className="h-4 w-4" />
            Run (manual)
          </Button>
        </div>
      </div>

      <div
        data-testid="cutover-manual-note"
        className="flex items-start gap-2 rounded-lg border border-mesh-accent/40 bg-mesh-primary-soft px-4 py-3 text-sm text-mesh-text"
      >
        <Info aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-mesh-accent" />
        <span>
          Read-only plan. The LAN DNS switch is a manual, owner-approved step: Panoptikon does not change DNS. Simulate
          runs the flow through the change banner as a dry run.
        </span>
      </div>

      {error && (
        <p role="alert" className="text-sm text-status-offline">
          {error}
        </p>
      )}

      <section className="mesh-card rounded-lg p-4" data-testid="cutover-progress">
        {!c ? (
          <Skeleton className="h-8 w-full" />
        ) : (
          <>
            <div className="flex h-2.5 w-full overflow-hidden rounded-full bg-mesh-border">
              {barTotal > 0 &&
                segments.map((s) =>
                  s.n > 0 ? <div key={s.key} className={s.cls} style={{ width: `${(s.n / barTotal) * 100}%` }} /> : null,
                )}
            </div>
            <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-[13px] text-mesh-text-dim">
              {segments.map((s) => (
                <span key={s.key} className="inline-flex items-center gap-1.5" data-testid={`count-${s.key}`}>
                  <span aria-hidden className={cn("h-2 w-2 rounded-full", s.cls)} />
                  {s.label} <b className="font-mono text-mesh-text">{s.n}</b>
                </span>
              ))}
              <span className="inline-flex items-center gap-1.5" data-testid="count-disabled">
                <span aria-hidden className="h-2 w-2 rounded-full bg-mesh-border-strong" />
                disabled: <b className="font-mono text-mesh-text">{c.disabled}</b> (not counted)
              </span>
              <span className="ml-auto font-mono text-[12px] text-mesh-text-mute">
                {c.moving_names} names → Caddy{plan?.caddy_ip ? ` ${plan.caddy_ip}` : ""}
              </span>
            </div>
          </>
        )}
      </section>

      <div className="grid gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
        <div className="min-w-0 space-y-4">
          <Card title="Steps" testId="cutover-steps">
            {!plan ? (
              <Skeleton className="h-32 w-full" />
            ) : (
              <ol className="space-y-2.5">
                {plan.steps.map((s, i) => (
                  <li key={s.key} data-step={s.key} className="flex gap-3 text-sm">
                    <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full border border-mesh-border-strong font-mono text-[11px] text-mesh-text-dim">
                      {i + 1}
                    </span>
                    <span>
                      <span className="font-semibold text-mesh-text">{s.label}</span>
                      <span className="text-mesh-text-dim"> — {s.detail}</span>
                    </span>
                  </li>
                ))}
              </ol>
            )}
          </Card>

          <Card title="DNS diff" testId="cutover-dns-diff">
            {!plan ? <Skeleton className="h-32 w-full" /> : <ChangeJsonDiff diff={plan.dns_diff} maxHeight="20rem" testId="cutover-diff" />}
          </Card>

          <Card title="Stays on NPM" testId="cutover-stays">
            {!plan ? (
              <Skeleton className="h-16 w-full" />
            ) : plan.stays_on_npm.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">Every name moves to Caddy.</p>
            ) : (
              <div className="space-y-3">
                {STAY_GROUPS.map((g) => {
                  const items = plan.stays_on_npm.filter((s) => s.reason === g.reason);
                  if (items.length === 0) return null;
                  return (
                    <div key={g.reason} data-testid={`stay-group-${g.reason}`}>
                      <div className="mb-1.5 text-[13px] font-semibold text-mesh-text">
                        {g.label} <span className="font-mono text-mesh-text-mute">{items.length}</span>
                      </div>
                      <div className="flex flex-wrap gap-1.5">
                        {items.map((s) => {
                          const chip = (
                            <span
                              title={s.detail}
                              data-testid="stay-name"
                              className="inline-flex rounded border border-mesh-border-strong bg-mesh-primary-soft px-2 py-0.5 font-mono text-[12px] text-mesh-text"
                            >
                              {s.name}
                            </span>
                          );
                          return s.host_id ? (
                            <Link key={s.name} href={`/caddy/host/?id=${encodeURIComponent(s.host_id)}`} className="hover:opacity-80">
                              {chip}
                            </Link>
                          ) : (
                            <span key={s.name}>{chip}</span>
                          );
                        })}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
            {plan?.npm_error && (
              <p className="mt-3 text-xs text-mesh-text-mute" data-testid="npm-error">
                NPM host list: {plan.npm_error}.
              </p>
            )}
          </Card>

          <Card title="Readiness per host" testId="cutover-hosts">
            {!plan ? (
              <Skeleton className="h-24 w-full" />
            ) : plan.hosts.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">No Caddy hosts yet.</p>
            ) : (
              <div className="max-h-[28rem] overflow-auto">
                <table className="w-full text-left text-sm">
                  <thead>
                    <tr className="border-b border-mesh-border font-mono text-[10px] uppercase tracking-[0.14em] text-mesh-text-mute">
                      <th className="py-2 pr-3 font-semibold">Host</th>
                      <th className="py-2 pr-3 font-semibold">Lane verdict</th>
                      <th className="py-2 font-semibold">After the run</th>
                    </tr>
                  </thead>
                  <tbody>
                    {plan.hosts.map((h) => (
                      <tr key={h.id} data-testid="cutover-host" data-verdict={h.verdict} className="border-b border-mesh-border align-top">
                        <td className="py-2 pr-3">
                          <Link href={`/caddy/host/?id=${encodeURIComponent(h.id)}`} className="font-mono text-[13px] text-mesh-text hover:text-mesh-accent">
                            {h.domain}
                          </Link>
                          {h.names.length > 1 && <div className="font-mono text-[11px] text-mesh-text-mute">+ {h.names.slice(1).join(", ")}</div>}
                        </td>
                        <td className={cn("py-2 pr-3 font-semibold", VERDICT_TONE[h.verdict])} title={h.detail ?? undefined}>
                          {VERDICT_LABEL[h.verdict]}
                        </td>
                        <td className="py-2 text-mesh-text-dim">
                          {h.verdict === "pass"
                            ? "Caddy"
                            : h.verdict === "broken"
                              ? "owner decision"
                              : h.verdict === "disabled"
                                ? "not counted"
                                : "stays on NPM"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </Card>
        </div>

        <div className="min-w-0 space-y-4">
          <Card title="Before launch" testId="cutover-readiness">
            {!plan ? (
              <Skeleton className="h-40 w-full" />
            ) : (
              <ul className="divide-y divide-dashed divide-mesh-border">
                {plan.readiness.map((r) => (
                  <li key={r.key} data-testid="readiness-item" data-key={r.key} data-state={r.state} className="flex gap-3 py-2.5 first:pt-0 last:pb-0">
                    <ReadinessIcon state={r.state} />
                    <div>
                      <div className="text-sm font-semibold text-mesh-text">{r.label}</div>
                      <div className="text-[13px] text-mesh-text-mute">{r.detail}</div>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </Card>

          <Card title="Rollback" testId="cutover-rollback">
            {!plan ? (
              <Skeleton className="h-28 w-full" />
            ) : (
              <div className="space-y-3 text-sm">
                <ol className="list-decimal space-y-1.5 pl-5 text-mesh-text-dim">
                  {plan.rollback.map((s) => (
                    <li key={s.key}>
                      <span className="font-semibold text-mesh-text">{s.label}</span> — {s.detail}
                    </li>
                  ))}
                </ol>
                <p className="rounded-md border border-mesh-border bg-mesh-bg px-3 py-2 text-[13px] text-mesh-text-dim" data-testid="ttl-note">
                  <b className="text-mesh-text">TTL:</b> {plan.ttl_note}
                </p>
              </div>
            )}
          </Card>
        </div>
      </div>
    </div>
  );
}
