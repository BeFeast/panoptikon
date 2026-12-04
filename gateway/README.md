# panoptikon-gw — Gateway v0 config renderer

Gateway v0 replaces a pfSense router with a plain Debian VM that runs standard
daemons (pppd, nftables, unbound, dnsmasq, chrony) whose configuration
Panoptikon renders. `panoptikon-gw` is the first piece: it reads the pfSense
`config.xml`, turns what is in use into a versioned desired state, and renders
deterministic config files from it. Tracking issue:
[#937](https://git.oklabs.uk/BeFeast/panoptikon/issues/937).

## Status

- **Current (this crate):** importer, renderer, lease converter, validators
  and state diff. `apply`/`confirm` (timed automatic rollback, see below) is
  implemented and tested against a scratch root. The management API
  (`serve`, contract [`api/openapi.yaml`](api/openapi.yaml)), its root
  helper, the generation store and `pki` are implemented and tested over
  mTLS on loopback against a scratch root; on a gateway host they are
  unverified.
- **Planned:** verifying `apply` on the lab Gateway VM; deploy tooling that
  fills the `*.template` secrets from Infisical and enables the units;
  cutover tooling; UI.
- **Blocked:** commit-confirm is not claimed as shipped, and no forwarding
  feature, routerd or OpenWrt support is shipped, until the packet-path,
  failure and recovery gates in
  [`docs/GATEWAY-ARCHITECTURE.md`](../docs/GATEWAY-ARCHITECTURE.md) pass.

## Commands

```sh
# pfSense config.xml -> desired state (fails on anything unsupported)
panoptikon-gw import-pfsense --config-xml config.xml [--api-dir api/] --out desired-state.json

# desired state (+ optional overlay) -> files in an empty directory
panoptikon-gw render --state desired-state.json [--overlay overlay.json] --out rendered/

# active dynamic leases from the pfSense REST API -> dnsmasq lease file
panoptikon-gw import-leases --api-leases status_dhcp_server_leases.json \
    --state desired-state.json [--overlay overlay.json] --out dnsmasq.leases [--now EPOCH]

# check a rendered tree with the daemons' own checkers
panoptikon-gw validate --rendered rendered/ [--require unbound ...]

# on the gateway: install with automatic rollback unless confirmed in time
panoptikon-gw apply --rendered rendered/ [--confirm-timeout 300]
panoptikon-gw confirm

# compare two desired states (e.g. final pfSense snapshot vs lab)
panoptikon-gw diff --state a.json [--overlay o.json] --state-b b.json [--overlay-b o.json]
```

`validate` prints PASS, FAIL, SKIPPED (tool missing or no privileges) or
PARTIAL per checker. PARTIAL is `nft -c` without CAP_NET_ADMIN and without a
usable user namespace (as in an unprivileged CI container): nft parses and
evaluates the ruleset, but the kernel never sees it. `--require` accepts PASS
and PARTIAL.

Exit codes: `0` success; `1` the check ran and found something (`diff`
differences, a failed or required-but-skipped validator); `2` the command
refused or could not run (unsupported config, invalid state, I/O, usage).

## apply and confirm

`apply` validates the tree, backs up every file it will change (and every
file the previous apply installed that the new tree drops), then arms two
independent guards before it touches anything: a transient systemd unit that
waits for `confirm` (its `ExecStopPost` rolls back if the watcher dies for
any reason) and a transient timer at the deadline + 60 s that rolls back if
both are gone. Files are installed atomically; affected services are
reloaded in a fixed order (daemon-reload, systemd-tmpfiles, `nft -f`,
sysctl, resolved, unbound, dnsmasq, chrony, `ppp@wan` last; services are
only restarted when running). Secret templates (`*.template`) are never
installed: filling secrets is the deploy step's job, so a credential change
still goes through the deploy tooling. Without `confirm` before the deadline the previous files are
restored and reloaded. The decision file is created with `O_EXCL`, so a late
confirm never races a rollback. State: `/var/lib/panoptikon-gw/apply/`.

## Management API

`panoptikon-gw serve` is the HTTPS API the Panoptikon Controller uses to
read and change the gateway (contract: [`api/openapi.yaml`](api/openapi.yaml),
`/api/v1`). It is rendered and enabled only when the desired state has a
`management.api` section (set it in the overlay; the API itself can never
change it):

```json
{"management": {"api": {"port": 8443,
                        "controller_ips": ["192.0.2.10"],
                        "allowed_client_cns": ["panoptikon-controller"]}}}
```

- **Listener:** the LAN address only (`listen` may be omitted; any other
  address is refused), default port 8443. nftables accepts the port only on
  the LAN NIC, only from `controller_ips`, only to that address.
- **mTLS:** rustls (ring). A client without a certificate, or with one not
  signed by the API CA, fails the handshake; a certificate CN outside
  `allowed_client_cns` gets `403`. The gateway holds `ca.crt`,
  `server.crt`, `server.key` in `/etc/panoptikon-gw/api/`; the CA key never
  lives on the gateway.
- **Privilege split (why not root):** the API process faces the network, so
  it runs as the system user `panoptikon-gw-api` with no capabilities,
  `NoNewPrivileges`, `ProtectSystem=strict`, private `/tmp` and a syscall
  filter. Whatever needs root (apply, confirm, rollback, `nft -j list
  ruleset`, conntrack, service restarts, the forced DDNS run) is one JSON
  request to `panoptikon-gw _priv` over `/run/panoptikon-gw/priv.sock`
  (`panoptikon-gw-priv.socket`, mode 0660, group `panoptikon-gw-api`, one
  root process per connection). The helper accepts a closed set of
  operations, allow-listed service names and re-runs every check itself, so
  a compromised API process can do no more than an authenticated client.
  sudo was rejected because it needs `NoNewPrivileges=no` on the
  network-facing process; polkit adds D-Bus policy for the same effect.
- **Writes:** validate → render → `apply` with a confirm deadline
  (`confirm_timeout`, default 300 s, 10..1800). One pending transaction at
  a time (`409`). `PUT /desired-state` and restores need `If-Match` with the
  current ETag; the `/dns`, `/dhcp` and `/nat` endpoints edit the current
  state server-side and never rename (`422 key_mismatch`). Protected
  sections (`schema_version`, `source`, `host` (its `alert_command` runs as
  root), `management`, `lan`, `wan.pfsense_nic`, `wan.ppp_ifname`,
  `wan.pppoe`, `ddns`, `dns.custom_options`) change only through the CLI
  (`apply-state`). On the gateway a `lan` address/prefix that is not
  configured on the LAN NIC is refused on every path.
- **Self-restart:** an apply that changes the API's own unit restarts it
  3 s later from a transient timer, never inside the request; helper
  instances are `CollectMode=inactive-or-failed`. The delay is not a
  delivery guarantee: a slow client can still lose the response. Then
  `GET /transactions` shows the pending transaction and its id; without a
  decision it is rolled back at its deadline.
- **Raw `apply`:** the CLI `apply` starts under the store lock and refuses
  while a store transaction is pending; decisions name their transaction
  down to the apply layer, so a decision never lands on another one.
- **Decisions:** `POST /confirm` and `/rollback` name the reviewed
  transaction (`{"transaction_id": ...}`); another pending transaction is
  `409 transaction_mismatch`. A transaction started with the CLI is decided
  on the gateway only (`409 local_transaction` over the API). Every
  decision and the reader reconciliation run under the store lock. If the
  pending record cannot be written after an install, that transaction is
  rolled back at once (`502 store_write_failed`).
- **Redaction:** the WAN monitor alert command is `<redacted>` in every
  remote state, generation, diff and audit view (its rendered file is
  withheld from rendered diffs); sending `<redacted>` back keeps it.
- **Outbound NAT** rules are addressed by position, so every outbound write
  needs `If-Match` with the one strong ETag of the list that was edited
  (`GET /nat/outbound` returns it); `*` is refused.
- **Alert command output** goes to `/dev/null`: the WAN monitor journal,
  which the API can read, never sees what the command prints.
- **LAN check:** on the gateway the LAN address check fails closed: if
  `ip -j -4 addr` cannot verify the address, the change is refused.
- **Pending reads:** while a transaction is pending, the `/dns`, `/dhcp`
  and `/nat` GETs show the pending (installed) generation with
  `X-Panoptikon-Pending: <tx id>`; `GET /desired-state` stays on the
  confirmed state. The pending transaction carries its `state_diff` and
  `rendered_diff`, and every rolled-back or failed generation a `reason`.
- **Generations:** every accepted change is a numbered generation in
  `/var/lib/panoptikon-gw/store/`; it becomes current on confirm (or at once
  when the rendered files do not change). `GET /transactions` lists them;
  `POST /generations/{n}/restore` applies an old one again.
- **Audit:** `/var/lib/panoptikon-gw/audit.jsonl`, one JSON line per write
  attempt, accepted or refused for any reason (including If-Match, unknown
  route or method, CN not allowed), and per CLI `apply-state`, `confirm`,
  `rollback`: time, client CN, `X-Panoptikon-Actor` (the Controller user),
  operation, result, message, state diff.
- **Firewall drop log:** `firewall.log_drops` (default on) adds a
  rate-limited `log prefix "pgw-drop "` before the WAN input and forward
  drops; `GET /logs?unit=firewall` reads them from the kernel journal.
- **DNS zones:** `dns.zones` holds API-managed local zones (`redirect`,
  `carve_out` below a redirect zone, `single_name`), rendered into unbound;
  zones in the pfSense custom options stay read-only.

```sh
# PKI, on the Controller host or an operator machine (never on the gateway)
panoptikon-gw pki init --dir CA_DIR
panoptikon-gw pki issue-server --ca-dir CA_DIR --out-dir SRV_DIR --cn GW_NAME --ip GW_LAN_IP [--dns GW_FQDN]
panoptikon-gw pki issue-client --ca-dir CA_DIR --out-dir CLIENT_DIR --cn panoptikon-controller

# on the gateway: record and apply a state (CLI path; may change protected sections)
panoptikon-gw apply-state --state desired-state.json --overlay overlay.json [--confirm-timeout 300]
panoptikon-gw confirm          # or: panoptikon-gw rollback
```

Deploy prerequisites of the API: the binary at `/usr/local/sbin/panoptikon-gw`
(the units call it there); `iputils-ping` and `traceroute` for the
diagnostics; after the first `apply-state` with `management.api` (which
creates the user via sysusers.d), install the TLS files
(`/etc/panoptikon-gw/api/`, directory 0750 `root:panoptikon-gw-api`,
`server.key` 0640 `root:panoptikon-gw-api`, certificates 0644) and
`systemctl enable --now panoptikon-gw-priv.socket panoptikon-gw-api.service`.

## Import rules

- `config.xml` is the only source. REST API v2 dumps in `--api-dir` (named
  after the endpoint path: `firewall_nat_port_forwards.json`,
  `services_dns_resolver_host_overrides.json`, `services_dhcp_servers.json`,
  `services_dns_resolver_settings.json` (custom options text and flags),
  `firewall_nat_outbound_mode.json`) are only cross-checked; any disagreement
  is an error. Other dump files are listed in one warning.
- Snapshots may replace secret values with `REDACTED`; secrets are only
  checked for presence, so that is accepted and never emitted.
- pfSense 2.8 shapes accepted on purpose: top-level `dhcpbackend` `isc`
  (`kea` is refused), port-forward filter rules without `<type>`, empty
  `statepolicy`, an empty `<gateway>` on the PPPoE gateway, outbound `target`
  `wanip`, a single outbound `sourceport` (with tcp/udp), the default LAN
  allow rule policy-routed via the WAN gateway itself (warning), a static map
  `cid` (warning; dnsmasq matches by MAC) and a DDNS `username` (warning,
  never echoed; the updater uses the Infisical API token only).
- Every element the importer does not know, and every supported section with
  an unsupported feature turned on (VLANs, VPNs, extra enabled interfaces,
  gateway groups, filter rules other than the default LAN allow rule and
  port-forward rules, IPv6, unknown unbound flags, non-default unbound
  tunables, packages other than the REST API), fails the import with a list.
  Dead items (a gateway on a missing interface, an unreferenced PPP entry,
  disabled rules and scopes) are warnings and are recorded in
  `source.warnings`. `system` is only checked for keys that change traffic
  (DNS servers, IPv6, NAT reflection); users, web GUI and time zone are ignored.
- The state keeps the pfSense NIC names (`wan.pfsense_nic`, `lan.pfsense_nic`).
  Linux NIC names are render parameters from the overlay (`host.interfaces`,
  default `ens18` = WAN/PPPoE, `ens19` = LAN).
- DNS rebinding protection follows pfSense (`system/webgui/nodnsrebindcheck`
  turns it off). As in pfSense's `unbound.inc`, only domain overrides get a
  `private-domain` exemption; everything the gateway answers itself (host
  overrides, system domain, redirect zones, DHCP names) is local data, which
  `private-address` never strips.
- Domain overrides (`unbound/domainoverrides`, IPv4 server with optional
  `@port`) become a `forward-zone` per domain, plus `domain-insecure` when
  DNSSEC is on. Reverse-zone (`.arpa`) overrides, IPv6 servers and
  per-override DNS-over-TLS are refused.
- Descriptions are stored with pfSense's HTML entities decoded.
- Secrets are never read beyond a presence check. The state holds Infisical
  references (`infisical://infrastructure/prod/pfsense/pppoe-user`,
  `.../pppoe-password`, `infisical://external/prod/cloudflare/api-token-ddns-oklabs-me`).

## Overlay

`--overlay` merges local additions on top of the imported state. Schema
(every section optional):

```json
{"schema_version": 1,
 "host": {"interfaces": {"wan_nic": "ens18", "lan_nic": "ens19"},
          "wan_monitor": {"alert_command": "logger -t gw-alert",
                          "secondary_ip": "198.51.100.53", "consecutive": 3}},
 "dhcp": {"extra_reservations": [{"mac": "...", "ip": "...", "hostname": "...", "description": "..."}]}}
```

`host.interfaces` names the gateway VM's NICs (defaults `ens18`/`ens19`, the
predictable names on the Debian 13 VM); they must be untagged and distinct.
`host.wan_monitor.alert_command` runs on every WAN state change as
`sh -c CMD wan-monitor OLD NEW LOSS RTT FAILED_TARGETS` (one line, no single
quotes; FAILED_TARGETS e.g. `peer=192.0.2.1` or `secondary=198.51.100.53`).
`secondary_ip` adds a target beyond the ISP's PPPoE endpoint (catches an ISP
core outage while the session stays up); `consecutive` (1..10, default 3) is
the number of rounds in a row that must disagree before the state changes.

Use it for reservations pfSense cannot hold because the IP is inside the
dynamic range (ISC dhcpd refuses that; dnsmasq pins the address). A MAC or IP
clash with an imported reservation and an IP outside the LAN are errors.
Overlay entries are marked `# overlay (not in pfSense)` in the rendered files,
and `MANIFEST.json` records the overlay hash.

## Rendered files

| File | Daemon / purpose |
|---|---|
| `etc/ppp/peers/wan`, `etc/ppp/panoptikon/wan-user.template`, `etc/ppp/{chap,pap}-secrets.template` | pppd PPPoE (credentials only as `{{infisical://...}}` placeholders) |
| `etc/nftables.conf` | one atomic ruleset: input (LAN services only, WAN dropped), forward (LAN→WAN, DNAT'ed WAN→LAN, IPv6 dropped, MSS 1452), NAT |
| `etc/sysctl.d/90-panoptikon-gw.conf`, `etc/modules-load.d/panoptikon-gw.conf` | forwarding on, IPv6 off, conntrack sizing, LAN rp_filter |
| `etc/unbound/unbound.conf.d/panoptikon.conf`, `etc/unbound/panoptikon/{custom-options,dhcp-static}.conf` | unbound on LAN + localhost, DNS-over-TLS forwarding, DNS rebinding protection (`private-address` for RFC 1918, link-local, loopback, IPv4-mapped, ULA, IPv6 link-local; `private-domain` only for domain overrides, as pfSense), domain override forward zones, host overrides, one PTR per address (gateway, then overrides by FQDN, then static DHCP names, like pfSense), pfSense custom options verbatim |
| `etc/dnsmasq.d/panoptikon-dhcp.conf`, `usr/local/lib/panoptikon-gw/dhcp-event` | DHCP only (`port=0`); the script owns the runtime file `/var/lib/unbound/panoptikon/dhcp-dynamic.conf` (included by glob, never rendered), registers A + PTR and leaves configured PTRs alone. The directory sits below `/var/lib/unbound`, which Debian's stock AppArmor profile of unbound already reads, and is created at boot by `etc/tmpfiles.d/panoptikon-gw.conf` (a missing directory fails unbound's include glob; `validate` checks both). dnsmasq pings only before an OFFER, so import the active leases at cutover; pfSense's max lease time has no dnsmasq equivalent |
| `etc/ppp/ip-up.d/50-ddns`, `usr/local/lib/panoptikon-gw/ddns-update`, `etc/systemd/system/panoptikon-gw-ddns{,-force}.{service,timer}` | Cloudflare DDNS on link up, every 10 min, forced daily; `ddns-update --dry-run` only reads |
| `usr/local/lib/panoptikon-gw/wan-monitor`, `etc/panoptikon-gw/wan-monitor.conf`, `etc/systemd/system/panoptikon-gw-wan-monitor.{service,timer}` | dpinger replacement: every 30 s, 10 pings via `ppp0` to the monitor IP (default the PPPoE peer) and an optional second target; up / degraded (loss ≥ 10 % or RTT ≥ 200 ms) / down (≥ 20 % or ≥ 500 ms), the worse target wins; a change needs `consecutive` rounds in a row (default 3); state in `/var/lib/panoptikon-gw/wan-monitor.json`; alert command on change, naming the failed target |
| `etc/systemd/system/ppp@wan.service.d/`, `etc/systemd/system/nftables.service.d/` | the WAN never runs without the firewall (`BindsTo=`/`After=nftables.service`: no start without it, stops with it); nftables before networking, and starting nftables starts `ppp@wan` again (`Wants=`) |
| `etc/tmpfiles.d/panoptikon-gw.conf` | directories that must exist before the daemons start (unbound runtime include, monitor state, apply transactions) |
| `etc/chrony/conf.d/panoptikon.conf` | NTP for the LAN |
| `etc/systemd/system/panoptikon-gw-api.service`, `etc/systemd/system/panoptikon-gw-priv{.socket,@.service}`, `etc/sysusers.d/panoptikon-gw.conf` | only with `management.api`: the mTLS API (unprivileged user) and its root helper socket; see [Management API](#management-api) |
| `etc/systemd/resolved.conf.d/panoptikon.conf`, `etc/resolv.conf` | systemd-resolved gives up port 53 (no stub, LLMNR, mDNS) and asks unbound; the gateway's own resolver is `127.0.0.1` |
| `MANIFEST.json` | every file with mode and sha256, the state and overlay hashes, and `units_to_enable` |

NAT notes: static-port outbound mappings use a plain `masquerade` (Linux keeps
the port unless it collides); LAN UDP 500 → 500 (ISAKMP) keeps its port, as
pfSense's automatic outbound NAT does; everything else is `masquerade random`.

Deploy prerequisites (for the planned deploy step): Debian 13 with the full
kernel `linux-image-amd64` (the cloud kernel has no PPP modules); packages
`ppp`, `nftables`, `unbound`, `dnsmasq`, `chrony`, `curl`, `jq`, `iputils-ping`;
enable the units in `MANIFEST.json` `units_to_enable` (WAN unit `ppp@wan.service`); replace the
`/etc/resolv.conf` stub symlink with the rendered file; the unbound
package's `remote-control` config (used by `dhcp-event`); remove the package's
`root-auto-trust-anchor-file.conf` when DNSSEC is on (panoptikon.conf owns the
trust anchor); fill each `*.template` into the file without the suffix, mode 0600.

## Tests

`cargo test -p panoptikon-gw` runs golden, semantic, secret-leak, script,
CLI and API tests (`tests/api.rs`: real mTLS on loopback, apply into a scratch root) on synthetic fixtures in `tests/fixtures/` (documentation address
ranges, `example.test`, made-up MACs and secrets; never real data). Golden
output lives in `tests/golden/`; after an intended change regenerate it with
`UPDATE_GOLDEN=1 cargo test -p panoptikon-gw` and review the diff. CI also runs
`panoptikon-gw validate` on the golden tree with `unbound-checkconf`, `nft -c`
and `dnsmasq --test`.
