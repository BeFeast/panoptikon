-- Migration 040: operator place labels of Xiaomi mesh nodes (Wi-Fi pages).
-- Keyed by node address. No semicolons inside comments: the migrator splits statements on them.
CREATE TABLE IF NOT EXISTS mesh_node_labels (
    node_ip    TEXT PRIMARY KEY,
    place      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
