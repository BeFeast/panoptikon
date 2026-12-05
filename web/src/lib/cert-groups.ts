/**
 * Certificates page model: groups live TLS probe rows (`GET /caddy/certificates`)
 * by the certificate actually presented, classifies the issuer and works out
 * who serves it (Caddy, NPM or something else) without guessing.
 */
import type { CaddyCertificate, NpmCertificate } from "./types";

export type IssuerKind = "acme" | "internal" | "untrusted" | "public" | "none";
export type ServedBy = "caddy" | "npm" | "other" | "none";
export type Tone = "ok" | "warn" | "bad" | "off";

export interface CertHost {
  domain: string;
  via: string;
  endpoint: string | null;
  proxyHostId: string | null;
  error: string | null;
  probedAt: string;
}

export interface CertGroup {
  /** Certificate fingerprint, or `error` for the probes that got no certificate. */
  key: string;
  subject: string;
  sans: string[];
  wildcard: boolean;
  issuer: string | null;
  issuerOrg: string | null;
  issuerKind: IssuerKind;
  issuerLabel: string;
  notAfter: string | null;
  daysRemaining: number | null;
  chainValid: boolean | null;
  servedBy: ServedBy;
  npmCertId: number | null;
  hosts: CertHost[];
  /** Unique names, sorted. */
  domains: string[];
  lastProbedAt: string | null;
  errors: number;
  privateTld: boolean;
}

/** TLDs no public CA issues for: reserved and common LAN suffixes. */
export const PRIVATE_TLDS = new Set([
  "lan", "local", "localdomain", "home", "internal", "intranet", "corp",
  "private", "test", "localhost", "arpa", "invalid", "example",
  "ok", "main", "mox", "nas",
]);

/** ACME CAs Caddy can use. */
const ACME_ORGS = ["let's encrypt", "zerossl", "google trust services", "buypass", "ssl.com"];

export const EXPIRY_WARN_DAYS = 30;

export function isPrivateTld(name: string): boolean {
  const tld = name.toLowerCase().replace(/\.$/, "").split(".").pop() ?? "";
  return !name.includes(".") || PRIVATE_TLDS.has(tld);
}

function dnField(dn: string | null, key: string): string | null {
  if (!dn) return null;
  const part = dn
    .split(",")
    .map((p) => p.trim())
    .find((p) => p.toUpperCase().startsWith(`${key}=`));
  return part ? part.slice(key.length + 1) : null;
}

export function classifyIssuer(
  issuer: string | null,
  chainValid: boolean | null,
  wildcard: boolean,
): { kind: IssuerKind; org: string | null; label: string } {
  if (!issuer) return { kind: "none", org: null, label: "No certificate" };
  const org = dnField(issuer, "O") ?? dnField(issuer, "CN");
  const all = issuer.toLowerCase();
  if (all.includes("caddy local authority")) {
    return { kind: "internal", org: "Caddy Local Authority", label: "Caddy internal CA" };
  }
  if (ACME_ORGS.some((o) => all.includes(o))) {
    // A wildcard can only come from DNS-01; for a single name the challenge
    // type is not visible in the certificate.
    return { kind: "acme", org, label: `${org ?? "ACME"} · ${wildcard ? "ACME DNS-01" : "ACME"}` };
  }
  if (chainValid === false) {
    return { kind: "untrusted", org, label: `${org ?? "Private CA"} · not publicly trusted` };
  }
  return { kind: "public", org, label: org ?? issuer };
}

/** Covers `name` when one SAN matches exactly or as a one-label wildcard. */
export function sanCovers(san: string, name: string): boolean {
  const s = san.toLowerCase();
  const n = name.toLowerCase().replace(/\.$/, "");
  if (s === n) return true;
  if (!s.startsWith("*.")) return false;
  const base = s.slice(2);
  return n.endsWith(`.${base}`) && n.split(".").length === base.split(".").length + 1;
}

/** Colour of an expiry: expired or below the alert threshold red, < 30 d amber. */
export function expiryTone(days: number | null, thresholdDays: number): Tone {
  if (days == null) return "off";
  if (days < 0) return "bad";
  if (thresholdDays > 0 && days < thresholdDays) return "bad";
  if (days < EXPIRY_WARN_DAYS) return "warn";
  return "ok";
}

function sameDay(a: string | null, b: string | null): boolean {
  return !!a && !!b && a.slice(0, 10) === b.slice(0, 10);
}

/** NPM certificate with the same expiry day and an overlapping name. */
export function matchNpm(
  notAfter: string | null,
  names: string[],
  npm: NpmCertificate[],
): NpmCertificate | null {
  const lower = new Set(names.map((n) => n.toLowerCase()));
  return (
    npm.find(
      (c) =>
        sameDay(c.expires_on, notAfter) &&
        c.domain_names.some((d) => lower.has(d.toLowerCase())),
    ) ?? null
  );
}

function maxIso(a: string | null, b: string): string {
  return !a || b > a ? b : a;
}

export function groupCertificates(
  rows: CaddyCertificate[],
  npm: NpmCertificate[] = [],
): CertGroup[] {
  const byKey = new Map<string, CaddyCertificate[]>();
  for (const r of rows) {
    const key = r.fingerprint_sha256 ?? "error";
    const list = byKey.get(key) ?? [];
    list.push(r);
    byKey.set(key, list);
  }
  const groups: CertGroup[] = [];
  for (const [key, list] of byKey) {
    const first = list[0];
    const sans = key === "error" ? [] : first.sans;
    const cn = dnField(first.subject, "CN");
    const subject =
      key === "error" ? "No certificate" : cn ?? sans[0] ?? first.domain;
    const wildcard = sans.some((s) => s.startsWith("*.")) || subject.startsWith("*.");
    const issuer = key === "error" ? null : first.issuer;
    const cls = classifyIssuer(issuer, first.chain_valid, wildcard);
    const hosts: CertHost[] = list
      .map((r) => ({
        domain: r.domain,
        via: r.via,
        endpoint: r.endpoint,
        proxyHostId: r.proxy_host_id,
        error: r.error,
        probedAt: r.probed_at,
      }))
      .sort((a, b) => a.domain.localeCompare(b.domain) || a.via.localeCompare(b.via));
    const domains = [...new Set(hosts.map((h) => h.domain))].sort();
    let servedBy: ServedBy = "none";
    let npmCertId: number | null = null;
    if (key !== "error") {
      if (list.some((r) => r.via === "caddy")) {
        servedBy = "caddy";
      } else {
        const m = matchNpm(first.not_after, [...sans, ...domains], npm);
        servedBy = m ? "npm" : "other";
        npmCertId = m?.id ?? null;
      }
    }
    groups.push({
      key,
      subject,
      sans,
      wildcard,
      issuer,
      issuerOrg: cls.org,
      issuerKind: cls.kind,
      issuerLabel: cls.label,
      notAfter: key === "error" ? null : first.not_after,
      daysRemaining: key === "error" ? null : first.days_remaining,
      chainValid: key === "error" ? null : first.chain_valid,
      servedBy,
      npmCertId,
      hosts,
      domains,
      lastProbedAt: list.reduce<string | null>((acc, r) => maxIso(acc, r.probed_at), null),
      errors: list.filter((r) => r.error).length,
      privateTld: domains.some(isPrivateTld),
    });
  }
  const rank = (g: CertGroup) => (g.key === "error" ? -1 : g.daysRemaining ?? Number.MAX_SAFE_INTEGER);
  return groups.sort((a, b) => rank(a) - rank(b) || a.subject.localeCompare(b.subject));
}

/** Names whose DNS answer is not the certificate Caddy serves for them. */
export function namesNotOnCaddy(rows: CaddyCertificate[]): string[] {
  const caddy = new Map<string, string | null>();
  for (const r of rows) if (r.via === "caddy") caddy.set(r.domain, r.fingerprint_sha256);
  const out = new Set<string>();
  for (const r of rows) {
    if (r.via !== "dns" || !r.fingerprint_sha256) continue;
    if (caddy.get(r.domain) !== r.fingerprint_sha256) out.add(r.domain);
  }
  return [...out].sort();
}

export type CertFilter = "all" | "expiring" | "errors" | "private" | "not-caddy";

export function matchesFilter(g: CertGroup, f: CertFilter, thresholdDays: number): boolean {
  switch (f) {
    case "expiring":
      return g.daysRemaining != null && (g.daysRemaining < EXPIRY_WARN_DAYS || g.daysRemaining < thresholdDays);
    case "errors":
      return g.errors > 0;
    case "private":
      return g.privateTld;
    case "not-caddy":
      return g.servedBy === "npm" || g.servedBy === "other";
    default:
      return true;
  }
}

export function matchesQuery(g: CertGroup, q: string): boolean {
  const s = q.trim().toLowerCase();
  if (!s) return true;
  return (
    g.subject.toLowerCase().includes(s) ||
    g.domains.some((d) => d.toLowerCase().includes(s)) ||
    g.sans.some((d) => d.toLowerCase().includes(s) || sanCovers(d, s))
  );
}

/** The group that would serve `name`: a probed name first, else a SAN that covers it. */
export function coveringGroup(groups: CertGroup[], name: string): CertGroup | null {
  const n = name.trim().toLowerCase().replace(/\.$/, "");
  if (!n) return null;
  const real = groups.filter((g) => g.key !== "error");
  const caddyFirst = [...real].sort(
    (a, b) => Number(b.servedBy === "caddy") - Number(a.servedBy === "caddy"),
  );
  return (
    caddyFirst.find((g) => g.domains.includes(n)) ??
    caddyFirst.find((g) => g.sans.some((s) => sanCovers(s, n))) ??
    null
  );
}
