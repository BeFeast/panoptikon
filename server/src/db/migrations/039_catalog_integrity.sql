-- Existing duplicate spellings can have linked records. Preserve their IDs
-- and give one row the canonical MAC so scanner lookups find it.
WITH compact AS (
    SELECT id, mac, lower(replace(replace(trim(mac), ':', ''), '-', '')) AS hex
    FROM devices
), canonical AS (
    SELECT id, mac,
        substr(hex, 1, 2) || ':' || substr(hex, 3, 2) || ':' || substr(hex, 5, 2) || ':' ||
        substr(hex, 7, 2) || ':' || substr(hex, 9, 2) || ':' || substr(hex, 11, 2) AS normalized
    FROM compact
    WHERE length(hex) = 12 AND hex NOT GLOB '*[^0-9a-f]*'
), ranked AS MATERIALIZED (
    SELECT id, mac, normalized,
        row_number() OVER (PARTITION BY normalized ORDER BY mac = normalized DESC, id) AS rank
    FROM canonical
)
UPDATE devices
SET mac = ranked.normalized
FROM ranked
WHERE devices.id = ranked.id AND ranked.rank = 1 AND ranked.mac <> ranked.normalized;

CREATE INDEX IF NOT EXISTS idx_alerts_open_groups
ON alerts (type, device_id, (CASE WHEN device_id IS NULL THEN agent_id END), created_at DESC, id DESC)
WHERE acknowledged_at IS NULL;
