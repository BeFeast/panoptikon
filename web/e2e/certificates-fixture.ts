import type { CaddyCertificate, CaddyCertificatesResponse, NpmCertificate } from "../src/lib/types";

/**
 * Live TLS probe result for the Certificates page: one wildcard served by
 * Caddy, a name still answered by NPM, an internal-CA name on a private TLD,
 * a name served by something else and a failed handshake.
 */
const probedAt = () => new Date(Date.now() - 4 * 60_000).toISOString();

function row(p: Partial<CaddyCertificate> & Pick<CaddyCertificate, "domain" | "via">): CaddyCertificate {
  return {
    endpoint: p.via === "caddy" ? "192.0.2.10:443" : `${p.domain}:443`,
    proxy_host_id: null,
    issuer: null,
    subject: null,
    sans: [],
    not_before: null,
    not_after: null,
    serial: null,
    fingerprint_sha256: null,
    chain_valid: null,
    days_remaining: null,
    status: "ok",
    error: null,
    probed_at: probedAt(),
    ...p,
  };
}

const LE_E6 = "C=US, O=Let's Encrypt, CN=E6";
const WILD: Partial<CaddyCertificate> = {
  issuer: LE_E6,
  subject: "CN=*.example.com",
  sans: ["*.example.com", "example.com"],
  not_before: "2026-11-01T00:00:00Z",
  not_after: "2027-01-30T00:00:00Z",
  fingerprint_sha256: "fp-wild",
  chain_valid: true,
  days_remaining: 57,
};

export function certificatesFixture(overrides: Partial<CaddyCertificatesResponse> = {}): CaddyCertificatesResponse {
  return {
    probe_running: false,
    last_probe_at: new Date(Date.now() - 5 * 60_000).toISOString(),
    interval_secs: 21600,
    probe_host: "192.0.2.10",
    probe_port: 443,
    threshold_days: 14,
    certificates: [
      row({ domain: "broken.example.org", via: "dns", proxy_host_id: "h4", status: "error",
        error: "handshake failed: received fatal alert: UnrecognizedName" }),
      row({ domain: "nas.lan", via: "caddy", proxy_host_id: "h3",
        issuer: "CN=Caddy Local Authority - ECC Intermediate", subject: null, sans: ["nas.lan"],
        not_after: "2026-12-10T00:00:00Z", fingerprint_sha256: "fp-int", chain_valid: false,
        days_remaining: 6, status: "expiring" }),
      row({ domain: "grafana.example.com", via: "dns", proxy_host_id: "h2",
        issuer: "C=US, O=Let's Encrypt, CN=R11", subject: "CN=grafana.example.com", sans: ["grafana.example.com"],
        not_after: "2026-12-20T00:00:00Z", fingerprint_sha256: "fp-npm", chain_valid: true, days_remaining: 16 }),
      row({ domain: "app.example.com", via: "caddy", proxy_host_id: "h1", ...WILD }),
      row({ domain: "app.example.com", via: "dns", proxy_host_id: "h1", ...WILD }),
      row({ domain: "grafana.example.com", via: "caddy", proxy_host_id: "h2", ...WILD }),
      row({ domain: "legacy.example.net", via: "dns", proxy_host_id: "h5",
        issuer: "C=US, O=DigiCert Inc, CN=DigiCert Global G2 TLS RSA SHA256 2020 CA1",
        subject: "CN=legacy.example.net", sans: ["legacy.example.net"], not_after: "2027-06-22T00:00:00Z",
        fingerprint_sha256: "fp-other", chain_valid: true, days_remaining: 200 }),
    ],
    ...overrides,
  };
}

export const NPM_CERTIFICATES: NpmCertificate[] = [
  { id: 20, provider: "letsencrypt", nice_name: "grafana.example.com", domain_names: ["grafana.example.com"],
    expires_on: "2026-12-20 00:00:00", created_on: "2026-09-21 00:00:00", status: "expiring", days_remaining: 16 },
  { id: 21, provider: "letsencrypt", nice_name: "*.example.net", domain_names: ["*.example.net", "example.net"],
    expires_on: "2027-02-08 00:00:00", created_on: "2026-11-10 00:00:00", status: "valid", days_remaining: 66 },
];
