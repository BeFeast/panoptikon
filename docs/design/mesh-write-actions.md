# Design note: Xiaomi mesh write actions

Status: **planned until this PR is merged**, then **current, off by default**
(`xiaomi_mesh_manage_enabled=0`). Builds on the read-only mesh health
([XIAOMI-MESH-MANAGEMENT.md](../XIAOMI-MESH-MANAGEMENT.md)). Issue #941.

## Goal

Two operator actions on the house mesh, from the Wi-Fi pages (`/wifi`,
`/wifi/node`) and `/mesh/health`:

- **Fix**: reapply the desired radio settings on one selected drifted node,
  under a 5-minute confirm window (see invariant 12).
- **Reboot**: reboot one node, guarded, with verification. Direct action, no
  window.

The operator selects a node and explicitly confirms each action.

Both actions require explicit confirmation of a node in the current mesh observation.

## Invariants

1. **Nothing is written while management is off or inside the quiet window.**
   (Exception: the automatic restore of an unconfirmed Fix runs inside the
   quiet window; the switch still stops it, see 12.)
   The switch and the window are read under a write gate right before every
   router write; the configuration endpoint holds the same gate while it
   saves them. The client checks the clock again immediately before each
   POST leaves, also after a session renewal the POST needed. A refused
   dispatch sends nothing.
2. **One action at a time.** An action lock covers the whole job. Fix has
   a five-minute cooldown per node.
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
   and an uptime consistent with the request time and below the pre-reboot
   uptime. Verification runs for up to 10 minutes. A confirmed reboot with a
   slow login reports degraded recovery and preserves the new session.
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
11. **Action history.** Admitted jobs and guard refusals are kept in
    `mesh_actions` (migration 036) and the audit log. Finished reboots and
    failed or stopped fixes raise an alert.

## Login cost

Each node has a hard cap of two login POSTs per rolling hour and a
configurable UTC-day budget. Every POST goes through the durable ledger,
including a login fallback or renewal. The jobs reuse existing tokens.
Reboot also checks that the node has hourly login capacity for verification.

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
12. **Fix is confirmed or restored.** Before a band is written, its current
    on/off, channel, width and TX power are read; a band whose settings
    cannot be read completely is not touched. The pending change in the
    shared change workflow (`changes`, module `mesh`, 300 s) and its restore
    snapshot are recorded **before the first `set_wifi`**, so a controller
    that dies between the bands or during the read-back still leaves a record
    the startup watchdog restores. Confirm is refused until the apply step
    finishes; then the change is narrowed to the bands actually sent
    (verified or not) and the 300 s window starts. A Fix that sent nothing
    closes its change as failed. The stored before-state holds no SSID,
    password or encryption: they are read from the node again when the
    settings are written back. Without Confirm the server writes the snapshot
    back at the deadline, also when the page is closed; a controller restart
    writes it back at startup. The restore takes the action lock and the
    write gate, needs the management switch but **not** the quiet window,
    checks that the node is still the one written to (live MAC, see 15), and
    reads the result back. It is idempotent: a band already on its saved
    settings is not written again.
    A restore that fails (node unreachable, login budget exhausted, switch
    off, identity mismatch, action lock busy) does **not** close the change:
    it stays pending with `restore_state = restore_failed`, the error and an
    attempt count, and the watchdog retries it after 1, 2, 4 … min (capped at
    30 min, counted from the deadline). Roll back retries at once; Confirm
    stops the retries and keeps the node's current settings. Each failed
    attempt raises an alert.
13. **A pending change blocks every mesh action.** While any change waits for
    Confirm, Fix and Reboot are refused (`change_pending`), so the restore at
    the deadline never meets a running action.
14. **The login budget gates the UI and the server alike.** The daily budget
    (default 60 per node) and the rolling hourly cap (2 per node, write
    logins only; polling keeps the daily budget alone) are shown per node; Fix needs 2 logins of today's budget, Reboot 6. With less, the
    action is blocked in the dialog and refused by the server. Fix, restore
    and reads reuse the node's session. A Fix also needs room in the rolling
    hour for its own restore login (plus its own login when its session has
    expired); otherwise it is refused (`restore_login_capacity`).
15. **The node is identified by its live MAC before every job.** Fix, Reboot
    and restore read the MAC of the device answering on the node's address
    right before their first authenticated request and compare it with the
    MAC recorded for the node: the primary's own MAC from its unauthenticated
    topology, a satellite's from the neighbour table after an unauthenticated
    request. A missing or different MAC refuses the job.
16. **Fix writes what the dialog showed.** The dialog sends the node's radio
    target with the request; the server refuses with 409 `desired_changed`
    when the desired settings differ from it or from the target of the poll
    the dialog showed, and the job refuses to write a field that drifted only
    after that poll.
17. **Only operators and admins resolve changes.** Confirm and Roll back of
    any change need the `operator` or `admin` role: the read-only guard of
    `auth_middleware` answers 403 to every write of a `read-only` session.

