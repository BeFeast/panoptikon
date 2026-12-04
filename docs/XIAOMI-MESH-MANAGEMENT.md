# Xiaomi mesh health and management

Status: **current** for read-only monitoring and drift alerts; write actions
(Fix, Reboot) are **current but off by default** (`xiaomi_mesh_manage_enabled=0`).
Automatic healing (reboot without an operator click) is **not implemented**.

Page: `/mesh/health` (linked from the Mesh topology toolbar). API:
`/api/v1/mesh/manage/*`.

## What is polled

The poller reads every node of the mesh every `xiaomi_mesh_health_interval_minutes`
(default 15, 5–120). Node list: the primary (`xiaomi_mesh_ip`) plus the
satellites in its `misystem/topo_graph` (no login needed).

Credentials go only to verified nodes. A topology leaf counts as a satellite
only when it carries a backhaul `link_type` (other leafs are client devices),
and only when its unauthenticated `xqsystem/init_info` reports the same
hardware model as the primary's (and as the topology entry, when it names
one). Entries that fail are listed as "unverified" on the page and never get a
login; satellites recovered from history when the topology is unreadable pass
the same check. Write targets come only from these verified nodes.

Per verified node, through the node's single long-lived `XiaomiClient`:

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

Every router write re-reads the switch and the quiet window right before it
is sent, under a write gate that the settings endpoint also holds while it
changes them: switching management off stops a running multi-node Fix before
its next `set_wifi`, and a reboot admitted just before the quiet window is not
sent inside it.

Roles: changing the configuration (including the switch) needs `admin`; Fix
and Reboot need `admin` or `operator`. `read-only` sessions get 403.

**Fix** re-reads each drifted node, then calls `xqnetwork/set_wifi` only for
the band that drifted, sending SSID, password and encryption back unchanged
(if any of them cannot be read, that band is not touched). Nodes without
fixable drift get no request. Success needs a positive read-back of every
changed field; an empty or failed read-back marks the fix failed. Backhaul,
missing satellites and MLO are reported but not fixed (no verified write API).

**Reboot** (one node, from the UI, with confirmation) is refused when:

- another action runs, or the quiet window is active;
- the node was sent a reboot less than 12 h ago, or the reboot history cannot
  be read;
- the last mesh observation is older than one poll interval + 5 min;
- two or more nodes are degraded, any other node is degraded or was not
  polled (e.g. its budget is used up), or (for a satellite) the topology is
  incomplete;
- the node is booting (`dead -> alive`), unreachable (`dead`), did not report
  its uptime, or has been up less than 30 min;
- fewer than 6 logins are left in the node's daily budget.

The job first asks every other node for its status again (all must answer),
checks the target's uptime once more (it must be a number of at least 30 min),
records the cooldown marker (no marker, no reboot), then posts
`xqsystem/reboot` (a lost response is not an error). It verifies from 75 s on,
every 20 s, up to 10 min, until both signals are there: a login under 3 s
after the request and an uptime that reset (below the time since the request,
or below the uptime before it).

Every request, including refused ones, is kept in `mesh_actions` and the audit
log. Every finished reboot and every fix that failed or was stopped also
raises an alert; refusals at request time do not.

## Login budget

`xiaomi_mesh_login_budget_per_day` (default 60, 10–500) applies to every
MiWiFi client in Panoptikon (scanner, API pages, mesh poller), per node and UTC
day, and counts login **POSTs** (on a BE3600 the very first login is two: the
rejected SHA256 attempt and the plain one; later renewals are one). Each POST
is reserved in `mesh_login_events` by one atomic check-and-insert **before** it
is sent, so a crash after the POST still counts and a restart cannot reset the
budget; the configured limit and the store are loaded at startup before any
router client runs. If the store cannot be written, the login is refused (fail
closed). Past the limit, logins are refused without contacting the router, the
refusal is recorded and alerted once, and the page shows `used/limit` and the
refusals per node.

An endpoint that rejects a fresh session (for example the MLO read on a
firmware that does not allow it) is not allowed to force a new login for 6 h;
normal token renewal (every 30 min) still re-tests it.

Error texts from the router are never passed on: the client reports only the
endpoint, HTTP status or error code, and strips URLs (they carry the session
token) from transport errors.

## Switching over from an external cron script

If another tool already checks and heals the mesh, keep Panoptikon read-only
until the switch:

1. Leave `xiaomi_mesh_manage_enabled=0`. Login load during coexistence: with
   healthy tokens Panoptikon logs in about 48 times per node per day (one
   renewal every 30 min, shared by scanner, API pages and poller), plus one
   extra POST after each restart on a BE3600. The budget of 60 caps only
   Panoptikon. An external monitor that logs in on every 15-minute run adds
   its own ~96 per node per day, so the router sees both during the overlap.
2. In the external tool, stop its write paths (fix and auto-heal reboot) and
   keep or drop its read-only checks. Wait until it has no reboot in progress.
3. Enable management on `/mesh/health`.

The two must never act at once: Panoptikon cannot see another tool's lock. Its
own guards still refuse a reboot of a node that booted less than 30 min ago,
which covers a reboot the other tool has just made, but not one it starts
afterwards. An external tool can check `GET /api/v1/mesh/manage/config`
(`manage_enabled`) and skip its own actions while Panoptikon's are on.
