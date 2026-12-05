-- One change workflow shared by modules (desired, applied, observed).
-- A change is applied immediately and stays pending until the operator
-- confirms it. Without Confirm it is rolled back at its deadline or when the
-- controller restarts. At most one change is pending at a time.
-- No semicolons inside comments: the migrator splits statements on them.
CREATE TABLE IF NOT EXISTS changes (
    id TEXT PRIMARY KEY,
    module TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    op TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    resolved_by TEXT,
    result TEXT NOT NULL DEFAULT '',
    host_ids TEXT NOT NULL DEFAULT '[]',
    steps TEXT NOT NULL DEFAULT '[]',
    fields TEXT NOT NULL DEFAULT '[]',
    diff TEXT NOT NULL DEFAULT '',
    before TEXT NOT NULL DEFAULT '[]',
    confirm_timeout_secs INTEGER NOT NULL DEFAULT 120,
    created_at TEXT NOT NULL,
    deadline TEXT,
    resolved_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_changes_created ON changes(created_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_changes_one_pending ON changes(status) WHERE status = 'pending';
