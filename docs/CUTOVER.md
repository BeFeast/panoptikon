# pfSense → Panoptikon Gateway cutover

> **Status:** Staged plan and record
>
> **Issue:** [#942](https://git.oklabs.uk/BeFeast/panoptikon/issues/942) (part of
> [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834))
>
> **Updated:** 2026-12-05

This document describes how a pfSense router that runs as a VM is replaced by a
Panoptikon Gateway VM on the same hypervisor, without new hardware, and records
how far that path has gone. It uses the status language of
[`GATEWAY-ARCHITECTURE.md`](./GATEWAY-ARCHITECTURE.md#status-language):

- **Current** — shipped in this repository, or a step that has been carried out.
- **Planned** — accepted direction, not done yet.
- **Blocked** — must not be presented as done until a named gate passes.

## What "Gateway v0" is

Gateway v0 is a plain Debian VM running standard daemons (pppd, nftables,
unbound, dnsmasq, chrony) whose configuration is rendered by `panoptikon-gw`
from a desired state imported from pfSense. See
[`gateway/README.md`](../gateway/README.md). The Linux kernel forwards packets
under an nftables ruleset; Panoptikon renders and installs files.

Gateway v0 is not the target architecture of `GATEWAY-ARCHITECTURE.md`. The
following stay **planned** or **blocked** and are not shipped:

- `panoptikon-routerd` and the Core↔routerd split;
- native forwarding through a Panoptikon Netlink adapter;
- commit-confirm as a production safety invariant (see
  [stage 5](#5-routing-cutover--vm-swap));
- OpenWrt / Panoptikon Edge.

## Summary

| # | Stage | Status |
|---|---|---|
| 1 | Shadow import: pfSense → desired state → rendered configs | **Current** |
| 2 | Lab behind the production router | Ad-hoc lab used for v0 and [deterministic Proxmox baseline](GATEWAY-LAB.md) (**current**) |
| 3 | Shadow DNS on the real LAN | **Planned**, not carried out before the swap |
| 4 | Service peel-off, router last | Not followed as written: DNS and DHCP moved together with routing. Reverse-proxy peel-off **planned** (tooling: plan and dry-run only) |
| 5 | Routing cutover = VM swap | **Current** since 2026-12-04; one open item [#956](https://git.oklabs.uk/BeFeast/panoptikon/issues/956); commit-confirm **blocked** |
| 6 | Out-of-band access | Hypervisor console (**current**); dedicated management NIC **planned** |
| 7 | Later hardware move | **Planned** |

## 1. Shadow import

pfSense configuration becomes a versioned desired state and a rendered config
tree; nothing is applied.

**Current:**

- `panoptikon-gw import-pfsense` reads pfSense `config.xml` and cross-checks it
  against REST API v2 dumps; any disagreement, unknown element or unsupported
  feature fails the import ([import rules](../gateway/README.md#import-rules)).
  Secrets are only checked for presence and stored as references.
- `panoptikon-gw render` produces deterministic files with a `MANIFEST.json`;
  `validate` runs the daemons' own checkers; `diff` compares two desired states
  (for example the last pfSense snapshot against the lab).
- `panoptikon-gw import-leases` converts active pfSense DHCP leases into a
  dnsmasq lease file for the cutover.

**Planned:** a Controller page that stores snapshots and shows a per-item parity
report. The Controller has no pfSense desired-state import today; the importer
is the `panoptikon-gw` CLI.

## 2. Lab

Isolated WAN/LAN bridges without physical ports, a PPPoE "ISP" VM, the Gateway
VM and client VMs, double-NATed behind the production router.

- **Current:** Gateway v0 was exercised and tuned on a lab VM before the swap
  (for example the virtio `queues=2` measurement referenced in #956).
- **Current:** the [deterministic Proxmox baseline](GATEWAY-LAB.md) adds a
  dedicated management bridge, a synthetic WAN with no production uplink,
  reproducible lifecycle commands, and IPv4 packet-path smoke checks.
- **Planned:** the full failure matrix, including recovery under
  `panoptikon-gw apply`.
- **Blocked:** routerd, native forwarding and commit-confirm claims require
  the forwarding, failure and recovery gates in
  [the Gateway architecture](GATEWAY-ARCHITECTURE.md#blocking-safety-invariants).

## 3. Shadow DNS on the real LAN

The Gateway resolver answers on a spare LAN address, and a nightly job compares
its answers with the production resolver. No DHCP is served on the production
segment.

- **Planned.** There is no parity job in this repository, and this stage was
  not carried out before the routing cutover. It remains useful for later
  resolver changes (it can run against a candidate Gateway VM in the same way).

## 4. Service peel-off, router last

The intended order moves one service at a time, each with its own rollback, and
the router last:

1. Reverse proxy (NPM → Caddy).
2. DNS: Gateway resolver as secondary in DHCP options, then primary.
3. DHCP: stop the old daemon, start the new one; the gateway option is
   unchanged; active leases imported first.
4. Routing ([stage 5](#5-routing-cutover--vm-swap)).

**What happened:** Gateway v0 carries DNS (unbound) and DHCP (dnsmasq) itself,
so DNS, DHCP and routing moved together in the VM swap. `import-leases`
exists to carry active leases across such a move. Steps 2 and 3 were not done
as separate stages.

**Reverse proxy:**

- **Current:** the Controller's **Ingress › Cutover** page
  (`/api/v1/ingress/cutover`) computes a read-only NPM → Caddy plan from Caddy
  host checks, the NPM host list and local DNS records, and **Simulate** opens a
  dry-run change in the shared change workflow (countdown, diff, confirm / roll
  back) that writes nothing.
- **Planned:** the LAN DNS switch itself. It is a manual, owner-approved step;
  Panoptikon does not change DNS, NPM or Caddy as part of the cutover.

## 5. Routing cutover = VM swap

The Gateway VM is attached to the same WAN and LAN bridges as the old router and
uses the same LAN gateway address, so clients need no change.

1. Stop the old router VM.
2. Start the Gateway VM.
3. Verify WAN (PPPoE up), DNS, DHCP, port forwards and DDNS from a LAN client.
4. Rollback = reverse swap: stop the Gateway VM, start the old router VM
   (about two minutes).
5. Keep the old router VM intact with autostart off for at least two weeks.

**Current:** the swap was done on 2026-12-04; Gateway v0 is the production
router. A side-by-side comparison against the previous router showed equal or
better download, upload and LAN latency under load. Steps 4 and 5 (reverse
swap, old VM kept with autostart off) are the rollback path for the retention
window.

**Open item:** [#956](https://git.oklabs.uk/BeFeast/panoptikon/issues/956) — TX
drops on the host tap of the Gateway WAN NIC under burst download (one of three
runs; no ping loss or throughput effect).

**Commit-confirm — blocked:** the swap itself was protected only by the manual
reverse swap. `panoptikon-gw apply` / `confirm` (timed automatic rollback of a
config generation) is implemented and tested against a scratch root, and the
Controller proxies the Gateway management API (Gateway operator pages such as overview,
firewall, DDNS, diagnostics, logs, history), but neither is a verified
commit-confirm for the packet path on a gateway host. Commit-confirm stays a
blocking invariant of `GATEWAY-ARCHITECTURE.md`.

## 6. Out-of-band access

- **Current:** the hypervisor console of the Gateway VM is the out-of-band path.
  It does not depend on the Gateway's network configuration; the boot guard of
  `panoptikon-gw` keeps the console and LAN SSH up when it holds back the
  network services
  ([manual recovery](../gateway/README.md#manual-recovery-from-a-failed-boot-unit)).
  Reverse swap to the old router VM is the second recovery path while that VM is
  kept.
- **Planned:** a dedicated management NIC, and a documented, repeatedly tested
  recovery path per supported target (a blocking invariant before any
  production claim for native Gateway mutation).

## 7. Later hardware move

- **Planned:** move the same Gateway image to a dedicated x86-64 appliance
  (10 GbE class). The image only needs the overlay's interface names
  (`host.interfaces`) changed; the cutover repeats stage 5 with a cable move
  instead of a VM swap, and the hypervisor VM stays as the rollback target.
- This is not the ER605 V1, which remains sacrificial HIL hardware only.
