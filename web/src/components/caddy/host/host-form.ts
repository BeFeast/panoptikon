import type { CaddyAccessList, CaddyPathRoute, CaddyProxyHost, CaddyProxyHostRequest } from "@/lib/types";

/** Names that never get a public certificate: plain HTTP by default. */
export const PRIVATE_TLDS = ["ok", "main", "mox", "lan", "local", "home", "internal", "arpa", "localhost", "test", "invalid"];

/** Editable host definition as the form holds it (strings for free-text fields). */
export interface HostForm {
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
export function blankForm(): HostForm {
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

export const splitList = (s: string) =>
  s
    .split(/[\s,]+/)
    .map((x) => x.trim())
    .filter(Boolean);

export function formFromHost(h: CaddyProxyHost): HostForm {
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

/** Form → API body, or a human error string when a field does not parse. */
export function toRequest(f: HostForm): CaddyProxyHostRequest | string {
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
    aliases: splitList(f.aliases),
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
    upstream_read_timeout_ms: f.upstream_read_timeout_ms ?? null,
    upstream_write_timeout_ms: f.upstream_write_timeout_ms ?? null,
    access_list_id: f.access_list_id || null,
    path_routes: f.path_routes,
    request_headers: req,
    request_headers_delete: splitList(f.request_headers_delete),
    extra_headers: resp,
    response_headers_delete: splitList(f.response_headers_delete),
    max_body_bytes: mb ? Math.round(mb * 1048576) : null,
    flush_immediately: f.flush_immediately,
    fallback_upstream: f.fallback_upstream.trim() || null,
    fallback_host_header: f.fallback_host_header.trim() || null,
    custom_routes: custom,
    tags: splitList(f.tags),
    notes: f.notes.trim() || null,
  };
}

/** Upstream timeout in seconds as typed (read and write share one value in the UI). */
export function timeoutSeconds(f: HostForm): string {
  const ms = f.upstream_read_timeout_ms ?? f.upstream_write_timeout_ms;
  return ms ? String(Math.round(ms / 1000)) : "";
}

export function withTimeoutSeconds(f: HostForm, s: string): HostForm {
  const n = Number(s);
  const ms = s.trim() && Number.isFinite(n) && n > 0 ? Math.round(n * 1000) : null;
  return { ...f, upstream_read_timeout_ms: ms, upstream_write_timeout_ms: ms };
}

/** One changed field: label, value before, value after. */
export type FieldChange = [label: string, before: string, after: string];

const onOff = (b: boolean) => (b ? "on" : "off");
const orDash = (s: string) => (s.trim() ? s.trim() : "—");

/** Human-readable values per field, in the order the Edit tab shows them. */
function describe(f: HostForm, acls: CaddyAccessList[]): [string, string][] {
  const acl = f.access_list_id ? acls.find((a) => a.id === f.access_list_id)?.name ?? f.access_list_id : "public";
  const upstream = f.kind === "proxy" ? `${f.forward_scheme}://${f.forward_host}${f.forward_port ? `:${f.forward_port}` : ""}` : "—";
  const t = timeoutSeconds(f);
  return [
    ["Domain", f.domain.trim()],
    ["Aliases", orDash(splitList(f.aliases).join(", "))],
    ["Type", f.kind],
    ["Upstream", upstream],
    ["Redirect to", f.kind === "redirect" ? `${orDash(f.redirect_to)} (${f.redirect_code}${f.redirect_preserve_path ? ", keep path" : ""})` : "—"],
    ["HTTPS", onOff(f.tls_enabled)],
    ["HTTP → HTTPS", onOff(f.force_https)],
    ["HSTS", f.hsts ? (f.hsts_subdomains ? "on, includeSubDomains" : "on") : "off"],
    ["Block exploits", onOff(f.block_exploits)],
    ["Access", acl],
    ["Upstream timeout, s", orDash(t)],
    ["Max body, MiB", f.max_body_mb.trim() || "no limit"],
    ["Upstream Host", orDash(f.upstream_host_header)],
    ["Upstream SNI", orDash(f.upstream_sni)],
    ["Skip upstream TLS verify", onOff(f.upstream_tls_insecure)],
    ["Path routes", f.path_routes.length ? f.path_routes.map((r) => `${r.path} → ${r.kind === "proxy" ? r.upstream ?? "" : r.redirect_to ?? ""}`).join("; ") : "—"],
    ["Request headers", orDash(f.request_headers.split("\n").filter(Boolean).join("; "))],
    ["Remove request headers", orDash(f.request_headers_delete)],
    ["Response headers", orDash(f.extra_headers.split("\n").filter(Boolean).join("; "))],
    ["Remove response headers", orDash(f.response_headers_delete)],
    ["Stream responses", onOff(f.flush_immediately)],
    ["Fallback upstream", orDash(f.fallback_upstream)],
    ["Fallback Host / SNI", orDash(f.fallback_host_header)],
    ["Custom routes", f.custom_routes.trim() ? `${f.custom_routes.trim().length} chars of JSON` : "—"],
    ["Tags", orDash(splitList(f.tags).join(", "))],
    ["Notes", orDash(f.notes)],
    ["Needs review", onOff(f.needs_review)],
  ];
}

/** Per-field diff between the stored definition and the draft. */
export function fieldChanges(before: HostForm, after: HostForm, acls: CaddyAccessList[]): FieldChange[] {
  const a = describe(before, acls);
  const b = describe(after, acls);
  const out: FieldChange[] = [];
  a.forEach(([label, v], i) => {
    if (v !== b[i][1]) out.push([label, v, b[i][1]]);
  });
  // Custom routes: same length but different JSON still counts.
  if (!out.some(([l]) => l === "Custom routes") && before.custom_routes.trim() !== after.custom_routes.trim()) {
    out.push(["Custom routes", "previous JSON", "edited JSON"]);
  }
  return out;
}
