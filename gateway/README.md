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
  implemented and tested against a scratch root; on a host it is unverified.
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

A transaction moves `installing` -> `installed` -> `confirmed`, or
`rolling-back` -> `rolled-back`. The state is written durably (fsync of the
file and its directory) under `/var/lib/panoptikon-gw/apply/`. Every
operation (apply, confirm, the watcher, the guards, boot recovery) runs under
one exclusive `flock` on `/var/lib/panoptikon-gw/apply/lock`, so none of them
overlap.

`apply`:
1. Validates the tree.
2. On the live root, installs and enables the boot recovery unit
   `panoptikon-gw-apply-recover.service` with a copy of its own binary in
   `/var/lib/panoptikon-gw/bin/`. The unit runs before nftables, unbound,
   dnsmasq, chrony, resolved and `ppp@wan`, and rolls back any undecided
   transaction after a crash or power loss.
3. Backs up every file it will change (symlinks as symlinks) and records
   whether each affected service is active.
4. Arms two guards before touching anything, `--foreground` included: a
   transient watcher unit whose `ExecStopPost` rolls back if the watcher
   dies, and a backstop timer at the deadline + 60 s.
5. Installs the files atomically and reloads in a fixed order:
   daemon-reload, systemd-tmpfiles, `nft -f`, sysctl, `dhcp-event
   reconcile`, then resolved, unbound, dnsmasq, chrony, and `ppp@wan` last.
   Services are only restarted when they are running, and only when
   needed: unbound is reloaded in place with its cache (`unbound-control
   reload_keep_cache`, then `reload`, a restart only if both fail; the
   Debian package's `remote-control.conf` provides the control socket) and
   restarted only when a listening or control setting changes; dnsmasq gets
   a SIGHUP (`systemctl reload`) when only reservations change and a restart
   when its config changes; `dhcp-event` changes need nothing (dnsmasq runs
   the script afresh for every event); `/etc/hostname` is applied with
   `hostname -F`.

Only after all of that is the transaction `installed`. Only then does
`confirm [--tx ID]` accept it, and only for the current transaction.

Rollback (deadline, a dead watcher, boot, or a failed install) restores the
files. It then restarts every affected service that was active before and
stops the ones that were not; at boot it only restores the files and loads
the configuration before the services start. The transaction is marked
`rolled-back` only when every step succeeded. Otherwise it stays
`rolling-back` and the next guard, boot or apply retries it.

Boot recovery gates startup: `apply` also installs drop-ins
(`Requires=`/`After=` the recovery unit) for systemd-sysctl, nftables,
unbound, dnsmasq, chrony and `ppp@wan`. If recovery fails, none of them
start with candidate files: no candidate sysctls, the WAN stays down (fail
closed), no ruleset is loaded, DHCP is down (static-address clients only),
and the gateway stays reachable over SSH on the LAN from a host with a
static address, and on the hypervisor console.

Recovery never waits for the apply lock: it uses a non-blocking `flock`,
and when the lock is held (an apply, confirm or guard is running and owns
the transaction) it exits successfully at once. It only rolls back a
transaction of an earlier boot (the kernel boot id is recorded in the
transaction); within the same boot the watcher, the backstop and the next
apply own it. `apply` starts the recovery unit (oneshot, `RemainAfterExit`)
before it takes the lock, so restarts it issues while holding the lock
never activate recovery. Every
directory the journal creates and every removal is made durable (fsync of
the parent, in dependency order). The confirmed inventory is the
transaction's own `installed` list; `installed.json` only caches it.
`confirm` after the deadline is refused under the lock, so a confirm queued
behind a slow install never overrides the rollback. The runtime DHCP names
are never restored from a snapshot: apply and rollback run `dhcp-event
rebuild` (regenerate them from dnsmasq's live lease file under the
configuration on disk) before restarting unbound, and `dhcp-event settle`
after it (rebuild again and reload unbound if a DHCP event that was already
running wrote a stale record). `rebuild` waits at most 5 s for the DHCP
lock and fails the apply otherwise; `settle` (also unbound's
`ExecStartPre`) never blocks: with the lock busy it schedules itself again
15 s later. A failed publish fails the script.

The confirmed inventory is the last confirmed transaction (`committed`,
written by confirm and repaired before `current` moves on), so it survives a
crash followed by a rolled-back candidate.

Journals written by the first apply (up to 1fd0b13: a `decision` file, a
`rolled-back` marker, `installed.json` as a bare array) are read as-is and
migrated: a confirmed one stays confirmed and is never rolled back.

A transaction left undecided after its deadline + 60 s (guards gone) is
rolled back by the next `apply` instead of blocking it. Transaction ids are
`<seconds>-<pid>-<nanos>-<n>`, and the directory is created exclusively, so
an id is never reused. Secret templates (`*.template`) are never installed.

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
- Port forwards are imported only when pfSense lets their traffic through
  (desired states written before this rule lack `nat.port_forwards[].filter`
  and no longer load: re-import them from `config.xml`):
  `associated-rule-id` = `pass` (the redirect passes itself), or an enabled
  WAN pass rule associated with it that is exactly the redirect's pass:
  interface wan, IPv4, source any, destination the target address and port,
  no negation, no policy gateway. A missing, disabled or different rule, or no association ("None"),
  fails the import. The rendered DNAT matches only traffic to the PPP
  interface's own address (`fib daddr . iif type local`), as pfSense's `wanip`.
- Secret-bearing settings (e.g. a DHCP TSIG `ddnsdomainkey`) are refused
  without their value ever appearing in a message.
- The state keeps the pfSense NIC names (`wan.pfsense_nic`, `lan.pfsense_nic`),
  validated as interface identifiers; the WAN NIC, LAN NIC and PPP interface
  must all differ. All DDNS records share one token reference.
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

`host.hostname` replaces `system.hostname` (the host name and its DNS name).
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
| `etc/sysctl.d/90-panoptikon-gw.conf`, `etc/modules-load.d/panoptikon-gw.conf` | forwarding on, IPv6 off, conntrack sizing, LAN rp_filter, `net.core.{r,w}mem_max` = unbound's `so-rcvbuf`/`so-sndbuf` (4 MiB; its AppArmor profile denies CAP_NET_ADMIN, so the limits must allow them) |
| `etc/unbound/unbound.conf.d/panoptikon.conf`, `etc/unbound/panoptikon/{custom-options,dhcp-static}.conf` | unbound on LAN + localhost, DNS-over-TLS forwarding, DNS rebinding protection (`private-address` for RFC 1918, link-local, loopback, IPv4-mapped, ULA, IPv6 link-local; `private-domain` only for domain overrides, as pfSense), domain override forward zones, host overrides, one PTR per address (gateway, then overrides by FQDN, then static DHCP names, like pfSense), pfSense custom options verbatim |
| `etc/dnsmasq.d/panoptikon-dhcp.conf`, `etc/panoptikon-gw/dhcp-hosts`, `usr/local/lib/panoptikon-gw/dhcp-event` | DHCP only (`port=0`); reservations in a `dhcp-hostsfile` (re-read on SIGHUP; `validate` checks them by inlining); the script owns the runtime file `/var/lib/unbound/panoptikon/dhcp-dynamic.conf` (included by glob, never rendered), registers A + PTR and leaves configured PTRs alone. The directory sits below `/var/lib/unbound`, which Debian's stock AppArmor profile of unbound already reads, and is created at boot by `etc/tmpfiles.d/panoptikon-gw.conf` (a missing directory fails unbound's include glob; `validate` checks both). dnsmasq pings only before an OFFER, so import the active leases at cutover; pfSense's max lease time has no dnsmasq equivalent |
| `etc/ppp/ip-up.d/50-ddns`, `usr/local/lib/panoptikon-gw/ddns-update`, `etc/systemd/system/panoptikon-gw-ddns{,-force}.{service,timer}` | Cloudflare DDNS on link up, every 10 min, forced daily; `ddns-update --dry-run` only reads |
| `usr/local/lib/panoptikon-gw/wan-monitor`, `etc/panoptikon-gw/wan-monitor.conf`, `etc/systemd/system/panoptikon-gw-wan-monitor.{service,timer}` | dpinger replacement: every 30 s, 10 pings via `ppp0` to the monitor IP (default the PPPoE peer) and an optional second target; up / degraded (loss ≥ 10 % or RTT ≥ 200 ms) / down (≥ 20 % or ≥ 500 ms), the worse target wins; a change needs `consecutive` rounds in a row (default 3); state in `/var/lib/panoptikon-gw/wan-monitor.json`; alert command on change, naming the failed target |
| `etc/systemd/system/ppp@wan.service.d/`, `etc/systemd/system/nftables.service.d/` | the WAN never runs without the firewall (`BindsTo=`/`After=nftables.service`: no start without it, stops with it); nftables before networking, and starting nftables starts `ppp@wan` again (`Wants=`) |
| `etc/hostname`, `etc/hosts`, `etc/cloud/cloud.cfg.d/99-panoptikon-gw.cfg` | host name from the desired state (overlay `host.hostname` wins), its FQDN on the LAN address; cloud-init keeps its hands off both |
| `etc/tmpfiles.d/panoptikon-gw.conf` | directories that must exist before the daemons start (unbound runtime include, monitor state, apply transactions) |
| `etc/chrony/conf.d/panoptikon.conf` | NTP for the LAN |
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

`cargo test -p panoptikon-gw` runs golden, semantic, secret-leak, script and
CLI tests on synthetic fixtures in `tests/fixtures/` (documentation address
ranges, `example.test`, made-up MACs and secrets; never real data). Golden
output lives in `tests/golden/`; after an intended change regenerate it with
`UPDATE_GOLDEN=1 cargo test -p panoptikon-gw` and review the diff. CI also runs
`panoptikon-gw validate` on the golden tree with `unbound-checkconf`, `nft -c`
and `dnsmasq --test`.
