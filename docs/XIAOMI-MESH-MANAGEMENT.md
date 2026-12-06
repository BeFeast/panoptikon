# Xiaomi mesh health

Status: health monitoring is **current** and read-only. Write actions
(re-applying radio settings, guarded node reboot) are **current but off by
default** (`xiaomi_mesh_manage_enabled=0`); see
[design/mesh-write-actions.md](design/mesh-write-actions.md) for their
guards.

Pages: `/wifi` (mesh overview), `/wifi/node?ip=` (node page with tabs),
`/wifi/topology`, and `/mesh/health` (settings, desired state, guards). API:
`GET /api/v1/mesh/manage/state`, `/config`, `/latency`, `/actions`,
`/labels`, `/nodes/{ip}/clients` (on request, cached 60 s; read over the
poller's session only, it never logs in and answers "available after the
next poll" when there is no session);
`PUT /config` (admin); `POST /fix`, `POST /nodes/{ip}/reboot`,
`PUT /nodes/{ip}/label` (admin or operator). A Fix is confirmed or rolled
back through `/api/v1/changes` (module `mesh`).

## What is polled

Every `xiaomi_mesh_health_interval_minutes` (default 15, 5–120), when the
Xiaomi integration is enabled with a password and `xiaomi_mesh_monitor_enabled`
is not `0`. Saving the Xiaomi settings form (admin or operator) resets the
last snapshot and polls at once only when the address, proxy host or password
changed; a new interval applies from the next scheduled poll. Node list: the primary (`xiaomi_mesh_ip`) and the satellites in its
`misystem/topo_graph` (no login needed).

**Credentials go only to verified nodes.** The primary is the trust anchor
(configured address, credentialed). A topology leaf is eligible for polling
when it reports a backhaul `link_type`. The controller compares the expected
satellite MAC with the current ARP entry after an unauthenticated
`xqsystem/init_info` request. A missing or mismatched identity is shown as
unverified and alerts after two polls. If the topology cannot be read,
satellite polling waits for a successful topology read.

On firmware that omits satellite MACs, such as BE3600 RD15 1.0.87, configure
`xiaomi_mesh_satellite_macs` in the SQLite `settings` table. The value is a JSON
object keyed by the satellite IP, with its verified **LAN** MAC as the value,
for example `{"192.0.2.20":"02:00:00:00:00:20"}`. Obtain the LAN MAC from a
trusted inventory independently of the controller's neighbour table. Pins
apply only to current satellite topology entries. If topology also reports
a MAC, it must agree with the pin. The next poll reads the updated settings.

Per verified node, through the node's single long-lived `XiaomiClient`:

| Read | Endpoint |
|---|---|
| uptime, health | `misystem/status` (not `newstatus`, which returns the Wi-Fi key) |
| radio state | `xqnetwork/wifi_detail_all` (`wl0` = 5 GHz, `wl1` = 2.4 GHz; the Wi-Fi password in it is not deserialized) |
| MLO (primary only) | `xqnetwork/get_hostap_mlo` |

A token lives 30 minutes. A durable rolling limit allows at most two login POSTs per node in an hour.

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
node. Drift must persist two polls before it alerts (radio values flap while
Wi-Fi restarts); one alert per episode, one "resolved" alert at the end. A
node degraded in two polls in a row, a missing satellite and a used-up login
budget alert too.

They are edited on `/mesh/health` (admin only, saved atomically).

## Login budget

`xiaomi_mesh_login_budget_per_day` (default 60, 10–500) applies to every
MiWiFi client in Panoptikon (scanner, API pages, mesh poller), per node and UTC
day, and counts login **POSTs** (on a BE3600 the first login is two: the
rejected SHA256 attempt and the plain one; later renewals are one).

- Each POST is reserved in `mesh_login_events` by one atomic statement that
  reads the saved daily limit **before** the POST is sent. Logins of a write
  (Fix, Reboot, restore) are also held to a rolling hourly cap of 2 per node;
  polling and reads are not. A crash after the POST still counts; a restart cannot reset the
  budget; a lowered limit applies to the next POST.
- If the store cannot be read or written, the login is refused (fail closed).
- The store is attached at startup before the scanner or any API handler can
  reach a router.
- Past the limit, logins are refused without contacting the router, the
  refusal is recorded and alerted once, and the page shows `used/limit` and
  the refusals per node.

Session renewal is bounded: a rejected token is renewed once. If the endpoint
also rejects the token just obtained for it, it is marked and may not force a
login for 6 h (normal 30-minute renewal still re-tests it). Only one caller at
a time handles a rejection, so a burst of calls to a broken endpoint costs one
renewal. Redirects are never followed by the Xiaomi HTTP client, so a login
POST cannot be replayed outside the budget or to another host.

Error texts from the router are never passed on: the client reports only the
endpoint, HTTP status or error code, and strips URLs (they carry the session
token) from transport errors.

## Rollout and coexistence

With healthy tokens Panoptikon logs in about 48 times per node per day (one
renewal every 30 min, shared by scanner, API pages and poller), plus one extra
POST after each restart on a BE3600; the budget of 60 caps only Panoptikon. An
external monitor that logs in on every 15-minute run adds its own ~96 per node
per day, so the router sees both while they run side by side. Before enabling
write actions, stop the external tool's own writes (see the design note).
