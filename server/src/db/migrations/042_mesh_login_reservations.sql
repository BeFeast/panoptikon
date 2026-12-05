-- A mesh Fix reserves one login slot of the node for its own automatic
-- restore. Ordinary logins count the reservation as used. The restore login
-- consumes it, and resolving the change releases it.
-- No semicolons inside comments: the migrator splits statements on them.
CREATE TABLE IF NOT EXISTS mesh_login_reservations (
    node_ip TEXT PRIMARY KEY,
    created_at TEXT NOT NULL
);
-- Login method that worked last per node (plain or sha256), so a restart
-- does not spend a login slot on a method the router rejects.
CREATE TABLE IF NOT EXISTS mesh_node_auth (
    node_ip TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
