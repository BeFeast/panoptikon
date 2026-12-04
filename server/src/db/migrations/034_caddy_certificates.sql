-- Migration 034: leaf certificates seen by the TLS probe (server/src/caddy_probe.rs).
-- One row per (name, vantage point): via = 'caddy' (the Caddy host) or 'dns' (where the
-- name resolves today). Written by the probe only.
-- NOTE: run_migrations splits this file on semicolons, so comments must not contain them.
CREATE TABLE IF NOT EXISTS caddy_certificates (
    domain              TEXT NOT NULL,
    via                 TEXT NOT NULL,
    endpoint            TEXT,
    proxy_host_id       TEXT,
    issuer              TEXT,
    subject             TEXT,
    sans                TEXT,
    not_before          TEXT,
    not_after           TEXT,
    serial              TEXT,
    fingerprint_sha256  TEXT,
    chain_valid         INTEGER,
    error               TEXT,
    probed_at           TEXT NOT NULL,
    PRIMARY KEY (domain, via)
)
