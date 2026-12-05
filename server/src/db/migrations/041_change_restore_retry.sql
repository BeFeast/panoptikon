-- A rollback that could not be written (node unreachable, login budget
-- exhausted, management switched off) keeps its change pending with a
-- visible restore_failed state. The watchdog retries it at next_restore_at.
-- No semicolons inside comments: the migrator splits statements on them.
ALTER TABLE changes ADD COLUMN restore_state TEXT;
ALTER TABLE changes ADD COLUMN restore_error TEXT;
ALTER TABLE changes ADD COLUMN restore_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE changes ADD COLUMN next_restore_at TEXT;
