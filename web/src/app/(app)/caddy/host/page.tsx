"use client";

import { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import {
  ArrowLeft,
  FlaskConical,
  History,
  Loader2,
  Plus,
  RotateCcw,
  Save,
  ScrollText,
  Trash2,
} from "lucide-react";
import { toast } from "sonner";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { PageTransition } from "@/components/PageTransition";
import { DiffView } from "@/components/caddy/DiffView";
import { AccessLogPanel } from "@/components/caddy/AccessLogPanel";
import {
  createCaddyProxyHost,
  fetchCaddyAccessLists,
  fetchCaddyHostHistory,
  fetchCaddyProxyHost,
  fetchCaddySettings,
  fetchCaddyUpstreamCandidates,
  restoreCaddyHostRevision,
  testCaddyHost,
  updateCaddyProxyHost,
} from "@/lib/api";
import {
  hostToRequest,
  type CaddyAccessList,
  type CaddyCertSummary,
  type CaddyHostRevision,
  type CaddyPathRoute,
  type CaddyProxyHost,
  type CaddyProxyHostRequest,
  type CaddyTestResult,
  type CaddyUpstreamCandidate,
} from "@/lib/types";

const PRIVATE_TLDS = ["ok", "main", "mox", "lan", "local", "home", "internal", "arpa", "localhost", "test", "invalid"];

interface Form {
  domain: string;
  aliases: string;
  kind: "proxy" | "redirect";
  forward_scheme: string;
  forward_host: string;
  forward_port: string;
  redirect_to: string;
  redirect_code: string;
  redirect_preserve_path: boolean;
  tls_enabled: boolean;
  force_https: boolean;
  hsts: boolean;
  hsts_subdomains: boolean;
  block_exploits: boolean;
  upstream_tls_insecure: boolean;
  upstream_sni: string;
  upstream_host_header: string;
  upstream_read_timeout_ms?: number | null;
  upstream_write_timeout_ms?: number | null;
  access_list_id: string;
  path_routes: CaddyPathRoute[];
  request_headers: string;
  request_headers_delete: string;
  extra_headers: string;
  response_headers_delete: string;
  max_body_mb: string;
  flush_immediately: boolean;
  fallback_upstream: string;
  fallback_host_header: string;
  custom_routes: string;
  tags: string;
  notes: string;
  needs_review: boolean;
}

/** Smart defaults: HTTPS with HSTS for public names, plain HTTP for fake TLDs. */
function blankForm(): Form {
  return {
    domain: "",
    aliases: "",
    kind: "proxy",
    forward_scheme: "http",
    forward_host: "",
    forward_port: "80",
    redirect_to: "",
    redirect_code: "301",
    redirect_preserve_path: true,
    tls_enabled: true,
    force_https: true,
    hsts: true,
    hsts_subdomains: false,
    block_exploits: false,
    upstream_tls_insecure: false,
    upstream_sni: "",
    upstream_host_header: "",
    access_list_id: "",
    path_routes: [],
    request_headers: "",
    request_headers_delete: "",
    extra_headers: "",
    response_headers_delete: "",
    max_body_mb: "",
    flush_immediately: false,
    fallback_upstream: "",
    fallback_host_header: "",
    custom_routes: "",
    tags: "",
    notes: "",
    needs_review: false,
  };
}

const headerText = (m: Record<string, string>) =>
  Object.entries(m)
    .map(([k, v]) => `${k}: ${v}`)
    .join("\n");
const list = (s: string) =>
  s
    .split(/[\s,]+/)
    .map((x) => x.trim())
    .filter(Boolean);

function formFromHost(h: CaddyProxyHost): Form {
  return {
    domain: h.domain,
    aliases: h.aliases.join(", "),
    kind: h.kind,
    forward_scheme: h.forward_scheme,
    forward_host: h.forward_host,
    forward_port: String(h.forward_port || ""),
    redirect_to: h.redirect_to ?? "",
    redirect_code: String(h.redirect_code),
    redirect_preserve_path: h.redirect_preserve_path,
    tls_enabled: h.tls_enabled,
    force_https: h.force_https,
    hsts: h.hsts,
    hsts_subdomains: h.hsts_subdomains,
    block_exploits: h.block_exploits,
    upstream_tls_insecure: h.upstream_tls_insecure,
    upstream_sni: h.upstream_sni ?? "",
    upstream_host_header: h.upstream_host_header ?? "",
    upstream_read_timeout_ms: h.upstream_read_timeout_ms,
    upstream_write_timeout_ms: h.upstream_write_timeout_ms,
    access_list_id: h.access_list_id ?? "",
    path_routes: h.path_routes,
    request_headers: headerText(h.request_headers),
    request_headers_delete: h.request_headers_delete.join(", "),
    extra_headers: headerText(h.extra_headers),
    response_headers_delete: h.response_headers_delete.join(", "),
    max_body_mb: h.max_body_bytes ? String(Math.round(h.max_body_bytes / 1048576)) : "",
    flush_immediately: h.flush_immediately,
    fallback_upstream: h.fallback_upstream ?? "",
    fallback_host_header: h.fallback_host_header ?? "",
    custom_routes: h.custom_routes.length ? JSON.stringify(h.custom_routes, null, 2) : "",
    tags: h.tags.join(", "),
    notes: h.notes ?? "",
    needs_review: h.needs_review,
  };
}

function parseHeaders(text: string): Record<string, string> | string {
  const out: Record<string, string> = {};
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line) continue;
    const i = line.indexOf(":");
    if (i <= 0) return `Invalid header line: "${line}" (expected Name: value)`;
    out[line.slice(0, i).trim()] = line.slice(i + 1).trim();
  }
  return out;
}

function toRequest(f: Form): CaddyProxyHostRequest | string {
  const req = parseHeaders(f.request_headers);
  if (typeof req === "string") return req;
  const resp = parseHeaders(f.extra_headers);
  if (typeof resp === "string") return resp;
  let custom: unknown[] = [];
  if (f.custom_routes.trim()) {
    try {
      const v = JSON.parse(f.custom_routes);
      if (!Array.isArray(v)) return "Custom routes must be a JSON array of Caddy routes";
      custom = v;
    } catch {
      return "Custom routes are not valid JSON";
    }
  }
  const mb = f.max_body_mb.trim() ? Number(f.max_body_mb) : null;
  if (mb !== null && (!Number.isFinite(mb) || mb <= 0)) return "Max body size must be a positive number of MB";
  return {
    domain: f.domain.trim(),
    aliases: list(f.aliases),
    kind: f.kind,
    forward_scheme: f.forward_scheme,
    forward_host: f.kind === "proxy" ? f.forward_host.trim() : "",
    forward_port: f.kind === "proxy" ? parseInt(f.forward_port, 10) || 0 : 0,
    redirect_to: f.kind === "redirect" ? f.redirect_to.trim() : null,
    redirect_code: parseInt(f.redirect_code, 10) || 301,
    redirect_preserve_path: f.redirect_preserve_path,
    tls_enabled: f.tls_enabled,
    force_https: f.force_https,
    hsts: f.hsts,
    hsts_subdomains: f.hsts_subdomains,
    block_exploits: f.block_exploits,
    upstream_tls_insecure: f.upstream_tls_insecure,
    upstream_sni: f.upstream_sni.trim() || null,
    upstream_host_header: f.upstream_host_header.trim() || null,
    upstream_read_timeout_ms: f.upstream_read_timeout_ms,
    upstream_write_timeout_ms: f.upstream_write_timeout_ms,
    access_list_id: f.access_list_id || null,
    path_routes: f.path_routes,
    request_headers: req,
    request_headers_delete: list(f.request_headers_delete),
    extra_headers: resp,
    response_headers_delete: list(f.response_headers_delete),
    max_body_bytes: mb ? Math.round(mb * 1048576) : null,
    flush_immediately: f.flush_immediately,
    fallback_upstream: f.fallback_upstream.trim() || null,
    fallback_host_header: f.fallback_host_header.trim() || null,
    custom_routes: custom,
    tags: list(f.tags),
    notes: f.notes.trim() || null,
  };
}

export default function HostPage() {
  return (
    <Suspense fallback={<Skeleton className="mx-auto mt-8 h-64 max-w-6xl bg-mesh-surface-1" />}>
      <HostEditor />
    </Suspense>
  );
}

function HostEditor() {
  const router = useRouter();
  const params = useSearchParams();
  const id = params.get("id");
  const cloneId = params.get("clone");
  const [existing, setExisting] = useState<CaddyProxyHost | null>(null);
  const [form, setForm] = useState<Form | null>(id || cloneId ? null : blankForm());
  const [zones, setZones] = useState<string[]>([]);
  const [acls, setAcls] = useState<CaddyAccessList[]>([]);
  const [candidates, setCandidates] = useState<CaddyUpstreamCandidate[]>([]);
  const [test, setTest] = useState<CaddyTestResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [confirm, setConfirm] = useState<CaddyTestResult | null>(null);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [history, setHistory] = useState<CaddyHostRevision[] | null>(null);
  const [touchedTls, setTouchedTls] = useState(false);

  const loadHistory = useCallback(async () => {
    if (!id) return;
    try {
      setHistory(await fetchCaddyHostHistory(id));
    } catch {
      setHistory([]);
    }
  }, [id]);

  useEffect(() => {
    fetchCaddySettings()
      .then((s) => setZones(list(s.caddy_acme_zones)))
      .catch(() => undefined);
    fetchCaddyAccessLists().then(setAcls).catch(() => undefined);
    fetchCaddyUpstreamCandidates().then(setCandidates).catch(() => undefined);
    const src = id ?? cloneId;
    if (src) {
      fetchCaddyProxyHost(src)
        .then((h) => {
          if (id) setExisting(h);
          const f = formFromHost(h);
          if (cloneId) {
            f.domain = "";
            f.aliases = "";
            f.needs_review = false;
          }
          setForm(f);
        })
        .catch(() => toast.error("Host not found"));
    }
    loadHistory();
  }, [id, cloneId, loadHistory]);

  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => (f ? { ...f, [k]: v } : f));

  // New host: pick TLS from the domain (public zone → HTTPS + HSTS, fake TLD → HTTP).
  function onDomain(v: string) {
    set("domain", v);
    if (existing || touchedTls) return;
    const tld = v.trim().toLowerCase().split(".").pop() ?? "";
    const isPrivate = PRIVATE_TLDS.includes(tld);
    setForm((f) => (f ? { ...f, domain: v, tls_enabled: !isPrivate, hsts: !isPrivate, force_https: true } : f));
  }

  const zoneWarning = useMemo(() => {
    if (!form || !form.tls_enabled || zones.length === 0) return null;
    const labels = form.domain.trim().toLowerCase().split(".");
    if (labels.length < 2 || PRIVATE_TLDS.includes(labels[labels.length - 1])) return null;
    const reg = labels.slice(-2).join(".");
    return zones.includes(reg) ? null : `${reg} is not in the DNS token zones (${zones.join(", ")}): no certificate can be issued`;
  }, [form, zones]);

  const pickedCandidate = useMemo(
    () => candidates.find((c) => c.ip === form?.forward_host),
    [candidates, form?.forward_host],
  );

  async function runTest(): Promise<CaddyTestResult | null> {
    if (!form) return null;
    const req = toRequest(form);
    if (typeof req === "string") {
      setFormError(req);
      return null;
    }
    setFormError(null);
    setTesting(true);
    try {
      const r = await testCaddyHost(req, id ?? undefined);
      setTest(r);
      if (!r.valid) setFormError(r.error);
      return r;
    } catch (e) {
      setFormError(e instanceof Error ? e.message : "Test failed");
      return null;
    } finally {
      setTesting(false);
    }
  }

  async function onSave() {
    if (!form) return;
    if (!form.domain.trim()) return setFormError("Domain is required");
    if (form.kind === "proxy" && !form.forward_host.trim()) return setFormError("Forward host is required");
    const r = await runTest();
    if (r?.valid) setConfirm(r);
  }

  async function commit() {
    if (!form) return;
    const req = toRequest(form);
    if (typeof req === "string") return setFormError(req);
    setSaving(true);
    try {
      if (existing) {
        const body = {
          ...hostToRequest(existing),
          ...req,
          ...(existing.source === "npm-import" ? { needs_review: form.needs_review } : {}),
        };
        const h = await updateCaddyProxyHost(existing.id, body);
        setExisting(h);
        setForm(formFromHost(h));
        toast.success(`Updated ${h.domain}`);
        loadHistory();
      } else {
        const h = await createCaddyProxyHost(req);
        toast.success(`Created ${h.domain}`);
        router.replace(`/caddy/host/?id=${h.id}`);
      }
      setConfirm(null);
    } catch (e) {
      setConfirm(null);
      setFormError(e instanceof Error ? e.message : "Failed to save proxy host");
    } finally {
      setSaving(false);
    }
  }

  async function restore(rev: CaddyHostRevision) {
    if (!id) return;
    try {
      const h = await restoreCaddyHostRevision(id, rev.id);
      setExisting(h);
      setForm(formFromHost(h));
      toast.success(`Restored the state before #${rev.id} (${rev.action})`);
      loadHistory();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Restore failed");
    }
  }

  if (!form) {
    return (
      <div className="mx-auto max-w-6xl space-y-4 py-8">
        <Skeleton className="h-10 w-1/3 bg-mesh-surface-1" />
        <Skeleton className="h-64 w-full bg-mesh-surface-1" />
      </div>
    );
  }

  const title = existing ? existing.domain : cloneId ? "Clone host" : "New host";

  return (
    <PageTransition>
      <div className="mx-auto max-w-6xl space-y-6 py-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <Link href="/caddy/" className="text-mesh-text-dim hover:text-white" aria-label="Back to hosts">
              <ArrowLeft className="h-4 w-4" />
            </Link>
            <h1 className="t-h1 text-white" data-testid="host-title">{title}</h1>
            {existing && (
              <Badge variant="outline" className={existing.enabled ? "border-[#4ade80]/30 text-[#4ade80]" : "text-mesh-text-mute"}>
                {existing.enabled ? "enabled" : "disabled"}
              </Badge>
            )}
            {existing?.source === "npm-import" && <Badge variant="outline">NPM</Badge>}
          </div>
          <div className="flex gap-2">
            <Button variant="outline" size="sm" onClick={runTest} disabled={testing}>
              {testing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <FlaskConical className="mr-1.5 h-3.5 w-3.5" />}
              Test
            </Button>
            <Button size="sm" onClick={onSave} disabled={saving || testing}>
              <Save className="mr-1.5 h-3.5 w-3.5" />
              {existing ? "Update" : "Create"}
            </Button>
          </div>
        </div>

        {formError && (
          <div className="rounded-md border border-[#fb7185]/30 bg-[#fb7185]/10 px-3 py-2 text-xs text-[#fb7185]" data-testid="form-error">
            {formError}
          </div>
        )}

        <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]">
          <div className="space-y-6">
            <Section title="Host" description="The names this route answers on.">
              <Field id="domain" label="Domain">
                <Input id="domain" value={form.domain} onChange={(e) => onDomain(e.target.value)} placeholder="app.example.com" />
              </Field>
              <Field id="aliases" label="Aliases" hint="Extra names for the same route. `*.` matches exactly one label.">
                <Input id="aliases" value={form.aliases} onChange={(e) => set("aliases", e.target.value)} placeholder="www.app.example.com" />
              </Field>
              <Field id="kind" label="Type">
                <Select value={form.kind} onValueChange={(v) => set("kind", v as Form["kind"])}>
                  <SelectTrigger id="kind" className="h-9">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="proxy">Reverse proxy</SelectItem>
                    <SelectItem value="redirect">Redirect</SelectItem>
                  </SelectContent>
                </Select>
              </Field>
            </Section>

            {form.kind === "proxy" ? (
              <Section title="Upstream" description="Pick a discovered device and port, or type it.">
                {candidates.length > 0 && (
                  <Field id="upstream-picker" label="From inventory">
                    <Select
                      value={pickedCandidate?.ip ?? ""}
                      onValueChange={(ip) => {
                        set("forward_host", ip);
                        const c = candidates.find((x) => x.ip === ip);
                        const port = c?.ports[0]?.port;
                        if (port) set("forward_port", String(port));
                      }}
                    >
                      <SelectTrigger id="upstream-picker" className="h-9">
                        <SelectValue placeholder="Choose a device…" />
                      </SelectTrigger>
                      <SelectContent>
                        {candidates.map((c) => (
                          <SelectItem key={`${c.device_id}-${c.ip}`} value={c.ip}>
                            {c.name} — {c.ip}
                            {c.online ? "" : " (offline)"}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </Field>
                )}
                {pickedCandidate && (pickedCandidate.ports.length > 0 || pickedCandidate.used_ports.length > 0) && (
                  <div className="flex flex-wrap gap-1" data-testid="port-chips">
                    {pickedCandidate.ports.map((p) => (
                      <button key={p.port} type="button" onClick={() => set("forward_port", String(p.port))}
                        className="rounded border border-mesh-border-strong px-1.5 py-0.5 text-[11px] text-mesh-text hover:border-mesh-primary">
                        {p.port} {p.service}
                      </button>
                    ))}
                    {pickedCandidate.used_ports.map((p) => (
                      <span key={`u${p}`} className="rounded border border-dashed border-mesh-border-strong px-1.5 py-0.5 text-[11px] text-mesh-text-mute" title="already proxied">
                        {p} in use
                      </span>
                    ))}
                  </div>
                )}
                <div className="grid grid-cols-[6rem_minmax(0,1fr)_6rem] gap-3">
                  <Field id="forward-scheme" label="Scheme">
                    <Select value={form.forward_scheme} onValueChange={(v) => set("forward_scheme", v)}>
                      <SelectTrigger id="forward-scheme" className="h-9">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="http">http</SelectItem>
                        <SelectItem value="https">https</SelectItem>
                      </SelectContent>
                    </Select>
                  </Field>
                  <Field id="forward-host" label="Host">
                    <Input id="forward-host" value={form.forward_host} onChange={(e) => set("forward_host", e.target.value)} placeholder="10.0.0.5" />
                  </Field>
                  <Field id="forward-port" label="Port">
                    <Input id="forward-port" type="number" min={1} max={65535} value={form.forward_port} onChange={(e) => set("forward_port", e.target.value)} />
                  </Field>
                </div>
                {form.forward_scheme === "https" && (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <Toggle id="upstream-tls-insecure" label="Skip upstream certificate verification" value={form.upstream_tls_insecure} onChange={(v) => set("upstream_tls_insecure", v)} />
                    <Field id="upstream-sni" label="Upstream SNI" hint="{http.request.host} sends the client's name">
                      <Input id="upstream-sni" value={form.upstream_sni} onChange={(e) => set("upstream_sni", e.target.value)} />
                    </Field>
                  </div>
                )}
              </Section>
            ) : (
              <Section title="Redirect">
                <Field id="redirect-to" label="Target">
                  <Input id="redirect-to" value={form.redirect_to} onChange={(e) => set("redirect_to", e.target.value)} placeholder="https://example.org" />
                </Field>
                <div className="grid gap-3 sm:grid-cols-2">
                  <Field id="redirect-code" label="Code">
                    <Select value={form.redirect_code} onValueChange={(v) => set("redirect_code", v)}>
                      <SelectTrigger id="redirect-code" className="h-9">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {["301", "302", "307", "308"].map((c) => (
                          <SelectItem key={c} value={c}>{c}</SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </Field>
                  <Toggle id="redirect-preserve-path" label="Keep path and query" value={form.redirect_preserve_path} onChange={(v) => set("redirect_preserve_path", v)} />
                </div>
              </Section>
            )}

            <Section title="TLS & security">
              <div className="grid gap-3 sm:grid-cols-2">
                <Toggle id="tls-enabled" label="HTTPS (certificate automatic)" value={form.tls_enabled} onChange={(v) => { setTouchedTls(true); set("tls_enabled", v); }} />
                <Toggle id="force-https" label="Redirect HTTP to HTTPS" value={form.force_https} onChange={(v) => set("force_https", v)} />
                <Toggle id="hsts" label="HSTS" value={form.hsts} onChange={(v) => set("hsts", v)} />
                <Toggle id="hsts-subdomains" label="HSTS includeSubDomains" value={form.hsts_subdomains} onChange={(v) => set("hsts_subdomains", v)} />
                <Toggle id="block-exploits" label="Block common exploits (NPM rules)" value={form.block_exploits} onChange={(v) => set("block_exploits", v)} />
                <Field id="access-list" label="Access list">
                  <Select value={form.access_list_id || "none"} onValueChange={(v) => set("access_list_id", v === "none" ? "" : v)}>
                    <SelectTrigger id="access-list" className="h-9">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="none">Open to everyone</SelectItem>
                      {acls.map((a) => (
                        <SelectItem key={a.id} value={a.id}>{a.name}</SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </Field>
              </div>
              {zoneWarning && <p className="text-xs text-[#fbbf24]" data-testid="zone-warning">{zoneWarning}</p>}
              <p className="text-[11px] text-mesh-text-mute">WebSockets and HTTP/2 work without configuration.</p>
            </Section>

            <details className="mesh-card rounded-md" open={form.path_routes.length > 0 || !!form.fallback_upstream || !!form.custom_routes}>
              <summary className="cursor-pointer px-4 py-3 text-sm font-medium text-white">Advanced</summary>
              <div className="space-y-4 px-4 pb-4">
                <div className="space-y-2">
                  <div className="flex items-center justify-between">
                    <Label className="text-xs text-mesh-text-dim">Path routes</Label>
                    <Button size="sm" variant="ghost" onClick={() => set("path_routes", [...form.path_routes, { path: "/api/*", kind: "proxy", upstream: "", scheme: "http", strip_prefix: false }])}>
                      <Plus className="mr-1 h-3 w-3" /> Add path route
                    </Button>
                  </div>
                  <p className="text-[11px] text-mesh-text-mute">Exact match with wildcards: /api/* matches /api/anything but not /api.</p>
                  {form.path_routes.map((r, i) => (
                    <div key={i} className="grid grid-cols-[minmax(0,1fr)_6.5rem_minmax(0,1fr)_auto] items-end gap-2">
                      <Input id={`path-route-path-${i}`} value={r.path} aria-label="Path" onChange={(e) => set("path_routes", form.path_routes.map((x, j) => (j === i ? { ...x, path: e.target.value } : x)))} />
                      <Select value={r.kind} onValueChange={(v) => set("path_routes", form.path_routes.map((x, j) => (j === i ? { ...x, kind: v as CaddyPathRoute["kind"] } : x)))}>
                        <SelectTrigger className="h-9" aria-label="Kind"><SelectValue /></SelectTrigger>
                        <SelectContent>
                          <SelectItem value="proxy">proxy</SelectItem>
                          <SelectItem value="redirect">redirect</SelectItem>
                        </SelectContent>
                      </Select>
                      <Input
                        id={`path-route-upstream-${i}`}
                        aria-label={r.kind === "proxy" ? "Upstream host:port" : "Redirect to"}
                        placeholder={r.kind === "proxy" ? "10.0.0.5:8081" : "/elsewhere"}
                        value={r.kind === "proxy" ? r.upstream ?? "" : r.redirect_to ?? ""}
                        onChange={(e) => set("path_routes", form.path_routes.map((x, j) => (j === i ? (r.kind === "proxy" ? { ...x, upstream: e.target.value } : { ...x, redirect_to: e.target.value }) : x)))}
                      />
                      <Button variant="ghost" size="sm" aria-label="Remove path route" onClick={() => set("path_routes", form.path_routes.filter((_, j) => j !== i))}>
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  ))}
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <Field id="request-headers" label="Request headers (Name: value)">
                    <Textarea id="request-headers" rows={3} value={form.request_headers} onChange={(e) => set("request_headers", e.target.value)} />
                  </Field>
                  <Field id="extra-headers" label="Response headers (Name: value)">
                    <Textarea id="extra-headers" rows={3} value={form.extra_headers} onChange={(e) => set("extra_headers", e.target.value)} />
                  </Field>
                  <Field id="request-headers-delete" label="Remove request headers">
                    <Input id="request-headers-delete" value={form.request_headers_delete} onChange={(e) => set("request_headers_delete", e.target.value)} />
                  </Field>
                  <Field id="response-headers-delete" label="Remove response headers">
                    <Input id="response-headers-delete" value={form.response_headers_delete} onChange={(e) => set("response_headers_delete", e.target.value)} />
                  </Field>
                  <Field id="upstream-host-header" label="Upstream Host header">
                    <Input id="upstream-host-header" value={form.upstream_host_header} onChange={(e) => set("upstream_host_header", e.target.value)} />
                  </Field>
                  <Field id="max-body" label="Max request body (MB)" hint="Empty = unlimited">
                    <Input id="max-body" value={form.max_body_mb} onChange={(e) => set("max_body_mb", e.target.value)} />
                  </Field>
                  <Toggle id="flush-immediately" label="Stream responses (SSE, no buffering)" value={form.flush_immediately} onChange={(v) => set("flush_immediately", v)} />
                  <div />
                  <Field id="fallback-upstream" label="Fallback upstream" hint="Used when the primary fails; a partly read request body is not replayed.">
                    <Input id="fallback-upstream" value={form.fallback_upstream} onChange={(e) => set("fallback_upstream", e.target.value)} placeholder="https://backup.example.com" />
                  </Field>
                  <Field id="fallback-host-header" label="Fallback Host / SNI">
                    <Input id="fallback-host-header" value={form.fallback_host_header} onChange={(e) => set("fallback_host_header", e.target.value)} />
                  </Field>
                </div>
                <Field id="custom-routes" label="Custom Caddy routes (JSON array)" hint="Raw routes placed before path routes — for nginx advanced_config without a typed field.">
                  <Textarea id="custom-routes" rows={4} className="font-mono text-xs" value={form.custom_routes} onChange={(e) => set("custom_routes", e.target.value)} />
                </Field>
              </div>
            </details>

            <Section title="Notes">
              <Field id="tags" label="Tags">
                <Input id="tags" value={form.tags} onChange={(e) => set("tags", e.target.value)} placeholder="media, lan-only" />
              </Field>
              <Field id="notes" label="Notes">
                <Textarea id="notes" rows={3} value={form.notes} onChange={(e) => set("notes", e.target.value)} />
              </Field>
              {existing?.source === "npm-import" && (
                <div className="space-y-2">
                  {existing.npm_advanced_config && (
                    <pre data-testid="npm-advanced-config" className="mesh-card-2 max-h-40 overflow-auto rounded-md p-2 font-mono text-[11px] text-mesh-text-dim">
                      {existing.npm_advanced_config}
                    </pre>
                  )}
                  {existing.review_reasons.length > 0 && (
                    <ul className="list-disc pl-4 text-[11px] text-[#fbbf24]">
                      {existing.review_reasons.map((r) => (
                        <li key={r}>{r}</li>
                      ))}
                    </ul>
                  )}
                  <Toggle id="needs-review" label="Needs review" value={form.needs_review} onChange={(v) => set("needs_review", v)} />
                </div>
              )}
            </Section>
          </div>

          <div className="space-y-6">
            <TestPanel result={test} testing={testing} />
            {id && <AccessLogPanel hostId={id} />}
            {id && (
              <Card>
                <CardHeader className="pb-2">
                  <CardTitle className="flex items-center gap-2 text-sm text-white">
                    <History className="h-4 w-4" /> History
                  </CardTitle>
                </CardHeader>
                <CardContent className="space-y-2" data-testid="host-history">
                  {history === null ? (
                    <Skeleton className="h-10 w-full bg-mesh-surface-1" />
                  ) : history.length === 0 ? (
                    <p className="text-xs text-mesh-text-mute">No changes recorded yet.</p>
                  ) : (
                    history.map((r) => (
                      <details key={r.id} className="mesh-card-2 rounded-md px-2 py-1.5" data-testid="revision">
                        <summary className="flex cursor-pointer items-center justify-between gap-2 text-xs">
                          <span className="text-mesh-text">
                            #{r.id} {r.action} <span className="text-mesh-text-mute">· {r.actor} · {r.created_at}</span>
                          </span>
                          {r.restorable && (
                            <Button size="sm" variant="ghost" className="h-6 px-2 text-[11px]" onClick={(e) => { e.preventDefault(); restore(r); }} aria-label={`Undo #${r.id}`}>
                              <RotateCcw className="mr-1 h-3 w-3" /> Undo
                            </Button>
                          )}
                        </summary>
                        <DiffView diff={r.diff} maxHeight="12rem" />
                      </details>
                    ))
                  )}
                </CardContent>
              </Card>
            )}
          </div>
        </div>

        <Dialog open={confirm !== null} onOpenChange={(o) => !o && setConfirm(null)}>
          <DialogContent className="sm:max-w-3xl" data-testid="save-confirm">
            <DialogHeader>
              <DialogTitle className="text-white">Save {form.domain}</DialogTitle>
              <DialogDescription>
                This route replaces what Caddy serves for the host (when the host is enabled and Caddy is managed the
                whole config is pushed atomically; a rejected config leaves Caddy unchanged).
              </DialogDescription>
            </DialogHeader>
            {confirm?.route ? (
              <DiffView diff={confirm.route.diff} testId="save-diff" />
            ) : (
              <p className="text-xs text-mesh-text-mute">No route preview.</p>
            )}
            {confirm?.upstream && !confirm.upstream.reachable && (
              <p className="text-xs text-[#fbbf24]">Upstream is not reachable from Panoptikon ({confirm.upstream.error}).</p>
            )}
            <div className="flex justify-end gap-2">
              <Button variant="outline" onClick={() => setConfirm(null)}>Cancel</Button>
              <Button onClick={commit} disabled={saving}>
                {saving && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                Save &amp; push
              </Button>
            </div>
          </DialogContent>
        </Dialog>
      </div>
    </PageTransition>
  );
}

function Section({ title, description, children }: { title: string; description?: string; children: React.ReactNode }) {
  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm font-medium text-white">{title}</CardTitle>
        {description && <CardDescription className="text-xs text-mesh-text-mute">{description}</CardDescription>}
      </CardHeader>
      <CardContent className="space-y-3">{children}</CardContent>
    </Card>
  );
}

function Field({ id, label, hint, children }: { id: string; label: string; hint?: string; children: React.ReactNode }) {
  return (
    <div className="space-y-1.5">
      <Label htmlFor={id} className="text-xs text-mesh-text-dim">{label}</Label>
      {children}
      {hint && <p className="text-[11px] text-mesh-text-mute">{hint}</p>}
    </div>
  );
}

function Toggle({ id, label, value, onChange }: { id: string; label: string; value: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="flex items-center gap-3">
      <Switch id={id} checked={value} onCheckedChange={onChange} />
      <Label htmlFor={id} className="text-sm text-mesh-text">{label}</Label>
    </div>
  );
}

function CertLine({ label, c }: { label: string; c: CaddyCertSummary | null }) {
  if (!c) return null;
  const ok = !c.error && c.covers_name;
  return (
    <div className="flex items-start justify-between gap-2 text-xs">
      <span className="text-mesh-text-dim">{label}</span>
      <span className={ok ? "text-[#4ade80]" : "text-[#fb7185]"}>
        {c.error
          ? c.error
          : `${c.covers_name ? "covers the name" : "does not cover the name"} · ${c.days_remaining}d · ${c.chain_valid ? "trusted" : "untrusted chain"}`}
      </span>
    </div>
  );
}

function TestPanel({ result, testing }: { result: CaddyTestResult | null; testing: boolean }) {
  return (
    <Card>
      <CardHeader className="pb-2">
        <CardTitle className="flex items-center gap-2 text-sm text-white">
          <FlaskConical className="h-4 w-4" /> Test before save
        </CardTitle>
        <CardDescription className="text-xs text-mesh-text-mute">
          Validation, upstream from Panoptikon, TLS on Caddy for the name and its lane, and the route Caddy would get.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-2" data-testid="test-panel">
        {testing ? (
          <Skeleton className="h-16 w-full bg-mesh-surface-1" data-testid="test-skeleton" />
        ) : !result ? (
          <p className="text-xs text-mesh-text-mute">Press Test (or Create/Update) to run the checks.</p>
        ) : (
          <>
            <div className="flex justify-between text-xs" data-testid="test-valid">
              <span className="text-mesh-text-dim">Definition</span>
              <span className={result.valid ? "text-[#4ade80]" : "text-[#fb7185]"}>{result.valid ? "valid" : result.error}</span>
            </div>
            {result.upstream && (
              <div className="flex justify-between text-xs" data-testid="test-upstream">
                <span className="text-mesh-text-dim">Upstream</span>
                <span className={result.upstream.reachable ? "text-[#4ade80]" : "text-[#fb7185]"}>
                  {result.upstream.reachable
                    ? `reachable · ${result.upstream.latency_ms} ms${result.upstream_http?.status ? ` · HTTP ${result.upstream_http.status}` : ""}`
                    : `unreachable · ${result.upstream.error}`}
                </span>
              </div>
            )}
            <CertLine label="TLS on Caddy" c={result.caddy_cert} />
            <CertLine label={`Lane ${result.lane_name ?? ""}`} c={result.lane_cert} />
            {result.route && (
              <details>
                <summary className="cursor-pointer text-xs text-mesh-primary">
                  <ScrollText className="mr-1 inline h-3 w-3" />
                  Caddy route {result.route.live ? "(diff vs live)" : "(new)"}
                </summary>
                <DiffView diff={result.route.diff} maxHeight="16rem" testId="test-route-diff" />
              </details>
            )}
          </>
        )}
      </CardContent>
    </Card>
  );
}
