# Xiaomi mesh health and management

Status: **current** for read-only monitoring and drift alerts; write actions
(Fix, Reboot) are **current but off by default** (`xiaomi_mesh_manage_enabled=0`).
Automatic healing (reboot without an operator click) is **not implemented**.

Page: `/mesh/health` (linked from the Mesh topology toolbar). API:
`/api/v1/mesh/manage/*`.

## What is polled

The poller reads every node of the mesh every `xiaomi_mesh_health_interval_minutes`
(default 15, 5–120). Node list: the primary (`xiaomi_mesh_ip`) plus the
satellites in its `misystem/topo_graph` (no login needed). Per node, through
the node's single long-lived `XiaomiClient`:

| Read | Endpoint |
|---|---|
| uptime, health | `misystem/status` (not `newstatus`, which returns the Wi-Fi key) |
| radio state | `xqnetwork/wifi_detail_all` (`wl0` = 5 GHz, `wl1` = 2.4 GHz) |
| MLO (primary only) | `xqnetwork/get_hostap_mlo` |

A token lives 30 min, so a node sees at most about two logins per hour. The
Wi-Fi password returned by `wifi_detail_all` stays in memory only: it is not
stored, logged or returned by the API.

Health class per poll: `ok`; `slow` (last login within 45 min took more than
6 s); `alive` (API fails, TCP/80 answers); `dead` (nothing answers);
`unknown` (not polled, e.g. budget used up). `dead -> alive` is a node booting,
not a hung one.

## Desired state

Stored as JSON in `xiaomi_mesh_desired_state`; defaults:

- 3 satellites, all with wired backhaul;
- 5 GHz on, 160 MHz, channel 40, tx power `max`, on every node;
- 2.4 GHz on;
- MLO off on the primary.

Exceptions are keyed by node IP: override any radio field, or `ignore` the
node completely. Drift must persist two polls before it alerts (radio values
flap while Wi-Fi restarts); one alert per episode, one "resolved" alert at the
end.

## Write actions

Off until `xiaomi_mesh_manage_enabled=1` (switch on the page). One action at a
time; none inside the quiet window `xiaomi_mesh_quiet_window` (default
`01:55-02:15` UTC, when the satellites reboot on their own schedule).

**Fix** re-reads each drifted node, then calls `xqnetwork/set_wifi` only for
the band that drifted, sending SSID, password and encryption back unchanged.
Nodes without fixable drift get no request. Backhaul, missing satellites and
MLO are reported but not fixed (no verified write API).

**Reboot** (one node, from the UI, with confirmation) is refused when:

- another action runs, or the quiet window is active;
- the node was sent a reboot less than 12 h ago;
- two or more nodes are degraded, or any other node is degraded, or (for a
  satellite) the topology is incomplete;
- the node is booting (`dead -> alive`), unreachable (`dead`), or has been up
  less than 30 min;
- fewer than 6 logins are left in the node's daily budget.

The job checks uptime once more, posts `xqsystem/reboot` (a lost response is
not an error), then verifies from 75 s on, every 20 s, up to 10 min: success
needs a login under 3 s and an uptime that reset. Every request, including
refused ones, is kept in `mesh_actions`, the audit log and an alert.

## Login budget

`xiaomi_mesh_login_budget_per_day` (default 60, 10–500) applies to every
MiWiFi client in Panoptikon (scanner, API pages, mesh poller), per node and UTC
day. Past the limit, logins are refused without contacting the router, the
refusal is counted and alerted once, and the page shows `used/limit` and the
refusals per node. Counters are persisted (`mesh_login_events`) and restored
after a restart.

## Switching over from an external cron script

If another tool already checks and heals the mesh, keep Panoptikon read-only
until the switch:

1. Leave `xiaomi_mesh_manage_enabled=0`. Panoptikon's read-only polling adds
   about two logins per node per hour.
2. In the external tool, stop its write paths (fix and auto-heal reboot) and
   keep or drop its read-only checks. Wait until it has no reboot in progress.
3. Enable management on `/mesh/health`.

The two must never act at once: Panoptikon cannot see another tool's lock. Its
own guards still refuse a reboot of a node that booted less than 30 min ago,
which covers a reboot the other tool has just made, but not one it starts
afterwards. An external tool can check `GET /api/v1/mesh/manage/config`
(`manage_enabled`) and skip its own actions while Panoptikon's are on.
