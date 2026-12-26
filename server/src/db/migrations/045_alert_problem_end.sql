-- The end of a problem. resolved_at is set on the alert of the problem itself,
-- by the code that knows for certain that exactly this problem is over.
-- problem_key names the problem (kind and node) of alerts that have no device
-- and no agent. Rows without a certain end keep resolved_at NULL and so their
-- severity.
-- No semicolons inside comments: the migrator splits statements on them.
ALTER TABLE alerts ADD COLUMN problem_key TEXT;
ALTER TABLE alerts ADD COLUMN resolved_at TEXT;
CREATE INDEX IF NOT EXISTS idx_alerts_open_problems
ON alerts (problem_key)
WHERE problem_key IS NOT NULL AND resolved_at IS NULL;

-- Existing offline alerts of a device that is online now and has a recorded
-- change to online after the alert.
UPDATE alerts
SET resolved_at = (
    SELECT min(l.changed_at) FROM device_state_log l
    WHERE l.device_id = alerts.device_id AND l.state = 'online'
      AND julianday(l.changed_at) > julianday(alerts.created_at)
)
WHERE type = 'device_offline'
  AND device_id IN (SELECT id FROM devices WHERE is_online = 1);

-- Existing offline alerts of an agent that is connected now and has reported
-- after the alert.
UPDATE alerts
SET resolved_at = (
    SELECT a.last_report_at FROM agents a
    WHERE a.id = alerts.agent_id AND a.is_online = 1
      AND julianday(a.last_report_at) > julianday(alerts.created_at)
)
WHERE type = 'agent_offline';

-- Existing alerts about missing or unverified satellites. This message was
-- only ever written when the topology was readable and all satellites were
-- verified. 'Mesh topology shows' is the text that the first version wrote for
-- the same problem. The older messages about one node also appeared when the node did
-- not answer, so they prove nothing and those problems stay open.
UPDATE alerts
SET resolved_at = (
    SELECT min(e.created_at) FROM alerts e
    WHERE e.type = 'mesh_drift' AND e.severity = 'INFO'
      AND e.message = 'All expected Xiaomi mesh satellites are verified'
      AND julianday(e.created_at) > julianday(alerts.created_at)
)
WHERE type = 'mesh_drift' AND severity = 'CRITICAL'
  AND (message LIKE 'Xiaomi mesh has % verified satellites (%'
       OR message LIKE 'Mesh topology shows % of % satellites');
