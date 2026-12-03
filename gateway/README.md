# panoptikon-gw — Gateway v0 config renderer

Gateway v0 replaces a pfSense router with a plain Debian VM that runs standard
daemons (pppd, nftables, unbound, dnsmasq, chrony) whose configuration
Panoptikon renders. `panoptikon-gw` is the first piece: it reads the pfSense
`config.xml`, turns what is in use into a versioned desired state, and renders
deterministic config files from it. Tracking issue:
[#937](https://git.oklabs.uk/BeFeast/panoptikon/issues/937).

## Status

- **Current (this crate):** importer, renderer, lease converter, validators
  and state diff. The output is a directory of files plus `MANIFEST.json`. Nothing is applied to a host.
- **Planned:** deploy tooling that fills the `*.template` secrets from
  Infisical and installs the tree on the Gateway VM; cutover tooling; UI.
- **Blocked:** Panoptikon does not ship forwarding. Applying these files to a
  host, routerd, and commit-confirm/rollback are out of scope until the gates in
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
- Secrets are never read beyond a presence check. The state holds Infisical
  references (`infisical://infrastructure/prod/pfsense/pppoe-user`,
  `.../pppoe-password`, `infisical://external/prod/cloudflare/api-token-ddns-oklabs-me`).

## Overlay

`--overlay` merges local additions on top of the imported state. Schema
(every section optional):

```json
{"schema_version": 1,
 "host": {"interfaces": {"wan_nic": "ens18", "lan_nic": "ens19"}},
 "dhcp": {"extra_reservations": [{"mac": "...", "ip": "...", "hostname": "...", "description": "..."}]}}
```

`host.interfaces` names the gateway VM's NICs (defaults `ens18`/`ens19`, the
predictable names on the Debian 13 VM); they must be untagged and distinct.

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
| `etc/unbound/unbound.conf.d/panoptikon.conf`, `etc/unbound/panoptikon/{custom-options,dhcp-names}.conf` | unbound on LAN + localhost, DNS-over-TLS forwarding, host overrides with PTR, pfSense custom options verbatim |
| `etc/dnsmasq.d/panoptikon-dhcp.conf`, `usr/local/lib/panoptikon-gw/dhcp-event` | DHCP only (`port=0`); the script registers DHCP names (A + PTR) in unbound |
| `etc/ppp/ip-up.d/50-ddns`, `usr/local/lib/panoptikon-gw/ddns-update`, `etc/systemd/system/panoptikon-gw-ddns{,-force}.{service,timer}` | Cloudflare DDNS on link up, every 10 min, forced daily |
| `etc/chrony/conf.d/panoptikon.conf` | NTP for the LAN |
| `etc/systemd/resolved.conf.d/panoptikon.conf`, `etc/resolv.conf` | systemd-resolved gives up port 53 (no stub, LLMNR, mDNS) and asks unbound; the gateway's own resolver is `127.0.0.1` |
| `MANIFEST.json` | every file with mode and sha256, plus the state and overlay hashes |

Deploy prerequisites (for the planned deploy step): Debian 13 with the full
kernel `linux-image-amd64` (the cloud kernel has no PPP modules); packages
`ppp`, `nftables`, `unbound`, `dnsmasq`, `chrony`, `curl`, `jq`; replace the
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
