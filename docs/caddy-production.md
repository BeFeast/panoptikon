# Caddy in production: Panoptikon owns the whole config

Panoptikon can own the complete configuration of a dedicated Caddy instance on
the LAN: proxy hosts, the authenticated admin gate and DNS-01 certificate
automation. It generates one JSON document and loads it with `POST /load`,
which Caddy validates and swaps atomically (if the new config fails, the old
one stays in place without downtime).

This document covers the production setup. The Docker Compose demo stack keeps
its Caddyfile-driven Caddy with `caddy_managed=false`; proxy-host management is
not available there.

## What every pushed document contains

| Part | Why |
|---|---|
| `admin.listen` = `caddy_admin_listen` (default `127.0.0.1:2019`) | The raw admin API never listens on the LAN. |
| `apps.http.servers.admin-gate` | The only LAN path back to the admin API: listens on `<caddy_lan_ip>:<caddy_admin_gate_port>`, matches `caddy_admin_gate_host` (TLS name, optional) and the `caddy_admin_allowed_ranges` source CIDRs, requires HTTP basic auth (bcrypt) and reverse-proxies to the raw admin listener with `Host` rewritten to it, so `admin.origins` can stay at Caddy's defaults. Everything else gets `403` and the connection is closed. |
| `apps.http.servers.proxy` (`:443`) | TLS hosts, plus every host's verification-lane name (see below). |
| `apps.http.servers.http` (`:80`) | Plain-HTTP hosts (fake TLDs such as `.ok`). The server listens only on the HTTP port, so Caddy applies no automatic HTTPS to it and still inserts its HTTP→HTTPS redirects for the TLS hosts after these routes. |
| `apps.tls` | `certificates.automate` lists only wildcards (`*.<parent>`) and apexes that are hosts themselves; one ACME policy with the DNS-01 challenge for them, an internal-CA policy for TLS hosts on private TLDs, and a subject-less DNS-01 base policy so Caddy never falls back to HTTP-01/TLS-ALPN-01. |

The DNS API token never leaves the Caddy host: the document only carries the
placeholder from `caddy_dns_token_placeholder`, e.g. `{env.CLOUDFLARE_API_TOKEN}`
or `{file./etc/caddy/cf_token}`. A literal token is rejected by the settings
API. Do not emit `automatic_https.prefer_wildcard`: it was removed in Caddy
2.10 and makes `/load` fail. Caddy 2.10+ uses an automated wildcard for the
matching hosts on its own.

Requirements: Caddy ≥ 2.10 (CI pins 2.11.4) built with
`github.com/caddy-dns/cloudflare`. The cloudflare module rejects a malformed
token while provisioning, so the placeholder must resolve to a real token on
the Caddy host (CI exports a dummy with the right shape).

## Push discipline

- Nothing is pushed unless `caddy_managed` is `true`. The default is `false`;
  the startup sync, host edits and the Sync button are no-ops until then.
- A config that cannot be generated (missing gate setting, a TLS host outside
  `caddy_acme_zones`, duplicate hostnames, …) pushes nothing. `GET
  /api/v1/caddy/config` returns `422` with the reason.
- Automatic pushes (startup, host CRUD, the Services wizard) never change the
  admin gate. If the generated gate differs from the live one, or a
  gate-affecting setting changed since the last successful push, they are
  refused and the page shows "Admin gate changes"; only a confirmed Sync pushes.
- The startup push refuses to drop hostnames Caddy serves today but SQLite does
  not have, so an empty or restored database cannot wipe the live ingress.
- The Sync button always shows the plan first: generated vs live config,
  per-host diffs and the full diff (password hashes redacted).
- After every successful load Panoptikon reads `/config/` through the gate with
  the credentials that are valid after the load. If that fails the status is
  `Locked out` (see Recovery).
- Password rotation: a new admin password is stored as pending. Panoptikon
  keeps authenticating with the current one until a confirmed push has loaded
  the new hash and the probe succeeded with the new password.

## Verification lane

With `caddy_lane_zone` set (e.g. `c.example.com`, with a split-horizon DNS
wildcard `*.c.example.com → <caddy-lan-ip>`), every enabled host also answers
on a lane name over TLS: `git.example.com → git.c.example.com`, other zones are
flattened (`cv.example.org → cv-example-org.c.example.com`). This lets each
host be checked through Caddy before its canonical DNS name moves.

## Taking over a running Caddy (bootstrap)

The Caddy host already runs a bootstrap config with the admin gate (for
example loaded by hand on the host). To take it over without changing the gate:

1. On the Caddy page set the Admin URL (the gate, e.g.
   `https://caddy-admin.example.com:2019`), "Resolve admin host to" (the Caddy
   LAN IP when the gate name has no DNS record), the admin user and password.
   Keep "Panoptikon manages this Caddy" off. Test Connection must succeed.
2. Click **Adopt from live Caddy**. Unset settings are filled from the running
   config: gate listen address, TLS name, allowed ranges, user, ACME email, DNS
   token placeholder, resolvers and propagation. The live bcrypt hash is
   adopted only when it verifies against the stored password. Existing
   settings are never overwritten.
3. Fill in `caddy_acme_zones` (zones the DNS token can edit) and, if used, the
   lane zone. Save.
4. Click **Sync to Caddy**. While unmanaged this is a no-op; open the plan via
   `GET /api/v1/caddy/plan` (or turn management on and use the dialog) and
   check that the admin gate shows no change and the host list is what you
   expect.
5. Turn "Panoptikon manages this Caddy" on, Save, Sync, review the plan and
   push.

For a brand-new Caddy without a gate: set every setting, keep
`caddy_managed=false`, fetch `GET /api/v1/caddy/config?raw=true` and load it on
the Caddy host once:

```bash
curl -X POST -H 'Content-Type: application/json' \
  --data-binary @config.json http://127.0.0.1:2019/load
```

Then continue with step 4.

## Recovery

If a push reports `Locked out` (the config loaded but the gate no longer lets
Panoptikon in):

1. Fix the settings in Panoptikon (allowed ranges, gate address, user,
   password).
2. Fetch `GET /api/v1/caddy/config?raw=true`.
3. On the Caddy host, load it through the loopback admin API:
   `curl -X POST -H 'Content-Type: application/json' --data-binary @config.json http://127.0.0.1:2019/load`.
   A previously saved bootstrap document works too.
4. Test Connection, then Sync.

Keep a host firewall in front of the gate port (only the Panoptikon host may
reach it): a bad push can then lock Panoptikon out, but never expose the admin
API to the LAN.

## Certificates

The Caddy admin API cannot list the leaf certificates its `tls` app manages,
so the Certificates page probes them: a TLS handshake with `SNI = <name>` for
every TLS proxy host, on the Caddy host (`via caddy`, enabled hosts only;
`caddy_cert_probe_host`/`_port`, default the Caddy LAN IP and 443) and where
the name resolves from Panoptikon today (`via dns`, every TLS host — before a
cutover that is NPM). The interval (`caddy_cert_probe_interval_secs`, default
6 h, `0` = manual only) and the alert threshold
(`caddy_cert_expiry_threshold_days`, default 14, `0` = off) are on the Caddy
page. A certificate below the threshold raises one `certificate_expiring`
alert per name per day (in-app, WebSocket, webhook, email).
