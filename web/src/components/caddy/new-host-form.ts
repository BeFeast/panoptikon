import type { CaddyAccessList, CaddyProxyHostRequest, CaddyTlsPlan } from "@/lib/types";

/** Form state of the Add host page. One form, no tabs; advanced fields collapsed. */
export interface NewHostForm {
  /** Domain first, then aliases. */
  domains: string[];
  /** Text typed into the domains field but not yet turned into a tag. */
  draft: string;
  scheme: "http" | "https";
  host: string;
  port: string;
  /** Empty = public. */
  accessListId: string;
  forceHttps: boolean;
  blockExploits: boolean;
  readTimeoutS: string;
  maxBodyMb: string;
  hostHeader: string;
  skipVerify: boolean;
}

export function blankNewHost(): NewHostForm {
  return {
    domains: [],
    draft: "",
    scheme: "http",
    host: "",
    port: "",
    accessListId: "",
    forceHttps: true,
    blockExploits: false,
    readTimeoutS: "",
    maxBodyMb: "",
    hostHeader: "",
    skipVerify: false,
  };
}

const PRIVATE_TLDS = ["ok", "main", "mox", "lan", "local", "home", "internal", "arpa", "localhost", "test", "invalid"];

export const isPrivateName = (n: string) => PRIVATE_TLDS.includes(n.split(".").pop() ?? "");

export const normName = (n: string) => n.trim().replace(/\.$/, "").toLowerCase();

/** Every name of the form, including a draft that was typed but not committed. */
export function allNames(f: NewHostForm): string[] {
  const out: string[] = [];
  for (const raw of [...f.domains, ...f.draft.split(/[\s,]+/)]) {
    const n = normName(raw);
    if (n && !out.includes(n)) out.push(n);
  }
  return out;
}

/**
 * Accepts `10.0.0.5`, `10.0.0.5:8080` or `http://10.0.0.5:8080/` pasted into
 * the host field and splits it into scheme / host / port.
 */
export function splitUpstream(text: string): Partial<Pick<NewHostForm, "scheme" | "host" | "port">> | null {
  const m = text.trim().match(/^(?:(https?):\/\/)?(\[[0-9a-f:]+\]|[^\s/:]+)(?::(\d{1,5}))?\/?$/i);
  if (!m || (!m[1] && !m[3])) return null;
  return {
    ...(m[1] ? { scheme: m[1].toLowerCase() as "http" | "https" } : {}),
    host: m[2].replace(/^\[|\]$/g, ""),
    ...(m[3] ? { port: m[3] } : {}),
  };
}

export function defaultPort(f: NewHostForm): number {
  return f.scheme === "https" ? 443 : 80;
}

export function portOf(f: NewHostForm): number {
  const p = parseInt(f.port, 10);
  return Number.isFinite(p) ? p : defaultPort(f);
}

export function upstreamText(f: NewHostForm): string {
  const host = f.host.includes(":") ? `[${f.host.trim()}]` : f.host.trim();
  return host ? `${f.scheme}://${host}:${portOf(f)}` : "";
}

/** Local errors that need no server round trip. */
export function localError(f: NewHostForm): string | null {
  const port = f.port.trim();
  if (port && (!/^\d+$/.test(port) || +port < 1 || +port > 65535)) return "Port must be 1-65535";
  if (f.readTimeoutS.trim() && !(Number(f.readTimeoutS) > 0)) return "Upstream timeout must be a positive number of seconds";
  if (f.maxBodyMb.trim() && !(Number(f.maxBodyMb) > 0)) return "Max body must be a positive number of MiB";
  if (/\s/.test(f.hostHeader.trim())) return "Upstream Host must not contain spaces";
  return null;
}

export function toRequest(f: NewHostForm): CaddyProxyHostRequest {
  const names = allNames(f);
  const allPrivate = names.length > 0 && names.every(isPrivateName);
  const timeoutMs = f.readTimeoutS.trim() ? Math.round(Number(f.readTimeoutS) * 1000) : null;
  return {
    domain: names[0] ?? "",
    aliases: names.slice(1),
    kind: "proxy",
    forward_scheme: f.scheme,
    forward_host: f.host.trim(),
    forward_port: portOf(f),
    // TLS is always on: DNS-01 wildcard for public zones, internal CA for private TLDs.
    tls_enabled: true,
    force_https: f.forceHttps,
    hsts: !allPrivate,
    hsts_subdomains: false,
    block_exploits: f.blockExploits,
    upstream_tls_insecure: f.scheme === "https" && f.skipVerify,
    upstream_host_header: f.hostHeader.trim() || null,
    upstream_read_timeout_ms: timeoutMs,
    upstream_write_timeout_ms: timeoutMs,
    max_body_bytes: f.maxBodyMb.trim() ? Math.round(Number(f.maxBodyMb) * 1048576) : null,
    access_list_id: f.accessListId || null,
  };
}

/** Short label for a TLS plan, as in the mockup's help line. */
export function tlsLabel(p: CaddyTlsPlan): string {
  switch (p.mode) {
    case "acme":
      return `${p.subject}: Let's Encrypt, DNS-01`;
    case "internal":
      return `${p.subject}: Caddy internal CA (private TLD)`;
    case "http":
      return "HTTP only";
    case "uncovered":
      return `zone ${p.zone ?? p.name} is not in the DNS token zones`;
    default:
      return `${p.name}: no certificate subject`;
  }
}

/** Per-field "before → after" rows for a new host (before is always empty). */
export function fieldRows(f: NewHostForm, acls: CaddyAccessList[], tls: CaddyTlsPlan[]): [string, string][] {
  const names = allNames(f);
  const rows: [string, string][] = [];
  if (names[0]) rows.push(["Domain", names[0]]);
  if (names.length > 1) rows.push(["Aliases", names.slice(1).join(", ")]);
  if (f.host.trim()) rows.push(["Upstream", upstreamText(f)]);
  const subjects = [...new Set(tls.map(tlsLabel))];
  if (subjects.length) rows.push(["TLS", subjects.join("; ")]);
  rows.push(["Access", f.accessListId ? (acls.find((a) => a.id === f.accessListId)?.name ?? f.accessListId) : "public"]);
  rows.push(["HTTP → HTTPS", f.forceHttps ? "308 redirect" : "HTTP served too"]);
  if (f.blockExploits) rows.push(["Block exploits", "on"]);
  if (f.readTimeoutS.trim()) rows.push(["Upstream timeout, s", f.readTimeoutS.trim()]);
  if (f.maxBodyMb.trim()) rows.push(["Max body, MiB", f.maxBodyMb.trim()]);
  if (f.hostHeader.trim()) rows.push(["Upstream Host", f.hostHeader.trim()]);
  if (f.scheme === "https" && f.skipVerify) rows.push(["Upstream TLS", "skip verification"]);
  return rows;
}
