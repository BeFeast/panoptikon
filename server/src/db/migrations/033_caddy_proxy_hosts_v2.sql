-- Migration 033: Caddy proxy hosts v2 (everything the NPM inventory uses), access lists
-- and NPM import provenance.
-- NOTE: run_migrations splits this file on semicolons, so comments must not contain them.
ALTER TABLE caddy_proxy_hosts ADD COLUMN kind TEXT NOT NULL DEFAULT 'proxy';
ALTER TABLE caddy_proxy_hosts ADD COLUMN aliases TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN path_routes TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN force_https INTEGER NOT NULL DEFAULT 1;
ALTER TABLE caddy_proxy_hosts ADD COLUMN hsts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN hsts_subdomains INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN upstream_tls_insecure INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN upstream_sni TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN upstream_host_header TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN fallback_upstream TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN fallback_host_header TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN request_headers TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN request_headers_delete TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN extra_headers TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN response_headers_delete TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN max_body_bytes INTEGER;
ALTER TABLE caddy_proxy_hosts ADD COLUMN flush_immediately INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN block_exploits INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN access_list_id TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN redirect_to TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN redirect_code INTEGER NOT NULL DEFAULT 301;
ALTER TABLE caddy_proxy_hosts ADD COLUMN redirect_preserve_path INTEGER NOT NULL DEFAULT 1;
ALTER TABLE caddy_proxy_hosts ADD COLUMN custom_routes TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN tags TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN notes TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN source TEXT NOT NULL DEFAULT 'manual';
ALTER TABLE caddy_proxy_hosts ADD COLUMN npm_id INTEGER;
ALTER TABLE caddy_proxy_hosts ADD COLUMN npm_kind TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN npm_advanced_config TEXT;
ALTER TABLE caddy_proxy_hosts ADD COLUMN needs_review INTEGER NOT NULL DEFAULT 0;
ALTER TABLE caddy_proxy_hosts ADD COLUMN review_reasons TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_caddy_proxy_hosts_npm ON caddy_proxy_hosts(npm_kind, npm_id) WHERE npm_id IS NOT NULL;
-- Access lists: IP allow/deny and basic-auth users, shared by hosts.
CREATE TABLE IF NOT EXISTS caddy_access_lists (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    allow_cidrs   TEXT NOT NULL DEFAULT '[]',
    deny_cidrs    TEXT NOT NULL DEFAULT '[]',
    users         TEXT NOT NULL DEFAULT '[]',
    satisfy_any   INTEGER NOT NULL DEFAULT 0,
    npm_id        INTEGER UNIQUE,
    created_at    TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at    TEXT NOT NULL DEFAULT (datetime('now'))
);
-- Every (kind, npm_id) a real import has written, so a re-run reports rows the operator deleted.
CREATE TABLE IF NOT EXISTS caddy_npm_import_seen (
    npm_kind  TEXT NOT NULL,
    npm_id    INTEGER NOT NULL,
    domain    TEXT NOT NULL,
    last_seen TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (npm_kind, npm_id)
);
-- Per-host change history (who/when/what) used for undo.
CREATE TABLE IF NOT EXISTS caddy_host_revisions (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    host_id    TEXT NOT NULL,
    domain     TEXT NOT NULL,
    action     TEXT NOT NULL,
    actor      TEXT NOT NULL DEFAULT 'operator',
    before     TEXT,
    after      TEXT,
    diff       TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_caddy_host_revisions_host ON caddy_host_revisions(host_id, id)
