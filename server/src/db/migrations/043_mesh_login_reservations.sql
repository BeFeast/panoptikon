-- A mesh Fix reserves one login slot of its node for its own automatic
-- restore, keyed by the change it belongs to. The reservation is written in
-- the same transaction as the pending change. Ordinary logins count it as
-- used. The restore login consumes it, and resolving the change releases it.
-- No semicolons inside comments: the migrator splits statements on them.
DROP TABLE IF EXISTS mesh_login_reservations;
CREATE TABLE IF NOT EXISTS mesh_restore_reservations (
    change_id TEXT PRIMARY KEY,
    node_ip TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mesh_restore_reservations_node ON mesh_restore_reservations (node_ip);
-- Login method that worked last per node (plain or sha256), so a restart
-- does not spend a login slot on a method the router rejects.
CREATE TABLE IF NOT EXISTS mesh_node_auth (
    node_ip TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
