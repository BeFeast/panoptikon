"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { ArrowLeft, Check, ChevronDown, ChevronRight, Minus, X } from "lucide-react";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { PageTransition } from "@/components/PageTransition";
import { DiffView } from "@/components/caddy/DiffView";
import {
  allNames,
  blankNewHost,
  fieldRows,
  localError,
  normName,
  splitUpstream,
  tlsLabel,
  toRequest,
  upstreamText,
  type NewHostForm,
} from "@/components/caddy/new-host-form";
import { ApplyChangeDialog, useChange } from "@/components/changes";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { planIngressChange, type ChangePlan, type IngressChangeRequest } from "@/lib/changes";
import {
  fetchCaddyAccessLists,
  fetchCaddyProxyHosts,
  fetchCaddyUpstreamCandidates,
  precheckCaddyHost,
  testCaddyHost,
} from "@/lib/api";
import type {
  CaddyAccessList,
  CaddyPrecheck,
  CaddyProxyHost,
  CaddyTestResult,
  CaddyUpstreamCandidate,
} from "@/lib/types";

type CheckState = "ok" | "warn" | "bad" | "idle" | "running";

export default function AddHostPage() {
  const router = useRouter();
  const [form, setForm] = useState<NewHostForm>(blankNewHost);
  const [acls, setAcls] = useState<CaddyAccessList[] | null>(null);
  const [hosts, setHosts] = useState<CaddyProxyHost[]>([]);
  const [candidates, setCandidates] = useState<CaddyUpstreamCandidate[]>([]);
  const [precheck, setPre] = useState<CaddyPrecheck | null>(null);
  const [test, setTest] = useState<{ key: string; result: CaddyTestResult | null; error: string | null } | null>(null);
  const [testing, setTesting] = useState<string | null>(null);
  const [advanced, setAdvanced] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [plan, setPlan] = useState<{ request: IngressChangeRequest; plan: ChangePlan } | null>(null);
  const [planning, setPlanning] = useState(false);
  const [planError, setPlanError] = useState<string | null>(null);
  const [changeId, setChangeId] = useState<string | null>(null);
  const { outcome, pending } = useChange();
  const write = useWriteAccess("Ingress");
  const denied = write.reason ?? undefined;
  const domainInput = useRef<HTMLInputElement>(null);
  const latestKey = useRef("");

  useEffect(() => {
    fetchCaddyAccessLists().then(setAcls).catch(() => setAcls([]));
    fetchCaddyProxyHosts().then(setHosts).catch(() => undefined);
    fetchCaddyUpstreamCandidates().then(setCandidates).catch(() => undefined);
    domainInput.current?.focus();
  }, []);

  const set = <K extends keyof NewHostForm>(k: K, v: NewHostForm[K]) => setForm((f) => ({ ...f, [k]: v }));

  const names = useMemo(() => allNames(form), [form]);
  const req = useMemo(() => toRequest(form), [form]);
  const reqKey = useMemo(() => JSON.stringify(req), [req]);
  useEffect(() => {
    latestKey.current = reqKey;
  }, [reqKey]);
  const local = localError(form);
  const ready = names.length > 0 && form.host.trim() !== "" && !local;

  // Cheap checks (names, TLS, lane) on every change of the names.
  const namesKey = names.join(" ");
  useEffect(() => {
    if (!namesKey) return;
    let live = true;
    const t = setTimeout(() => {
      precheckCaddyHost(req)
        .then((r) => live && setPre(r))
        .catch(() => undefined);
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // Names and the definition fields that the validator looks at.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [namesKey, reqKey]);

  // Full test (validation + upstream probe + TLS on Caddy + route) shortly after typing stops.
  const runTest = useCallback(async () => {
    if (!ready) return;
    const key = reqKey;
    setTesting(key);
    try {
      const r = await testCaddyHost(JSON.parse(key));
      // A slower run for an older definition must not hide the newest one.
      if (latestKey.current === key) setTest({ key, result: r, error: null });
    } catch (e) {
      if (latestKey.current === key) setTest({ key, result: null, error: e instanceof Error ? e.message : "Test failed" });
    } finally {
      setTesting((cur) => (cur === key ? null : cur));
    }
  }, [ready, reqKey]);

  useEffect(() => {
    if (!ready) return;
    const t = setTimeout(runTest, 900);
    return () => clearTimeout(t);
  }, [ready, runTest]);

  const pre = namesKey ? precheck : null;
  const current = test && test.key === reqKey ? test : null;
  const running = testing === reqKey;
  const result = current?.result ?? null;
  const clashes = pre?.clashes ?? [];
  const upstreamOk = !!result?.upstream?.reachable;
  const passed = ready && !running && !!result?.valid && upstreamOk && clashes.length === 0;

  const blockReason = !names.length
    ? "Enter a domain."
    : !form.host.trim()
      ? "Enter the upstream address."
      : local
        ? local
        : clashes.length
          ? `${clashes[0].name} is already served by ${clashes[0].host_domain}.`
          : running || !current
            ? "Running checks…"
            : result && !result.valid
              ? (result.error ?? "The definition is invalid.")
              : current.error
                ? current.error
                : !upstreamOk
                  ? "Upstream is not reachable from Panoptikon."
                  : null;

  function commitDraft() {
    const parts = form.draft.split(/[\s,]+/).map(normName).filter(Boolean);
    if (!parts.length) return;
    setForm((f) => ({ ...f, draft: "", domains: [...f.domains, ...parts.filter((p) => !f.domains.includes(p))] }));
  }

  function onHostChange(v: string) {
    const split = splitUpstream(v);
    if (split) setForm((f) => ({ ...f, ...split }));
    else set("host", v);
  }

  // Save → plan (dry run) → Apply dialog.
  async function save() {
    const request: IngressChangeRequest = { op: "create", host: req };
    setPlanning(true);
    setPlanError(null);
    try {
      setPlan({ request, plan: await planIngressChange(request) });
      setConfirmOpen(true);
    } catch (e) {
      setPlanError((e instanceof Error ? e.message : "Plan failed").replace(/^API error \d+: /, ""));
    } finally {
      setPlanning(false);
    }
  }

  // The applied change waits for Confirm in the shared banner; once confirmed, open the new host.
  const ours = changeId && outcome?.id === changeId ? outcome : null;
  const ourPending = changeId && pending?.id === changeId ? pending : null;
  useEffect(() => {
    if (ours?.status === "confirmed" && ours.host_ids[0]) router.push(`/caddy/host/?id=${ours.host_ids[0]}`);
  }, [ours, router]);

  const tlsPlans = pre?.tls ?? [];
  const rows = fieldRows(form, acls ?? [], tlsPlans);
  const tlsState: CheckState = !tlsPlans.length
    ? "idle"
    : tlsPlans.some((p) => p.mode === "uncovered" || p.mode === "invalid")
      ? "bad"
      : tlsPlans.some((p) => p.mode === "internal")
        ? "warn"
        : "ok";
  const usedHosts = useMemo(() => {
    const m = new Map<string, number>();
    hosts.forEach((h) => h.forward_host && m.set(h.forward_host, (m.get(h.forward_host) ?? 0) + 1));
    return [...m.entries()].sort((a, b) => b[1] - a[1]).slice(0, 12);
  }, [hosts]);
  const scope = `${upstreamText(form)}${tlsPlans[0] ? ` · ${tlsLabel(tlsPlans[0])}` : ""}`;

  return (
    <PageTransition>
      <div className="mx-auto max-w-7xl space-y-6 py-8">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <div className="space-y-1">
            <Link href="/caddy/" className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-foreground">
              <ArrowLeft className="h-3.5 w-3.5" /> Hosts
            </Link>
            <h1 className="t-h1 text-foreground" data-testid="add-host-title">Add host</h1>
            <p className="text-sm text-mesh-text-dim">Domain and upstream. TLS, redirect and WebSocket are already set up.</p>
          </div>
        </div>

        <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,28rem)]">
          <Card>
            <CardHeader className="flex flex-row items-center justify-between pb-3">
              <CardTitle className="text-sm font-medium text-foreground">New host</CardTitle>
              <span className="text-xs text-mesh-text-mute">one form, no tabs</span>
            </CardHeader>
            <CardContent>
              <form className="space-y-5" onSubmit={(e) => e.preventDefault()}>
                <div className="space-y-1.5">
                  <Label htmlFor="domains" className="text-xs text-mesh-text-dim">Domains</Label>
                  <div
                    className="flex min-h-9 flex-wrap items-center gap-1.5 rounded-md border border-input bg-background px-2 py-1 focus-within:ring-2 focus-within:ring-ring"
                    data-testid="domains-field"
                    onClick={() => domainInput.current?.focus()}
                  >
                    {form.domains.map((d, i) => (
                      <span key={d} className="inline-flex items-center gap-1 rounded border border-mesh-border-strong bg-mesh-primary-soft px-1.5 py-0.5 font-mono text-xs text-foreground" data-testid="domain-tag">
                        {d}
                        {i === 0 && form.domains.length > 1 && <span className="text-[10px] text-mesh-text-mute">main</span>}
                        <button
                          type="button"
                          aria-label={`Remove ${d}`}
                          className="text-mesh-text-mute hover:text-foreground"
                          onClick={() => set("domains", form.domains.filter((x) => x !== d))}
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                    <input
                      id="domains"
                      ref={domainInput}
                      value={form.draft}
                      autoComplete="off"
                      spellCheck={false}
                      placeholder={form.domains.length ? "add alias…" : "app.example.com, then Enter"}
                      className="min-w-[10rem] flex-1 bg-transparent py-1 text-sm text-foreground outline-none placeholder:text-mesh-text-mute"
                      onChange={(e) => set("draft", e.target.value)}
                      onBlur={commitDraft}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === "," || e.key === " ") {
                          e.preventDefault();
                          commitDraft();
                        } else if (e.key === "Backspace" && !form.draft && form.domains.length) {
                          set("domains", form.domains.slice(0, -1));
                        }
                      }}
                    />
                  </div>
                  <p className="text-[11px] text-mesh-text-mute" data-testid="tls-help">
                    {tlsPlans.length ? (
                      <TlsHelp plans={tlsPlans} />
                    ) : (
                      "The first name is the domain, the rest are aliases. TLS is picked by zone."
                    )}
                  </p>
                </div>

                <div className="space-y-1.5">
                  <Label htmlFor="upstream-host" className="text-xs text-mesh-text-dim">Upstream</Label>
                  <div className="grid grid-cols-[6.5rem_minmax(0,1fr)_6.5rem] gap-2">
                    <Select value={form.scheme} onValueChange={(v) => set("scheme", v as NewHostForm["scheme"])}>
                      <SelectTrigger id="upstream-scheme" className="h-9" aria-label="Upstream scheme">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="http">http://</SelectItem>
                        <SelectItem value="https">https://</SelectItem>
                      </SelectContent>
                    </Select>
                    <Input
                      id="upstream-host"
                      value={form.host}
                      list="upstream-suggestions"
                      autoComplete="off"
                      spellCheck={false}
                      placeholder="10.0.0.15"
                      onChange={(e) => onHostChange(e.target.value)}
                    />
                    <Input
                      id="upstream-port"
                      aria-label="Upstream port"
                      inputMode="numeric"
                      value={form.port}
                      placeholder={form.scheme === "https" ? "443" : "80"}
                      onChange={(e) => set("port", e.target.value.trim())}
                    />
                  </div>
                  <datalist id="upstream-suggestions">
                    {usedHosts.map(([ip, n]) => (
                      <option key={`u-${ip}`} value={ip}>{`${n} hosts`}</option>
                    ))}
                    {candidates
                      .filter((c) => !usedHosts.some(([ip]) => ip === c.ip))
                      .map((c) => (
                        <option key={`c-${c.device_id}-${c.ip}`} value={c.ip}>{c.name}</option>
                      ))}
                  </datalist>
                  <p className="text-[11px] text-mesh-text-mute">
                    Paste <span className="font-mono">http://host:port</span> into the address to fill all three. Suggestions: addresses already in use.
                  </p>
                </div>

                <div className="space-y-1.5">
                  <Label className="text-xs text-mesh-text-dim">Access</Label>
                  {acls === null ? (
                    <Skeleton className="h-9 w-64 bg-mesh-surface-1" />
                  ) : (
                    <AccessPicker acls={acls} value={form.accessListId} onChange={(v) => set("accessListId", v)} />
                  )}
                  <p className="text-[11px] text-mesh-text-mute" data-testid="access-help">
                    {form.accessListId
                      ? accessSummary(acls?.find((a) => a.id === form.accessListId))
                      : "Open to anyone who reaches the proxy."}
                  </p>
                </div>

                <div className="divide-y divide-mesh-border rounded-md">
                  <ToggleRow id="force-https" label="HTTP → HTTPS" help="Caddy 308, on by default" value={form.forceHttps} onChange={(v) => set("forceHttps", v)} />
                  <ToggleRow id="websocket" label="WebSocket" help="Caddy proxies it automatically, no switch needed" value locked />
                  <ToggleRow id="block-exploits" label="Block exploits" help="NPM rules, ported to Caddy (403)" value={form.blockExploits} onChange={(v) => set("blockExploits", v)} />
                </div>

                <div>
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 text-xs text-mesh-text-dim hover:text-foreground"
                    aria-expanded={advanced}
                    data-testid="advanced-toggle"
                    onClick={() => setAdvanced((a) => !a)}
                  >
                    {advanced ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
                    Advanced: timeout, body size, Host, upstream TLS
                  </button>
                  {advanced && (
                    <div className="mt-3 grid gap-3 sm:grid-cols-2">
                      <Field id="read-timeout" label="Upstream timeout, s">
                        <Input id="read-timeout" inputMode="numeric" placeholder="no limit" value={form.readTimeoutS} onChange={(e) => set("readTimeoutS", e.target.value)} />
                      </Field>
                      <Field id="max-body" label="Max body, MiB">
                        <Input id="max-body" inputMode="numeric" placeholder="no limit" value={form.maxBodyMb} onChange={(e) => set("maxBodyMb", e.target.value)} />
                      </Field>
                      <Field id="host-header" label="Upstream Host">
                        <Input id="host-header" placeholder="request Host" value={form.hostHeader} onChange={(e) => set("hostHeader", e.target.value)} />
                      </Field>
                      <div className="space-y-1.5">
                        <Label className="text-xs text-mesh-text-dim">Upstream TLS</Label>
                        <ToggleRow
                          id="skip-verify"
                          label="Skip certificate verification"
                          help={form.scheme === "https" ? "what nginx in NPM did" : "only for an https:// upstream"}
                          value={form.scheme === "https" && form.skipVerify}
                          locked={form.scheme !== "https"}
                          onChange={(v) => set("skipVerify", v)}
                        />
                      </div>
                    </div>
                  )}
                </div>
              </form>
            </CardContent>
          </Card>

          <div className="space-y-4">
            <Card>
              <CardHeader className="flex flex-row items-center justify-between pb-2">
                <CardTitle className="text-sm font-medium text-foreground">Checks</CardTitle>
                <Button size="sm" variant="outline" onClick={runTest} disabled={!write.allowed || !ready || running} title={denied} data-testid="run-test">
                  Test
                </Button>
              </CardHeader>
              <CardContent className="divide-y divide-mesh-border" data-testid="checks">
                <CheckRow
                  testId="check-names"
                  title="Names"
                  state={!names.length ? "idle" : !pre ? "running" : clashes.length ? "bad" : "ok"}
                  detail={
                    !names.length ? (
                      "Enter a domain."
                    ) : clashes.length ? (
                      clashes.map((c) => (
                        <span key={c.name} className="block">
                          {c.name} is already served by{" "}
                          <Link className="text-mesh-accent hover:underline" href={`/caddy/host/?id=${c.host_id}`}>{c.host_domain}</Link>
                        </span>
                      ))
                    ) : (
                      `${names.join(", ")}: no other host serves ${names.length > 1 ? "these names" : "this name"}`
                    )
                  }
                />
                <CheckRow
                  testId="check-tls"
                  title="TLS"
                  state={tlsState}
                  detail={tlsPlans.length ? <TlsDetail plans={tlsPlans} /> : "Picked by zone once a domain is entered."}
                />
                <CheckRow
                  testId="check-upstream"
                  title="Upstream TCP + HTTP"
                  state={!ready ? "idle" : running || !current ? "running" : upstreamOk ? "ok" : "bad"}
                  detail={upstreamDetail(form, result, current?.error ?? null, ready)}
                />
                <CheckRow
                  testId="check-definition"
                  title="Caddy config"
                  state={!ready ? "idle" : running || !current ? "running" : result?.valid ? "ok" : "bad"}
                  detail={
                    !ready
                      ? (local ?? "Validated with the whole config once the form is filled.")
                      : result?.valid
                        ? "The whole config generates with this host."
                        : (result?.error ?? pre?.error ?? current?.error ?? "Waiting for the test.")
                  }
                />
                <CheckRow
                  testId="check-lane"
                  title="Verification lane"
                  state="idle"
                  detail={
                    pre?.lane_name ? (
                      <>
                        <span className="font-mono">{pre.lane_name}</span> goes live on Apply and is probed before you confirm; the main name stays where it is served today until cutover.
                      </>
                    ) : (
                      "No lane zone configured: the host is checked on its own name."
                    )
                  }
                />
                {passed && (
                  <div className="pt-3">
                    <div className="rounded-md border border-status-online/40 bg-status-online/10 px-3 py-2 text-xs text-foreground" data-testid="ready-callout">
                      Ready to apply. Apply goes through the global change banner with auto-rollback.
                    </div>
                  </div>
                )}
              </CardContent>
            </Card>

            <Card>
              <CardHeader className="flex flex-row items-center justify-between pb-2">
                <CardTitle className="text-sm font-medium text-foreground">What changes</CardTitle>
                <span className="text-xs text-mesh-text-mute">Caddy JSON</span>
              </CardHeader>
              <CardContent className="space-y-3" data-testid="diff">
                {names.length === 0 && !form.host.trim() ? (
                  <p className="text-xs text-mesh-text-mute">Enter a domain and an upstream.</p>
                ) : (
                  <FieldDiff rows={rows} />
                )}
                {running && !result ? (
                  <Skeleton className="h-40 w-full bg-mesh-surface-1" data-testid="diff-skeleton" />
                ) : result?.route ? (
                  <DiffView diff={result.route.diff} maxHeight="22rem" testId="route-diff" />
                ) : null}
              </CardContent>
            </Card>

            <div className="space-y-1.5 text-right">
              <div className="flex flex-wrap justify-end gap-2">
                <Button variant="ghost" onClick={() => { setForm(blankNewHost()); setTest(null); setPre(null); }}>Reset</Button>
                <Button variant="outline" onClick={runTest} disabled={!write.allowed || !ready || running} title={denied}>Test</Button>
                <Button onClick={save} disabled={!write.allowed || !passed || planning || !!ourPending} title={denied} data-testid="save-host">
                  {planning ? "Planning…" : "Save…"}
                </Button>
              </div>
              <p className="text-xs text-mesh-text-mute" data-testid="save-hint">
                {ourPending
                  ? "Applied. Confirm in the banner within the countdown, or Caddy rolls back."
                  : ours && ours.status !== "confirmed"
                    ? `The change was ${ours.status === "failed" ? "not applied" : "rolled back"}: ${ours.result || ours.status}. Adjust and save again.`
                    : write.readOnly
                    ? write.reason
                    : planError
                      ? planError
                      : passed
                        ? "Checks passed."
                        : blockReason
                          ? `Save unlocks after passing checks. ${blockReason}`
                          : ""}
              </p>
            </div>
          </div>
        </div>

        <ApplyChangeDialog
          open={confirmOpen}
          onOpenChange={setConfirmOpen}
          plan={plan?.plan ?? null}
          request={plan?.request ?? null}
          subtitle={scope}
          onApplied={setChangeId}
        />
      </div>
    </PageTransition>
  );
}

function accessSummary(a: CaddyAccessList | undefined): string {
  if (!a) return "";
  const allow = a.allow_cidrs.length ? `allow ${a.allow_cidrs.slice(0, 4).join(", ")}${a.allow_cidrs.length > 4 ? ` +${a.allow_cidrs.length - 4}` : ""}` : "";
  const users = a.users.length ? `${a.users.length} basic-auth user${a.users.length > 1 ? "s" : ""}` : "";
  return `${a.name}: ${[allow, users].filter(Boolean).join(", ") || "no rules"}. Everyone else gets 403.`;
}

function AccessPicker({ acls, value, onChange }: { acls: CaddyAccessList[]; value: string; onChange: (v: string) => void }) {
  const inline = acls.slice(0, 3);
  const rest = acls.slice(3);
  const btn = (on: boolean) =>
    `px-3 py-1.5 text-sm transition-colors ${on ? "bg-mesh-primary-soft text-foreground" : "text-mesh-text-dim hover:text-foreground"}`;
  return (
    <div className="flex flex-wrap items-center gap-2">
      <div role="group" aria-label="Access" className="inline-flex divide-x divide-mesh-border-strong overflow-hidden rounded-md border border-mesh-border-strong">
        <button type="button" className={btn(!value)} aria-pressed={!value} onClick={() => onChange("")}>Public</button>
        {inline.map((a) => (
          <button key={a.id} type="button" className={btn(value === a.id)} aria-pressed={value === a.id} onClick={() => onChange(a.id)}>
            {a.name}
          </button>
        ))}
      </div>
      {rest.length > 0 && (
        <Select value={rest.some((a) => a.id === value) ? value : ""} onValueChange={onChange}>
          <SelectTrigger className="h-9 w-48" aria-label="Other access list">
            <SelectValue placeholder="Other list…" />
          </SelectTrigger>
          <SelectContent>
            {rest.map((a) => (
              <SelectItem key={a.id} value={a.id}>{a.name}</SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </div>
  );
}

function Field({ id, label, children }: { id: string; label: string; children: React.ReactNode }) {
  return (
    <div className="space-y-1.5">
      <Label htmlFor={id} className="text-xs text-mesh-text-dim">{label}</Label>
      {children}
    </div>
  );
}

function ToggleRow({
  id,
  label,
  help,
  value,
  onChange,
  locked,
}: {
  id: string;
  label: string;
  help: string;
  value: boolean;
  onChange?: (v: boolean) => void;
  locked?: boolean;
}) {
  return (
    <div className="flex items-center justify-between gap-3 py-2.5">
      <div>
        <Label htmlFor={id} className="text-sm text-foreground">{label}</Label>
        <p className="text-[11px] text-mesh-text-mute">{help}</p>
      </div>
      <Switch id={id} checked={value} disabled={locked} onCheckedChange={onChange} />
    </div>
  );
}

function StateIcon({ state }: { state: CheckState }) {
  if (state === "running") return <span className="mt-1 block h-3 w-3 animate-pulse rounded-full bg-mesh-surface-3" aria-label="running" />;
  if (state === "ok") return <Check className="h-4 w-4 text-status-online" aria-label="passed" />;
  if (state === "warn") return <Check className="h-4 w-4 text-status-warning" aria-label="passed with a note" />;
  if (state === "bad") return <X className="h-4 w-4 text-status-offline" aria-label="failed" />;
  return <Minus className="h-4 w-4 text-mesh-text-mute" aria-label="not run" />;
}

function CheckRow({ title, detail, state, testId }: { title: string; detail: React.ReactNode; state: CheckState; testId: string }) {
  return (
    <div className="flex gap-3 py-2.5" data-testid={testId} data-state={state}>
      <div className="w-4 shrink-0 pt-0.5"><StateIcon state={state} /></div>
      <div className="min-w-0">
        <div className="text-sm font-medium text-foreground">{title}</div>
        <div className="break-words text-xs text-mesh-text-dim">{detail}</div>
      </div>
    </div>
  );
}

function TlsHelp({ plans }: { plans: CaddyPrecheck["tls"] }) {
  const bad = plans.find((p) => p.mode === "uncovered" || p.mode === "invalid");
  if (bad) return <span className="text-status-offline">{tlsLabel(bad)}: no certificate can be issued</span>;
  const p = plans[0];
  return (
    <span>
      <span className="text-status-online">✓</span> TLS is automatic: {tlsLabel(p)}
      {p.mode === "acme" && p.subject_hosts > 0 ? `, certificate already used by ${p.subject_hosts} host${p.subject_hosts > 1 ? "s" : ""}` : ""}
    </span>
  );
}

function TlsDetail({ plans }: { plans: CaddyPrecheck["tls"] }) {
  const seen = new Set<string>();
  return (
    <>
      {plans
        .filter((p) => {
          const k = p.subject ?? p.name;
          if (seen.has(k)) return false;
          seen.add(k);
          return true;
        })
        .map((p) => (
          <span key={p.name} className={`block ${p.mode === "uncovered" || p.mode === "invalid" ? "text-status-offline" : ""}`}>
            {p.mode === "acme"
              ? `${p.subject}: Let's Encrypt, DNS-01. ${p.subject_hosts ? `Already used by ${p.subject_hosts} host${p.subject_hosts > 1 ? "s" : ""}, nothing to wait for.` : "Issued on first use (about a minute)."}`
              : p.mode === "internal"
                ? `${p.subject}: Caddy internal CA. Private TLD, clients must trust the Caddy root.`
                : p.mode === "uncovered"
                  ? `${p.name}: zone ${p.zone} is not in the DNS token zones. Add the zone in Caddy settings first.`
                  : tlsLabel(p)}
          </span>
        ))}
    </>
  );
}

function upstreamDetail(f: NewHostForm, r: CaddyTestResult | null, err: string | null, ready: boolean): React.ReactNode {
  if (!ready) return "Probed from Panoptikon once the address is entered.";
  if (err) return err;
  if (!r) return `Probing ${upstreamText(f)}…`;
  if (!r.valid && !r.upstream) return "Not probed: fix the definition first.";
  if (!r.upstream) return "Not probed.";
  if (!r.upstream.reachable) return `${upstreamText(f)}: unreachable (${r.upstream.error ?? "no answer"})`;
  const http = r.upstream_http;
  const httpPart = http?.status ? ` · HTTP ${http.status}` : http?.error ? ` · HTTP: ${http.error}` : "";
  return `${upstreamText(f)} accepts connections · ${r.upstream.latency_ms ?? "?"} ms${httpPart}`;
}

function FieldDiff({ rows }: { rows: [string, string][] }) {
  return (
    <div className="grid grid-cols-[minmax(0,9rem)_auto_auto_minmax(0,1fr)] items-baseline gap-x-3 gap-y-1 text-xs" data-testid="field-diff">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <span className="text-mesh-text-dim">{k}</span>
          <span className="text-mesh-text-mute">—</span>
          <span className="text-mesh-text-mute">→</span>
          <span className="break-all font-mono text-status-online">{v}</span>
        </div>
      ))}
    </div>
  );
}
