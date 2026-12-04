-- Migration 036: Xiaomi mesh write actions (#941, stacked on mesh health).
-- Audit trail of Fix and Reboot requests. The reboot marker starts the cooldown.

CREATE TABLE IF NOT EXISTS mesh_actions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT NOT NULL CHECK (kind IN ('fix', 'reboot')),
    node_ip      TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    finished_at  TEXT,
    state        TEXT NOT NULL CHECK (state IN ('running', 'ok', 'failed', 'skipped', 'refused')),
    reboot_sent  INTEGER NOT NULL DEFAULT 0,
    reboot_sent_at TEXT,
    note         TEXT
);

CREATE INDEX IF NOT EXISTS idx_mesh_actions_node ON mesh_actions (node_ip, kind, requested_at);
