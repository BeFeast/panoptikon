# Changelog

## Unreleased

### Added

- **Xiaomi mesh health** (`/mesh/health`, #941, read-only) — every mesh node
  is polled (default every 15 min, one shared client per node): health class
  (ok / slow login / API down / unreachable), uptime, backhaul, 5 GHz
  width/channel/tx power, 2.4 GHz, MLO on the primary, compared with a desired
  state that has per-node exceptions. Drift, degraded nodes, missing
  satellites and a used-up login budget raise alerts. Login latency history
  per node is kept for 30 days. Satellites get credentials only when their
  IP answers with the MAC the primary's topology names. Nothing writes to a
  router. See [docs/XIAOMI-MESH-MANAGEMENT.md](docs/XIAOMI-MESH-MANAGEMENT.md).
- **Xiaomi mesh write actions** (#941, off by default) — on `/mesh/health`,
  "Fix" re-applies radio settings on drifted nodes only and "Reboot" reboots
  one node behind guards (one action at a time, 12 h cooldown, quiet window
  checked at send time, every expected node present and healthy, uptime of at
  least 30 min, verification by login latency and uptime reset). Enabled with
  `xiaomi_mesh_manage_enabled=1` by an admin. See
  [docs/design/mesh-write-actions.md](docs/design/mesh-write-actions.md).
- **Wi-Fi pages** (`/wifi`, `/wifi/node`, `/wifi/topology`) — mesh overview
  with every node's role, place, backhaul, radio and login budget; a node page
  with Overview, Radio (desired vs observed, drift), Clients (on request),
  Login budget and History tabs; a topology view from the primary's graph.
  Operator place labels are stored in SQLite (migration 039). Fix opens a
  5-minute confirm window in the shared change workflow: without Confirm the
  node's previous radio settings are written back by the server, also after a
  page close or a restart. Fix and Reboot are blocked while any change is
  pending and when the node's login budget is too low. The pending change and
  its restore snapshot are written before the first router write; a restore
  that fails stays pending as `restore_failed` and is retried (inside the
  quiet window too) until it succeeds or an operator confirms. Fix, Reboot and
  restore check the node's live MAC (the primary included), a Fix is refused
  with 409 when the desired settings changed since the dialog opened, and
  Confirm / Roll back of any change need the operator or admin role
  (migration 040).
- **User administration is admin-only** — creating, changing or deleting
  users now needs the `admin` role; before, any signed-in account could change
  roles, including its own.
- **Daily MiWiFi login budget** — every router client is held to a hard
  per-node daily limit of login POSTs (default 60, UTC day). Each POST is
  reserved in SQLite before it is sent, so restarts cannot reset it and a
  store failure refuses the login. Refusals are counted, alerted and shown on
  the mesh health page. After a successful plain-password login the client
  skips the SHA256 attempt the BE3600 rejects anyway; a burst of rejected
  calls renews the session once; redirects are not followed.

### Fixed

- **Router admin API login on every scan cycle** — the scanner, the device
  resolver and the Xiaomi API endpoints each built a new MiWiFi client per
  call, so the cached `stok` token was discarded and the router saw a fresh
  login every cycle (~1440 per day at a 60 s interval). One long-lived client
  per router is now shared by all callers. Logins are single-flight, re-login
  happens only on token expiry (30 min) or an auth error, and failed logins
  back off up to 30 min.
- **Scan interval had two sources** — the scanner used `[scanner]
  interval_seconds` from the config file while the settings page edited a
  database value the scanner ignored. The saved setting now drives the scanner
  (re-read every cycle), the config value is the default, and intervals below
  10 s are rejected.
- **HTTP fingerprinting probed every host every cycle** — results, including
  hosts without an HTTP server, are now cached per IP for 24 h; new IPs are
  probed on the next cycle.

### Removed

- **`/settings/vyos` page** — standalone VyOS settings page removed. It was
  orphaned (not linked from the settings hub) and its functionality is fully
  covered by the VyOS tab in `/settings/router`.
- **`/settings/mikrotik` page** — standalone MikroTik settings page removed.
  Its functionality is fully covered by the MikroTik tab in `/settings/router`.
- **Duplicate "MikroTik" card in Settings hub** — the settings hub previously
  listed separate "MikroTik" and "VyOS Router" entries pointing to different
  pages. Consolidated into a single "Router" entry pointing to
  `/settings/router` (which has tabs for both).

### Fixed

- **Dead link on Router page** — the "Configure VyOS" button on the VyOS-not-
  configured state linked to the now-removed `/settings/vyos`; updated to point
  to `/settings/router`.

### Audit notes

Full UI audit performed. All other pages, components, and navigation links are
functional with corresponding backend APIs. No placeholder pages, stub
components, TODO markers, or "coming soon" content found.
