-- Migration 033: Xiaomi mesh management (#941).
-- Per-node health observations, MiWiFi login events (latency history and the
-- daily login budget) and the audit trail of management actions.

CREATE TABLE IF NOT EXISTS mesh_node_observations (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    observed_at TEXT NOT NULL,
    node_ip     TEXT NOT NULL,
    node_mac    TEXT,
    node_name   TEXT,
    is_primary  INTEGER NOT NULL DEFAULT 0,
    class       TEXT NOT NULL,
    api_ok      INTEGER NOT NULL DEFAULT 0,
    tcp80       INTEGER,
    status_ms   INTEGER,
    uptime_s    REAL,
    backhaul    TEXT,
    radio       TEXT,
    drift       TEXT,
    error       TEXT
);

CREATE INDEX IF NOT EXISTS idx_mesh_obs_node_time ON mesh_node_observations (node_ip, observed_at);
CREATE INDEX IF NOT EXISTS idx_mesh_obs_time ON mesh_node_observations (observed_at);

CREATE TABLE IF NOT EXISTS mesh_login_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    at          TEXT NOT NULL,
    node_ip     TEXT NOT NULL,
    outcome     TEXT NOT NULL CHECK (outcome IN ('pending', 'ok', 'failed', 'refused')),
    duration_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_mesh_login_node_time ON mesh_login_events (node_ip, at);
CREATE INDEX IF NOT EXISTS idx_mesh_login_time ON mesh_login_events (at);

CREATE TABLE IF NOT EXISTS mesh_actions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT NOT NULL CHECK (kind IN ('fix', 'reboot')),
    node_ip      TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    finished_at  TEXT,
    state        TEXT NOT NULL CHECK (state IN ('running', 'ok', 'failed', 'skipped', 'refused')),
    reboot_sent  INTEGER NOT NULL DEFAULT 0,
    note         TEXT
);

CREATE INDEX IF NOT EXISTS idx_mesh_actions_node ON mesh_actions (node_ip, kind, requested_at);
