# Changelog

## Unreleased

### Added

- **Xiaomi mesh health and management** (`/mesh/health`, #941) — every mesh
  node is polled read-only (default every 15 min, one shared client per node):
  health class (ok / slow login / API down / unreachable), uptime, backhaul,
  5 GHz width/channel/tx power, 2.4 GHz, MLO on the primary, compared with a
  desired state that has per-node exceptions. Drift and degraded nodes raise
  alerts. "Fix" re-applies radio settings on drifted nodes only; "Reboot"
  reboots one node behind guards (one action at a time, 12 h cooldown per
  node, 01:55–02:15 UTC quiet window, no reboot below 30 min uptime or with
  two nodes degraded, verification by login latency and uptime reset). Both
  write actions are off until `xiaomi_mesh_manage_enabled=1`. Login latency
  history per node is kept for 30 days. See
  [docs/XIAOMI-MESH-MANAGEMENT.md](docs/XIAOMI-MESH-MANAGEMENT.md).
- **Daily MiWiFi login budget** — every router client is held to a hard
  per-node daily login limit (default 60, UTC day, survives restarts). Logins
  past it are refused, counted, alerted and shown on the mesh health page.
  After a successful plain-password login the client skips the SHA256 attempt
  the BE3600 rejects anyway, so a login is one POST instead of two.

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
