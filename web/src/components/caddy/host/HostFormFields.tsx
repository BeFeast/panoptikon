"use client";

import { useMemo } from "react";
import { Plus, Trash2 } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { CaddyAccessList, CaddyPathRoute, CaddyProxyHost, CaddyUpstreamCandidate } from "@/lib/types";
import { PRIVATE_TLDS, timeoutSeconds, withTimeoutSeconds, type HostForm } from "./host-form";

export type SetField = <K extends keyof HostForm>(k: K, v: HostForm[K]) => void;

/** Warning when HTTPS is on but the registrable domain is outside the DNS token zones. */
export function useZoneWarning(form: HostForm | null, zones: string[]) {
  return useMemo(() => {
    if (!form || !form.tls_enabled || zones.length === 0) return null;
    const labels = form.domain.trim().toLowerCase().split(".");
    if (labels.length < 2 || PRIVATE_TLDS.includes(labels[labels.length - 1])) return null;
    const reg = labels.slice(-2).join(".");
    return zones.includes(reg) ? null : `${reg} is not in the DNS token zones (${zones.join(", ")}): no certificate can be issued`;
  }, [form, zones]);
}

/**
 * Every field of a proxy host the backend stores. Shared by the new-host
 * page and the Edit tab of an existing host; element ids are stable (tests).
 */
export function HostFormFields({
  form,
  set,
  setForm,
  existing,
  acls,
  candidates,
  zoneWarning,
  onDomain,
  onTlsTouched,
}: {
  form: HostForm;
  set: SetField;
  setForm: (f: HostForm) => void;
  existing: CaddyProxyHost | null;
  acls: CaddyAccessList[];
  candidates: CaddyUpstreamCandidate[];
  zoneWarning: string | null;
  onDomain: (v: string) => void;
  onTlsTouched: () => void;
}) {
  const picked = candidates.find((c) => c.ip === form.forward_host);
  return (
    <div className="space-y-6">
      <Section title="Host" description="The names this route answers on.">
        <Field id="domain" label="Domain">
          <Input id="domain" value={form.domain} onChange={(e) => onDomain(e.target.value)} placeholder="app.example.com" />
        </Field>
        <Field id="aliases" label="Aliases" hint="Extra names for the same route. `*.` matches exactly one label.">
          <Input id="aliases" value={form.aliases} onChange={(e) => set("aliases", e.target.value)} placeholder="www.app.example.com" />
        </Field>
        <Field id="kind" label="Type">
          <Select value={form.kind} onValueChange={(v) => set("kind", v as HostForm["kind"])}>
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
                value={picked?.ip ?? ""}
                onValueChange={(ip) => {
                  const c = candidates.find((x) => x.ip === ip);
                  const port = c?.ports[0]?.port;
                  setForm({ ...form, forward_host: ip, forward_port: port ? String(port) : form.forward_port });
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
          {picked && (picked.ports.length > 0 || picked.used_ports.length > 0) && (
            <div className="flex flex-wrap gap-1" data-testid="port-chips">
              {picked.ports.map((p) => (
                <button
                  key={p.port}
                  type="button"
                  onClick={() => set("forward_port", String(p.port))}
                  className="rounded border border-mesh-border-strong px-1.5 py-0.5 text-[11px] text-mesh-text hover:border-mesh-primary"
                >
                  {p.port} {p.service}
                </button>
              ))}
              {picked.used_ports.map((p) => (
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
                    <SelectItem key={c} value={c}>
                      {c}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Toggle id="redirect-preserve-path" label="Keep path and query" value={form.redirect_preserve_path} onChange={(v) => set("redirect_preserve_path", v)} />
          </div>
        </Section>
      )}

      <Section title="TLS & access">
        <Field id="access-list" label="Access">
          <Select value={form.access_list_id || "none"} onValueChange={(v) => set("access_list_id", v === "none" ? "" : v)}>
            <SelectTrigger id="access-list" className="h-9">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="none">Public (open to everyone)</SelectItem>
              {acls.map((a) => (
                <SelectItem key={a.id} value={a.id}>
                  {a.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
        <div className="grid gap-3 sm:grid-cols-2">
          <Toggle
            id="tls-enabled"
            label="HTTPS (certificate automatic)"
            value={form.tls_enabled}
            onChange={(v) => {
              onTlsTouched();
              set("tls_enabled", v);
            }}
          />
          <Toggle id="force-https" label="Redirect HTTP to HTTPS" value={form.force_https} onChange={(v) => set("force_https", v)} />
          <Toggle id="hsts" label="HSTS" value={form.hsts} onChange={(v) => set("hsts", v)} />
          <Toggle id="hsts-subdomains" label="HSTS includeSubDomains" value={form.hsts_subdomains} onChange={(v) => set("hsts_subdomains", v)} />
          <Toggle id="block-exploits" label="Block common exploits (NPM rules, 403)" value={form.block_exploits} onChange={(v) => set("block_exploits", v)} />
        </div>
        {zoneWarning && (
          <p className="text-xs text-mesh-warn" data-testid="zone-warning">
            {zoneWarning}
          </p>
        )}
        <p className="text-[11px] text-mesh-text-mute">WebSockets and HTTP/2 work without configuration.</p>
      </Section>

      <details className="mesh-card rounded-md" open={form.path_routes.length > 0 || !!form.fallback_upstream || !!form.custom_routes}>
        <summary className="cursor-pointer px-4 py-3 text-sm font-medium text-mesh-text">Advanced</summary>
        <div className="space-y-4 px-4 pb-4">
          <div className="grid gap-3 sm:grid-cols-2">
            <Field id="upstream-timeout" label="Upstream timeout, s" hint="Read and write; empty = Caddy default (no limit)">
              <Input
                id="upstream-timeout"
                inputMode="numeric"
                value={timeoutSeconds(form)}
                placeholder="no limit"
                onChange={(e) => setForm(withTimeoutSeconds(form, e.target.value))}
              />
            </Field>
            <Field id="max-body" label="Max request body (MB)" hint="Empty = unlimited">
              <Input id="max-body" value={form.max_body_mb} placeholder="no limit" onChange={(e) => set("max_body_mb", e.target.value)} />
            </Field>
            <Field id="upstream-host-header" label="Upstream Host header">
              <Input id="upstream-host-header" value={form.upstream_host_header} placeholder="request Host" onChange={(e) => set("upstream_host_header", e.target.value)} />
            </Field>
            <Toggle id="flush-immediately" label="Stream responses (SSE, no buffering)" value={form.flush_immediately} onChange={(v) => set("flush_immediately", v)} />
          </div>
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <Label className="text-xs text-mesh-text-dim">Path routes</Label>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => set("path_routes", [...form.path_routes, { path: "/api/*", kind: "proxy", upstream: "", scheme: "http", strip_prefix: false }])}
              >
                <Plus className="mr-1 h-3 w-3" /> Add path route
              </Button>
            </div>
            <p className="text-[11px] text-mesh-text-mute">Exact match with wildcards: /api/* matches /api/anything but not /api.</p>
            {form.path_routes.map((r, i) => {
              const patch = (p: Partial<CaddyPathRoute>) => set("path_routes", form.path_routes.map((x, j) => (j === i ? { ...x, ...p } : x)));
              return (
                <div key={i} className="grid grid-cols-[minmax(0,1fr)_6.5rem_minmax(0,1fr)_auto] items-end gap-2">
                  <Input id={`path-route-path-${i}`} value={r.path} aria-label="Path" onChange={(e) => patch({ path: e.target.value })} />
                  <Select value={r.kind} onValueChange={(v) => patch({ kind: v as CaddyPathRoute["kind"] })}>
                    <SelectTrigger className="h-9" aria-label="Kind">
                      <SelectValue />
                    </SelectTrigger>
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
                    onChange={(e) => patch(r.kind === "proxy" ? { upstream: e.target.value } : { redirect_to: e.target.value })}
                  />
                  <Button variant="ghost" size="sm" aria-label="Remove path route" onClick={() => set("path_routes", form.path_routes.filter((_, j) => j !== i))}>
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                </div>
              );
            })}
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
              <ul className="list-disc pl-4 text-[11px] text-mesh-warn">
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
  );
}

export function Section({ title, description, action, children }: { title: string; description?: string; action?: React.ReactNode; children: React.ReactNode }) {
  return (
    <Card>
      <CardHeader className="flex flex-row items-start justify-between gap-2 space-y-0 pb-3">
        <div className="space-y-1">
          <CardTitle className="text-sm font-medium text-mesh-text">{title}</CardTitle>
          {description && <CardDescription className="text-xs text-mesh-text-mute">{description}</CardDescription>}
        </div>
        {action}
      </CardHeader>
      <CardContent className="space-y-3">{children}</CardContent>
    </Card>
  );
}

export function Field({ id, label, hint, children }: { id: string; label: string; hint?: string; children: React.ReactNode }) {
  return (
    <div className="space-y-1.5">
      <Label htmlFor={id} className="text-xs text-mesh-text-dim">
        {label}
      </Label>
      {children}
      {hint && <p className="text-[11px] text-mesh-text-mute">{hint}</p>}
    </div>
  );
}

export function Toggle({ id, label, value, onChange }: { id: string; label: string; value: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="flex items-center gap-3">
      <Switch id={id} checked={value} onCheckedChange={onChange} />
      <Label htmlFor={id} className="text-sm text-mesh-text">
        {label}
      </Label>
    </div>
  );
}
