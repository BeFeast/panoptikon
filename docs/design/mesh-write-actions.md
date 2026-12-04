# Design note: Xiaomi mesh write actions

Status: **planned until this PR is merged**, then **current, off by default**
(`xiaomi_mesh_manage_enabled=0`). Builds on the read-only mesh health
([XIAOMI-MESH-MANAGEMENT.md](../XIAOMI-MESH-MANAGEMENT.md)). Issue #941.

## Goal

Two operator actions on the house mesh, from `/mesh/health`:

- **Fix**: re-apply the desired radio settings on nodes the poll found
  drifted, and only on those.
- **Reboot**: reboot one node, guarded, with verification.

No automatic healing: every action starts with an operator click.

## Invariants

1. **Nothing is written while management is off or inside the quiet window.**
   The switch and the window are read under a write gate right before every
   router write; the configuration endpoint holds the same gate while it
   saves them. The client checks the clock again immediately before each
   POST leaves, also after a session renewal the POST needed. A refused
   dispatch sends nothing.
2. **One action at a time.** An action lock covers the whole job.
3. **No reboot without current evidence that the rest of the mesh is fine.**
   Refused when the last poll is older than one poll interval + 5 min, when
   any expected satellite is missing, unverified or of unknown health, when
   any other node is degraded, or when two or more are. The job asks every
   other node for its status again right before sending. This applies to the
   primary too: a primary whose satellites dropped out is left to the
   operator (power cycle), not rebooted by the API.
4. **Cooldown is durable and fails closed.** 12 h per node. The last reboot
   is read at admission and again under the lock and gate right before the
   send; an unreadable history refuses. The marker is written before the
   POST; if it cannot be written, nothing is sent.
5. **Never reboot a node that just booted or whose uptime is unknown**
   (< 30 min, missing or non-finite uptime), and never a node that is
   booting (`dead -> alive`) or unreachable (`dead`).
6. **Verification needs both signals**: a login under 3 s after the request
   and an uptime that reset (below the time since the request, or below the
   uptime before it). It continues until both are seen or 10 min pass; once
   the uptime shows the reboot, it renews the session up to twice to get a
   fresh latency sample instead of reusing a slow first one.
7. **Fix preserves security settings and proves its result.** SSID, password
   and encryption are sent back as read; if any is missing, that band is not
   touched. Every field the poll saw drifted must be readable before a fix
   may report "already fixed". Success needs Xiaomi `code` 0 and a positive
   read-back of every changed field. Each band is handled on its own.
8. **Targets are verified nodes only** (MAC-bound to the primary's topology,
   see the read-only part). An unknown target is refused and recorded.
9. **Roles are enforced server-side.** Configuration (including the switch)
   needs `admin`; Fix and Reboot need `admin` or `operator`; user
   administration is admin-only, so no account can raise its own role.
10. **Configuration changes are atomic.** All values of one save are written
    in one transaction under the write gate.
11. **Everything is recorded.** Every request, refused or not, is kept in
    `mesh_actions` (migration 034) and the audit log; finished reboots and
    failed or stopped fixes also raise an alert.

## Login cost

A reboot needs at most 6 logins on the target (pre-check, renewal after the
reboot, up to two fresh samples, slack) and is refused below that budget; a
fix needs 2. The peer check reuses the peers' tokens.

## Switch-over from an external heal script

1. Merge with `xiaomi_mesh_manage_enabled=0` (default).
2. Stop the external script's write paths (fix, auto-heal reboot); make sure
   no heal worker is running.
3. Enable management on `/mesh/health` (admin).

Panoptikon cannot see another host's lock: the switch is the boundary. An
external tool can read `GET /api/v1/mesh/manage/config` and skip its own
actions while `manage_enabled` is true.

## Not in scope

Automatic healing, MLO and backhaul changes (no verified write API), and
rebooting nodes that are not verified members of the mesh.
