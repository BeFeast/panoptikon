# Gateway data-plane stack: managed standard daemons vs native Rust

> **Status:** Decision record (research)
>
> **Issue:** [#943](https://git.oklabs.uk/BeFeast/panoptikon/issues/943) (part of
> [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834), see also
> [#884](https://git.oklabs.uk/BeFeast/panoptikon/issues/884) and commit-confirm
> [#836](https://git.oklabs.uk/BeFeast/panoptikon/issues/836))
>
> **Updated:** 2026-12-05

## Decision

Panoptikon keeps managing **standard daemons** for every data-plane function
of the x86 Gateway. Panoptikon owns the desired state, the rendered
configuration, apply and rollback, and observability. It does not reimplement
the protocols. The one exception is **gateway monitoring**. That job is
already Panoptikon code (shell scripts the renderer emits), and it moves into
the Panoptikon binary. No native Rust replacement for PPPoE, NAT/firewall, the
DNS resolver or DHCP is planned. Each one is re-examined only against the
triggers listed per function below.

This confirms the 2026-12-03 direction in #943 ("start with Panoptikon
managing standard daemons") with evidence from Gateway v0. Gateway v0 has been
the production router since 2026-12-04 on exactly this stack (cutover record: [`docs/CUTOVER.md`](CUTOVER.md), merged in
[PR #964](https://git.oklabs.uk/BeFeast/panoptikon/pulls/964)).

Status language follows
[`GATEWAY-ARCHITECTURE.md`](./GATEWAY-ARCHITECTURE.md#status-language). This
record does not ship anything. routerd, native forwarding through a Panoptikon
Netlink adapter, commit-confirm as a verified packet-path invariant, and
OpenWrt / Panoptikon Edge stay **planned** or **blocked** as stated there.

## What runs today (current, from the code)

`panoptikon-gw` ([`gateway/README.md`](../gateway/README.md)) renders
configuration for these Debian 13 packages and installs it as one generation:

| Function | Daemon / mechanism | Rendered by `panoptikon-gw` |
|---|---|---|
| PPPoE WAN | `pppd` with the in-kernel `pppoe.so` plugin, `ppp@wan.service` | `etc/ppp/peers/wan` (`persist`, `maxfail 0`, LCP echo 10 s × 6), secrets only as Infisical templates |
| NAT / firewall | nftables, one ruleset | `etc/nftables.conf` (`flush ruleset` + tables, loaded with `nft -f`), sysctls, conntrack sizing |
| DNS resolver, split horizon | unbound | `local-zone` / `local-data` for the system domain, host overrides and DHCP names; `forward-zone` per domain override; DNS-over-TLS upstream; DNSSEC; rebinding protection |
| DHCP + reservations + DNS registration | dnsmasq (`port=0`, DHCP only) | `dhcp-host` reservations; `dhcp-script` hook writes unbound's runtime names file and calls `unbound-control` |
| Gateway monitoring | Panoptikon shell scripts + systemd timers | `wan-monitor` (dpinger replacement), optional `lan-monitor`, alert command, JSON state files |
| NTP for the LAN | chrony | `etc/chrony/conf.d/panoptikon.conf` |

Apply and rollback (current, tested against a scratch root, unverified on a
gateway host as a packet-path commit-confirm). `apply` writes
`/var/lib/panoptikon-gw/gen/<N>/` and switches one `active` symlink with an
atomic rename. It then runs `nft -f` and restarts the affected units (WAN
last). The change is confirmed before a deadline, or a watcher, a backstop
timer or the boot unit switches back and restarts the previous state
(`gateway/src/apply.rs`). Observability (current) comes from the management
API: DHCP leases parsed from `dnsmasq.leases`, ARP, journal lines
(`journalctl -o json`), the nftables ruleset (`nft -j`) and conntrack
(`/proc/net/nf_conntrack` or `conntrack -L`) through the root helper
(`gateway/src/api/live.rs`, `gateway/src/privileged.rs`), plus the monitors'
JSON state.

The point that matters for this decision: Gateway v0's atomicity does not
depend on any daemon having transactional config. Each daemon only has to
(a) validate a file offline, (b) start from a complete file, and (c) survive
a restart. The generation switch supplies the atomicity. All candidates below
are judged against that model.

## Per-function comparison

Footprint notes are qualitative. Nothing here was measured on Edge-class
hardware. Measuring per-target RAM/flash is a phase 4 gate in the architecture
doc.

### PPPoE

| | Standard: pppd + kernel PPPoE (Linux), `ppp` package (OpenWrt) | Native Rust |
|---|---|---|
| Maturity / failure | Decades in production. The kernel carries the session data path. pppd does LCP/auth/IPCP. With `persist` + `maxfail 0` + LCP echo it redials after a carrier or peer loss. After a crash systemd restarts the unit. After power loss it starts from the config file; the session state lives at the ISP. | No maintained user-space PPPoE/PPP control-plane implementation in Rust was found. A native one would still use the kernel `pppoe`/`ppp_generic` channel through ioctls for the data path. |
| Footprint | Small. On OpenWrt `ppp` / `ppp-mod-pppoe` are standard packages used by default images that support PPPoE WAN. | n/a |
| Atomic apply / rollback | Config is a peers file plus secrets. A change means a session restart (seconds of WAN loss), which is why apply restarts WAN last. This fits the generation model as is. | No better: a credential or MTU change needs a new session whatever implements it. |
| Observability | `ip-up`/`ip-down` hooks (v0 uses them for DDNS and WAN state), journal, interface counters. | Same kernel counters. |
| License / packaging | ppp: BSD-style with some GPL parts; Debian `ppp`, OpenWrt `ppp`. | — |

**Recommendation: keep pppd.** Native has no gain: the kernel already owns
the data path, and the control protocol is small, stable and done well.
Re-examine only if pppd stops shipping in Debian or OpenWrt.

### NAT / firewall

| | Standard: nftables (kernel) via `nft` | Native Rust over Netlink |
|---|---|---|
| Maturity / failure | Netfilter is the Linux packet path; it cannot be replaced, only addressed differently. `nft -f` applies a whole file as one Netlink transaction: all of it or none (the property `etc/nftables.conf` relies on). The ruleset lives in the kernel, so a user-space crash does not touch forwarding. After a reboot `nftables.service` loads the file, and v0 gates WAN on it (`BindsTo=`). | Crates exist: `rustables` and `nftnl` (Netlink rule building), `nftables` (JSON wrapper that still runs `nft`). They give the same kernel transaction, and none of them is as complete or as widely used as `nft`. |
| Footprint | `nft` + libnftables are small. OpenWrt ≥ 22.03 uses nftables by default (`firewall4`). | Saves one binary at best. |
| Atomic apply / rollback | Best of all functions: a ruleset swap is atomic in the kernel, and rollback means loading the previous generation's file. Conntrack entries survive a ruleset swap. | Same kernel transaction; no gain for commit-confirm. |
| Observability | `nft -j list ruleset` (current), counters, `log` prefixes into the journal (current: `pgw-drop`), conntrack table (current), conntrack events (`conntrack -E`, or Netlink `NFNLGRP_CONNTRACK_*`), NFLOG. | Netlink conntrack events and counters can be read natively without changing who owns the ruleset. This is a good read-side target. |
| License / packaging | GPL-2.0; Debian `nftables`, OpenWrt `nftables` / `firewall4`. | Varies per crate; check before vendoring. |

**Recommendation: keep nftables and render a complete ruleset file.**
The planned routerd Netlink adapter ("shelling out is not the primary
contract", architecture doc) is best satisfied for *reads* first: conntrack
events, counters and interface state over Netlink. Ruleset *writes* stay a
full-file `nft -f` transaction until a Netlink writer covers the rendered
ruleset and passes the same `validate` golden tests. On OpenWrt, rules go
through `firewall4`/UCI, not around it.

### DNS resolver with split horizon

| | Standard: unbound | Native Rust: Hickory DNS |
|---|---|---|
| Maturity / failure | A widely deployed validating recursive resolver (default in pfSense and OPNsense). It has DNSSEC, DNS-over-TLS forwarding, `local-zone`/`local-data` split horizon, `forward-zone`, and rebinding protection (`private-address` / `private-domain`). A crash is restarted by systemd. The cache is lost on restart and costs nothing to rebuild. It holds no durable state besides the trust anchor. | [Hickory DNS](https://hickory-dns.org/) provides a stub resolver, a recursor (`hickory-resolver` `recursor` feature), an authoritative server, forwarding and blocklists, with DNSSEC validation and DoT/DoH/DoQ ([README](https://github.com/hickory-dns/hickory-dns/blob/main/README.md)). It is far less deployed than unbound as a LAN recursive resolver, it publishes no benchmarks yet ("waiting on benchmarks to stabilize"), and its config model differs. |
| Footprint | Moderate, tunable (cache sizes). OpenWrt `unbound-daemon` exists in the packages feed. The OpenWrt default is dnsmasq as the resolver. | One static Rust binary. RAM is unknown for this workload. |
| Atomic apply / rollback | `unbound-checkconf` validates offline (current, `validate`). Apply restarts unbound from a complete file. Runtime names change through `unbound-control local_data` without a reload (current DHCP hook). Fits the generation model. | Hickory has dynamic updates (RFC 2136, SQLite journal), which would be a cleaner runtime-names API than `unbound-control`. Whole-config apply is still restart-from-file. |
| Observability | `unbound-control stats_noreset` (counters, cache, per-type), query/reply logging to the journal, dnstap. None of these is exposed in the UI yet (planned). | `tracing` logs. A metrics API would have to be added. |
| License / packaging | BSD-3-Clause; Debian `unbound`, OpenWrt `unbound-daemon`. | MIT / Apache-2.0; not packaged in Debian stable or OpenWrt as a daemon. |

Gaps that block Hickory as the Gateway resolver today: pfSense-parity
behaviours that the importer reproduces through unbound (rebinding protection
with per-domain exemptions, pfSense custom options passed verbatim, one-PTR
rules), and no field record as a home-router resolver.

**Recommendation: keep unbound.** Add `unbound-control stats` and optional
query logging as observability work. Re-examine Hickory if one of these
happens: (a) the resolver must embed into the Panoptikon process on an Edge
target too small for unbound + dnsmasq; (b) RFC 2136 updates become the
DHCP-name path and unbound's `local_data` path proves fragile; (c) Hickory
gains a DNS-rebinding filter and published resolver benchmarks.

### DHCP with reservations and DNS registration

| | Standard: dnsmasq (current) | Standard: ISC Kea | Native Rust: dora / dhcproto |
|---|---|---|---|
| Maturity / failure | Very widely deployed (OpenWrt default, many consumer routers). The lease file is rewritten on change, and active leases are reloaded at start (v0 imports pfSense leases into it at cutover). The `dhcp-script` hook gives add/old/del events. A main-config change needs a restart; SIGHUP rereads only hosts/`dhcp-hostsfile`-style files. | ISC's successor to ISC DHCP (EOL). Memfile or SQL lease backends, HA hook, a control socket with `config-test` / `config-set` / `config-reload`, hook libraries (lease commands, DDNS via `kea-dhcp-ddns`). | [dora](https://github.com/bluecatengineering/dora) (BlueCat, MPL-2.0) on [`dhcproto`](https://crates.io/crates/dhcproto): DHCPv4, static addresses, client classes, DDNS, ping/DAD, metrics and a leases HTTP API; SQLite leases. Its README says it "is in development and may contain bugs"; DHCPv6 is partial. |
| Footprint | Very small. | The heaviest candidate (C++, Boost, several processes for DDNS/control). OpenWrt has it only in the packages feed. | Single binary plus SQLite. |
| Atomic apply / rollback | `dnsmasq --test` (current, `validate`) + restart from a complete file. Leases survive a restart. Fits the generation model. | Best transactional story of the three (`config-test`, then `config-set`; a failed set keeps the running config). Not needed under the generation model, but a fit for routerd later. | Restart from file; a lease DB schema becomes part of rollback. |
| Observability | Lease file (current, parsed by the API), `dhcp-script` events (current: DNS names), journal `DHCPACK` lines. | Lease commands, statistics commands, structured logs. | Prometheus metrics, `/v1/leases` JSON. |
| License / packaging | GPL-2.0 or GPL-3.0; Debian `dnsmasq-base`, OpenWrt default. | MPL-2.0; Debian `kea-dhcp4-server`, OpenWrt packages feed. | MPL-2.0 / MIT; not packaged in Debian or OpenWrt. |

pfSense max lease time has no dnsmasq equivalent (README note). Reservations
inside the dynamic pool are supported (dnsmasq pins them; ISC dhcpd refused
that).

**Recommendation: keep dnsmasq in DHCP-only mode for the home/small x86
profile and for OpenWrt Edge (where it is already the system DHCP server).
Kea is the planned upgrade path if a profile needs DHCP HA, more than one
large subnet with strict lease durability, or a transactional control API for
routerd. Do not adopt a Rust DHCP server for production.** The native work
that pays off is on the *consumer* side: Panoptikon reading lease events
(hook → local socket or API) instead of tailing files. Re-examine dora
once it drops the "in development" warning and has a packaged release.

### Gateway monitoring

| | pfSense-style daemon (dpinger) | Current v0: Panoptikon shell scripts | Native: inside `panoptikon-gw` |
|---|---|---|---|
| Maturity / failure | dpinger is small and proven, but not in Debian main. | Simple; a systemd timer every 30 s, 10 pings per target, hysteresis (`consecutive`), state in JSON, alert command. A failed run is just a missed round. | Same logic in Rust with an ICMP socket (e.g. the `surge-ping` crate, or raw sockets with `CAP_NET_RAW`). |
| Footprint | Tiny. | `sh`, `ping`, `jq`. | No extra processes; would also work on Edge where `jq`/shell scripts are a liability. |
| Atomic apply / rollback | Config file. | Rendered into the generation (current). | Config in the desired state; no file to roll back. |
| Observability | Socket with loss/RTT. | JSON state files read by the API. | Direct metrics, history and events in the API/UI; continuous RTT/loss series rather than 30 s snapshots. |
| License / packaging | Permissive licence; not in Debian main. | Part of Panoptikon (MIT). | Part of Panoptikon (MIT). |

**Recommendation: go native.** This is the one function where Panoptikon
already owns the implementation, the logic is small, and moving it into the
binary removes shell/`jq` dependencies and gives the UI real time series.
Keep the current state-file and alert-command contract while doing it.

## Cross-cutting findings

- **Commit-confirm (#836) fit.** The generation switch makes every candidate
  equally rollback-able, provided it validates offline and restarts from a
  file. Native components bring no rollback advantage; Kea's control socket
  is the only daemon-level transaction worth noting. What still blocks
  commit-confirm is verification on a gateway host and in the isolated lab
  ([#885](https://git.oklabs.uk/BeFeast/panoptikon/issues/885)), not the
  daemon choice.
- **Disruption of apply.** WAN restart costs a PPPoE redial; unbound restart
  drops the cache; dnsmasq restart keeps leases; `nft -f` keeps conntrack.
  Reload-instead-of-restart is an optimisation to consider per daemon
  (unbound `reload`, dnsmasq SIGHUP for host files), not a reason to replace
  one.
- **Who owns the packet path.** The kernel forwards in every option. "Native
  forwarding" in the architecture doc means Panoptikon programming the kernel
  over Netlink, not a user-space data plane; this record does not change
  that plan or its gates.
- **OpenWrt Edge.** OpenWrt already ships pppd, nftables/`firewall4`,
  dnsmasq and `odhcpd`; the planned adapter writes UCI and calls `ubus`
  rather than rendering Debian files. Managing those standard components is
  the natural Edge path; a native Rust stack would fight the platform's
  service lifecycle. Footprint per target stays a phase 4 HIL measurement.
- **Licensing.** All recommended components are packaged in Debian and
  OpenWrt under BSD, MPL or GPL licences. Panoptikon talks to them as
  separate processes through config files and control sockets, so their
  licences do not affect Panoptikon's MIT licence.

## Summary

| Function | Recommendation | Re-examine when |
|---|---|---|
| PPPoE | Keep pppd + kernel PPPoE | pppd leaves Debian/OpenWrt |
| NAT / firewall | Keep nftables, full-file `nft -f`; native Netlink for reads first | a Netlink writer covers the rendered ruleset and passes the golden tests |
| DNS resolver | Keep unbound; add stats/query-log observability | Edge needs an embedded resolver, or Hickory gains rebinding protection and field record |
| DHCP | Keep dnsmasq (DHCP only); Kea as upgrade path | HA or a transactional API is needed (Kea); dora is released as stable (Rust) |
| Gateway monitoring | Move into `panoptikon-gw` (native Rust) | — (planned work) |

## Sources

- Code: [`gateway/README.md`](../gateway/README.md), `gateway/src/apply.rs`,
  `gateway/src/api/live.rs`, `gateway/src/privileged.rs`,
  `gateway/tests/golden/render/`.
- Hickory DNS: <https://hickory-dns.org/>,
  <https://github.com/hickory-dns/hickory-dns/blob/main/README.md>
- dora: <https://github.com/bluecatengineering/dora>; dhcproto:
  <https://crates.io/crates/dhcproto>
- unbound: <https://unbound.docs.nlnetlabs.nl/>
  (`unbound-control`, `local-zone`, `private-address`)
- dnsmasq: <https://thekelleys.org.uk/dnsmasq/docs/dnsmasq-man.html>
  (`dhcp-script`, `--test`, SIGHUP behaviour)
- Kea: <https://kea.readthedocs.io/> (control channel `config-test` /
  `config-set`, hooks); ISC DHCP end of life:
  <https://www.isc.org/dhcp/>
- nftables atomic rule replacement:
  <https://wiki.nftables.org/wiki-nftables/index.php/Atomic_rule_replacement>
- OpenWrt firewall4 (nftables):
  <https://openwrt.org/docs/guide-user/firewall/overview>
- Rust Netlink/nftables crates: <https://crates.io/crates/rustables>,
  <https://crates.io/crates/nftables>; ICMP: <https://crates.io/crates/surge-ping>
