# ADR: Panoptikon Edge on OpenWrt — package, firmware profiles and hardware-in-the-loop

> **Status:** Proposed. It takes effect when the PR that adds it is accepted.
>
> **Issue:** [#886](https://git.oklabs.uk/BeFeast/panoptikon/issues/886) (Phase 2, embedded track),
> part of [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834)
>
> **Builds on two proposed ADRs:**
>
> - "P§n" is section n of `docs/ADR-core-routerd-protocol.md`
>   ([#884](https://git.oklabs.uk/BeFeast/panoptikon/issues/884),
>   [PR #1034](https://git.oklabs.uk/BeFeast/panoptikon/pulls/1034)).
> - "C§n" is section n of `docs/ADR-gateway-commit-confirm.md`
>   ([#836](https://git.oklabs.uk/BeFeast/panoptikon/issues/836),
>   [PR #1035](https://git.oklabs.uk/BeFeast/panoptikon/pulls/1035)).
>
> **Updated:** 2026-12-23

This record defines how Panoptikon Edge runs on OpenWrt. It is design only and
ships no code, package or firmware. **Current**, **planned** and **blocked** have
the meaning given in
[`GATEWAY-ARCHITECTURE.md`](./GATEWAY-ARCHITECTURE.md#status-language). MUST,
MUST NOT, SHOULD and MAY are normative. A number marked "proposed" is a starting
value. A number marked "upstream" was read from OpenWrt 25.12.7 sources or release
files and was not measured on our hardware.

Contents:
[1 Decision](#1-decision) ·
[2 Status](#2-current-planned-blocked) ·
[3 Contract reuse](#3-contract-reuse) ·
[4 Architecture](#4-edge-architecture) ·
[5 UCI and ubus adapter](#5-uci-and-ubus-adapter) ·
[6 Daemon and runtime gate](#6-minimal-daemon-and-runtime-gate) ·
[7 Commit-confirm on flash](#7-commit-confirm-and-boot-recovery-on-flash) ·
[8 Packaging and updates](#8-packaging-firmware-profiles-and-updates) ·
[9 Hardware](#9-hardware-capability-matrix) ·
[10 ER605 V1](#10-er605-v1-prerequisites) ·
[11 HIL](#11-hil-test-matrix) ·
[12 Threats](#12-threat-and-failure-model) ·
[13 Amendments](#13-amendments-to-884-and-836) ·
[14 Alternatives](#14-alternatives-considered) ·
[15 Follow-on work](#15-follow-on-work) ·
[16 Acceptance criteria](#16-acceptance-criteria-of-886) ·
[17 Sources](#17-sources)

## 1. Decision

1. **Edge is routerd with another adapter.** It speaks the protocol of #884 and
   runs the state machine of #836. It adds no second protocol, transaction
   format or confirm rule.
2. **OpenWrt stays the owner of the platform.** Edge changes UCI and asks
   `netifd`, `fw4`, `dnsmasq` and `procd` to act on it. It does not write
   nftables rules or netlink routes behind their back.
3. **Reading comes first.** The first release observes and advertises no `tx.*`
   operation. Writes need the guard, the boot step and passed HIL rows on that
   exact target.
4. **The network-facing process has no root.** A small root helper performs a
   closed list of typed operations and refuses a write without a durable
   transaction and an armed guard.
5. **The language is decided by measurement.** Rust is preferred because it can
   share the contract library. It is chosen only if it fits the budgets of
   [section 6](#6-minimal-daemon-and-runtime-gate) on real hardware.
6. **No fork.** Edge is a package in a feed plus ImageBuilder profiles on an
   OpenWrt release branch.
7. **Firmware updates are signed and started by a person.** Panoptikon checks
   the signature itself, because a stock OpenWrt image does not enforce one.
8. **ER605 V1 is a test victim.** It is the minimum-profile stress target. It is
   never the reference appliance, and it does not delay an MVP on a roomier
   device.
9. **Embedded limits stay in the Edge package.** They appear in capabilities and
   constraints, never in the x86-64 Gateway.

## 2. Current, planned, blocked

Nothing in this table is shipped for OpenWrt.

| Area | Current (in this repository) | Planned (this ADR) | Blocked on |
|---|---|---|---|
| Edge package | Nothing | `panoptikon-edge` in a signed feed ([section 8](#8-packaging-firmware-profiles-and-updates)) | Acceptance of this ADR, #884 |
| Read-only adapter (roadmap 1) | Nothing | Inventory and capabilities over `ubus` and UCI | #884 issues A1 to A3, A5 |
| Enrollment and mTLS identity (roadmap 2) | Nothing for Edge. Gateway v0 has its own mTLS API for a different, inbound contract ([runbook](./gateway-mtls-runbook.md)). | P§6.3 to P§6.5 unchanged | #884 issues A5, A6 |
| Edge daemon (roadmap 3) | Nothing | Three small processes ([section 4](#4-edge-architecture)) | Runtime gate G-LANG |
| UCI write path (roadmap 4) | Nothing | One resource at a time, after stage 1 | **#836**, CC-9, HIL per target |
| Commit-confirm on OpenWrt | Nothing. The v0 engine uses systemd and does not run there. | Guard under `procd`, settle step in early boot | **#836**, H-01 to H-09 |
| ImageBuilder profiles (roadmap 5) | Nothing | One profile per supported target | Runtime gate, target selection |
| Signed updates (roadmap 6) | Nothing | Signed manifest, operator-started update | Release keys, H-10, H-11, E-07 to E-09 |
| Hardware matrix (roadmap 7) | Nothing measured | [Section 9](#9-hardware-capability-matrix), filled per target from HIL reports | Hardware |
| HIL rig (roadmap 8) | Nothing. The [Proxmox lab](./GATEWAY-LAB.md) covers x86 only. | [Section 11](#11-hil-test-matrix) | Rig, target devices |
| ER605 V1 experiments | Nothing | Stress and destructive tests | **ER-1 to ER-6** ([section 10](#10-er605-v1-prerequisites)) |
| MikroTik and pfSense in Controller mode | Supported | Unchanged. Edge does not replace them. | None |

Accepting this ADR makes nothing current. It allows the issues of
[section 15](#15-follow-on-work) to be cut, in their order. VyOS is not an adapter
in any column. Migration 026 removed it.

## 3. Contract reuse

### 3.1 What Edge takes over unchanged

| Topic | Source | On Edge |
|---|---|---|
| Direction | P§6.1 | Edge dials Core over TLS 1.3 with mutual authentication. It opens **no** management listener for Core. |
| Identity | P§6.3 to P§6.5 | Device key made on the device, SPKI pins on both sides, one-time enrollment token, in-band renewal, revocation by pin |
| Handshake and versions | P§7.1, P§7.2 | Same frames and rules. Unknown fields are refused. |
| Grants | P§6.6 | Enrollment gives `observe`, `plan` and `identity`. More needs `ctl` on the device. |
| Generations | P§8.2 | routerd allocates them. Generation 0 is the adopted OpenWrt configuration. |
| Reconciliation | P§8.4 | Same table. Core never pushes automatically. |
| State machine | C§3.2 | `staged → validated → applied-pending → confirmed \| reverted \| failed` |
| Confirm | C§9 | New control session after the apply, challenge, and `operator_signed` or `local` evidence |
| Deadline | C§5.2 | Boot-scoped clock on the device. A reboot ends the window and reverts. |
| Recovery | C§11 | `ctl`, recovery profile, four OpenWrt recovery levels |

Local tools on the router, for example LuCI or SSH, belong to OpenWrt and to its
owner. Edge neither needs nor exposes them, and its profiles open none of them
towards the WAN.

**Confirm on Edge.** Core forwards an approval that an operator key has signed.
routerd rebuilds the statement from its own state and checks it (C§9.3). Without
an enrolled approver key only `ctl confirm` on the device works. A new session
after the apply proves that Edge can still reach Core. It does not prove that a
person agreed, so both are required.

### 3.2 How differences are expressed

Differences live in the capability document (P§9.1). They never appear as
`if edge` in Core or in the shared engine.

| Difference | Expressed as |
|---|---|
| A resource or feature is missing | `access: none` or a missing feature name, with `reason` |
| Smaller tables | `constraints`, for example `max_rules`, `max_vlans`, `max_reservations` |
| Smaller frames and buffers | `limits.max_frame_bytes` (proposed 256 KiB, never below 64 KiB) and the RAM buffers of P§10.3 |
| No safe revert | `recovery.revert_survives` lacks an event, so `tx.*` is absent |
| Different disruption | `disruption` per resource |

### 3.3 Protection of the x86-64 Gateway

These rules answer the last acceptance criterion of #886. A review rejects a
change that breaks one of them.

- **N1.** An Edge limit MUST NOT lower a schema maximum, a default or a buffer on
  x86-64. A device advertises its own limit.
- **N2.** A feature that OpenWrt cannot express stays in the schema and in the
  Linux adapter. Edge advertises it as missing. Examples are DNS over TLS and
  filter rules outside the zone model.
- **N3.** The Linux adapter keeps rtnetlink, one atomic nftables ruleset, systemd
  units and unbound. It does not move to UCI.
- **N4.** Edge and x86-64 are separate builds. A shared library is welcome, a
  shared executable is not a goal. Language, TLS library and store format of Edge
  may differ as long as the conformance suite passes.
- **N5.** No contract change is accepted only to make Edge smaller. If the JSON
  framing does not fit a target, that target is dropped or a later protocol major
  is proposed under P§7.2.
- **N6.** CI builds and tests the x86-64 Gateway without any OpenWrt package or
  toolchain.

## 4. Edge architecture

```mermaid
flowchart TB
    CORE["panoptikon-core<br/>on another host"]
    OP["Operator<br/>approver key, or console"]

    subgraph dev["OpenWrt device (planned)"]
        subgraph pk["panoptikon-edge package"]
            RD["routerd<br/>own user, no root, procd jail<br/>TLS, protocol, engine, validation"]
            PRIV["edge-priv<br/>root, closed typed operations<br/>reads and writes UCI, reloads"]
            GUARD["guard<br/>root, no socket, no Core input<br/>deadline and revert"]
            SETTLE["settle<br/>boot step before network and firewall"]
            CTL["ctl<br/>root on the console"]
        end
        STORE[("Store on the overlay<br/>generations, LKG slots,<br/>tx.json, journal")]
        ROM[("Read-only image<br/>recovery profile, release keys")]
        UBUSD["ubusd<br/>ACL per user, object and method"]
        UCI[("/etc/config<br/>network, firewall, dhcp")]
        subgraph plat["OpenWrt services"]
            NETIFD["netifd"]
            FW4["fw4"]
            DNSMASQ["dnsmasq, odhcpd"]
        end
        KERNEL["Kernel packet path"]
    end

    RD -->|"outbound TLS 1.3, mTLS"| CORE
    OP -->|"signed approval, carried by Core"| CORE
    OP -->|"serial or SSH"| CTL
    CTL --> RD
    CTL -.->|"offline mode"| STORE
    RD --> STORE
    RD -->|"read methods, edge-priv methods"| UBUSD
    UBUSD --> PRIV
    UBUSD --> NETIFD
    PRIV -->|"checks tx.json and guard.ack"| STORE
    PRIV --> UCI
    PRIV -->|"reload"| plat
    GUARD --> STORE
    GUARD -->|"restore LKG"| UCI
    GUARD -->|"reload"| plat
    SETTLE --> STORE
    SETTLE -->|"restore LKG if a change was open"| UCI
    ROM --> SETTLE
    UCI --> plat
    plat --> KERNEL
```

Every box in the package is planned. No arrow leads from the network into the
device: the only control connection is the one that routerd opens.

| Process | User | Sees Core input | Can change the packet path |
|---|---|---|---|
| `routerd` | `panoptikon-routerd` | Yes, all of it | Only by asking `edge-priv` for a transaction step |
| `edge-priv` | root | A generation number and typed arguments, never text for a file | Yes, under the conditions of [section 5.4](#54-privilege-separation) |
| `guard` | root | No | Restore of the LKG only |
| `settle` | root, once per boot | No | Restore of the LKG or the recovery profile |

Core and routerd are not needed for forwarding. When Core, the control
channel or routerd stops, `netifd`, `fw4`, `dnsmasq` and the kernel keep running
with the configuration they have. Nothing on Edge expires because Core is away
(C§5.6).

The three programs SHOULD be one multi-call binary, because code pages are shared
and flash is scarce. Separation comes from users and processes, not from files.

## 5. UCI and ubus adapter

### 5.1 Two stages

| | Stage 1: read-only | Stage 4: transactional |
|---|---|---|
| Roadmap item | 1 to 3 | 4 |
| Operations | `capabilities.get`, `status.get`, `state.observe`, `logs.read`, `telemetry.subscribe`, identity | Adds `config.plan`, `tx.*`, `action.run` |
| `revert_survives` | Empty | All four events, after HIL |
| `edge-priv` | `uci_read` only | Adds `apply_step` |
| Guard and settle | Not installed | Required |
| Writes outside its own store | None | Managed sections of three UCI packages |

A stage 1 build does not contain the write code. A capability flag alone would
leave it one bug away from use.

### 5.2 Observation

| Data | Source |
|---|---|
| Board, release, target | `ubus call system board` |
| Uptime, memory, load | `ubus call system info` |
| Interfaces, addresses, routes, WAN state | `ubus call network.interface dump`, `ubus call network.device status` |
| Link and interface events | `ubus` events |
| DHCPv4 leases | The lease file of `dnsmasq` |
| Firewall in the kernel | `fw4 print` compared with the listed nftables table, read by `edge-priv` |
| Configuration | `uci_read` in `edge-priv` |
| Free flash and overlay type | `statvfs` and the mount table |

UCI holds PPPoE passwords, Wi-Fi keys and tunnel keys. `uci_read` returns an
allow-list of packages, section types and options, and replaces known secrets with
"set" or "not set". The `wireless` package is not read at all. An option that is
not on the list is reported only as "unmanaged option present".

Capabilities come from probes, not from the board name: loaded kernel modules,
installed packages, `ubus` objects and methods, free flash, and the RAM size. The
board name selects only the HIL record that says which recovery promises were
proven.

### 5.3 Mapping to UCI

| Resource (P§9.2) | UCI package and sections | Reload | Not expressible, so not advertised |
|---|---|---|---|
| `interfaces` | `network`: `interface`, `device`, `bridge-vlan` | `ubus call network reload` | Link types without a `netifd` handler |
| `routes` | `network`: `route`, `route6` | Same | — |
| `wan.pppoe` | `network`: `interface` with `proto pppoe` | Same, one interface | Free-form pppd options |
| `firewall.filter` | `firewall`: `defaults`, `zone`, `forwarding`, `rule` | `fw4 reload` | Rules whose order across zones `fw4` does not keep |
| `firewall.nat` | `firewall`: `redirect`, `zone` option `masq` | Same | NAT outside zones |
| `dhcp.v4` | `dhcp`: `dhcp`, `host` | `dnsmasq` init script | More than the advertised number of scopes |
| `dns.resolver` | `dhcp`: `dnsmasq`, `domain` | Same | `dnssec` and upstream `tls_name`, unless a package that provides them is present and tested |
| `vpn.wireguard` | `network`: `interface` with `proto wireguard`, peers | `ubus call network reload` | Everything, if `kmod-wireguard` is missing. The v1 schema has no section for it yet (P§14.4). |
| Host settings | `system`: read-only | None | **All writes.** The v1 schema has no `system` resource. |

`system` is used for inventory: hostname, time zone and `compat_version`.
Writing it needs an additive schema resource first, with its own issue. Until then
a document that contains such a section is refused as an unknown field.

**Refusal order.** Nothing is dropped silently.

1. Unknown field or section: `unknown_field`.
2. Known resource that the device does not advertise as writable:
   `capability_missing` with the capability ID.
3. Known feature or a number over a constraint: `capability_missing` or a
   validation error with the path.
4. The compiler finds a rule it cannot express exactly: `adapter_check_failed`.
   An approximation of a firewall rule is a wrong rule.

All four end before a UCI file is touched. Core shows the refusal and does not
send a smaller document in its place (C§3.4).

**Ownership of sections.** A UCI file can hold managed and unmanaged sections, for
example `loopback` next to `lan`.

- The adapter owns every section of the types listed above for a resource with
  `managed: true`. It gives the sections it creates stable names with the prefix
  `pk_`.
- Compiling starts from the current file. Managed sections are replaced, the others
  are kept byte for byte. The artifact is the complete resulting file.
- A section that can run code is not accepted in a managed package. This includes
  `config include` in `firewall` and options that name a script or a file. Such a
  configuration cannot be adopted for writing until the operator removes it.
- An edit in LuCI or by hand, including one waiting in `/tmp/.uci`, is drift
  (P§8.4). It blocks the next stage until the operator has seen it.

**Checks before arming.** The compiled files go to a directory on tmpfs. The
adapter parses them with the `uci` library, runs `dnsmasq --test` where it applies
and renders the ruleset with `fw4` for `nft -c`. `fw4 check` on 25.12 reads the live
configuration. Whether it can be pointed at a candidate directory, and what to do
if it cannot, is part of issue ED-9. A checker that did not run is a failure
(C§6).

### 5.4 Privilege separation

OpenWrt has two access lists that are easy to confuse:

| | `ubusd` ACL | `rpcd` ACL |
|---|---|---|
| Files | `/usr/share/acl.d/*.json` | `/usr/share/rpcd/acl.d/*.json` |
| Applies to | A local process with a non-root UID on the `ubus` socket | A login session, for example LuCI through `uhttpd` |
| Granularity | User or group, object, method | Session, object, method, UCI package |
| Used by Edge | Yes | No. Edge ships no `rpcd` ACL and is not reachable through `uhttpd`. |

This has a consequence. The `uci` object of `rpcd` checks UCI packages only when
the call carries a session ID. A local call without one is accepted for every
package. A `ubusd` ACL that lets routerd call `uci` would therefore allow it to
read every secret and to write every package. So:

- routerd gets a `ubusd` ACL for the listed read methods of `system` and `network`
  and for the object of `edge-priv`. It gets no access to the `uci`, `file`,
  `service` or `session` objects.
- Write access to `/etc/config` is equal to root, because OpenWrt starts programs
  named there. No ACL changes that. This is why writes go through a helper and not
  through a group permission on the directory.

**`edge-priv` operations.** The list is closed, as in P§5.3.

| Operation | Arguments | Conditions |
|---|---|---|
| `uci_read` | Resource ID | Allow-list and redaction |
| `ruleset_digest` | None | — |
| `apply_step` | Transaction ID, step number | `tx.json` durable, phase `applying`, matching `guard.ack`, before the deadline, manifest correct, every section and option on the allow-list |
| `service_restart` | Logical service name | No open transaction |

`apply_step` takes no configuration text. It reads the artifact of the generation
named in `tx.json` and checks the allow-list again, so a fault in the unprivileged
compiler does not become a script path in UCI. This enforces invariant V2 of C§12
in a second process.

**Jail.** `procd` can start a service as another user, with a capability list, a
seccomp filter and a mount namespace (`procd-ujail`, a default package on this
target at 25.12). The planned settings are:

| Process | User | Capabilities | Jail |
|---|---|---|---|
| `routerd` | `panoptikon-routerd` | None | Read-only root, own store and runtime directory writable, `no_new_privs`, `ubus` socket, seccomp if the target's kernel supports it |
| `edge-priv` | root | Bounded to what its steps need, measured in ED-9 | Read-only root except `/etc/config` and its runtime files |
| `guard` | root | Same, plus the right to signal routerd | As small as the restore path allows. It must work when the jail tool fails. |

A target where routerd cannot run as its own user or without the jail needs a
recorded exception in its support statement (P§5.2). Without the jail and as root it
is a read-only target.

**What this does not stop.** A compromised routerd can still stage and apply a
valid but harmful configuration, and it owns the store. The helper stops it from
running commands, reading Wi-Fi keys and writing without an armed guard. This is
the same limit that P§5.2 states for x86.

### 5.5 Enrollment on a small device

P§6.4 applies. Four points are specific to Edge:

- A firmware image MUST NOT contain a device key, a token or a certificate. One
  image is flashed to many devices.
- The token goes in over the console, over SSH from the LAN, or in a first-boot
  file for one device. That file is deleted after use.
- Key creation waits until the kernel random generator is ready.
- The key lies unencrypted on flash. Whoever has the device has the key. The answer
  is to revoke the pin in Core.

## 6. Minimal daemon and runtime gate

### 6.1 Budget

The minimum profile is 16 MiB SPI NOR and 128 MiB RAM, the size of ER605 V1. The
flash numbers below are upstream values for that board at 25.12.7:

| Item | Bytes | MiB | Origin |
|---|---:|---:|---|
| `firmware` partition, also the image limit | 14,090,240 | 13.44 | Upstream |
| Official sysupgrade image | 6,488,335 | 6.19 | Upstream |
| Left for our package and the overlay | 7,601,905 | 7.25 | Difference |

A proposed split of the 7.25 MiB:

| Use | Budget (MiB) | Note |
|---|---:|---|
| Edge package, compressed in squashfs, with its libraries | ≤ 2.50 | Hard limit of the gate |
| Store: five generations, two LKG copies, journal, reserve | ≤ 1.00 | Documents limited by `max_frame_bytes` and `constraints` |
| JFFS2 reserve | about 0.31 | Five 64 KiB erase blocks at this size, from the kernel's formula |
| OpenWrt's own overlay use | ≤ 1.00 | UCI, SSH keys, small packages |
| Growth of OpenWrt over the support period | ≥ 1.00 | Later releases tend to be larger |
| Unassigned | about 1.44 | |

| Runtime resource | Budget on the minimum profile (proposed) |
|---|---|
| Resident memory of all Edge processes, idle | ≤ 12 MiB |
| Peak during TLS handshake, a 256 KiB document and `config.plan` | ≤ 24 MiB |
| Guard alone, with the LKG artifact loaded | ≤ 2 MiB |
| `MemAvailable` under forwarding load, full buffers and an open transaction | ≥ 32 MiB |
| Full mTLS handshake | ≤ 3 s |
| Verify one Ed25519 approval | ≤ 500 ms |
| Validate and compile the largest advertised document | ≤ 5 s |
| Restore of the LKG by the guard, without WAN redial | ≤ 10 s, as P-05 |
| Loss of routing throughput while telemetry runs | ≤ 5 % |
| Erase blocks per confirmed transaction | ≤ 16, measured in H-09 |

**Crypto.** TLS 1.3 is mandatory (P§6.3). The MT7621 CPU has no AES instructions, so
the client offers `TLS_CHACHA20_POLY1305_SHA256` first. The hardware crypto engine
is not assumed to help short records. OpenWrt 25.12.7 builds mbedTLS 3.6 with TLS
1.3 on, and that library is already in the image. ALPN, mutual authentication and
pinning over it still need a proof. A second TLS library costs flash and must fit
into the package budget. Session resumption is off, so every reconnect pays for a
full handshake, which is why the backoff of P§7.4 matters here.

### 6.2 Candidates

| Candidate | For | Against | What to measure |
|---|---|---|---|
| **Rust, musl, static or linked to libc** | Shares the contract, canonical JSON and state machine code with x86. Memory safety in the process that parses Core input. | `mipsel-unknown-linux-musl` is a Rust Tier 3 target: no tested or prebuilt toolchain from the Rust project. The OpenWrt packages feed has a Rust build for it. 32-bit MIPS has no 64-bit atomics, which some crates assume. | Size, memory, toolchain build in CI |
| **C with `libubox`, `libubus`, `libuci` and mbedTLS** | Smallest. Uses libraries that are already in the image. | Second implementation of the contract, manual memory safety on hostile input | Conformance and fuzzing effort |
| **ucode** (or Lua) | `fw4` is written in ucode, so the interpreter is already there. Quick for adapter code. Lua is not a default package. | Slow for hashing and canonical JSON, no static types, weak control over `fsync` and signals | Only for the read-only adapter |
| **Hybrid: Rust routerd, C helper and guard** | Safe parsing where hostile input arrives, tiny root programs | Two toolchains, store format implemented twice | Size of the Rust part alone |

### 6.3 Decision gate G-LANG

**Status: blocked.** It needs ER-1 to ER-6 for ER605 V1, or a chosen MVP device.
No product code for the Edge daemon is written before the gate is decided. Work on
the shared contract crate and the simulator is not affected.

1. **Prototype.** A throwaway program for each serious candidate does the
   same six things: mTLS handshake with pin check, framing, parsing a 256 KiB
   document with unknown-field refusal, canonical JSON with SHA-256, one Ed25519
   verification, and one `ubus` call. It changes no configuration.
2. **Measure** on the minimum-profile hardware and on the MVP device, on a release
   build inside a real squashfs image: added image size, memory, times and
   throughput loss. Emulators may find build errors. Their numbers do not count.
3. **Decide** by the first rule that matches:

   | # | Result on the minimum profile | Decision |
   |---|---|---|
   | 1 | Rust meets every budget with 20 % headroom | Rust for all processes |
   | 2 | Rust meets the budgets for routerd only | Hybrid |
   | 3 | Rust fails, C meets the budgets | C, with the shared fixtures, conformance suite and fuzzing as a condition |
   | 4 | Nothing fits | The minimum profile is raised. ER605 V1 stays a recovery and flash test device and gets no write support. |

4. **Record** the numbers, tool versions and decision in this file through a PR.

Whatever wins must pass the same conformance suite and fixtures as x86 (P§9.3).
Rule 4 is a normal result. It is not a reason to shrink the contract.

## 7. Commit-confirm and boot recovery on flash

### 7.1 Where state lives

`/var` is a tmpfs on OpenWrt, so the store cannot use the x86 path. It lies in
`/etc/panoptikon-routerd/` on the overlay, with the names of C§4.1. Runtime files
stay in `/var/run/panoptikon-routerd/`.

| File system | Typical flash | Notes |
|---|---|---|
| JFFS2 | SPI NOR, 64 KiB erase blocks | Compresses data. Garbage collection can delay a write. Whole-partition scan at mount. |
| UBIFS on UBI | SPI NAND | UBI handles wear and bad blocks. Writes are buffered, so a missing sync is visible. |
| ext4 or F2FS | eMMC, SD, x86 | As in C§4 |

- The reserve file (256 KiB, C§4.1) MUST contain random data. JFFS2 would compress
  a file of zeros to almost nothing and the reserve would not exist.
- The store has mode `0700` and its files `0600`. After every `sysupgrade` settle
  sets owner and mode again, because `sysupgrade` archives files and not their
  directories, which come back owned by root.
- The LKG artifact on Edge contains the secret values that UCI needs in clear text.
  A backup made with `sysupgrade -b` contains them too, together with the device
  key. The runbook has to say so. `ctl backup` leaves both out (C§11.5).

### 7.2 Order of an apply

The K numbers are those of C§4.3.

| Step | Write | Flash |
|---|---|---|
| K1 to K3 | `head`, generation files with manifest, journal | Yes |
| K4 | `tx.json`, phase `applying` | Yes |
| K5 | `guard.ack`. The guard has the LKG artifact in memory. | No |
| K6a | All changed UCI files, one after another | Yes |
| K6b | Reload `fw4`, then `netifd`, then `dnsmasq` | No |
| K7 | Read back and compare, `tx.json` phase `applied` | Yes |
| K8 | **LKG slot, the commit point** | Yes |
| K9 | Second copy of the LKG artifact, journal, `tx.json` removed | Yes |

Rules that OpenWrt makes necessary:

- **F1. All files before the first reload.** An interface that comes up makes
  hotplug reload the firewall. With half of the files written it would load a mix
  of old and new.
- **F2. Our own durable write.** `uci commit` syncs the temporary file and renames
  it, and does not sync the directory. The adapter writes complete files with the
  sequence of C§4.2 and does not call `uci commit`.
- **F3. Several files are not atomic.** A power cut in K6a can leave a new
  `network` next to an old `firewall`. This is allowed, because `tx.json` exists and
  the settle step restores all of them before anything reads them.
- **F4. Only changed files are written**, compared by digest. A DNS change does not
  rewrite `network`.
- **F5. Reloads are addressed.** The adapter does not call `reload_config`, which
  also reloads services that Edge does not manage.
- **F6. The `rpcd` rollback is not used.** Its snapshot is on tmpfs and its timer in
  a process (P§9.2). A session of LuCI with its own pending rollback counts as
  drift and blocks staging.

### 7.3 When writes are allowed

routerd advertises `tx.*` only while all of these hold, and withdraws it when one
stops holding (C§3.4):

- **A1.** The overlay is on flash. On the first boot after flashing, JFFS2 may not
  be ready and OpenWrt runs on a temporary tmpfs overlay until the end of the boot.
  A record written there can disappear.
- **A2.** The boot has finished and `/sysupgrade.tgz` is gone. While it exists,
  the next boot unpacks it again over the store.
- **A3.** Settle ran successfully in this boot and the guard is running.
- **A4.** There is space for a new generation, the records and the JFFS2 reserve.
- **A5.** The target has passed its HIL rows with this package version and OpenWrt
  release.

### 7.4 Settle step and guard

**Settle** is an init script with `START=10`. The name `panoptikon-settle` sorts
after `boot` and before `system`. The firewall starts at 19 and the network at 20,
so all consumers of UCI see its result. It needs no network, clock, `ubus`, Core or
routerd.

It is not a `preinit` hook. `preinit` scripts run from the read-only image before
the overlay is mounted, so a hook installed by the package manager would not run at
that point. The init script works for a package and for an image. The time between
`preinit` and settle is safe, because no network service has started.

OpenWrt starts `network` even if an earlier init script failed. x86 gates its
daemons with `boot-ok`, and OpenWrt has no such mechanism. Therefore the script
around settle handles the error itself:

- If settle returns an error or crashes, the script mounts the recovery profile
  from the read-only image over `/etc/config` as a tmpfs copy. The files on flash
  are not changed.
- The profile turns forwarding and WAN off and keeps the management path, as in
  C§11.2. This is state S2.

**Guard** runs under `procd` with unlimited respawn and has a second trigger, a
cron entry or a small init loop, chosen in ED-10. It restores the complete LKG
artifact, runs the reloads of K6b and verifies. It writes to flash only the UCI
files that differ. It finds routerd's children through its process group or a
cgroup, tested in H-07.

The kernel driver for the MT7621 watchdog is in the upstream configuration and
`procd` feeds it. `recovery.watchdog` becomes true only after a HIL run has shown
that a stopped user space leads to a reset.

### 7.5 Boot and recovery flow

```mermaid
flowchart TD
    A["Power on"] --> B{"Bootloader starts<br/>a valid kernel?"}
    B -- "no" --> L4["Level 4<br/>bootloader or serial recovery"]
    B -- "yes" --> C{"Failsafe requested<br/>by button or serial key?"}
    C -- "yes" --> FS["Level 2: failsafe<br/>read-only image, no UCI from flash"]
    FS --> FS2["Operator runs mount_root, then<br/>ctl --offline revert, restore<br/>or factory-reset"]
    FS2 --> A
    C -- "no" --> D["mount_root"]
    D --> E{"Overlay on flash?"}
    E -- "no, tmpfs overlay" --> E2["Store read-only,<br/>no tx.* in this boot"]
    E -- "yes" --> F["boot script"]
    E2 --> F
    F --> S{"settle: valid LKG slot?"}
    S -- "no store, never adopted" --> P["Plain OpenWrt configuration<br/>writes blocked: not_adopted"]
    S -- "store exists, no valid slot" --> R["S2: recovery profile<br/>as tmpfs over /etc/config"]
    S -- "yes" --> T{"tx.json present?"}
    T -- "no" --> K["Leave /etc/config as it is<br/>report drift later"]
    T -- "yes, slot names its candidate" --> U["Finish cleanup<br/>outcome: confirmed"]
    T -- "yes, otherwise or unreadable" --> V{"LKG artifact or copy<br/>matches its manifest?"}
    V -- "no" --> R
    V -- "yes" --> W["Write LKG files to /etc/config<br/>sync files and directory"]
    W --> X["Remove tx.json, sync<br/>outcome: reverted, reason reboot"]
    W -. "power cut: repeat at next boot" .-> A
    U --> N
    K --> N
    X --> N["S1: firewall at 19, network at 20,<br/>then guard and routerd"]
    P --> N2["Normal OpenWrt boot"]
    R --> N3["Management path and console only"]
```

- `tx.json` is removed only after the UCI files are durable. A second power cut
  repeats the copy with the same result (H-04).
- Settle may have to write to flash. This happens only when a change was open. A
  normal boot writes nothing.
- **Lost overlay.** If the overlay cannot be mounted at all, OpenWrt starts with the
  defaults of the image. Settle cannot tell this from a new device. The device then
  forwards with OpenWrt's default firewall and not with the LKG. Core sees an
  unknown device or a new `store_epoch` and blocks writes (P§8.4, row 1). This is a
  remaining risk of a single overlay, listed as T-E6 and tested in E-06.

### 7.6 Flash wear

Assume a 7 MiB overlay of 64 KiB blocks and a rating of 100,000 erase cycles per
block. Data sheets of SPI NOR parts often state that value. It must be checked for
the chip in the device.

- The overlay has about 112 blocks, so about 11 million erases in total if JFFS2
  spreads them evenly.
- At the budget of 16 blocks per transaction and 20 transactions a day that is 320
  erases a day, or roughly 95 years.

Transactions of a person do not wear the flash out. Three other things can:

| Source | Rule |
|---|---|
| Telemetry, events, leases, logs | RAM only (P§10.3). The transaction journal is the only regular write. |
| Repeated `tx.stage` by a faulty or hostile Core | A write budget: proposed 12 stages an hour and 100 a day. Beyond it routerd refuses before it writes. `ctl` is exempt. |
| Restore loop of the guard | It compares digests first and writes only files that differ. A retry after a failed reload writes nothing. |

The more likely problem is space. JFFS2 slows down and then refuses writes when it
is nearly full, which is why A4 checks before `tx.stage` and not during the apply.

## 8. Packaging, firmware profiles and updates

### 8.1 Package and feed

- `panoptikon-edge` is a normal OpenWrt package, built with the official SDK of a
  release branch and published in a Panoptikon feed. The first baseline is the
  25.12 branch.
- It contains the binary, init scripts, the `ubusd` ACL file, jail and capability
  files, the recovery profile, a `keep.d` entry and the release public keys.
- It depends on packages of the release. It replaces none of them.
- The package manager refuses to remove or upgrade it while a transaction is open
  (C§11.6).

**No permanent fork.** A device or driver fix goes to OpenWrt first. If a release
cannot wait, a patch may be carried when it has a link to the upstream submission,
an owner and the release in which it will be dropped. Edge code never lives in such
a patch. A target that needs more than that is not supported.

### 8.2 ImageBuilder profiles

A profile is a small set of files in this repository: OpenWrt release, target,
ImageBuilder profile name, package list, overlay files, size budget and expected
board names. The official ImageBuilder turns it into an image, so no toolchain or
kernel build is needed.

| Profile (planned) | Purpose | Contents |
|---|---|---|
| `edge-observe` | First release | Stage 1 package |
| `edge-router` | After HIL | Stage 4 package with guard, settle and recovery profile in the read-only image |
| `edge-hil` | Test rig only | `edge-router` with failpoints and serial logging. Never published. |

CI fails when an image exceeds its size budget, a package comes from an unlisted
source, or the manifest of installed packages differs from the reviewed one.
Installing the package on an existing OpenWrt also works. The recovery profile is
then on the overlay and not in the read-only image, and it is lost together with
it. Such an installation stays at `edge-observe` until a HIL row covers it.

### 8.3 Signatures

OpenWrt has several signatures with different keys:

| Object | Mechanism in 25.12 | Checked by |
|---|---|---|
| Package index | `apk` signature, keys in `/etc/apk/keys` | `apk` |
| Package index in releases with `opkg` | `usign` (Ed25519), keys in `/etc/opkg/keys` | `opkg` |
| Release file list | `sha256sums` with a `usign` and a GPG signature | The person or tool that downloads |
| Firmware image | Optional certificate appended to the image, checked with `ucert` | `sysupgrade`, **only if configured** |

The last row matters. If `ucert` is not installed and the image is not required to
be signed, `sysupgrade` accepts an unsigned image. This is the state of the
official ER605 V1 image of 25.12.7: `ucert` is not a default package, and the
release metadata lists the same digest for the signed and the unsigned form. A
successful `sysupgrade -T` therefore says nothing about origin.

Panoptikon uses its own signed manifest. The signature is Ed25519 in `usign`
format, because `usign` is already part of the image:

| Field | Purpose |
|---|---|
| `format`, `channel`, `sequence` | A device refuses a lower `sequence` than the one it runs, unless the operator asks for a downgrade on the console |
| `target`, `profile`, `boards`, `compat_version` | Right hardware |
| `openwrt_release`, `edge_version` | Versions |
| `protocol`, `desired_state_schemas` | Checked against Core before the download |
| `store_format`, `artifact_formats` | Which stored LKG the new version can restore |
| `upgrade_from` | Tested source versions |
| `keep_config` | `yes`, or `no` with the reason |
| `image`, `size`, `sha256` | The exact file |
| `source` | Repository commit, ImageBuilder digest and package manifest digest |

- Release public keys are in the read-only image. A manifest signed by an old key
  can introduce the next one. Two keys are valid during a rotation.
- The private key is not on the CI runner. CI builds and proposes a manifest, and a
  separate step signs it.
- The manifest has no expiry date that a device enforces, because a small router
  may not know the time. Core warns about old versions instead.
- The device key and the approver keys of C§9.3 are different keys and cannot sign
  firmware.

### 8.4 Update procedure

Core may show that an update exists and may carry its bytes. It cannot start one.
P§5.1 rules out an update at Core's command, and the protocol has no such
operation. The first release updates with `ctl update` on the device. A remote
start would need a new operation with an `operator_signed` approval and its own
design.

1. Check the manifest signature, sequence, board, `upgrade_from`, protocol and
   store format.
2. Check that no transaction is open, the LKG verifies, RAM is sufficient for the
   image and the recovery level 4 of this target is documented.
3. Download to tmpfs and compare size and digest.
4. Write `ctl backup` and the platform archive to a place outside the device.
5. Record the intent in the journal.
6. Run `sysupgrade -T`, then `sysupgrade`. The store and LKG travel through
   `keep.d`.
7. After the boot, settle repairs owner and mode and verifies the LKG. routerd
   reports the new versions. The operator sees the result or its absence.

A file in `/lib/upgrade`, which `sysupgrade` sources, also refuses a direct
`sysupgrade` while a transaction is open. A person with root can bypass it. If that
happens, settle still finds `tx.json` after the upgrade and restores the LKG.

**Limits.** Commit-confirm covers configuration. It does not cover firmware:

- A board with one firmware partition has no previous image to return to. A power
  cut during the write leaves it to the bootloader.
- Such a target gets no unattended updates and a visible warning. A target with
  two firmware slots or a separate recovery system may offer more after E-08 passes.
- `F-09` in the [test plan](./test-plan.md) stays blocked until this is proven per
  target.

### 8.5 Version compatibility

| Pair | Rule | On mismatch |
|---|---|---|
| Core and Edge protocol | Core supports the current and the previous major. Upgrade Core first (P§7.2). | `protocol_unsupported`. Forwarding continues. |
| Edge and desired-state schema | Advertised list | `schema_unsupported`. Nothing is stored. |
| Edge and stored LKG | A new version restores artifacts of the previous one (C§11.6) | The update is refused before flashing |
| Edge and OpenWrt release | One package build per release branch. Tested pairs only. | The package does not install |
| Minor OpenWrt update, same branch | Allowed after the short HIL run | — |
| New OpenWrt branch | Full HIL run. UCI migrations can change files, so the result is adopted as a new generation by the operator. | Writes blocked, drift shown |
| `compat_version` major change | OpenWrt refuses the image | Manual installation from the runbook |
| `compat_version` minor change | Without old configuration only | Update with `keep_config: no`, then import a backup |
| Downgrade | Console only, if the store format allows it | Refused |

### 8.6 Backup, restore and provenance

C§11.5 defines `ctl backup`, `ctl import` and the signed provenance record. Edge
adds the OpenWrt release, board name, `compat_version`, package version and the
manifest `sequence` to that record. An import on another board is a new document
that has to pass validation there. Port names usually differ, so it is expected to
fail until the operator maps them. The platform archive of `sysupgrade -b` is for
the same board and a compatible release only.

## 9. Hardware capability matrix

### 9.1 Resource profiles

| | Below minimum | **Minimum** | **Recommended for the MVP** |
|---|---|---|---|
| Flash | < 16 MiB | 16 MiB SPI NOR | ≥ 128 MiB NAND or eMMC |
| Free for package and overlay | — | ≥ 7 MiB | ≥ 64 MiB |
| RAM | < 128 MiB | 128 MiB | ≥ 512 MiB |
| CPU | Any | 32-bit MIPS, 2 cores at 880 MHz | 64-bit ARM, 2 cores |
| Firmware recovery | — | Documented bootloader recovery | Second slot or separate recovery system |
| Serial console | — | Header, may need soldering | Accessible without soldering |
| OpenWrt support | — | In a release | In a release, with maintained port |
| Edge support | None | Observe. Write only if G-LANG and HIL pass. | Observe, then write after HIL |

### 9.2 Targets

Hardware data is upstream. No target has a HIL result.

| Target | Flash and RAM | OpenWrt | Role | Edge status |
|---|---|---|---|---|
| TP-Link ER605 V1 | 16 MiB NOR, 128 MiB | Merged upstream in August 2026 and backported. An official image is part of 25.12.7. | Sacrificial. Minimum-profile stress target. | **Blocked** on ER-1 to ER-6 |
| MVP device, to be selected | Recommended profile | In a release | First target with a write path | **Planned**, needs selection |
| OpenWrt x86-64 image in a VM | Free | Official | Adapter tests in CI. Not a product target and not a HIL substitute. | **Planned** |

A candidate for the MVP device is the OpenWrt One: 1 GiB RAM, SPI NAND for the
system and a separate SPI NOR with a recovery partition, supported in the upstream
tree. That second flash makes failed upgrades repeatable. This ADR does not
order it. The choice is made in ED-1 against the table above.

### 9.3 What is recorded per target

Each supported target gets one file with: hardware revision, flash chip and its
rated cycles, partition map, OpenWrt release, free flash and RAM with the package
installed, advertised resources and constraints, `revert_survives`, watchdog
result, recovery levels 1 to 4 with their runbooks, handshake and restore times,
erase count per transaction, HIL report digest and date. Capabilities that depend
on tests are generated from this file. A target without it is read-only.

## 10. ER605 V1 prerequisites

"ER605" alone is ambiguous. V1 has 16 MiB NOR and one firmware partition, V2 has
NAND and another image. The V1 label and the board must both be checked. A V2 result
says nothing about V1.

The issue text calls upstream support "still evolving". Since then V1 support has
been merged and released ([section 9.2](#92-targets)). The baseline is therefore an
official release image and not a private branch or an open PR. That reduces the risk
of ER-5. It does not replace any gate.

### 10.1 Gates

**No firmware of ours, not even an experimental one, is written to the device
before ER-1 to ER-6 have passed.** ER-5 and ER-6 use only the official OpenWrt
image, and they start after ER-1 to ER-4. ER-5 boots from RAM first if the
bootloader allows it.

| Gate | Requirement | Evidence | Status |
|---|---|---|---|
| **ER-1** UART | Find the 4-pin header. Measure levels before connecting: 3.3 V, not 5 V. Connect GND, TX and RX and leave VCC open. Upstream lists 115200 8N1. | Full boot log of the stock firmware, with bootloader output. A key press reaches the bootloader or its refusal is recorded. | **Blocked** on hardware access |
| **ER-2** Flash backup | Read all 16 MiB, not only the partitions that the running system shows. Read twice, once from the system or bootloader and once with an external programmer if possible. | Two identical SHA-256 values, size 16,777,216 bytes, digest per partition, JEDEC ID of the chip. Two copies in separate places. | **Blocked** on ER-1 |
| **ER-3** Stock restore | Erase and write the backup, then boot the stock firmware | The read-back digest matches. Stock firmware boots, has its original MAC addresses and forwards traffic. Done twice, and at least once **without** a working system on the device. | **Blocked** on ER-2 |
| **ER-4** Bootloader and failsafe | Record bootloader version, menu, network or serial load, reset button behaviour, checks it makes on an image, and what it does with a broken kernel | A runbook that a second person or an automated job can follow | **Blocked** on ER-1 |
| **ER-5** Upstream boot | Boot the unmodified official image of the pinned release. Check its published digest and signature first. | Boot log, `ubus call system board`, all five ports, reset button, failsafe entry, `sysupgrade` to the same version, return to stock through ER-3 | **Blocked** on ER-1 to ER-4 |
| **ER-6** Budget | Measure free flash and RAM on the running official image, idle and under forwarding load. This happens before the language is chosen. | The upstream rows of [section 6.1](#61-budget) confirmed or corrected, plus free RAM | **Blocked** on ER-5 |

Further rules:

- Bootloader, device data and calibration partitions are never written. Upstream
  marks them read-only, and so do our profiles.
- The backup contains MAC addresses, serial data and possibly keys. It is private
  and is never committed, attached to an issue or used as a CI artifact. Digests of
  the vendor partitions may be published, digests of device-specific ones not.
- Newer stock versions may block the installation path. Upstream describes a
  downgrade for 1.3.2. The installed version is recorded before anything else.
- The device is connected to the isolated test network only.

### 10.2 If ER605 V1 gets in the way

The MVP moves to the device of [section 9.2](#92-targets) when one of these is true:

- ER-1 to ER-5 are not complete when the read-only adapter is ready for hardware.
- G-LANG ends in rule 4, or an MVP feature must be cut to fit.
- The device cannot be restored without manual work, so the rig cannot run alone.
- The device is broken for good.

ER605 V1 then remains the minimum-profile stress target for full flash, low memory,
power loss and interrupted flashing. Its failure blocks a claim about V1 and
nothing else. A pass on it does not make it a supported product.

## 11. HIL test matrix

All rows are **planned**. The rig has a switchable power supply, a serial capture, a
WAN and a LAN emulator, switch ports that can be turned off, and a reflash procedure
that needs no person. It is not connected to a production network.

### 11.1 Coverage of the roadmap

| Case in #886 | Existing rows (C§13.3) | Added here |
|---|---|---|
| Reboot | H-02, H-05 | E-01 |
| Power loss | H-02, H-03, H-04 | E-02 |
| Link loss | H-06 | E-03, E-04 |
| Failed upgrade | H-10, H-11 | E-07, E-08, E-09 |
| Commit-confirm rollback | H-01, H-06, H-07 | E-05 |
| Flash and memory limits | H-08, H-09 | E-06, E-10 |

H-01 to H-11 are used as written there. H-11 runs on ER605 V1 or other sacrificial
hardware only.

### 11.2 Edge rows

| ID | Injection | Required result | Automated check |
|---|---|---|---|
| E-01 | Reboot by `reboot`, by watchdog and by reset button. With no change, an open change and a confirmed change. | LKG, LKG, candidate. Settle finishes before `firewall` and `network` start. | Order in the serial log, digests of UCI files, probes |
| E-02 | Cut power between two UCI files of K6a, for each pair of files | After the boot no mixed set, all files of the LKG | Digest of the complete set against the manifest |
| E-03 | Unplug WAN while idle, while pending and during the apply | LAN keeps working. A pending change without a session to Core reverts at the deadline. A confirmed one stays. | Switch port off, packet probes, `tx.get` after reconnect |
| E-04 | Unplug and replug every LAN port, 100 link flaps in a minute | No transaction, no flash write, events limited by the buffer | Flash write counter, event count |
| E-05 | Bring an interface up between K6a and the reloads. Edit UCI and use LuCI while a change is pending. | No mixed firewall. The revert restores the complete LKG and the edit appears as drift. | Listed ruleset against the artifact |
| E-06 | First boot after flashing with tmpfs overlay. `sysupgrade.tgz` still present. Overlay erased. | No `tx.*` offered. Afterwards writes appear, or the device reports a new epoch. | Capability document, P§8.4 row 1 |
| E-07 | Manifest with a wrong signature, digest, board, sequence, store format. Unsigned image. | Refused before flashing, reason in the journal | Exit code, unchanged flash digest |
| E-08 | Correct image that does not boot. Power cut at 10, 50 and 90 % of the write. | Recovery by the documented level without opening the device, or the target is marked as having no unattended updates | Rig reflashes and restores the backup |
| E-09 | Upgrade and downgrade with a stored LKG, with an open transaction and with a forced `sysupgrade` | LKG intact and restorable, refused, reverted by settle | Digests before and after, owner and mode of the store |
| E-10 | 1000 transactions, half reverted, and a Core that stages without pause | Within the erase budget, write budget triggers, no memory growth | Erase counters where available, otherwise block writes counted by the test kernel |
| E-11 | routerd tries `uci`, `file` and `service` calls, an apply without `guard.ack`, an artifact with an `include` section | All refused | Test client running as the routerd user |
| E-12 | Settle returns an error, crashes and is missing | S2 for error and crash. Missing file: the image check in CI fails, and routerd offers no writes. | Probes: no forwarding, management path works |
| E-13 | Core off for 72 h under traffic, one reboot in between | No loss apart from the reboot | Packet probes, as P-11 |

### 11.3 Rules

- Deterministic rows run 20 times and power rows 50 times per target (C§13.1). One
  unexplained result fails the gate.
- A result is valid for one hardware revision, one OpenWrt branch and one Edge
  version. The short run for a minor update consists of H-01, H-02, H-03, H-06,
  E-01, E-06 and E-09.
- Packet probes and serial output decide. The device's own report is compared with
  them.
- The rig resets a broken device to a known image. If this fails twice, it stops and
  reports the device.
- Every run stores versions, manifest, seeds, serial log, outcome and digests.
  Logs are cleaned of addresses, keys and serial numbers before they are published.

## 12. Threat and failure model

P§13 and C§12 apply. This table lists what is specific to Edge.

| # | Threat or failure | Control | Remaining risk |
|---|---|---|---|
| T-E1 | Core input reaches a script or file path in UCI | Typed schema, compiler, second allow-list in `edge-priv`, no `include` sections | A bug in both. Fuzz both. |
| T-E2 | routerd compromised over the network | Outbound only, no root, jail, no `uci` or `file` access | Harmful but valid configuration (C§9.3) |
| T-E3 | Hostile Core wears out the flash | Write budget, telemetry in RAM, exposure limit of C§9.3 | A slow loss of a few transactions a day |
| T-E4 | Power loss between UCI files | `tx.json` first, settle before all consumers | Flash that ignores its order. HIL per target. |
| T-E5 | Settle fails and OpenWrt starts the network anyway | Wrapper mounts the recovery profile | The wrapper itself. Kept short, tested in E-12. |
| T-E6 | Overlay lost | Core blocks writes, runbook | The device forwards with OpenWrt defaults, not with the LKG |
| T-E7 | Forged or old firmware | Signed manifest with `sequence` | Theft of the release key. Root on the device. |
| T-E8 | Failed flash on a single-partition board | Preconditions, level 4 runbook, no unattended update | A visit to the device |
| T-E9 | Stolen device | Pin revocation, no shared secret in images | Its own secrets are readable: PPPoE, Wi-Fi, tunnel keys. Change them. |
| T-E10 | Wrong clock | No decision uses wall time. P§6.3 for TLS, `sequence` for updates. | Odd timestamps |
| T-E11 | Out of memory under load | Budgets, small frames, guard keeps the LKG in locked memory | `netifd` or `dnsmasq` killed. `procd` restarts them. |
| T-E12 | Feed or build compromised | Pinned release, reviewed package manifest, separate signing step | A compromised upstream release |

## 13. Amendments to #884 and #836

Both ADRs are still proposed. If they are accepted with other section numbers or
names, this file is updated and its decisions stay.

| Section | Change | Reason |
|---|---|---|
| P§5.2 | On OpenWrt, `edge-priv` is the recorded helper for operations that need root | Write access to `/etc/config` equals root |
| C§5.1 | On OpenWrt the guard runs as root, not as the routerd user | It has to write UCI and reload services without routerd |
| C§4.1 | The reserve file contains random data | JFFS2 compression |
| C§5.5 | Settle runs at `START=10` after `boot`. Its wrapper activates the recovery profile. The conditions A1, A2 and A4 apply before arming. | [Sections 7.3](#73-when-writes-are-allowed) and [7.4](#74-settle-step-and-guard) |
| P§14.3 | `limits` gains `stages_per_hour` and `stages_per_day`. `recovery` gains `approval_schemes` (`ed25519`, `webauthn`). | Write budget. A small target may support Ed25519 approvals only. |
| P§14.1 | New error code `write_budget_exhausted` | Same |

These fields are optional and x86 may leave them out. None changes a rule for the
x86-64 Gateway.

**Open question for the review of C§5.5.** C§5.5 writes the candidate to flash while
it is pending. The alternative is a tmpfs copy of `/etc/config` mounted over the
original during the window. The files on flash would then stay the LKG until
confirm, a revert would write nothing, and a power cut would be safe even without
settle. In exchange, confirm would need a roll-forward copy after K8, and an edit
by another tool during the window would be lost at a reboot. This ADR keeps the
order of C§5.5. ED-10 compares both on hardware. A change needs an amendment to #836.

## 14. Alternatives considered

| Alternative | Why not |
|---|---|
| Own Edge protocol, for example MQTT or REST on the router | Repeats #884 and #836 and opens a listener or adds a broker |
| Manage OpenWrt over SSH or LuCI's JSON-RPC from Core | Core would hold root credentials of every router, and the revert timer would be outside the device |
| Use only `uci apply` with rollback from `rpcd` | Snapshot and timer do not survive a power cut |
| Write nftables and netlink directly on OpenWrt | `netifd` and `fw4` overwrite it at the next event |
| Let routerd run as root | Simpler, and puts the parser of network input into the process with full access |
| Settle as a `preinit` hook | Works only in our own images, before the overlay is there |
| Permanent OpenWrt fork | Security updates would depend on us. The feed and ImageBuilder cover the need. |
| Same binary for x86-64 and Edge | Couples both to the smaller one. Ruled out by the roadmap. |
| ER605 V1 as the first product target | Little flash, one firmware partition, unproven recovery |
| Choose Rust now | Probable, but the size on the minimum profile is unknown |
| Rely on the image signature check of `sysupgrade` | Not enforced in stock images |
| Automatic updates | No safe way back on single-partition boards |

**Costs we accept.** A second adapter and a HIL rig have to be maintained. Each new
OpenWrt branch costs a full test run. Updates need a person. Small devices stay
read-only if they cannot prove the revert.

## 15. Follow-on work

**Do not cut these issues before this ADR is accepted.** Issues that use the protocol
also wait for #884, and every write path waits for #836. A and B numbers refer to
P§16, CC numbers to C§16. Each is meant to be one PR or one hardware report.

| Order | Issue | Depends on | Machine-checkable result |
|---|---|---|---|
| ED-1 | Target records and MVP device selection | This ADR | A schema check passes for every target file. The selected device meets the recommended profile. |
| ED-2 | ER605 V1: UART, backup, stock restore, bootloader runbook | This ADR, hardware | ER-1 to ER-4: two equal digests, read-back digest, boot logs with checksums |
| ED-3 | HIL rig: power, serial, links, reflash | ED-1 | 50 unattended cycles of flash, boot and restore on the MVP device |
| ED-4 | Upstream boot and budget on both devices | ED-2 for ER605 V1, ED-3 | ER-5 and ER-6 reports in the target files |
| ED-5 | Runtime prototypes and decision G-LANG | ED-4, #884 A1, A2 | A script produces the budget table. The decision matches the first rule that applies. |
| ED-6 | Package skeleton, ImageBuilder profile, size and manifest gate | ED-5 | CI builds `edge-observe`. A test change that exceeds the budget fails. |
| ED-7 | Read-only adapter (B3) and `uci_read` | ED-6, #884 A3, A5 | Recorded `ubus` and UCI fixtures, OpenWrt VM, capability report from both devices. Marker secrets never appear. |
| ED-8 | Enrollment and renewal on Edge | ED-7, #884 A6 | A6 suite on the device, including no clock and a lost answer |
| ED-9 | UCI compiler, validator and `edge-priv` write operation, in a VM | ED-7, CC-3 | Golden files, every refusal of section 5.3, E-11 |
| ED-10 | Settle, guard and recovery profile (first half of CC-9) | ED-9, CC-2, ED-3 | H-02 to H-05, H-07, E-01, E-02, E-06, E-12 with a dummy change. Comparison of the two staging methods. |
| ED-11a | Write path DNS and DHCP | ED-10, CC-6 | H-01, H-06, H-08, H-09, E-10 for these resources |
| ED-11b | Write path firewall and NAT | ED-11a | Same, plus E-05 and the management rules of C§8 |
| ED-11c | Write path interfaces, routes, WAN | ED-11b | Same, plus E-03 and E-04 |
| ED-12 | Manifest format, signing step, `ctl update` | ED-6, CC-10 | E-07, test vectors, key rotation |
| ED-13 | Upgrade and recovery runbooks per target | ED-10, ED-12, CC-11 | H-10, E-08, E-09 from the written steps only. H-11 on ER605 V1. |
| ED-14 | Release gate per target | All above | Full matrix with repetitions. Capabilities are generated from the report. |

ED-1 and ED-2 need no protocol and no Panoptikon code, so they can start as soon as
this ADR is accepted. If ER605 V1 is late, ED-3 to ED-14 continue on the MVP device
([section 10.2](#102-if-er605-v1-gets-in-the-way)).

**Criteria for every child:**

1. It names the gates and rows it covers.
2. It changes no x86 limit, default or dependency (N1 to N6).
3. It adds no write path without guard and settle, and no operation that accepts a
   command, path or raw UCI text.
4. It runs in a VM or on the isolated rig, never on a production router.
5. UI work has the Playwright test that `AGENTS.md` requires.
6. The documentation says what became current, for which target and version.

## 16. Acceptance criteria of #886

"Designed" means that the rule and its test are defined here. No criterion is proven
in an implementation, so #886 stays open.

| Criterion | Where | Proof required | State |
|---|---|---|---|
| Common Core↔routerd/Edge and commit-confirm contracts are reused, not reinvented | [3.1](#31-what-edge-takes-over-unchanged), [13](#13-amendments-to-884-and-836) | Shared conformance suite, H-01 | Designed |
| Core failure leaves last-known-good forwarding active | [4](#4-edge-architecture), [7.5](#75-boot-and-recovery-flow) | E-03, E-13, H-02 | Designed |
| OpenWrt integration uses supported `ubus`/UCI mechanisms | [5](#5-uci-and-ubus-adapter), [7.2](#72-order-of-an-apply) | ED-7, ED-9, E-05, E-11 | Designed |
| Firmware packaging has signed update and documented recovery paths | [8](#8-packaging-firmware-profiles-and-updates), [7.5](#75-boot-and-recovery-flow) | E-07 to E-09, H-10, H-11 | Designed |
| ER605 work begins only after backup, UART and restore are proven | [10.1](#101-gates), ED-2 before ED-4 | ER-1 to ER-4 reports | Designed, **blocked** on hardware |
| Embedded constraints never force the x86 Gateway into a lowest-common-denominator architecture | [3.3](#33-protection-of-the-x86-64-gateway) | N1 to N6 in review, x86 CI without OpenWrt parts | Designed |

Roadmap items of #886:

| Item | Where |
|---|---|
| 1 Read-only capability and inventory adapter | [5.1](#51-two-stages), [5.2](#52-observation), ED-7 |
| 2 Enrollment and mTLS identity | [3.1](#31-what-edge-takes-over-unchanged), [5.5](#55-enrollment-on-a-small-device), ED-8 |
| 3 Minimal daemon | [4](#4-edge-architecture), [6](#6-minimal-daemon-and-runtime-gate), ED-5 |
| 4 Transactional UCI/`ubus` apply | [5.3](#53-mapping-to-uci), [7](#7-commit-confirm-and-boot-recovery-on-flash), ED-9 to ED-11c |
| 5 Package, feed and ImageBuilder profiles | [8.1](#81-package-and-feed), [8.2](#82-imagebuilder-profiles), ED-6 |
| 6 Signed metadata, compatibility, backup, recovery | [8.3](#83-signatures) to [8.6](#86-backup-restore-and-provenance), ED-12, ED-13 |
| 7 Hardware matrix and minimum profile | [6.1](#61-budget), [9](#9-hardware-capability-matrix), ED-1 |
| 8 HIL automation | [11](#11-hil-test-matrix), ED-3 |

## 17. Sources

Read on 2026-12-23. OpenWrt facts refer to 25.12.7 unless noted.

- ER605 V1 support: [openwrt#24331](https://github.com/openwrt/openwrt/pull/24331),
  backport [openwrt#24681](https://github.com/openwrt/openwrt/pull/24681)
- Image sizes, default packages and digests:
  [profiles.json for ramips/mt7621](https://downloads.openwrt.org/releases/25.12.7/targets/ramips/mt7621/profiles.json)
- Image validation:
  [fwtool.sh](https://github.com/openwrt/openwrt/blob/v25.12.7/package/base-files/files/lib/upgrade/fwtool.sh)
  and [sysupgrade](https://github.com/openwrt/openwrt/blob/v25.12.7/package/base-files/files/sbin/sysupgrade)
- Directory ownership after `sysupgrade`:
  [openwrt#26405](https://github.com/openwrt/openwrt/issues/26405)
- Boot order: [boot](https://github.com/openwrt/openwrt/blob/v25.12.7/package/base-files/files/etc/init.d/boot),
  [network](https://github.com/openwrt/openwrt/blob/v25.12.7/package/network/config/netifd/files/etc/init.d/network),
  [firewall](https://github.com/openwrt/firewall4/blob/master/root/etc/init.d/firewall)
- Temporary overlay on first boot:
  [mount_root.c](https://github.com/openwrt/fstools/blob/master/mount_root.c)
- UCI file replacement: [file.c](https://github.com/openwrt/uci/blob/master/file.c)
- `uci` object, session check and rollback:
  [rpcd uci.c](https://github.com/openwrt/rpcd/blob/master/uci.c)
- Local `ubus` access control:
  [ubusd_acl.c](https://github.com/openwrt/ubus/blob/master/ubusd_acl.c)
- JFFS2 reserve: [build.c](https://github.com/torvalds/linux/blob/v6.12/fs/jffs2/build.c)
- Rust target tiers:
  [platform support](https://doc.rust-lang.org/rustc/platform-support.html)
- OpenWrt One:
  [device tree](https://github.com/openwrt/openwrt/blob/main/target/linux/mediatek/dts/mt7981b-openwrt-one.dts)
