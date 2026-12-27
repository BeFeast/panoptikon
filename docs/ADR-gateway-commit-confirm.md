# ADR: Crash-safe commit-confirm across Core, routerd and Edge

> **Status:** Proposed. It takes effect when the PR that adds it is accepted.
>
> **Issue:** [#836](https://git.oklabs.uk/BeFeast/panoptikon/issues/836) (Phase 0, G0.2),
> part of [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834)
>
> **Builds on:** the Core↔routerd protocol ADR of
> [#884](https://git.oklabs.uk/BeFeast/panoptikon/issues/884) (G0.3), proposed in
> [PR #1034](https://git.oklabs.uk/BeFeast/panoptikon/pulls/1034) as
> `docs/ADR-core-routerd-protocol.md`. "P§n" below means section n of that document.
>
> **Updated:** 2026-12-27

This record defines how a network change is applied, confirmed, reverted and
recovered on a Panoptikon Gateway or Edge. It is design only and ships no code.
**Current**, **planned** and **blocked** have the meaning given in
[`GATEWAY-ARCHITECTURE.md`](./GATEWAY-ARCHITECTURE.md#status-language). MUST,
MUST NOT, SHOULD and MAY are normative. Numbers marked "proposed" are starting
values, not measurements.

Contents:
[1 Decision](#1-decision) ·
[2 Status](#2-current-planned-blocked) ·
[3 Transaction model](#3-transaction-model) ·
[4 Persistence](#4-persistence-model) ·
[5 Guard, clock and boot](#5-guard-clock-and-boot) ·
[6 Validation](#6-validation) ·
[7 Apply order and partial failure](#7-apply-order-and-partial-failure) ·
[8 Management reachability](#8-management-reachability) ·
[9 Confirmation and health](#9-confirmation-and-health) ·
[10 Mandatory failure cases](#10-mandatory-failure-cases) ·
[11 Recovery](#11-recovery) ·
[12 Threat and failure model](#12-threat-and-failure-model) ·
[13 Test matrix](#13-test-matrix) ·
[14 Amendments to #884](#14-amendments-to-884) ·
[15 Alternatives](#15-alternatives-considered) ·
[16 Follow-on work](#16-follow-on-work) ·
[17 Acceptance criteria](#17-acceptance-criteria-of-836)

## 1. Decision

1. **The device owns the revert.** The deadline, the last-known-good (LKG)
   configuration and the program that restores it live on the device. Core can
   ask for a revert. It cannot delay or cancel one.
2. **An unconfirmed change is never the boot configuration.** Persistent storage
   names the LKG as the configuration to boot until the moment of confirm. A
   reboot therefore reverts by default, without reading a clock.
3. **Confirm is one durable write.** Replacing one small LKG record is the commit
   point. Before it the change reverts. After it the change stays.
4. **A separate guard process does every revert after arming.** It is a packaged
   service that runs without routerd, Core, a database or a network. There is one
   revert path, so it is the path that gets tested.
5. **The whole configuration is the unit of change.** Firewall, interfaces, routes,
   VPN, DNS, DHCP and WAN are applied in a fixed order. If any required step
   fails, all of them go back.
6. **Management access is device policy, not desired state.** Core cannot remove it
   and the validator refuses a document that breaks it.
7. **Confirm needs proof that Core cannot make up.** By default routerd accepts a
   confirm only with an approval signed by an operator key that Core does not
   hold, or on the device itself. This closes the question left open in P§11.3.
   [Section 9.3](#93-compromised-core-resolution-of-884-113) lists what remains.

Gateway v0 already has most of the mechanics for item 1 and part of item 2. This
ADR keeps what the lab proved and changes the parts listed in
[section 2.2](#22-what-changes-from-gateway-v0).

## 2. Current, planned, blocked

### 2.1 Status table

| Area | Current (in this repository) | Planned (this ADR) | Blocked on |
|---|---|---|---|
| Transaction engine | `panoptikon-gw` in [`gateway/src/apply.rs`](../gateway/src/apply.rs): numbered generations, a pending record, one atomic `active` switch, `confirm` and `rollback` under one `flock` | `panoptikon-routerd` runs the state machine of [section 3](#3-transaction-model) | CC-1 to CC-4, lab matrix |
| Desired state history | [`gateway/src/store.rs`](../gateway/src/store.rs): documents by generation, `If-Match`, `plan_digest`, idempotency receipts, audit log | Same, plus `store_epoch` and `head_generation` (P§8.2) | #884 acceptance |
| LKG | `state.json` holds `confirmed` or `pending` + `prev`. Each generation has a SHA-256 manifest, checked before a switch. | Two checksummed LKG slots and two copies of the LKG artifact | CC-1 |
| Revert timer | On the gateway, never in the Controller. A transient systemd watcher with `ExecStopPost`, plus a transient backstop timer 60 s after the deadline. | Static packaged guard and a static check timer | CC-2, CC-4 |
| Deadline clock | Seconds from `/proc/uptime` with the kernel boot ID | `CLOCK_BOOTTIME`, no wall-clock fallback | CC-1 |
| Reboot or power loss while pending | `panoptikon-gw-boot.service` switches back before the gated daemons start. Passed in the lab after a hard VM power-off. | Boot always selects the LKG slot. The candidate is reachable only through a link on tmpfs. | CC-4, dm-log-writes and HIL runs |
| Confirm (CC-6) | Gateway v0: an HTTP call over the Controller's mTLS session. It checks generation, boot, deadline and `applied`, with no operator proof beyond the Controller's word. On the simulated device of `panoptikon-routerd`: a new session, the challenge, path evidence for a co-located Core and an approval ([section 9](#9-confirmation-and-health)), over the Unix socket and mTLS. Also there: `ctl confirm`, `ctl revert`, `ctl status` and `ctl reset-exposure` for UID 0 through `admin.sock`, see [section 11.1](#111-ctl-on-the-device). | The same on a device that forwards packets, called by the confirm UI | Core that talks to routerd, a routerd that uses the write path of CC-8a, CC-8b to CC-8d |
| Signed approvals (CC-5, CC-6) | On the simulated device only: `ed25519` and `webauthn` approvals, approver keys and the exposure limit. See the [status in section 9.3](#93-compromised-core-resolution-of-884-113). Gateway v0 has none of it. The web UI can hand over a request, take an approval and ask for a passkey, see the row of the confirm UI. | A page that registers a passkey, the same rules on a device that forwards packets | Core that talks to routerd, a routerd that uses the write path of CC-8a, CC-8b to CC-8d |
| Device key | `panoptikon-routerd` makes an Ed25519 key in its state directory and signs its plans, the record of every confirm and its backups with it. `panoptikon-signer` checks the signature of a plan. | Nothing more | None |
| Standalone signer (CC-12) | `panoptikon-signer`, a command-line program for the machine of an operator: its own Ed25519 key, pinned device keys, and an approval only for a plan that a pinned device has signed. It shows the new values from the `state_diff` of the device. Tested against the simulated device over the Unix socket and mTLS. See [its section in 9.3](#93-compromised-core-resolution-of-884-113). Gateway v0 does not use it, and it is not packaged. The web UI writes its request file and takes its approval. | A Core that sends plan and statement to the UI, a package | Core that talks to routerd. For a device that forwards packets: a routerd that uses the write path of CC-8a, and CC-8b to CC-8d, checked in CC-13 |
| Values in a signed plan (`state_diff`) | `routerd-engine` describes every value that a change adds, removes or replaces, without secrets. `plan_digest` and the device signature cover it. On the simulated device, and for plans of the read-only Linux mode. See [section 9.3](#93-compromised-core-resolution-of-884-113). Gateway v0 has an unsigned one. The confirm UI shows either one, escaped. | The text of a signed plan from a live device in the confirm UI | Core that talks to routerd. For a device that forwards packets: a routerd that uses the write path of CC-8a, and CC-8b to CC-8d |
| Backup, import and factory reset (CC-10) | On the simulated device only: a signed provenance record with every confirm, and `ctl --offline backup`, `import` and `factory-reset`. See the status in sections [11.4](#114-factory-reset) and [11.5](#115-backup-restore-and-provenance). Gateway v0 has none of it. | `ctl` that applies an imported document by itself, commands for the local policy and the secret slots, a copy of each backup in Core | `tx.stage` and `tx.apply` over `admin.sock`, CC-8b to CC-8d for a device that forwards packets, Core |
| Protected management settings | `PROTECTED` paths in `store.rs` (`lan`, `host`, `management` and others) can change by local CLI only. The CC-8b library compiles local management paths into nftables and checks the artifact and live readback. See [section 8.2](#82-how-it-is-enforced). | Local management of the paths on a forwarding device | Runtime integration, CC-8c, CC-8d and the lab |
| Confirm UI (CC-7) | In the web UI, for Gateway changes: a countdown that does not read the wall clock, affected resources, management impact, external effects, health regressions, missing evidence, lost contact, the escaped `state_diff`, the request and the approval of the standalone signer, and the confirm with a passkey. The API of Gateway v0 sends only the deadline and a `state_diff`, so there the rest reads "not reported" and Confirm works as before. See the [status in section 9.3](#93-compromised-core-resolution-of-884-113). | The same with a live routerd behind Core | Core that talks to routerd. For a device that forwards packets: CC-8b to CC-8d |
| Linux write path (CC-8a, CC-8b) | The [`LinuxServiceAdapter`](../routerd-linux/src/write/mod.rs) library manages nftables filter and NAT, the Unbound resolver and dnsmasq DHCP. It checks compiled artifacts, compares live readback, restores in forward order and cleans up conntrack on revert. `--mode linux-readonly` refuses writes. See [section 7.5](#75-status-of-the-linux-write-path). | A mode of `panoptikon-routerd` and its guard, with packaged units ordered after the network step | Interfaces, routes and WAN (CC-8c), VPN (CC-8d), lab and recovery runs (CC-13) |
| Controller-mode changes | [`server/src/api/changes.rs`](../server/src/api/changes.rs): the server's own database and wall clock hold the deadline. Correct for modules the server manages remotely. | Unchanged. It MUST NOT be used for the Gateway packet path. | None |
| Core and routerd split | Not in the repository | `panoptikon-core` and `panoptikon-routerd` on x86-64 | #884, this ADR, then implementation |
| OpenWrt Edge | Not in the repository | Same state machine with an OpenWrt adapter and boot guard | [#886](https://git.oklabs.uk/BeFeast/panoptikon/issues/886), CC-9, HIL |
| Out-of-band recovery | Hypervisor console for the Gateway VM, [manual steps](../gateway/README.md#manual-recovery-from-a-failed-boot-unit) for v0. `ctl` on the simulated device only. | `ctl` on a device that forwards packets, recovery profile and per-target runbooks ([section 11](#11-recovery)) | F-11 in the lab, HIL per target |
| Production claim for commit-confirm | None. Lab results only ([matrix](./GATEWAY-LAB.md#failure-and-recovery-matrix)). | Claimed per target after its gates pass | Proxmox fault injection and, for embedded, HIL |

Three limits apply to every row:

- Accepting this ADR makes nothing current. It allows the implementation issues to
  be cut.
- `tx.*` operations stay absent from a device's capabilities until its build
  passes the matching rows of [section 13](#13-test-matrix).
- ER605 V1 is sacrificial HIL and recovery hardware. A pass on it proves the
  test method. It does not make it a supported target or the reference appliance.

VyOS is not an adapter in any column. Migration 026 removed it.

### 2.2 What changes from Gateway v0

These differences come from reading the shipped code. Gateway v0 keeps working as
it does today, and none of them is a claim that v0 lost a configuration.

| v0 behaviour | This design | Why |
|---|---|---|
| Guards are transient units created for each apply, after `pending` is written | A packaged guard is always running and reads the record from disk | A helper killed between the two steps left a pending record that nothing decided. #1017 fixed it by reaping on a later write. With a static guard the record itself is the timer. |
| The persistent `active` link points at the candidate while it is pending, and a boot unit flips it back | The persistent record names only the LKG. The link to the candidate is on tmpfs. | A correct boot no longer depends on a repair step. |
| `uptime()` falls back to the wall clock if `/proc/uptime` is unreadable | No fallback. Arming fails, or a pending change reverts. | A wall-clock step could extend or end a window. |
| `apply` stops on a validator `Fail` but continues on `Skipped` or `Partial` | A missing or partial checker for a changed resource is a failure | `nft -c` without kernel access proves syntax only. |
| A failed service restore is retried by the next guard or CLI call | The guard retries until the restore verifies | After the last guard has run, nothing else is scheduled. |
| The watcher waits for the engine lock without a limit | The guard kills a stuck holder ([section 5.3](#53-fencing-a-stuck-routerd)) | A stuck process must not hold the network hostage. |
| Conntrack entries survive a rollback | Entries that the LKG would not allow are deleted ([section 7.4](#74-effects-that-a-revert-cannot-undo)) | A flow opened by a bad rule should end with that rule. |

## 3. Transaction model

### 3.1 Objects

| Object | Owner | Meaning |
|---|---|---|
| Desired-state document | Core writes, routerd stores | Complete, versioned intent for one device (P§8.1) |
| Artifact | routerd | The compiled, platform-specific form. Restoring needs nothing else. |
| Generation | routerd | Number, document, artifact and manifest. Never reused, never edited. |
| LKG | routerd | The last confirmed generation. Generation 0 is the adopted platform configuration (P§8.2). |
| Candidate | routerd | The generation of the open transaction. At most one per device. |
| Transaction record `tx.json` | routerd and guard | The open transaction. Its presence means "not decided yet". |

Core keeps intent, history and a cached copy of the LKG for display. Losing that
copy has no effect on the device.

### 3.2 State machine

```mermaid
stateDiagram-v2
    [*] --> staged: tx.stage, generation allocated and synced
    staged --> validated: schema, capability, local policy and checkers pass
    staged --> failed: any check fails
    validated --> reverted: tx.revert, reboot, or 300 s without apply
    validated --> failed: arming fails, nothing was changed

    state "applied-pending" as pending {
        [*] --> applying: tx.json durable and guard armed
        applying --> applied: all steps done and verified
        applying --> reverting: step error, routerd died, deadline, reboot
        applied --> reverting: deadline, tx.revert, reboot, clock lost
    }

    validated --> pending: tx.apply
    pending --> confirmed: valid tx.confirm, LKG slot synced
    pending --> reverted: LKG restored and verified
    pending --> failed: restore did not verify, writes blocked, retry continues
    confirmed --> [*]
    reverted --> [*]
    failed --> [*]
```

The six states are those of #836. On the wire `applied-pending` is
`applied_pending` (P§11.1). `applying`, `applied` and `reverting` are phases inside
it and are visible through `applied` and `phase`.

| From → to | Who | Condition | Durable before the effect | Packet path afterwards |
|---|---|---|---|---|
| → `staged` | routerd | Revision matches, no open transaction | `head_generation`, document | LKG |
| `staged` → `validated` | routerd | [Section 6](#6-validation) passes | Artifact and manifest | LKG |
| `validated` → `applied-pending` | routerd | Revision, plan, capability and drift checked again | `tx.json`, then guard acknowledgement | Changing |
| `applying` → `applied` | routerd | Last step done and `verify(candidate)` matches | `tx.json` phase `applied`, hash of the challenge | Candidate |
| → `confirmed` | routerd | [Section 9](#9-confirmation-and-health), before the deadline, under the lock | LKG slot | Candidate, now the LKG |
| → `reverted` | guard, or the boot settle step | Any revert trigger | `tx.json` phase `reverting`, if the disk accepts it | LKG |
| → `failed` after apply | guard | First restore attempt did not verify | Journal record, `write_block` | Unknown. The guard keeps trying. |

Rules:

- **T1.** No step may change the packet path before `tx.json` is durable and the
  guard has acknowledged it.
- **T2.** Only one durable write moves a candidate to LKG. No timeout, reconnect,
  restart or health result does it as a side effect.
- **T3.** Every uncertain situation is read as "not confirmed".
- **T4.** `tx.revert` never needs an approval. Going back must not be harder than
  going forward.
- **T5.** `failed` after apply is final for the transaction, not for the device.
  When a later restore attempt verifies, the guard journals `restored` and clears
  `write_block`. The transaction still reads `failed`.
- **T6.** The first configuration, an imported backup and a restored old generation
  all take this path. There is no unguarded apply.

### 3.3 Idempotency and replay

The request rules of P§8.3 apply. This table adds what happens across a crash.

| Repeated or late request | After a routerd restart | After a reboot |
|---|---|---|
| `tx.stage`, same ID and content | Returns the transaction as it is | Returns it, now `reverted` if it was open |
| `tx.stage`, record already pruned | `stale_generation`, because `head_generation` moved | Same |
| `tx.apply` | Returns the current state. Never applies twice, never restarts the window. | Returns `reverted`, reason `reboot` |
| `tx.confirm`, answer was lost | Returns `confirmed` if the LKG slot names the generation | Same. The slot survived. |
| `tx.confirm`, not decided before | Evaluated normally within the window | `transaction_decided`. The window ended with the boot. |
| `tx.revert` | Returns `reverted`, or `transaction_decided` if confirmed | Same |

Core MUST store the `transaction_id` before `tx.stage` and MUST ask with `tx.get`
after any ambiguous result. Core never resends an intent under a new ID and never
confirms by itself after a reconnect.

### 3.4 Capability and version negotiation

routerd refuses a document before it allocates a generation when the schema, a
resource, a feature or a constraint is not in its capability document (P§7.2,
P§9.1). It checks again at `tx.apply`, because a kernel module or package can
disappear between the two calls. Commit-confirm adds these conditions:

- `recovery.revert_survives` lists an event only if the packaged guard for that
  platform covers it and the release passed its tests. The device computes the
  list from installed parts: guard running, settle step enabled, store on
  persistent storage, boot-scoped clock readable.
- If one of those parts disappears at run time, routerd withdraws `tx.*` and
  raises `capabilities.changed`.
- Core shows a refused feature with the capability ID. It MUST NOT send a reduced
  document in its place.

## 4. Persistence model

### 4.1 Layout

Paths are the planned x86 paths. Edge uses the same names below its own state
directory ([section 5.5](#55-openwrt-edge)).

| Path | Content | Survives reboot |
|---|---|---|
| `/var/lib/panoptikon-routerd/epoch`, `head` | `store_epoch`, highest allocated generation | Yes |
| `…/gen/<n>/` | `document.json`, `artifact/`, `manifest.json` with SHA-256, mode and artifact format version | Yes |
| `…/lkg.a`, `…/lkg.b` | `seq`, `store_epoch`, `generation`, manifest digest, the signed provenance record, SHA-256 of the record itself | Yes |
| `…/lkg-copy/` | Second copy of the LKG artifact | Yes |
| `…/identity.json` | Version, device ID and fingerprint of the device key. Written after the key, so it says that the device is initialized. | Yes |
| `…/device-key` | Private key of the device, mode 0600 | Yes |
| `…/approvers.json` | Public keys of the approvers | Yes |
| `…/local-policy.json` | Local policy, if an operator keeps it here ([section 11.5](#115-backup-restore-and-provenance)) | Yes |
| `…/secrets/` | One file for each filled secret slot, mode 0600 | Yes |
| `…/factory-reset.json` | A factory reset has begun and has not ended ([section 11.4](#114-factory-reset)) | Yes |
| `…/tx.json` | Open transaction: IDs, base, candidate, boot ID, deadline, phase, touched resources, prior service states and sysctls | Yes, as evidence of an undecided change |
| `…/journal/` | Append-only outcomes, each record with the hash of the previous one | Yes |
| `…/reserve` | Preallocated file, proposed 8 MiB on x86 and 256 KiB on Edge | Yes |
| `/run/panoptikon-routerd/active` | Link to the artifact in use. Daemon configuration paths lead through it. | **No** |
| `/run/panoptikon-routerd/boot-ok` | Settle step finished in this boot | No |
| `/run/panoptikon-routerd/guard.ack` | Transaction and deadline the guard has loaded | No |
| `/run/panoptikon-routerd/reset-request` | Proposed. The guard asks for a reset of the machine ([section 5.3.1](#531-proposal-asking-for-a-reset)) | No |
| `/run/panoptikon-routerd/running` | The network step of this boot has loaded something, or a change was acknowledged ([section 5.4](#54-boot-sequence)) | No |
| `/run/panoptikon-routerd/engine.lock` | `flock` for every decision and every packet-path write | No |

`active` on tmpfs is what makes item 2 of the decision work. If the settle step
does not run, the link does not exist and the gated daemons have no configuration
to start with. That fails closed, as the v0 `boot-ok` marker does.

**Reading the LKG.** Take the slot with a valid checksum, a matching epoch and the
highest `seq`. A damaged newer slot leaves the older one, which names the previous
LKG. A program that acts on a slot syncs the slot and its directory first, so a
value that only reached the page cache cannot decide anything.

### 4.2 Durable write

Every record uses the sequence that `write_atomic` in `apply.rs` uses today:

1. Write a temporary file in the same directory.
2. `fsync` the file.
3. `rename` it over the target.
4. `fsync` the directory.

A crash leaves the old record or the new one. Only after step 4 may the caller
act on the write or report it. Generation files are written once, and their
manifest is written last, so a generation without a valid manifest is incomplete
and is never applied.

### 4.3 Order of writes and crash points

`K` numbers name the crash points used in [section 13](#13-test-matrix). The
result is the same for a killed process group with a reboot and for a power cut.

| # | Write or action | Crash right after it leads to |
|---|---|---|
| K1 | `head` = n | Number burned. LKG active. |
| K2 | `gen/n` files, then the manifest | Unreferenced generation, removed by cleanup. LKG active. |
| K3 | Journal: `validated` | LKG active. The transaction ends as `reverted`. |
| K4 | `tx.json`, phase `applying` | LKG active, nothing was changed yet. The guard closes the transaction. |
| K5 | Guard acknowledgement | Same as K4 |
| K6 | Any step of the apply | Boot takes the LKG. Without a reboot the guard restores it. |
| K7 | `tx.json`, phase `applied` | Boot takes the LKG. If only routerd died, the window continues. |
| K8 | **LKG slot replaced and synced (commit point)** | Candidate is the LKG, even if nobody received the answer |
| K9 | Second LKG artifact copy, journal `confirmed`, provenance record next to the generation, `tx.json` removed | Confirmed. The next start finishes the cleanup. |

A power cut during K8 leaves the old slot or the new slot. Both are documented
states. Core learns which one with `tx.get`.

If `tx.json` exists and the LKG slot already names its candidate, the transaction
is confirmed and only cleanup is missing. If `tx.json` cannot be parsed, it counts
as undecided and the LKG wins.

### 4.4 Storage faults

| Fault | Behaviour |
|---|---|
| Not enough space for a new generation and its records | `tx.stage` fails with `store_unavailable`. Nothing is allocated. |
| Disk fills while a change is pending | The guard releases `reserve` for its records. A revert does not wait for a successful write. |
| Store turns read-only while pending | Confirm fails, because K8 cannot complete. The guard restores the live state from the copy it loaded into memory. The next boot also selects the LKG. |
| Storage hangs | Same live restore from memory. If the slot later proves to name the candidate, routerd reports drift and blocks writes until an operator decides ([section 11.1.1](#1111-proposal-deciding-about-a-tainted-store)). |
| LKG artifact fails its manifest check | Use `lkg-copy/`. If both are damaged, start the recovery profile ([section 11.2](#112-recovery-profile)). routerd does not choose an older generation by itself, because an older firewall may open ports that were closed since. |

The LKG, the candidate, its base and five more generations are kept. Cleanup runs
only while no transaction is open. On flash, one transaction should cost a small,
fixed number of record writes plus the artifact. The HIL runs measure it.

## 5. Guard, clock and boot

### 5.1 Components on x86

| Unit (planned) | Type | Job |
|---|---|---|
| `panoptikon-settle.service` | Oneshot, `DefaultDependencies=no`, after local file systems, before `network-pre.target` and every gated daemon | Select the LKG, close an open transaction, create `active` and `boot-ok` |
| `panoptikon-net.service` | Oneshot after settle, before `network.target` and the gated daemons | Load the LKG firewall, then links, addresses, routes and VPN |
| `panoptikon-guard.service` | Long-running, `Restart=always`, no start limit | Watch `tx.json`, revert, retry a failed restore |
| `panoptikon-guard-check.timer` | Monotonic, every 30 s (proposed) | Run the same check once, in case the guard is not running |
| `panoptikon-routerd.service` | Long-running | Sessions, validation, apply, confirm |

The guard is a small program that shares only the store library and the adapter's
`restore` and `verify` functions with routerd. It parses no Core input, opens no
socket and renders nothing. It runs as the routerd user with the same single
capability, so it can signal a stuck routerd without extra privilege. None of the
units depends on Core or on `network-online.target`.

**Arming.** routerd takes the engine lock and writes `tx.json`. The guard loads the
record and the LKG artifact into memory, checks the manifest and writes
`guard.ack` with the transaction ID and deadline. Without a matching
acknowledgement in 5 s, routerd closes the transaction with `arm_failed` and has
changed nothing. If routerd dies between the record and the acknowledgement, the
guard still finds the record.

**When the guard reverts:**

| Observation | Action |
|---|---|
| Deadline reached | Revert |
| Phase `reverting`, set for `tx.revert` or an apply error | Revert now |
| Phase `applying` and the engine lock is free | routerd died in the middle of an apply. Revert now, do not wait for the deadline. |
| Phase `applied`, routerd is gone | Keep the window open. A restarted routerd can still accept a confirm. |
| Boot ID in the record differs from the current one, or the boot-scoped clock is unreadable | Revert now |

### 5.2 Clock rules

- The deadline is `CLOCK_BOOTTIME` at arming plus the window. Apply time counts. The
  window is 10 to 1800 s, default 300 s, as in v0 and P§11.2.
- `CLOCK_REALTIME` never takes part in a decision. NTP steps, a dead RTC battery, a
  router that boots in 1970 and manual clock changes have no effect. Wall time
  appears in the journal for people, with the clock state next to it.
- A deadline is meaningful only in the boot that created it. It is never converted
  to wall time and carried over. The boot decision needs no time at all.
- The boot decision also does not rely on the boot ID. Some restarts of user space
  keep the kernel, and with it the boot ID and the uptime, for example
  `systemctl soft-reboot`. Every run of the settle step closes an open
  transaction.
- Hosts that run the Gateway disable suspend. A paused VM forwards nothing, and
  its boot-scoped clock may stand still. The window then continues after the
  resume, so it can last longer than its nominal length in wall time. The device
  still ends it.

### 5.3 Fencing a stuck routerd

Each apply step has a timeout of 30 s or the time left, whichever is less, so
routerd normally releases the lock before the deadline. If the lock is still held
2 s after the deadline (proposed), the guard kills routerd and its child processes
(`SIGKILL`) and retries `flock(LOCK_EX | LOCK_NB)` on `EWOULDBLOCK` every 50 ms
for up to a 2 s fence grace period. If the lock is acquired, the guard reads the LKG
slots again before it acts: if routerd completed K8 just before it died, the
change is confirmed and the guard only cleans up; otherwise the guard restores.
A confirm and a deadline therefore cannot both win.

If `routerd` or a child is stuck in uninterruptible sleep (`D` state, for example
inside a hung `fsync` on stalled storage), `SIGKILL` is deferred by the kernel
and `flock` stays held indefinitely. The guard MUST NOT block on `flock` or on
disk reads of the hung store past the 2 s fence grace period. Instead it
immediately restores the live data plane from the in-memory LKG snapshot loaded
at arming (K5), writes a taint marker on tmpfs (`/run`) so no new write can start,
and triggers a watchdog reset/reboot if live verification cannot complete. When
storage recovers, the pending `SIGKILL` terminates the old `routerd`; if the LKG
slot later proves to name the candidate, a restarted `routerd` reports drift and
blocks writes until an operator decides (as in [section 4.4](#44-storage-faults)
and [section 11.1.1](#1111-proposal-deciding-about-a-tainted-store)).

A restarted routerd takes the lock and reads the store before it touches anything.
It never continues an interrupted apply.

If user space as a whole stops responding while the kernel still forwards, neither
process can run. A hardware or hypervisor watchdog that resets the machine turns
that case into a reboot, and the reboot selects the LKG. A target without a
watchdog MUST say so in its support statement.

#### 5.3.1 Proposal: asking for a reset

> **Proposal**, added with
> [#1056](https://git.oklabs.uk/BeFeast/panoptikon/issues/1056). Section 5.3 asks for a
> reset if live verification cannot complete. It does not say when that is certain, who does
> the reset, or what stops the next one.

**Current**, on the simulated device only: the guard writes the request. **Planned:**
something that follows it, and the hardware watchdog. Nothing in the repository resets,
reboots or opens a watchdog device.

**Two mechanisms.** They see different failures, and neither can replace the other.

| | Explicit request | Liveness |
|---|---|---|
| Failure | The guard runs and knows that only a boot leads to S1 or S2 | User space as a whole has stopped, so nobody can ask for anything |
| Mechanism | `reset-request` on tmpfs | A hardware or hypervisor watchdog that PID 1 feeds (planned, `RuntimeWatchdogSec=`) |
| Why not the other one | To stop feeding a watchdog says the same later and without a reason | A guard that feeds the watchdog would turn its own restart, crash or upgrade into an outage |

The guard needs no new privilege. The planned backend is a root unit outside the sandbox of
the guard. It follows the record with an immediate reset that neither syncs nor unmounts,
because both would wait for the storage that hangs. If that unit cannot run, liveness is
what is left. `recovery.watchdog` stays false until a target has shown both.

**When the guard asks.** A revert is due, and for 60 s and at least five attempts (proposed)
the store has not given the way back, or the live state has not verified with the copy from
memory while the store does not answer. A disk command that times out after 30 s and the
recovery after it fit into that time. Less would turn a stall into an outage.

The attempts wait 1, 2, 4, 8, 16 and 32 s for each other. The wait starts again at 1 s when
the store fails, also if the device has refused restores before and the wait had grown to
60 s. So the request comes 60 to 65 s after the guard has noticed the failure. It notices at
once if `tx.json` cannot be read. If only another part of the store fails, it notices at its
next attempt, which can be another 60 s away.

**An error is not a hang.** A read that hangs has used up its second. An error comes back at
once, and the next read can work. Between K8 and K9 it would be wrong to go back to the copy
in memory because of it. The guard repeats reads that fail every 50 ms, and gives the store
up after at least three looks in 1 s (proposed). It also looks at the deadline itself and not
up to a second later. The live restore then comes about 1 s after the deadline, or after
routerd was killed.

An error can also take almost the second after which a read counts as a hang. The bound for a
guard with a copy in memory: **the restore starts no later than the deadline + 2 s + 2 s, or
with the end of the one read that is running then.** So it is 1 s more at most. After an error
no read starts past the limit, and an error that comes back past it is enough, also if it is
the only one. Up to the limit a single error never decides. If slow reads that work come first
in the same look, the end of that look is the bound, which has 2 s for all its reads. For a
revert that is due without a deadline, the limit is 2 s after the first error.

As long as the guard waits for the lock it does not ask the store, because the answer counts
only with the lock. So a slow error on `tx.json` cannot delay the kill. A guard without a copy
in memory asks again after the kill. It also looks for one before it waits, which takes up to
2 s in a look and can delay its kill by as much. The time between two looks (50 ms) comes on top
of all these limits.

| Case | Request |
|---|---|
| Revert due, store hangs or returns only errors, no copy in memory because the guard was restarted | **Yes** |
| Revert due, store hangs, the restore from memory does not verify | **Yes**. The guard goes on trying. |
| The live state was restored from memory, also by a guard that has ended since | No. The LKG runs and the marker says so. |
| The taint marker waits for an operator | No |
| The store is slow and each operation stays below 1 s | No. Without a copy in memory a revert has 8 s for its reads, as the comparison after a boot. |
| A stall that ends within the 60 s | No. The revert follows. |
| Guard starts while the store hangs, and no change is open or its window is | No |
| The device refuses the restore and the store works | No. The guard retries. The reboot of [section 7.2](#72-partial-failure) is a separate opt-in and not implemented. |
| The store hangs after a boot, before the live state was compared | No. The LKG was loaded, and writes stay blocked. |
| The open change is from an earlier boot, or its acknowledgement is missing or unreadable | No. A boot has been tried already, or nothing proves the opposite. |
| Recovery profile | No. This is S2. |
| The boot-scoped clock cannot be read | No. Nobody knows how long it lasts. |
| `panoptikon-guard check` | No. One pass cannot tell for how long. It ends with an error. |

**Once.** Writing the record is the request. One record names one transaction. A restarted
guard leaves it as it is. A guard that ends before the write starts the 60 s again in its
successor. If the revert works after all, or a settle step runs, the record is removed.

**No loop.** The guard asks only for a change that was acknowledged in this boot. The reset
ends the change and the settle step removes the acknowledgement, so the next request needs
another change that somebody applies. This needs no counter on the storage that failed.

| Storage after the reset | State |
|---|---|
| Works | S1, the change is `reverted` with reason `reboot`, or `confirmed` if K8 was reached |
| Hangs or cannot be read | S2, the recovery profile, until a later boot finds the store |
| Works for the boot and then fails | S1, writes blocked, no request |

### 5.4 Boot sequence

```mermaid
flowchart TD
    A["Power on or reboot"] --> B["Local storage mounted<br/>no network, no clock needed"]
    B --> C{"Valid LKG slot?"}
    C -- "no" --> R["Recovery profile<br/>WAN and forwarding off,<br/>management path and console on"]
    C -- "yes" --> D{"tx.json present?"}
    D -- "no" --> G
    D -- "yes, slot names its candidate" --> E["Finish cleanup<br/>outcome: confirmed"]
    D -- "yes, otherwise or unreadable" --> F["Close it<br/>outcome: reverted, reason reboot"]
    E --> G
    F --> G{"LKG artifact or its copy<br/>matches the manifest?"}
    G -- "no" --> R
    G -- "yes" --> H["Create active and boot-ok on tmpfs"]
    H --> I{"Management interface identity<br/>matches local policy?"}
    I -- "no" --> R
    I -- "yes" --> J["Load firewall, then links, routes, VPN"]
    J --> K["Start DNS, DHCP, WAN"]
    K --> L["Guard verifies the live state against the LKG<br/>and restores it if it differs"]
    L --> M["routerd starts, Core may connect"]
```

The two documented safe states are:

- **S1:** the LKG is active and verified.
- **S2:** the recovery profile is active, because the LKG cannot be used.

Every failure in this ADR ends in S1 or S2. A live device whose restore fails is
in a transitional state that is reported as `failed`, while the guard keeps
working towards S1.

The verify step at the end covers a user-space restart that kept the candidate's
kernel state. After a normal boot it finds nothing to do.

The network step is for a boot. Started by hand on a running device, it could load the LKG
over an open candidate. In doubt the two need opposite answers: at a boot the recovery
profile, and on a running device no change. The file `running` and the acknowledgement of the
guard, both on tmpfs, tell which one it is. If neither is there, it is a boot. The order:

| # | Change on tmpfs | Crash right after it leads to |
|---|---|---|
| 1 | Settle removes `running` and `guard.ack`, before anything else | A boot. Settle has to run again. |
| 2 | Settle writes `active`, then `boot-ok` | A boot. The network step loads the LKG, or the recovery profile if it cannot read it. |
| 3 | The network step loads the configuration, and then writes `running` | Before the write it still is a boot, so the step can be repeated |
| 4 | The guard has verified the boot. It writes `running` if it is missing, and then `boot-ok`. | A running device |
| 5 | The guard writes `running` again, and then `guard.ack`, before the first change | A running device |

On a running device the step refuses with exit code 4 and changes nothing if a change is open,
if the LKG is a newer generation than the selected one, or if the store or a record cannot be
read. A failed write of `running` is logged.

`running` can be missing on a running device, after an upgrade in place or a failed write. The
guard adds it on Linux as soon as it sees a verified boot. On Edge a boot without an open change
has nothing to verify, so there the file waits for the next change. Until then a newer LKG is
still refused, but a store that fails means the recovery profile, as at a boot. A `tx.json`
that the settle step could not remove does not stop a boot. **Current** on the simulated device
only.

### 5.5 OpenWrt Edge

The rule is the same, the mechanism differs. Everything here is **planned** and
needs HIL proof on each target.

- `netifd`, `fw4` and `dnsmasq` read UCI files from flash, so the candidate has to
  be written there while it is pending. The order is: LKG copy and `tx.json`
  durable, then guard armed, then the UCI files.
- An init script that runs after the `boot` script and before `firewall` and
  `network` performs the settle step using the same K8 commit-point rule as
  [sections 4.3](#43-order-of-writes-and-crash-points) and
  [5.4](#54-boot-sequence). If `tx.json` is valid and the LKG slot already names
  its candidate (power cut between K8 and K9), the transaction is `confirmed`: the
  script ensures `/etc/config` and `lkg-copy/` match the confirmed candidate,
  syncs them, records `confirmed`, and only then removes `tx.json`. Only if the
  LKG slot does not name `tx.json`'s candidate (or `tx.json` is unreadable) does
  it write the LKG copy back to `/etc/config`, sync it, record `reverted`, and
  remove `tx.json`. A power cut during either copy repeats it at the next boot.
- Without an open transaction the script leaves `/etc/config` alone, even if it
  differs from the LKG. The difference may be an emergency fix made on the
  console. routerd reports it as drift.
- `procd` supervises the guard with unlimited respawn. A cron or init-based check
  replaces the systemd timer.
- The rollback timer of `rpcd` MAY be an extra layer. Its state is lost at a
  reboot, so it does not count towards `revert_survives` (P§9.2).
- The store, both LKG copies and the guard are in the `sysupgrade` keep list.
  routerd and the upgrade wrapper refuse `sysupgrade` while a transaction is open.
- Fencing without cgroups needs its own test: the guard must reach every child of
  routerd.

If a target cannot run the guard before `network` starts, or its flash loses a
synced rename, it is a read-only target.

### 5.6 Core offline

A device without Core keeps forwarding on the LKG for as long as the outage lasts.
Nothing on the device expires because Core is absent. The one thing that ends
without Core is an unconfirmed transaction, and it ends with a revert.

## 6. Validation

All checks run before arming. They run on the compiled artifact, because that is
what the kernel and the daemons will see.

1. **Contract.** Schema, unknown fields, capabilities, constraints, revision.
2. **Local policy.** Management paths ([section 8](#8-management-reachability)) and
   window bounds.
3. **Cross-resource rules.** Checks that no single daemon can make.
4. **Platform checkers.** The daemons' own offline checks.
5. **Rollback readiness.** The LKG artifact passes its manifest and its own
   checkers. An apply without a usable way back is refused.

| Resource | Platform checker | Extra checks by routerd |
|---|---|---|
| Firewall and NAT | `nft -c -f` on the complete ruleset with `CAP_NET_ADMIN`, so the kernel evaluates it. Through Netlink: the same batch as a dry run, once that writer exists. | Every interface name exists or is created by this document. `iifname "typo"` passes `nft -c` and matches nothing. One owned base chain per hook. Management rules first. |
| Interfaces and VLANs | None. rtnetlink has no general dry run. | Parent exists, identity matches, no duplicate or overlapping prefixes, MTU fits the parent |
| Routes | None | Next hop on-link in the candidate's addresses, no loop through a tunnel's own endpoint, route to every management peer kept |
| VPN (WireGuard) | None | Secret slot filled, key format, allowed IPs do not cover the endpoint or a management path unless a more specific route exists |
| DNS (unbound) | `unbound-checkconf` | Listen addresses exist in the candidate, upstream not reachable only through a tunnel that needs this resolver |
| DHCP (dnsmasq) | `dnsmasq --test`, with reservations inlined, because the test does not read the hosts file | Range and gateway inside the prefix, DNS options are IPv4 addresses, no duplicate MAC or IP. Whether an address answers cannot be known before the apply. That is a matter of health. |
| WAN (pppd) | None | Typed fields only, secret slots filled, parent exists |
| OpenWrt | `uci` parse, `fw4 check`, `dnsmasq --test` where present | The same cross-resource rules on the UCI model |

- For a changed resource, a checker that is missing, was skipped or ran without
  kernel access is a failure. **Current** in the engine: an adapter names the
  resources that it can check, and a change of any other one fails with
  `adapter_check_failed`. The write adapter for Linux names DNS and DHCP if
  `unbound-checkconf` and `dnsmasq` are installed. The read-only ones name none.
- `nft -f` replaces the ruleset in one kernel transaction. The kernel uses the old
  ruleset or the new one, never a mix. No other resource has this property, which
  is why [section 7](#7-apply-order-and-partial-failure) exists.
- Resources without a dry run can fail during the apply. That is a normal, handled
  outcome: the step fails and everything goes back.
- `config.plan` returns the diff, a risk class per resource, the management paths
  it touches and the effects a revert cannot undo. The operator sees the same list
  that routerd acts on. There is no plan while a change is applied and not decided.

## 7. Apply order and partial failure

### 7.1 Forward order

New things are added before old ones are removed, and the filter is in place before
anything it has to protect.

| Step | Resource | Method | Atomic | Disruption |
|---|---|---|---|---|
| 1 | Firewall and NAT | One `nft -f` transaction | Yes | Existing flows stay in conntrack |
| 2 | New links, VLANs and addresses. Attribute changes. | rtnetlink | Per message | `link` for changed parents |
| 3 | VPN interfaces and peers | Generic Netlink | Per interface | Tunnel handshake |
| 4 | Routes: add and replace, then remove | rtnetlink `replace` | Per route | Short reroute |
| 5 | DNS resolver | Reload, restart if listeners change | Per daemon | Cache or short outage |
| 6 | DHCP | Reload for reservations, restart for scopes | Per daemon | Short outage, leases stay |
| 7 | Old addresses and links removed | rtnetlink | Per message | Sessions on them end |
| 8 | WAN | pppd restart, not awaited | No | WAN down for the redial |
| 9 | Verify | Read back and compare with the artifact | n/a | None |

DHCP follows DNS and routes, because its leases tell clients to use them. WAN is
last, because it is the most disruptive step and an earlier failure should not cost
a redial. v0 orders its actions the same way, with the firewall first and WAN last.

A document may change several resources. The plan lists only the steps it needs.
Step 9 always runs over all managed resources.

### 7.2 Partial failure

- The first required step that fails or times out ends the apply. No later forward
  step runs.
- routerd sets phase `reverting`, wakes the guard and releases the lock.
- The guard restores the whole LKG artifact. It does not replay inverse steps, so
  it needs no knowledge of how far the apply got. `restore` may run again after an
  interruption at any point.
- The restore uses the forward order. It continues after a failed step, because a
  resolver that will not start is no reason to leave a wrong firewall in place.
- `reverted` is recorded only after `verify(LKG)` matches. If it does not, the
  transaction becomes `failed`, writes are blocked with `restore_failed`, and the
  guard retries after 1 s, doubling to 60 s, without giving up.
- Local policy MAY allow one reboot per transaction after five failed attempts. A
  boot builds the state from nothing and may succeed where an in-place restore
  cannot. It is off by default.

An optional step, such as rebuilding runtime DHCP names, may fail without ending
the apply. The adapter declares which steps are optional. The document cannot.

### 7.3 WAN and health

routerd does not wait for the WAN session during step 8, as in v0 since #1017. A
gateway can be configured with its cable unplugged. Whether WAN works is a health
result shown to the operator, and a missing WAN that worked before the apply is
marked as a regression ([section 9.4](#94-health-policy)).

### 7.4 Effects that a revert cannot undo

| Effect | Handling |
|---|---|
| A client got a DHCP lease with a wrong gateway or DNS server | The plan names it as an external effect with the lease time. The client keeps the values until it renews. For scope changes the UI suggests shortening the lease time in an earlier transaction. |
| Flows opened by a candidate rule | After a revert that changed the firewall or NAT, the guard deletes conntrack entries created since the apply. If the kernel has no conntrack timestamps, it flushes the table. Clients reconnect. |
| Dynamic DNS published a new address | Updates started by a changed DDNS setting wait until confirm. An update caused by a new WAN address does not wait. |
| Sessions that ended with a link or WAN restart | Lost. `disruption` in the plan announces it. |
| Lease database | Not part of a generation. The restored daemon reads it and drops leases outside its ranges. |

### 7.5 Status of the Linux write path

| | What |
|---|---|
| **Current**, as a library (CC-8a and CC-8b) | Steps 1, 5, 6 and 9 of [section 7.1](#71-forward-order) and their restore. nftables, Unbound and dnsmasq have real artifact checks. Tests exercise the engine and guard with recorded host state. |
| **Planned** | A mode of `panoptikon-routerd` and `panoptikon-guard` with this adapter, and units of Unbound and dnsmasq that wait for the network step ([section 5.4](#54-boot-sequence)). The health checks of [section 9.4](#94-health-policy). |
| **Blocked** | Interfaces, routes and WAN (CC-8c), WireGuard (CC-8d), and a forwarding mode of routerd until those steps and the independent guard are integrated. Packet-path and recovery claims on a real device require the lab (CC-13). |

The adapter's nftables mode takes the same operator-owned management policy and interface-to-zone
bindings in routerd and in its guard. Bindings refer to existing interfaces. Documents may
refer to zones for filters and NAT without taking ownership of links. IPv4 masquerade
uses the named egress zones. IPv4 and IPv6 port forwards check the kernel's local-destination
lookup for the ingress and admit the matching translated flow after document
forwarding rules. The document opens any DHCP service traffic it needs.

- **Firewall artifact.** One deterministic JSON listing supplies both the policy check and
  a single atomic nftables batch. The stored listing, batch and firewall sections have a
  SHA-256 manifest. The batch owns `inet panoptikon` and preserves other tables. First
  takeover requires a compatible platform ruleset. A table with that name needs the local
  ownership marker. New artifacts retain the artifact in use for rollback. A managed filter
  stays under adapter control during ordinary transactions. The guard can remove the owned table
  to restore the platform baseline after a first takeover. If the persistent artifact cannot
  be written during restore, the guard publishes a checksummed copy on tmpfs for apply and
  readback.
- **Firewall check and readback.** `nft -j -c -f` checks the batch and local policy checks the
  prospective full ruleset before arming. The adapter reads `nft -j list ruleset` before service
  changes, after the last apply step and at confirm. It checks policy over the whole listing
  and compares the owned table against the artifact, ignoring kernel handles and comparing
  sets by their contents. A resolver listener change also schedules step 1, before step 5.
- **Conntrack.** A same-boot receipt ties the kernel timestamp cutoff to the armed
  transaction before the firewall batch starts. On revert the guard restores the firewall,
  then deletes IPv4 and IPv6 entries created in the reverted interval before restoring DNS
  and DHCP. It continues with both services if cleanup fails. The timestamp interval includes
  1 ms of tolerance at each end and a retry retains the upper cutoff. Missing or disabled
  timestamps, a detected clock discontinuity or a damaged or unattributable receipt require
  a full flush. Realtime is only interpreted as a conntrack timestamp. Cleanup failure keeps
  the revert unverified so the guard retries. Confirm discards the receipt once the LKG slot
  names the candidate.

DNS and DHCP artifacts and units:

- **Artifact.** A section becomes one configuration file, next to the section itself and a
  manifest with the SHA-256 of both. The directory has the digest of the manifest as its
  name. The same section always gives the same files. Only letters, digits and `. _ : -`
  of a value get into a file.
- **Switch.** One drop-in for the unit of the package, below `/run/systemd/system`, names the
  file. Replacing it is one `rename`. It is on tmpfs, so a reboot forgets a change that
  nobody has confirmed. It takes the place of the `active` link of
  [section 4.1](#41-layout) for these two daemons, because the AppArmor profile of Debian
  lets Unbound read only below `/etc/unbound` and `/var/lib/unbound`. The configuration of
  the platform is never touched, and a revert of the first change gives it back. The drop-in
  also clears the commands that the packages run around the start. Those of Unbound copy and
  mount files for the chroot of the platform's configuration, and they would run at every
  revert.
- **Restart, not reload.** A reload is a signal, and nobody learns whether the daemon took
  the new file. dnsmasq does not read its configuration again at all. A restart fails if the
  daemon does. The cache of Unbound is lost, as with its reload. Leases stay.
- **Verify.** The switch, the digest of every file, a note on tmpfs that the daemon has
  loaded this artifact, and the state of the service. A daemon that ends later is drift, so
  the change cannot be confirmed.
- **Restore.** Without the checkers. A checker that has disappeared must not stop a revert.
  The artifact in use is kept on the disk during a change, so a revert needs no space there.
- **Recovery.** Both daemons stop and the firewall stays in place for management. Success
  requires IP forwarding to be disabled already. A recovery profile that takes WAN down
  and disables forwarding belongs to the runtime integration and CC-8c.

**Resolver ingress.** When the document manages the resolver and firewall together, the
firewall admits router-local queries over loopback and TCP and UDP port 53 on the interfaces
in `dns.listen`. It drops port 53 on every other input interface ahead of the established
and document rules.
This protects Unbound from Linux's weak host model. An interface explicitly bound to the
local WAN zone cannot be a listener even if the filter is platform-owned. With a
platform DNS resolver the document's ordinary filter rules control port 53. The adapter
refuses to hand off a managed resolver in a forward transaction that would remove its
ingress protection. The DNS/DHCP-only configuration relies on the platform firewall.
Complete validation of link and WAN identity and forwarding on a real device remain in
CC-8c and CC-13.

**Boot order.** The network step makes the drop-ins, and not the settle step. Until the units of
Unbound and dnsmasq start after `panoptikon-net.service`, they start with the configuration of
the platform after a reboot, and the network step replaces it a moment later. The packaging has
to avoid a deadlock there: the network step waits for its `systemctl restart`, and a unit that is
ordered after that service would wait for the network step.

**What a document means here:**

- **`dnssec`** is offered only if `/var/lib/unbound/root.key` exists. The package of Unbound puts
  it there when it starts with its own configuration. This adapter never does.
- **`domain_overrides`** are not validated with DNSSEC on (`domain-insecure`). A private zone has
  no signature that its public parent knows.
- **`host_overrides`** replace the types of address that they have. For a name with an IPv4
  override alone, a query for IPv6 gets an empty answer and is not sent on. Names below it are.
- **Refused:** encrypted and unencrypted upstream servers in one list, because Unbound encrypts
  a zone or does not. A resolver without an interface. A DHCP range with the gateway or an
  address of the device, because dnsmasq does not look whether somebody has an address. An IPv4
  address in the form `::ffff:192.0.2.1`.

## 8. Management reachability

### 8.1 Two policies

| | Management policy | Data-plane policy |
|---|---|---|
| Content | Interfaces by identity, addresses, ports, peer prefixes, and the path routerd uses to reach Core | Everything in the desired-state document |
| Stored in | routerd's local policy | Generations |
| Changed by | `ctl` on the device only | Transactions |
| Core can | Read it | Propose changes |
| Conflict | Wins. The document fails with `local_policy_violation`. | |

Core cannot stage a change to this policy, which matches how v0 treats `lan`,
`host` and `management` today.

### 8.2 How it is enforced

A separate nftables table with an early priority does not protect management
access. In nftables an `accept` ends only the base chain that issued it, and a
later base chain on the same hook can still drop the packet. So the design is:

- routerd owns the only filter base chain on the `input` hook. The compiler puts
  the management rules first, before `ct state invalid` and before any rule from
  the document. The matching reply traffic is allowed the same way on `output`.
- The validator reads the compiled ruleset, not the document. It refuses an
  artifact in which a management rule is missing, comes after another verdict, or
  is overtaken by a NAT rule that redirects the management address and port. It also
  refuses a second filter base chain on `input`, and any other base chain that could
  drop, redirect or change this traffic.
- The validator refuses a document that removes or renames a management interface,
  its address or the route to a management peer.
- `verify` checks the same facts in the kernel after the apply. A foreign base
  chain that could drop management traffic is drift.
- On OpenWrt the adapter writes these rules through `fw4` and checks their position
  in the generated ruleset.

DNS and DHCP are not part of a management path. Access must work with a literal
address and a static client configuration. IPv6 neighbour discovery is part of it for
every IPv6 peer. Without it nobody finds the device, and a filter with a drop policy
stops it. The compiler puts its rules next to the management rules, and the validator
refuses a ruleset without them.

**Current**, as a library with policy fixtures, a compiled golden ruleset and kernel checks:

- The document check, `LocalPolicy::check` in `routerd-engine`. The engine runs it for
  every plan, stage and apply.
- The port check, `LocalPolicy::check_ports`. Each management path names the permanent
  hardware address of its port. The engine compares it with the links of the device at
  every plan, stage and apply. A port that is missing, that exists twice or that cannot be
  found below the interface is refused. The simulator and the read-only Linux adapter
  report their links. The OpenWrt adapter does not, so with a management path it
  refuses every document.
- The ruleset check, `LocalPolicy::check_ruleset`. It reads the complete ruleset in the
  JSON form of `nft -j list ruleset`. It refuses what it does not understand, which
  includes a jump, a named set, a limit or a verdict map that could meet management
  traffic.

- The Linux compiler and `verify` run the policy check on the full prospective and live
  listings respectively. The golden test checks and installs the batch in an isolated
  kernel and verifies actual JSON readback.

**Planned:** the Linux runtime integration and the position check on OpenWrt (CC-9).
**Blocked:** management reachability claims on a forwarding device until the lab runs.

Two limits of the ruleset check:

- An interface that serves management ports and also carries the connection to Core needs
  two paths in local policy. Policy does not say which path Core is on.
- The Linux compiler validates the interface names of firewall and NAT rules using local
  zone bindings or document links, and the host's current interfaces.

### 8.3 Moving a management path

An operator adds the new path with `ctl`, applies it as a transaction, confirms it
through the new path and then removes the old one in a second transaction. At least
one path stays unchanged at every moment. A device with a single network path uses
its console for this.

## 9. Confirmation and health

### 9.1 What a confirm must prove

Three separate questions need three separate proofs. One proof does not replace
another.

| Question | Proof | Protects against |
|---|---|---|
| Is this the change the device is running now? | Transaction, generation, phase `applied`, same boot, time left, and the 128-bit challenge (P§11.2) | Replay, stale tabs, confusion between changes |
| Can an operator still reach the device? | Path evidence, [section 9.2](#92-path-evidence) | Accidental lockout |
| Did a person allowed to decide approve it? | Approval, [section 9.3](#93-compromised-core-resolution-of-884-113) | A compromised or faulty Core |

Process liveness proves none of these. Core, routerd and their socket can all be
healthy while the firewall drops every client. `/health`, an open session, a
successful `status.get` and a running unit are never accepted as evidence.

### 9.2 Path evidence

**Remote Edge.** When the apply is done, routerd closes all control sessions. It
shows the challenge only in a session whose handshake finished afterwards. A
confirm that carries the challenge therefore proves that a new connection from the
device to Core works under the new rules. If the new rules break it, no challenge
reaches Core, no confirm is possible and the device reverts.

**Co-located Gateway.** The Unix socket works whatever the firewall does, so a new
socket session proves nothing about access. In addition:

1. After `post_apply` Core closes its own client connections. The operator's
   browser has to connect again under the new rules.
2. Core reports the socket that carried the operator's confirm: local address and
   port, peer address and the boot-scoped time it was accepted. routerd checks that
   this socket exists, belongs to a declared management path and is newer than the
   apply.
3. routerd compares the management paths in the base and candidate artifacts. If the
   path used is unchanged, this evidence is enough. A port forward or a DNS record
   falls into this group.
4. If the change touches the path that was used, that path alone is not enough. The
   confirm needs a second path that the plan does not touch: a separate management
   interface, or `ctl` on the console. A Gateway with one LAN interface that
   changes that interface is confirmed on its console.

"Touches" covers the interface and its parent, its address, the management rules
and the route to the peer. If routerd cannot tell, it counts as touched. A
connection through a local reverse proxy arrives from loopback and does not count
as path evidence.

This evidence relies on what Core reports, so it covers accidents and not a hostile
Core. The approval covers that.

**What counts as new.** For a remote device the connection itself has to be newer than the
apply, and not only its handshake. New rules can let a connection live that they would not
let begin. routerd therefore notes the time before it dials. If a connection from before the
end of the apply arrives later, it gets `post_apply` like every open session, and routerd
dials again. It does not replace a session from after the apply, which can be on the other
transport.

**What routerd refuses for a co-located Core**, each time with `path_evidence_insufficient`:

| Evidence | Why |
|---|---|
| None | Core's own session shows nothing |
| Any, while the device cannot list its own addresses | Nobody can tell where the connection comes from |
| A loopback address at either end, a peer that is the address it connects to, or a peer with an address that the device has right now, that an interface has in the base or the candidate, or that a declared management path has | It comes from this device, as through a local reverse proxy. This holds also if local policy names such an address. |
| Accepted at or before the end of the apply, or later than now | It does not show the new rules |
| Not in the socket table, or not established | It does not exist |
| No declared management path has its local address, port and peer | Nobody promised to keep this path |
| Only paths that the change touches | [Item 4](#92-path-evidence) above |

An IPv4 address that a socket for both families shows as `::ffff:192.0.2.1` counts as the
IPv4 address.

**Socket table on Linux.** routerd reads `/proc/net/tcp` and `/proc/net/tcp6` at each confirm.
It needs no privilege and it has to share the network namespace with Core. The kernel shows
there whether a connection is established, and not when it was accepted. That time is the
word of Core. A table that cannot be read has no connections.

**Own addresses on Linux.** routerd reads them at each confirm too, from the local routes in
`/proc/net/fib_trie` and from `/proc/net/if_inet6`. So the addresses of DHCP, PPPoE and
WireGuard count, which are in no document. They are those of one network namespace. A proxy in a
container has another address, so the network of a container runtime must not be a peer of a
management path. A whole IPv6 prefix that is routed to the device is not in the list. For IPv4
it is.

**Status of CC-6 for sessions and path evidence:**

| | What |
|---|---|
| **Current**, in the simulator mode of `panoptikon-routerd` | Sessions end with `post_apply`, and only a connection from after the apply shows the challenge, over both transports. With `--co-located-policy` a confirm needs path evidence, checked against the socket table of the host or, in tests, against a list. The option needs a guard of its own (`--runtime-dir`), because only then do the device and Core have the same clock. |
| **Current**, as a library | The check of the evidence in `routerd-engine`, and the socket table and the own addresses of the host in `routerd-linux`, tested with recorded tables and with connections on loopback |
| **Planned** | Management paths in a local policy that `ctl` keeps on the device. For the simulator they are in a file on the command line. Core closing the connections of its own clients and reporting the one of the operator (CC-7). The same rules on a device with a packet path (CC-8b to CC-8d). |
| **Blocked** | Any claim that this protects access to a real device. The tests cut a channel by not coming back on it. No packet filter took part. |

### 9.3 Compromised Core: resolution of #884 §11.3

P§11.3 states the problem. A Core with `change` and `decide` can stage a valid but
harmful policy, apply it, reconnect and confirm it. The decision here is that
signed approval is **required for the first release that has any write path**, not
an extension for later.

**Evidence types:**

| Type | What routerd verifies | Can a compromised Core produce it alone? |
|---|---|---|
| `local` | The call came through `admin.sock` from UID 0 on the device | No |
| `operator_signed` | Signature by an approver key enrolled on the device, over the statement below | No |
| `operator` | Nothing. Core says that a logged-in operator clicked Confirm. | **Yes** |
| `health_policy` | routerd's own measurements, [section 9.4](#94-health-policy) | It can request it, not fake the measurements |

**Default policy.** routerd computes the risk class from the compiled difference.
Core cannot set it. A resource or field without a class is `high`.

| Risk class | Contents | Accepted by default | May be relaxed with `ctl` to |
|---|---|---|---|
| `high` | Firewall, NAT, interfaces, routes, WAN, VPN, DNS upstreams, domain overrides and listeners, DHCP scopes and options, any touched management path | `operator_signed` or `local` | Nothing weaker |
| `low` | DNS host overrides, DHCP reservations | `operator_signed` or `local` | `operator`, or `health_policy` |

A transaction has the highest class among its resources. A DNS host override can
send users to a wrong server, so `low` means less damage, not none. This is why the
relaxation is a local choice by the owner of the device. The `decide` grant still
controls who may call `tx.confirm`. The evidence rule comes on top of it.

**The signed statement:**

```yaml
ApprovalStatement:
  description: Canonical JSON (RFC 8785). The signature covers the domain string, a zero byte and this object.
  type: object
  additionalProperties: false
  required: [purpose, device_id, store_epoch, boot_id, transaction_id, generation, base_generation,
             document_digest, plan_digest, challenge]
  properties:
    purpose: { enum: [panoptikon-routerd/confirm/v1, panoptikon-routerd/apply/v1] }
    device_id: { $ref: '#/components/schemas/Uuid' }
    store_epoch: { $ref: '#/components/schemas/Uuid' }
    boot_id: { $ref: '#/components/schemas/Uuid' }
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    generation: { $ref: '#/components/schemas/Generation' }
    base_generation: { $ref: '#/components/schemas/Generation' }
    document_digest: { $ref: '#/components/schemas/Sha256' }
    plan_digest: { $ref: '#/components/schemas/Sha256' }
    challenge: { type: string, pattern: '^[0-9a-f]{32}$', description: The confirm challenge, or the apply challenge of a validated transaction. }
Approval:
  type: object
  additionalProperties: false
  required: [key_id, scheme, signature]
  properties:
    key_id: { $ref: '#/components/schemas/Sha256' }
    scheme: { enum: [ed25519, webauthn] }
    signature: { type: string, maxLength: 1024 }
    authenticator_data: { type: string, maxLength: 1024, description: WebAuthn only. }
    client_data: { type: string, maxLength: 2048, description: WebAuthn only. }
```

routerd builds the statement from its own state and checks the signature against
that. It never accepts a statement sent by Core as true. The confirm challenge
exists only after the apply, so nobody can collect a confirm approval in advance,
and it cannot be used for another device, boot or transaction. An `apply` approval
uses a separate challenge that `tx.get` returns for a validated transaction. It
allows the apply and never counts as a confirm.

**Two kinds of approver key:**

- **Standalone signer** (`ed25519`). A small program that Core does not
  serve, `panoptikon-signer`. It gets the plan with the device's own signature, checks that signature
  against the device key it stored at enrollment,
  shows the affected resources and signs after the operator agrees. Core only
  carries the bytes.
- **Passkey** (`webauthn`). The browser signs with a hardware or platform key. The
  WebAuthn challenge is the SHA-256 of the bytes that a standalone signer would sign,
  and routerd checks the
  relying party ID, origin, user presence and user verification. This needs a
  domain name and HTTPS. It is not available when the UI is opened by IP address.

Every routerd has a device key for these signatures, also a co-located one that
needs no certificate for its Unix socket. Approver keys are added and removed only
with `ctl` on the device. Core cannot add
one. If no key is enrolled, only `local` can confirm. That is inconvenient and
safe, and the UI has to explain it before the operator applies anything.

**Encoding.** A public key is 32 raw bytes and an `ed25519` signature is 64, each in
standard base64 with padding. No other spelling is accepted. `key_id` is the SHA-256 of
the 32 raw bytes. Verification is strict: the scalar has to be reduced, and a public key
of small order or with a second encoding cannot be enrolled. A key that is no point of
the curve is not recognized at enrollment. No signature fits it, so the operator has to
compare the printed `key_id` with the one that the signer shows. Signing with a private
key has to take constant time. Verification has only public input, so this does not
apply to it. The device signs a plan in
the same way as an approver signs a statement: the domain string
`panoptikon-routerd/plan/v1`, a zero byte and the canonical JSON of the plan without
`device_signature`.

**Encoding of a passkey approval.** Only ES256 is accepted: ECDSA over P-256 with SHA-256.

| Field | Content, in standard base64 with padding |
|---|---|
| `key_id` | Not base64: the SHA-256 of the 65 bytes of the public key, in hexadecimal |
| `signature` | ASN.1 DER, as `AuthenticatorAssertionResponse.signature` has it. The form of WebCrypto with 64 bytes is refused. |
| `authenticator_data` | `authenticatorData`: 37 bytes, and more only with extensions |
| `client_data` | The bytes of `clientDataJSON` as the browser made them. The signature covers their hash, so nobody may write the JSON again. |

The public key is the uncompressed point, `0x04`, x and y, 65 bytes. These are the last 65
bytes of what `getPublicKey()` returns at the registration. A key that is no point of the curve
cannot be enrolled. routerd accepts an approval if all of this holds, and otherwise answers
`approval_invalid`:

1. `client_data` is one JSON object, with no repeated field among those that count. Unknown
   fields are allowed, because browsers add some.
2. `type` is `webauthn.get`.
3. `challenge` is SHA-256 over the domain string, a zero byte and the canonical statement, in
   base64url without padding.
4. `origin` is, character by character, one of the origins that were enrolled with the key.
5. `crossOrigin` is absent or `false`, and there is no `topOrigin`.
6. The first 32 bytes of `authenticator_data` are the SHA-256 of the enrolled relying party ID.
7. The flags have user presence (`0x01`) **and** user verification (`0x04`). They do not have
   attested credential data (`0x40`), which belongs to a registration, and not a backup state
   (`0x10`) without backup eligibility (`0x08`). There are bytes after the first 37 if and only
   if the flags have extensions (`0x80`). What is in the extensions is not looked at.
8. The signature fits `authenticator_data` followed by the SHA-256 of `client_data`.

The relying party ID and the origins belong to the key. `ctl` stores them together and there is
no other way to set them, so a new domain name means a new enrollment. The relying party ID is a
domain name with at least two labels. An origin is `https://NAME`, or `https://NAME:PORT` as
WebAuthn allows, where `NAME` is the relying party ID or below it. HTTP, an IP address, a path, a
slash at the end and the default port 443 are refused at enrollment, because no browser sends
them for a passkey that could be used. The signature counter is not checked. The challenge
already limits a signature to one change, and synced passkeys do not count.

`approvers.json` has the keys in this form. `webauthn` is absent without passkeys, so a list from
CC-5 stays valid, and a version from before CC-6 refuses a list with one:

```json
{"ed25519": ["<32 bytes>"],
 "webauthn": [{"public_key": "<65 bytes>", "rp_id": "gateway.example.test",
               "origins": ["https://gateway.example.test"]}]}
```

**The standalone signer.** `panoptikon-signer --dir DIR` runs on a machine that Core cannot
write to. It opens no connection. Its directory has mode `0700` and two files:

| File | Content |
|---|---|
| `operator-key` | The private key, mode `0600`. `init` makes it and never replaces one. A file that others can read is refused. |
| `devices.json` | `{"format": "panoptikon-signer/devices/v1", "devices": [{"device_id": "...", "public_key": "<32 bytes>"}]}`. An ID has one key and a key has one ID. `device enroll` refuses another key for a known ID until `device remove`. |

The setup needs both consoles once. `public-key` prints the ID and the key for
`ctl --offline approver enroll` on the device. `ctl --offline device-key` prints the device ID, the
ID of the key and the key for `device enroll`. It is the line that `device list` shows afterwards.

Core gives the operator a file, and `sign` returns the `Approval` as JSON:

```json
{"format": "panoptikon-signer/request/v1",
 "plan": {},
 "statement": {}}
```

`plan` is the whole result of `config.plan` with its `device_signature`, and `statement` is the
whole `ApprovalStatement`. The plan has to be the one from before `tx.stage`: a later
one has another `head_generation`. Core has to keep it for the confirm. An unknown or repeated
field, or an array in place of an object, is refused at every depth, because it would be signed
and not shown. The signer refuses the request unless all of this holds:

1. `statement.device_id` is pinned, and the plan has a valid signature of that key over
   `panoptikon-routerd/plan/v1`.
2. The plan is valid, has no diagnostics and changes something.
3. `store_epoch` and `base_generation` are `base.store_epoch` and `base.confirmed_generation` of
   the plan, and `generation` is the number after `base.head_generation`.
4. `plan_digest` is the one of the plan.
5. `plan_digest` is also the SHA-256 of the canonical JSON of an object with `base`,
   `capability_digest`, `affected`, `risk`, `management_touched`, `external_effects` and
   `state_diff` (`null` if there is none) from the plan, and `document_digest` from the statement.
   The plan has no document digest, so this ties the document to it.

**A plan belongs to one state of the device.** A plan compares the document with what the device
runs, so the same document can have a harmless plan at one moment and a harmful one at another.
Two rules keep a compromised Core from showing the wrong one:

- The digest of a transaction comes from the evaluation at `tx.stage`, over the same fields as
  above, and `tx.apply` computes it again. A plan that the device has signed at another time and
  that names other resources, another risk or other effects has another `plan_digest`, so the
  signer refuses it for this transaction. This also covers a change of the local policy and a
  device that somebody has changed outside of routerd.
- `config.plan` is refused with `transaction_open` from the apply of a change to its decision,
  and with `write_blocked` or `store_unavailable` while the guard could not go back. Otherwise
  Core could apply the harmful part of a document without an approval, and get a signed plan for
  all of it that shows the harmless rest only.

Then it shows the new values, the device and its key, the purpose, both generations, the risk
class, the management path, the affected resources, the external effects, the digests and the
challenge. Everything but printable ASCII in a text of the plan is escaped. The operator types
`confirm` or `apply`, at a terminal. `--yes` skips the question and is for tests. `boot_id`,
`transaction_id` and `challenge` are not in a plan. Only the device can check them, and it
compares the signature with its own.

**The new values.** With the resources and the fields alone, a compromised Core could put another
firewall rule in the place of the one that the operator wants: the resource, the field and the risk
are the expected ones. So the device describes the values in `state_diff`, and the signer shows it:

```text
~ firewall.filter.rules[00000000-0000-4000-8000-000000000002].action: "accept" -> "drop"
+ dns.resolver.host_overrides[nas.example.test]: added as 2 of 2
+ dns.resolver.host_overrides[nas.example.test].addresses: ["192.0.2.30"]
~ wan.pppoe.password: <secret in slot pppoe-password> -> <secret in slot pppoe-new>
```

- It compares the document with what the device runs, like the rest of the plan. The same input gives
  the same text.
- Two documents with different resources never have the same text for one running configuration. A
  new or moved item comes with its place, because the first firewall rule that fits decides.
- It never has a secret. A document has only the name of a slot, and this name is what is shown. The
  text has only fields that are in a list in the code. The value of any other field, such as one of
  a later schema, is `<redacted>`.
- It is complete or absent. It is absent if it is longer than 262144 bytes as a JSON string, or than
  half a frame of the device. A text that is cut could end before the line that matters, and Core
  decides how much comes before it. It is also absent if the document is not valid, because nobody
  can approve that, and the findings need the space in the frame. An empty text means that no value differs. Three things are
  not in it: the `requires` list of a document, which changes nothing on the device, whether a
  section is absent or `managed: false`, which means the same, and what the platform had configured
  in a section that routerd takes over.
- `plan_digest` and the signature cover it. Another value in the same field is another plan, for
  the signer and for `tx.apply`.

The signer escapes the text and breaks its long lines itself. Every row has a mark, so a long
description cannot look like a line of the signer.

**Whoever shows this text has to escape it.** A description can have every character but ASCII
control characters. The confirm UI (CC-7) and every other reader have to escape marks that change
the direction (such as U+202E), C1 control characters (U+0080 to U+009F) and the line ends U+2028
and U+2029. Otherwise a description can change how the values next to it look. The confirm UI shows
them as `\u{202E}`, in every text of a change and not only in this one. It escapes U+061C, U+200E,
U+200F, U+202A to U+202E and U+2066 to U+2069, U+2028 and U+2029, U+007F to U+009F, and U+0000 to
U+001F except the line feed and the tab. Letters of a script that is written from right to left stay
as they are, but every value is isolated (`<bdi>`), so they cannot turn round the old and the new
value next to them. The order within one value is that of its script. The diffs are drawn without
ligatures, because an arrow of the font can point the wrong way next to such letters.

**A plan without a `state_diff` is not signed.** Core decides how long a document is, so it can
always make one that the device does not describe. `sign` therefore refuses a plan without a
`state_diff`, in every risk class and also with `--yes`. The one way around it is
`--expected-document-digest`, with the SHA-256 of the canonical JSON (RFC 8785) of the document. The
operator computes it with `panoptikon-signer digest --document FILE`, from a document that they have
from a source other than Core. The file has the desired state and nothing else. `digest` reads it as
the device does and refuses one with an unknown or repeated field or an array in place of an object,
because its digest would be one for something else than what is written there. The digest that
`inspect` shows is the one that Core asks for, so to copy it from there proves nothing. If the option
is given, another document is refused in any case, also if there is a `state_diff`. `inspect` still
shows a plan without a `state_diff`, with a warning at the end, next to the digest.

**Gate.** Until the device signed a `state_diff` and the signer showed it, nobody could claim that an
approval protects a `high` change against a compromised Core. Both are **current on the simulated
device**. The claim for a device that forwards packets stays **blocked** on its write path (CC-8b
to CC-8d, and a routerd that uses the one of CC-8a) and on CC-13. For a plan without a `state_diff` it holds only as far as the operator got the
expected digest from somewhere else.

**The confirm UI (CC-7).** If a change needs `operator_signed` and Core reports what can be signed,
the details of the change offer both ways. Core does not report it yet, so the names of these fields
of the change resource are provisional:

| Field | Content |
|---|---|
| `signing_request` | The whole request of the signer. Or `plan` and `approval_statement` with its two parts. If there is a plan, only its `state_diff` is shown, and never the one next to it, also if the plan has none or cannot be used. |
| `webauthn_challenge` | Optional. The challenge in base64url without padding. If there is a statement, the page computes the challenge from it and refuses another one. |
| `passkeys` | A list of `{credential_id, key_id, rp_id}`. An assertion names the credential and not the public key, so without this list the page cannot tell the `key_id`. `approvers.json` has no credential ID, so Core has to keep it from the registration. An `rp_id` that no key can be enrolled for is ignored. If the host has keys of more than one relying party, there is a button for each, because one prompt can ask for one only. |

- **Signer.** The page refuses a request that the signer would refuse for its form, because plan
  and statement do not fit together, or because the plan is not valid or changes nothing. It also
  refuses one for another generation or for `apply`. It writes only
  ASCII into the file. An approval is checked for its form when it is pasted or opened. It is sent as
  `{"approval": {...}}` with the confirm, and only for the statement that it was made for: a new
  challenge drops it, and so does the answer `approval_invalid`.
- **Passkey.** The button is there only on an HTTPS page with a domain name of at least two labels,
  and only if the device sent its values. `localhost` does not count, because no key can be enrolled
  for it. Otherwise the page says why, and names the signer and `ctl confirm`. The browser is asked
  only when nothing but the signature is missing.
- The page does not check the signature of the device, and says so. A page that a compromised Core
  serves could claim anything about it.

**Status of CC-5, CC-6, CC-7 and CC-12 for approvals.**

| | What |
|---|---|
| **Current**, in the simulator mode of `panoptikon-routerd` | `ed25519` and `webauthn` approvals for `confirm` and `apply`, checked against the keys in `approvers.json` in the state directory. A list that is damaged or has another form stops the start. `ctl --offline approver` enrolls, lists and removes them. Without a key every `operator_signed` confirm fails with `approval_invalid`. The `local` confirm: `ctl confirm` through `admin.sock`, which only UID 0 can use. It needs no key and no path evidence, also if the change touches every management path. `ctl reset-exposure` resets the exposure limit the same way, and the journal records it. The exposure limit (3 changes or 3600 s) is counted from the journal, so it survives a reboot. |
| **Current**, in every mode with a state directory | The device key with its recorded fingerprint, and its signature on plans with their `state_diff`. `ctl --offline device-key` shows the device ID and the public half. |
| **Current**, as a program for an operator | `panoptikon-signer`: `init`, `public-key`, `device enroll`, `device list`, `device remove`, `inspect`, `sign` and `digest`. Its `apply` and `confirm` approvals are accepted by the simulator mode of `panoptikon-routerd`, over the Unix socket and over mTLS. It is not packaged. |
| **Current**, in the web UI | The escaped `state_diff` with a warning if the device sent none, the request file for `panoptikon-signer`, the import of its approval, and the confirm with a passkey. `panoptikon-signer` reads the request file in its own tests. A real Chromium with a virtual authenticator has made a passkey approval, and the test checks it by the rules above with code of its own, not with routerd. All of it runs against a simulated API: no Gateway sends these fields, and the proxy of the Controller refuses a confirm with an `approval`. |
| **Planned** | Core that talks to routerd: it sends plan, statement and passkeys to the UI and hands the approval over as `tx.confirm`. The page that registers a passkey. A change of the approver keys and of the local policy through `admin.sock`. |
| **Blocked** | Any claim for a device that forwards packets. No program has a write path to a real network configuration. The one for DNS and DHCP (CC-8a) is a library, and the others are CC-8b to CC-8d. So the claim that an approval protects a `high` change against a compromised Core is one for the simulated device only. A signer key in a hardware token is out of scope for now. |

A change of the approver keys needs a stopped routerd, because `admin.sock` has no request for it
yet. The new list counts from the next start.

**The key of a device does not change by itself.** The first start writes `device-key` and
then `identity.json` with its fingerprint. If it is interrupted in between, the next start
goes on with the same key. After that, a key that is missing or has another fingerprint
stops the start, and so does a directory that has a device ID and no such record. An
operator restores the file, or uses `ctl --offline new-device-key` and tells every signer
the new key. Every `new-device-key` makes another key. After an error or a timeout the
operator first compares `ctl --offline device-key` with the previous fingerprint, and gives
the signers only the key that is confirmed as the last one.

**A restore can lose the record of the identity.**

| What is lost | What happens |
|---|---|
| Only `identity.json`, and there are saved events | routerd stores events only after its identity, so the device was initialized. It does not start and gets no random ID, because Core would refuse that with an identity mismatch. The operator restores the file, or starts routerd with `--device-id` and the ID that Core knows. That makes the record again with the same key. A device certificate names the ID too, so with one the record is made again without a question. |
| `identity.json` and `device-key`, and there are saved events | The device does not start, also with a given ID. The operator restores the files or begins with an empty state directory. |
| `identity.json`, and there are no saved events | This looks like an interrupted first start. A key that is there is kept. Without a given ID the device gets a new random one, and Core refuses it. There are no saved events after a crash, in a copy of a running device, and in the read-only Linux mode. A store or a list of approvers proves nothing, because the settle step and `ctl` can make them before the first start. The way back is to stop routerd and restore the file. |
| The whole state directory | The device counts as new. |

Until there is a backup of the device identity, an operator who relies on a restore keeps the
device ID and the fingerprint of the key somewhere else.

**What this needs from the operating system.** The guarantee that Core cannot change the
approver keys has two parts. The protocol has no request for it, and P-31 tests that over
both transports. The other part is that Core cannot write to the state directory. For that
Core and routerd need separate service accounts, and every directory above the state
directory has to belong to root or to the account of routerd. File modes do not separate
two processes of one user. The simulator tests run both as one user, so they say nothing
about this part. It has to be tested with the packages (CC-4), before anybody claims it.

**What the resolution does not cover:**

| Remaining risk | Limit |
|---|---|
| A passkey user trusts a page served by the compromised Core. It can show a harmless diff and request a signature for a harmful one. | One real user gesture per change, no unattended confirm. The standalone signer shows the plan that the device signed. It removes this risk for the changed resources, the risk class, the effects and the values. It refuses a plan without a `state_diff`, unless the operator brings the digest of the document. Local policy can require it for `high`. |
| Core applies a harmful policy without confirming it, again and again | **Exposure limit.** After three reverted transactions in a row without an approval, or 3600 s of pending time in total (proposed), routerd refuses `tx.apply` from Core with `unconfirmed_budget` unless the request carries a signed `apply` approval. A remote Edge therefore stays manageable without a visit. Only a change confirmed with `operator_signed` or `local`, or `ctl`, resets the counters. They survive a reboot. |
| Harm inside one window | Up to the length of the window. Local policy can require the signed `apply` approval for every change. Off by default, since it doubles the prompts. |
| A passkey enrolled through a Core that was already compromised | Enroll on the console, or compare the fingerprint on a second device |
| Stolen approver key | Remove it with `ctl`. An attacker also needs a Core session with `change`. |

### 9.4 Health policy

The health policy lets a `low` change finish without a person, if the owner of the
device enabled it. It never confirms a `high` change. routerd accepts it only if
all of these hold:

1. The transaction is `low` and touches no management path.
2. A control session was opened after the apply.
3. At least 60 s have passed since the apply finished.
4. Every check that passed just before the apply passes in three rounds in a row,
   10 s apart. A check that failed before the apply does not block and is reported.

| Check | Passes when |
|---|---|
| Resolver | A query to the managed address, not loopback, returns the expected answer for a changed name and for one upstream name |
| DHCP | The daemon holds its socket and its loaded configuration matches the artifact |
| WAN | The next hop answers. If the ISP does not answer probes, two configured targets are used instead. |
| Management | `verify` finds the management rules, address and route unchanged |
| Drift | `verify(candidate)` still matches |

routerd runs the checks with the probe helper of P§5.2. Core sees the results and
cannot send its own. For an operator the same results are advice: the UI shows a
regression next to the Confirm button and the journal stores what was failing at
the time. A person may accept a WAN that is down. The policy may not.

A health failure does not end the window early. The operator may be fixing the
cause, and the deadline still ends the transaction.

### 9.5 UI contract

While a transaction is pending, every page shows:

- a countdown based on `remaining_ms` from the device, updated on each `tx.get`, and
  counted locally with the browser's monotonic clock. The browser's wall clock is
  not used;
- the affected resources in concrete terms, for example "NAT: TCP 443 on WAN",
  "LAN: DHCP range", with the disruption of each;
- whether a management path is touched and which second path the confirm needs;
- external effects from [section 7.4](#74-effects-that-a-revert-cannot-undo);
- health results against the state before the apply;
- which evidence is missing. Confirm is disabled until it can succeed;
- **Revert now**, always enabled.

If the UI loses contact, it says so and says that the device will revert by itself
at the end of the window. It does not show the change as failed or as applied. When
the countdown reaches zero it shows "waiting for the device" until `tx.get` returns
the outcome.

## 10. Mandatory failure cases

Notation: base generation 41 is the LKG and generation 42 is the candidate. Every
row ends in S1 unless stated otherwise. Test IDs refer to
[section 13](#13-test-matrix).

### 10.1 Core killed before and after apply

| Moment | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| Before `tx.stage` arrives | None | LKG 41, no `tx.json` | Core finds its stored ID. `tx.get` returns `transaction_unknown` and the revision is unchanged, so nothing happened. | P-01 |
| After `validated`, before `tx.apply` | `validated → reverted`, reason `stage_expired`, after 300 s | LKG 41, `head` 42 | None needed. Core stages again under a new ID. | P-01 |
| During the apply | `applying → applied`, then `→ reverted` at the deadline | LKG 41, `tx.json` until the revert ends | The apply does not depend on Core and finishes. No confirm arrives. The guard restores 41. | P-02 |
| After the apply, Core returns in time | `applied-pending → confirmed` if the operator confirms | LKG slot 42 | Core reconciles, shows the time that is left and waits for the operator. It never confirms by itself. | P-02 |
| After it sent `tx.confirm` | `confirmed` if K8 finished, else `reverted` | Slot 42, or slot 41 with `tx.json` | `tx.get` tells which | P-03 |

### 10.2 routerd killed before and after apply

| Moment | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| Before `tx.json` (K1 to K3) | `→ reverted` or an incomplete generation | LKG 41, `head` 42 | The restarted routerd closes the transaction. The packet path was not touched. | P-04 |
| Between `tx.json` and the acknowledgement (K4) | `→ reverted` | LKG 41, `tx.json` phase `applying` | The guard sees the free lock and closes it at once. This is the window that #1017 dealt with in v0. | P-04 |
| In the middle of the apply (K6) | `applying → reverted` | Same | The lock is free while the phase is `applying`. The guard restores 41 without waiting for the deadline. | P-05 |
| After the apply (K7) | Stays `applied-pending`, then `confirmed` or `reverted` | `tx.json` phase `applied` | systemd restarts routerd. It reads the record, changes nothing, creates a new challenge and accepts a confirm in the time that is left. If it stays down, the guard reverts at the deadline. | P-06 |
| During the confirm (K8) | `confirmed` or `reverted` | Slot 42 or slot 41 | The guard reads the slot under the lock and follows it | P-07 |
| Stuck, not dead | `→ reverted` | As at the moment it got stuck | Fencing, [section 5.3](#53-fencing-a-stuck-routerd) | P-08 |
| Guard killed as well | Same outcome, later | Unchanged | systemd restarts it. The check timer covers the time in between. | P-09 |

### 10.3 Control channel dropped

| Moment | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| Before `tx.apply` arrives | `validated → reverted` | LKG 41 | Same as 10.1 | P-10 |
| After the apply, because of the change | `applied-pending → reverted` at the deadline | LKG 41 | No new session, so no challenge and no confirm. After the revert the Edge connects again and reports `reverted`, reason `deadline`. | P-10, H-06 |
| After the apply, for another reason, back in time | Stays pending | `tx.json` | A new session shows the challenge again. The deadline did not move. | P-10 |
| No transaction open | None | LKG 41 | Forwarding continues for as long as needed. Core marks its data stale. | P-11 |

### 10.4 Management rule accidentally denied

| Variant | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| The document would drop or redirect a declared management path | `staged → failed`, `local_policy_violation` | LKG 41 | Refused before arming | P-12 |
| A path the operator uses but never declared | `applied-pending → reverted` | LKG 41, `tx.json` until the revert ends | Core drops old connections, the operator cannot reconnect and cannot confirm. The guard reverts. | P-13 |
| Only the established session still works | `applied-pending → reverted` | Same | The confirm is refused with `path_evidence_insufficient`, because its socket is older than the apply | P-13 |
| Confirmed anyway, for example over the console | `confirmed` | Slot 42 | The operator uses the out-of-band path and `ctl restore --generation 41`, which is a new transaction | P-14 |

### 10.5 WAN or LAN interface renamed or misconfigured

| Variant | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| The document names an interface that does not exist | `staged → failed` | LKG 41 | routerd compares names with observed links. `nft -c` alone would accept the name. | P-15 |
| WAN and LAN swapped | `staged → failed` for a management interface, otherwise `applied-pending → reverted` | LKG 41 | Local policy knows the management interface by hardware identity, not by name. Compared at the stage and again at the apply. | P-15 |
| Wrong address, VLAN or MTU that passes validation | `applied-pending → reverted` | LKG 41 | No path evidence, or a WAN regression in the UI. Revert at the deadline. | P-16 |
| Link fails to configure during the apply | `applying → reverted` | LKG 41 | [Section 7.2](#72-partial-failure) | P-16 |
| The kernel or hypervisor renames a NIC without a transaction | No transaction. Boot goes to S1 or **S2**. | LKG 41 | Packaged link files pin names to hardware identity. If the management identity still does not match, the device starts the recovery profile. It does not guess which port is the WAN. | P-17 |

### 10.6 Invalid nftables, route, DHCP or DNS input

| Input | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| Schema error, unknown field, unsupported feature | None. No generation is allocated. | LKG 41, `head` 41 | Typed error with the path | P-18 |
| `nft -c`, `unbound-checkconf` or `dnsmasq --test` refuses the artifact | `staged → failed` | `head` 42 | `adapter_check_failed` with the cleaned checker output | P-18 |
| Route with an unreachable next hop, DHCP range outside the prefix | `staged → failed` | `head` 42 | Cross-resource rules | P-18 |
| Passes the check and is refused by the kernel or daemon at load | `applying → reverted` | `tx.json`, then removed | The step fails, the guard restores the whole LKG | P-19 |
| Loads, but does not work | `applied-pending → reverted` | Same | A health regression is visible. Without a confirm it reverts. | P-19 |

### 10.7 Reboot and power loss while pending

| Moment | Transition | On disk after power returns | Recovery | Test |
|---|---|---|---|---|
| During the apply or after it (K4 to K7) | `applied-pending → reverted`, reason `reboot` | Slot 41, `tx.json` | The settle step selects 41 before the network starts. It needs no clock, network, Core or database. | P-20, H-02 |
| During the confirm write (K8) | `confirmed` or `reverted` | Exactly one valid newest slot | Both are allowed. Core reads the outcome. | P-21, H-03 |
| During the revert | `→ reverted` | Slot 41, `tx.json` phase `reverting` | Boot selects 41. The interrupted restore no longer matters. | P-20 |
| During the settle step | Same as the first row | Unchanged, or `tx.json` already removed | The step can run again from the start. On Edge the copy to `/etc/config` repeats. | P-22, H-04 |
| Several power cuts in a row | Same | Same | Same result every time | P-22, H-04 |
| Power loss damages the newest slot or an artifact | S1 with the older slot or the copy, otherwise **S2** | One valid slot or one valid copy | [Section 4.4](#44-storage-faults) | P-23 |

### 10.8 Expired transaction after a wall-clock or time-sync anomaly

| Anomaly | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| NTP step forward or back while pending | None from the step. The deadline acts as planned. | `tx.json` with a boot-scoped deadline | The decision never reads wall time | P-24 |
| Reboot with a clock years in the past or future | `→ reverted`, reason `reboot` | Slot 41 | Presence of `tx.json` decides, not its age | P-24, H-05 |
| No RTC, NTP reachable only through the WAN | Same | Same | Boot does not wait for time. TLS follows the rule for unsynchronized clocks in P§6.3. | H-05 |
| Boot-scoped clock unreadable | Before the apply `→ failed`, `arm_failed`. While pending `→ reverted`. | LKG 41 | No fallback to wall time | P-25 |
| User-space restart that keeps the boot ID | `→ reverted` | Slot 41 | The settle step ignores the boot ID, then the guard verifies the live state | P-26 |
| VM paused and resumed while pending | `applied-pending`, then normal | `tx.json` | The remaining time continues or has already passed. No confirm without a new session. | P-27 |
| Confirm arrives as the deadline passes | Exactly one of `confirmed` or `reverted` | Slot 42 or slot 41 | The lock orders both. A confirm that takes the lock after the deadline gets `transaction_expired`. | P-07 |

### 10.9 Stale Core with an older desired-state generation

| Variant | Transition | On disk | Recovery | Test |
|---|---|---|---|---|
| Core restored from an old backup sends `tx.stage` for base 38 | None | LKG 41 unchanged, refusal in the journal | `stale_generation`. Core fetches what it missed (P§8.4, row 6). | P-28 |
| It sends `tx.apply` for a plan made before another change | `validated → reverted` later | LKG 41 | Revision and plan digest are checked again at apply | P-28 |
| It sends an old `tx.confirm` | None | Unchanged | Transaction, boot and challenge do not match | P-28 |
| A transaction was open when Core was restored | Stays pending | `tx.json` | Core shows it as foreign and does not decide it. Without an approval it reverts. | P-29 |
| Two copies of Core connect | None | Unchanged | `core_instance_conflict` blocks writes (P§7.4) | P-29 |
| The device disk was restored from an older snapshot | None | Older LKG with an older `head` | Core sees a lower generation, or the same number with another digest, and blocks writes (P§8.4, row 7). The device forwards on the LKG it has. | P-30 |

## 11. Recovery

No step in this section needs Core, its database, the UI or a network connection.

### 11.1 `ctl` on the device

`panoptikon-routerd ctl` runs as root through `admin.sock`. If routerd is not
running, `ctl --offline` takes the engine lock and works on the store directly
with the same library.

| Command | Effect |
|---|---|
| `ctl status` | LKG, open transaction, time left, write blocks. Offline also the last outcomes |
| `ctl revert`, `ctl confirm` | Decide the open transaction. `confirm` shows the affected resources first. |
| `ctl reset-exposure` | Count the unconfirmed changes from zero again ([section 9.3](#93-compromised-core-resolution-of-884-113)) |
| `ctl restore --generation N` | Stage and apply an old generation as a new one, with the normal window |
| `ctl recovery enter`, `ctl recovery leave` | Switch to the recovery profile and back to the LKG |
| `ctl backup`, `ctl import` | [Section 11.5](#115-backup-restore-and-provenance) |
| `ctl factory-reset` | [Section 11.4](#114-factory-reset) |
| `ctl resolve --keep lkg\|running` | Proposed. Decide about a tainted store, see below |
| `ctl approver list`, `ctl approver enroll`, `ctl approver remove` | The keys whose signature can confirm a change ([section 9.3](#93-compromised-core-resolution-of-884-113)) |
| `ctl device-key` | The ID and the public key of the device, for a standalone signer |
| `ctl new-device-key` | Give the device a new key after a loss, and keep its ID |

**Status.**

| | What |
|---|---|
| **Current**, through `admin.sock` | `status` with any routerd that has `--admin-socket PATH`. `confirm`, `revert` and `reset-exposure` on the simulated device. With `linux-readonly` no change is ever open, and `reset-exposure` is refused with `operation_unsupported`. |
| **Current**, only as `ctl --offline` | `status`, `resolve`, `backup`, `import` and `factory-reset` on the simulated device, and `approver`, `device-key` and `new-device-key` on the state directory of any routerd |
| **Planned** | `restore` and `recovery`. The approver keys, the local policy and `resolve` through `admin.sock`. A packaged path for the socket |
| **Blocked** | Any claim for a device that forwards packets. No program has a write path to a real network configuration. The one for DNS and DHCP (CC-8a) is a library, and the others are CC-8b to CC-8d. |

**`admin.sock`.** `panoptikon-routerd --admin-socket PATH` makes a second Unix socket next to the way
to Core. `ctl --admin-socket PATH` uses it.

- It has mode `0600`, and `SO_PEERCRED` decides on top of that. Only UID 0 gets in, as principal
  `local:admin`. Everybody else gets `peer_not_authorized` and a closed connection, also the user of
  routerd, who owns the file. No option and no file names another user. The socket of Core refuses
  UID 0 as before.
- A directory that is made for it has mode `0700`. An existing one has to belong to root or to
  routerd, and nobody else may be able to write it.
- `ctl` checks the path before it connects: absolute, without a link in a directory or at the end, and
  a socket. Every directory above the one of the socket has to belong to root, and others may write
  one only if it is sticky and the next one belongs to root. So `/run/panoptikon-routerd/admin.sock` is
  fine, and a path below `/tmp/NAME` or a home is not, if somebody else owns that. After it has
  connected, whoever listens has to be the owner of the directory, unless that is root.
- The grants are `observe` and `decide`. There is no `change`, because an apply of `local:admin` needs
  no approval and does not count for the exposure limit. `ctl restore` will need it.
- Core and the administrator have one session each. A new session replaces the old one of the same
  peer and never the one of the other peer. So a `ctl` that hangs keeps no other one out. One that
  loses its session to another `ctl` waits 0.5 s and connects again. The telemetry streams belong to Core, so `telemetry.subscribe` is refused here.
- Nothing here waits for a reading of the host. Core gets a new reading for its handshake and its
  status, which can take 8 s if the host hangs. The administrator gets the answer from the last one,
  so that a host that hangs cannot keep anybody from `confirm` or `revert`. The open change is in the
  store and is always the current one. Drift and capabilities can be 5 minutes old, or as old as the
  open change.
- When an apply finishes, `post_apply` ends this session too. The next one shows the challenge and can
  confirm at once. The path evidence of [section 9.2](#92-path-evidence) is not
  asked for, because it stands for an operator who is somewhere else.

`ctl confirm` shows the transaction, the generations, the risk, the management path, the resources,
the digests and the challenge, with everything but printable ASCII escaped. The operator types
`confirm` at a terminal. `--yes` skips the question and is for tests. Then a second session sends the
confirm with the challenge that was shown, so another change cannot be confirmed by mistake. It does
not show the new values, because there is no plan while a change is applied. An operator who needs
them compares the document digest with `panoptikon-signer digest`.

`ctl revert` needs no question and waits until the guard has finished, 30 s at most. `ctl
reset-exposure` works while a change is staged, so that Core can apply it then. It is refused from the
apply of a change to its end. If a part of the journal is damaged, the limit
counts as used up after it too, and the command says so.

`ctl --offline status` only reads. It takes no lock, so it also works next to
routerd and the guard, and it gives up on storage that hangs. It names what it could
not read and then ends with exit code 3. `--json` prints the same in a stable form. A
damaged record is reported as unknown and not as a negative answer. This includes
the record that tells whether routerd runs.

A child process does the work of each command, because a thread in `D` state would
keep the command itself from ending. The command waits for a limited time and then
kills the child, and the child also ends with the command. A write that is stuck
keeps its locks until it has ended. For `resolve`, `import` and `factory-reset` these are the
engine lock and the lock of the state directory. `backup` takes no lock on the device. A change of the approver keys or of the device key takes only the lock
of the state directory. While it is stuck, routerd and the settle step cannot start. A guard
that runs does not need this lock and can still revert.

The offline commands run as the user of routerd, because the store accepts only
files of one user. Whether `ctl --offline` started by root changes to that user by itself
is open.

#### 11.1.1 Proposal: deciding about a tainted store

> **Proposal**, added with
> [#1056](https://git.oklabs.uk/BeFeast/panoptikon/issues/1056). Sections 4.4 and
> 5.3 say that an operator decides, and not how.

The state: a confirm hung at K8, the guard restored the old LKG from memory, and
later the slot turned out to name the candidate. The store and the device
disagree, the taint marker is set and every change is refused.

`ctl --offline resolve --keep <side>` ends it. The side has no default.

| Side | Meaning | Result |
|---|---|---|
| `lkg` | The confirm counts | The LKG of the store is loaded and verified. This is what a reset of the machine would do. |
| `running` | The restored configuration counts | The base of the confirmed generation gets a **new** generation number and becomes the LKG. The packet path does not change. |

- **A new number**, because Core takes a lower confirmed generation for a diverged
  history (P§8.4, row 7). A higher one is an ordinary local change (row 6).
- **`running` needs a stored generation.** The live state has to match the
  generation before the confirm. If somebody has edited the device since, only `lkg`
  is accepted, and the edit can be staged as a normal change afterwards. On
  OpenWrt `running` is also refused if the confirmed change took over sections of
  the platform, because `/etc/config` has lost those.
- **No confirm window.** T6 forbids an unguarded apply. `running` applies nothing, and
  `lkg` loads a generation that was already confirmed. It has no automatic way back.
  An operator who may lose access with it needs the console, as for a reset. The help
  and the status say so.
- **T2 for `running`.** The slot is written once, by this command and nothing else.
  It is the second write that can name a new LKG, next to K8.

Order of writes, under the engine lock:

| # | Write | Crash right after it leads to |
|---|---|---|
| 1 | Only `running`: `head`, then the generation and its manifest | Number burned, still tainted. The operator repeats the command. |
| 2 | Journal: `taint_decided` | Still tainted. The operator repeats the command, with either side. |
| 3 | Only `running`: LKG slot | Store and device agree. The marker is left, and repeating the command removes it. |
| 4 | `boot-ok` with the request to verify | The guard finishes: it compares the live state with the LKG, restores it if it differs, and does the rest |
| 5 | `active`, on Edge `/etc/config`, LKG copy, journal `taint_resolved`, marker removed | Same |
| 6 | `boot-ok` verified | Done |

The command does steps 4 to 6 with the code of the guard, so there is still one
restore path. The guard reads `boot-ok` and `tx.json` again under the lock, so one
that was delayed does not act on an old request. It removes the marker only after it
could read the journal and record the end of the decision. The command reports success
only after it has read that the live state is verified and the marker is gone.

A reboot at any point follows the slot, and the settle step closes the decision in the
journal. The entry names the side that took effect: `lkg` if the slot was not written.

`lkg-copy/` is written after `/etc/config`, and a confirm keeps `tx.json` until then. So
without `tx.json` a copy of an older generation than the LKG proves that `running` was
interrupted after step 3, also if the journal entry is damaged or cannot be read. The
settle step or the guard then finishes the work. If the journal may miss an entry and the
copy is damaged too, nothing proves what `/etc/config` has, and Edge starts the recovery
profile. An append that was cut short is not a damaged entry.

`active` names what the boot selected, and a confirm does not change it. The network step
therefore refuses a selection if the LKG is a newer generation, and leaves the device as it
is. Before this proposal it loaded the recovery profile. It still does if the LKG is an
older generation than the selection, because then the selected slot was damaged.

The comparison after a boot has a limit of its own for store I/O (8 s, one operation 1 s),
because it reads more than a revert. The guard asks for it only with the engine lock and
after it has read that no transaction is open. No transaction can start before it gives
the lock back, so no deadline can pass meanwhile. The limits for fencing and reverts stay.

It is refused, and changes nothing, without a taint marker, with an open transaction,
while the store does not answer, while another process has the engine lock, and
while routerd runs, because routerd has the generations in memory, or while nobody can
tell whether it runs. The command also holds the lock of the state directory, so no
routerd starts until it has ended. One that tries fails at once and has to be started
again. A running guard is no obstacle. Through `admin.sock` routerd could make the same decision
itself (planned).

### 11.2 Recovery profile

The profile is packaged, read-only and does not come from a generation. It turns
forwarding and WAN off, loads a ruleset that drops everything except the declared
management paths, and starts no DNS or DHCP service. Entering it removes `boot-ok`,
so the gated daemons do not start afterwards. If local policy is damaged
too, only the console works. An operator can request it with a boot entry
(`panoptikon.recovery=1` on the kernel command line) when a confirmed
configuration is the problem.

### 11.3 Out-of-band path per platform

A target may advertise write operations only if its out-of-band path is documented
and was tested with the LAN and WAN rules both broken.

| Platform | Path | Notes | Status |
|---|---|---|---|
| Proxmox Gateway VM | Hypervisor VM console or serial terminal, reached through the hypervisor's own management network | That network MUST NOT route through the Gateway being changed. The guest agent is a convenience, not the recovery path. | Console **current**. Tested lockout recovery **blocked** on F-11. |
| x86-64 appliance | Local console, serial port or a BMC on a separate network | A dedicated management NIC helps, but it is a second in-band path, because it uses the same kernel and ruleset | **Planned** |
| OpenWrt Edge | Serial console, failsafe mode, vendor bootloader recovery | [Below](#openwrt-contract) | **Planned**, blocked on HIL per target |

A VM snapshot is not commit-confirm. Restoring one moves the device back in time
and appears to Core as a diverged history. Snapshots that include memory should not
be taken while a transaction is open.

#### OpenWrt contract

Every supported Edge target documents and tests four levels, from least to most
destructive:

1. **Guard.** Automatic revert and boot settle, without a person.
2. **Failsafe mode.** Boots without the writable overlay and ignores `/etc/config`.
   The operator mounts the overlay and runs `ctl --offline revert`, `restore` or
   `factory-reset`. The runbook states how the target enters failsafe and how the
   operator connects.
3. **sysupgrade.** Reinstalls the image, keeping or dropping the configuration. The
   keep list preserves the store. The runbook states whether the target checks
   image signatures, and with which key. An image without a valid check is not
   offered by Panoptikon.
4. **Bootloader or serial recovery.** The vendor's method for a device that does not
   boot, with the serial settings, the exact image and its checksum.

A target with no working level 4 has no support for unattended firmware upgrades.
The ER605 V1 is used to rehearse levels 2 to 4 until something breaks. It is never
the reference appliance.

### 11.4 Factory reset

1. Ask for confirmation at the console. Core cannot trigger a reset.
2. Start the recovery profile.
3. Write a reset marker, so that an interrupted reset continues at the next boot.
4. Delete generations, LKG slots, journal, local policy, approver keys and secret
   slots. Device identity is deleted unless `--keep-identity` is given.
5. Create a store with a new `store_epoch`, and remove the marker.
6. The operator boots the device, sets the local policy, adopts generation 0 and enrolls
   again.

Core sees a new epoch and blocks writes (P§8.4, row 1). It MUST NOT push the old
configuration to the device.

The recovery profile comes before the marker, and not at the end. A guard that runs has the
way back of an open change in memory, and it restores nothing once the recovery profile is
selected. So nobody who finds a marker runs the configuration that is being deleted. A crash
between steps 2 and 3 leaves a device in the recovery profile that has lost nothing, and the
next boot brings its LKG back.

**Status: current on the simulated device**, as `ctl --offline factory-reset --yes`
(`--confirm` is the same). Without the option it is refused, and there is no request of the
protocol for it. routerd has to be stopped.

The marker is `factory-reset.json` in the state directory:

```json
{"version": 1, "keep_identity": false}
```

| Crash right after | Leads to |
|---|---|
| The recovery profile | Nothing is deleted. The next boot loads the LKG. The same holds if the device reports that it could not enter the profile: then the reset ends there with an error. |
| The marker, or any deletion | Whoever next opens the state directory to change something finishes the reset first: the settle step, routerd, `ctl factory-reset`, `ctl import` and the changes of the keys. `ctl resolve` and the commands that only read refuse. |
| The new store | It is deleted and made again, with another epoch |
| The marker is removed | Done |

- **Order of the deletion:** secret slots, approver keys, local policy, saved events, device key and
  record of the identity, store. Every step can be repeated.
- **A second reset** can delete an identity that the first one was going to keep. It cannot keep one
  that the first one has begun to delete, and it says so. A damaged marker stops everything but a
  reset without `--keep-identity`.
- **At the end** it removes `taint`, `guard.ack`, `revert-request` and `reset-request` on tmpfs, so
  that `ctl status` does not show a change from before the reset. The settle step does that too.
- **Generation 0** of the simulated device is adopted with the new store. A real device needs a
  command for that (**planned**).
- **Not deleted:** the files of the remote transport (certificate, key and CA), because the command
  line names them and they are not in the state directory. An enrollment ends in Core.
- Deleting a file does not overwrite it. On flash the old content can stay readable for
  somebody who takes the storage out.

### 11.5 Backup, restore and provenance

**Provenance record.** With every confirm routerd stores and signs, with its device
key: device ID, epoch, generation, base, document and manifest digests, schema,
routerd and adapter versions, evidence type, the approval with its signature, and
the journal hash. Anyone with the device's public key can check later what was
confirmed, on which device and with whose key.

```yaml
SignedProvenance:
  type: object
  additionalProperties: false
  required: [record, device_signature]
  properties:
    record: { $ref: '#/components/schemas/Provenance' }
    device_signature:
      description: Ed25519 over the domain string, a zero byte and the canonical JSON (RFC 8785) of `record`. The domain string is panoptikon-routerd/provenance/v1.
      type: object
      additionalProperties: false
      required: [key_id, signature]
Provenance:
  type: object
  additionalProperties: false
  required: [device_id, store_epoch, boot_id, transaction_id, generation, base_generation, document_digest,
             manifest_digest, plan_digest, challenge, schema, routerd_version, adapter_version,
             evidence_type, approval, journal_hash]
  properties:
    evidence_type: { enum: [local, operator_signed, operator, health_policy] }
    approval: { oneOf: [{ $ref: '#/components/schemas/Approval' }, { type: 'null' }], description: Only for operator_signed. }
    journal_hash: { oneOf: [{ $ref: '#/components/schemas/Sha256' }, { type: 'null' }], description: SHA-256 of the last journal entry before the confirm. null if no entry could be read. }
```

`boot_id`, `transaction_id`, `plan_digest` and `challenge` are more than the list above. With them the
[statement](#93-compromised-core-resolution-of-884-113) can be made again, so the signature
of the approver can be checked too, by somebody who has that public key. The challenge is used up by
then. Keys and signatures are encoded as in section 9.3.

The signed record is a part of the LKG slot, so K8 writes both in one step. There is no signed
record of a change that was not confirmed, and a crash cannot take the record from a confirm. K9
copies it to `gen/<n>/`, where it stays as long as the generation. The guard and the settle step
do that without the key. If the disk refuses only this copy, the cleanup goes on and the device
boots normally, because the slot has the record. The next confirm tries the copy again before the
slot is used for another generation. A LKG has no record if `ctl resolve --keep running` made it, or a version
from before CC-10.

**Backup.** `ctl backup` writes the LKG document, its provenance record, the local
policy and the list of secret slots. It contains no secret values, no private keys
and no approver secrets. Core stores a copy after each confirm. The backup works
without it.

The file is one JSON object, and an unknown, missing or repeated field is an error at every
depth:

| Field | Content |
|---|---|
| `format` | `panoptikon-routerd/backup/v1` |
| `document` | The LKG document |
| `provenance` | Its `SignedProvenance`, or `null` |
| `local_policy` | The object from `local-policy.json`, or `null` |
| `secret_slots` | Names of the filled slots |
| `device_signature` | Over the domain string `panoptikon-routerd/backup/v1`, a zero byte and the canonical JSON of the other fields. `null` if the device has no key yet. |

The second signature is there because the first one covers neither the policy nor the slots.

**Restore.** `ctl import` checks the signature against this device's key or a key the
operator names on the command line. A file without a valid signature is refused
unless `--unsigned` is given, and the journal records that. The document then goes
through validation, apply and confirm as a new generation. It gets no shortcut,
because a signature proves origin and not fitness for this hardware. Missing
secrets fail with `secret_missing`.

A signature is valid if both signatures of the file fit the same key, and the document has the
digest of the record. After `ctl new-device-key` a backup has two different ones until the next
confirm. `ctl backup` warns about that.

**Status of CC-10.**

| | What |
|---|---|
| **Current**, on the simulated device | The provenance record with every confirm. `ctl --offline backup --output FILE`, also next to a running routerd. It makes a new file in one step and never replaces one, also not one that another process makes at the same moment. `ctl --offline import --input FILE`, with `--device-public-key KEY` or `--unsigned`. |
| **Planned** | An import that goes on to apply and confirm at the console. `admin.sock` can confirm and has no `change` grant yet, which `ctl restore` needs too. A command that stores the local policy: until then an operator keeps it as `local-policy.json` in the state directory, in the form of `--co-located-policy`, and routerd does not take it from there by itself. A command that fills a secret slot: until then that is a file in `secrets/`. A copy of the backup in Core. |
| **Blocked** | Any claim for a device that forwards packets, before CC-8b to CC-8d. P-34 in the lab. |

`import` does the first part of the way, and Core does the rest:

1. It checks the document like `config.plan`, with the adapter, the local policy and the slots of
   the device. If anything is wrong it lists all findings and stores nothing.
2. It writes `backup_imported` to the journal, with the digest of the document and the key that has
   signed the backup, or `null` if `--unsigned` let a file without a valid signature pass. This comes first, so no crash leaves a document
   without its origin.
3. It stages the document as `local:admin` and gives the transaction up. The document now has a
   generation number, and it was never active.
4. Somebody stages that number (`tx.stage` with `restore_generation`), applies it and confirms it,
   with every check and with an approval, like any other change.

It has the lock of the state directory from its first look at the key, the policy and the slots,
and the engine lock from its first look at the store, both until it ends. If an entry in the
journal is refused, the import is an error and not a success.

It never writes the LKG and never changes the packet path. The policy and the slots in the file are
for the operator. An import does not store them, because a document from elsewhere must not decide
who can reach the device.

**At boot** the settle step checks digests, not signatures. The digest finds
corruption. Someone who can rewrite the store as root can also replace the program
that checks signatures. Protection against that is verified boot, which is outside
this ADR.

### 11.6 Software upgrades

- The package refuses to upgrade routerd, the guard or the adapter while a
  transaction is open.
- A new version MUST be able to restore artifacts of the previous version. The
  package checks the format of the stored LKG artifact before it replaces files.
- The guard and routerd are upgraded together. The guard restarts first.

Rolling back a failed operating system image needs its own design. F-09 stays
blocked until that exists.

## 12. Threat and failure model

In scope: crashes and hangs of Core, routerd and the guard, power loss, storage
faults, clock faults, operator mistakes, a compromised Core and a hostile host on
the LAN or WAN. Out of scope: a compromised kernel or root on the device, a
compromised routerd, attacks on the update supply chain and physical attacks. The
privilege boundary itself is covered in P§13.

| # | Failure or threat | Control | Remaining risk |
|---|---|---|---|
| R1 | Core crashes, hangs or is lost | Revert and LKG live on the device | None for forwarding |
| R2 | routerd crashes or hangs | Independent guard, lock check, fencing | A few seconds of partial state after a crash during the apply |
| R3 | Guard crashes | systemd restart, check timer, settle at boot | Revert late by up to 30 s |
| R4 | routerd and guard share a bug in `restore` | `restore` is tested at every step, reboot as second way, recovery profile | Correlated bug. Out-of-band access. |
| R5 | User space stops while the kernel forwards | Watchdog reset, then settle | Targets without a watchdog |
| R6 | Power loss at any write | [Section 4.3](#43-order-of-writes-and-crash-points), single commit point | Storage that ignores flushes. Checked per target. |
| R7 | Corrupt or full storage | Two slots, two artifact copies, reserve, memory copy | S2, which means no forwarding until an operator acts |
| R8 | Wrong or jumping wall clock | Never used for a decision | Odd timestamps in the journal |
| R9 | Operator locks out management | Local policy, validator, path evidence, deadline | Paths that were never declared, confirmed on the console |
| R10 | Operator confirms a working but wrong change | Diff, affected resources, health regressions | Human error. `ctl restore`. |
| R11 | Compromised Core confirms its own change | `operator_signed` or `local`, approver keys only through `ctl` | [Section 9.3](#93-compromised-core-resolution-of-884-113), deceived passkey user |
| R12 | Compromised Core applies without confirming, repeatedly | Exposure limit | Harm inside a few windows |
| R13 | Compromised Core blocks the owner by keeping transactions open | One transaction with a bounded window. `ctl` can revert at any time. | Nuisance |
| R14 | Replayed confirm or approval | Challenge, boot, epoch and transaction inside the signature | None known |
| R15 | Someone edits the live state by hand while a change is pending | `verify` and drift. A revert restores the complete LKG. | The manual edit is lost. The journal has it as drift. |
| R16 | A LAN client keeps a wrong DHCP lease after a revert | Announced in the plan | Until the client renews |

**Invariants.** They extend I2, I3, I5 and I6 of P§13. Each needs an automated test
before a device may advertise writes.

| # | Invariant |
|---|---|
| V1 | The persistent boot configuration is the LKG at every moment up to K8. |
| V2 | A packet-path write happens only under the engine lock, with a durable `tx.json` and a matching guard acknowledgement. |
| V3 | After any single fault the device reaches S1 or S2 without Core and without a person. |
| V4 | A transaction has exactly one final outcome, and every reader gets the same one. |
| V5 | No decision reads the wall clock. |
| V6 | Core alone cannot produce the evidence for a `high` change. |
| V7 | No artifact that removes a declared management path is ever applied. |

## 13. Test matrix

All rows are **planned**. P-02, P-03, P-10, P-13 and P-31 also run in CI against the simulated
device, over the Unix socket and mTLS, and P-34 over the Unix socket. P-18, P-19 and P-32 run in CI for DNS and DHCP on a host in a
temporary directory. That shows the protocol and the adapter and does not pass a row. The release gates of [`test-plan.md`](./test-plan.md)
stay blocked until their rows pass. No row runs against a production router, the
Controller-mode host or any network with real clients.

### 13.1 Method

- **State machine model.** Before the lab, the engine and guard run on the simulator
  adapter with a fault injected after every write and every step, in all orders of
  confirm, revert, deadline and crash. This checks V1 to V6 in CI without
  privileges.
- **Process faults.** `SIGKILL` and `SIGSTOP` at K1 to K9, triggered by named
  failpoints in a test build.
- **Power loss.** Stopping a VM does not test `fsync`. The host page cache keeps
  writes that a real power cut would lose. The storage rows therefore record the
  block writes with `dm-log-writes`, replay them up to each flush, boot from the
  result and check the outcome. `qm stop` remains the end-to-end test.
- **Independent observation.** Probes run on lab clients and the WAN emulator. The
  Gateway's own report is compared with them and never replaces them.
- **Repetition.** Deterministic rows run 20 times without a failure, power rows
  100 times on Proxmox and 50 times on hardware (proposed). One unexplained
  outcome fails the gate.

Every run records versions, capability digest, generations, transaction ID, crash
point, outcome from `tx.get`, journal, ruleset, routes and packet captures.

### 13.2 Proxmox fault injection

| ID | Injection | Required result | Gate |
|---|---|---|---|
| P-01 | Kill Core before `tx.stage` and after `validated` | Base active, transaction expires, no orphan | F-01 |
| P-02 | Kill Core during and after the apply, with and without a restart in time | Revert at the deadline without Core. With a restart the window continues and nothing confirms itself. | F-01, F-07 |
| P-03 | Kill Core right after it sends the confirm | `tx.get` returns the same outcome that is on disk | F-06 |
| P-04 | Kill routerd at K1 to K5 | Packet path never changed, next transaction accepted | F-03 |
| P-05 | Kill routerd after each apply step | Guard restores within 10 s, verify matches | F-03, F-05 |
| P-06 | Kill routerd after the apply, once with restart and once masked | Confirm possible after the restart. Revert at the deadline if masked. | F-03, F-07 |
| P-07 | Kill during K8. Race 1000 confirms against the deadline. | Exactly one outcome each time, slot and live state agree | F-06, F-07 |
| P-08 | `SIGSTOP` routerd during a step and while it holds the lock | Fenced after the deadline, restored, no later write by the old process | F-07 |
| P-09 | Kill the guard while pending, and the guard together with routerd | Revert no later than 30 s after the deadline | F-07 |
| P-10 | Cut the control channel before the apply, by the change, and for part of the window | As in 10.3 | F-02 |
| P-11 | Core off for 72 h under traffic, including one reboot of the Gateway | No loss caused by the Gateway apart from the reboot | F-01, F-02 |
| P-12 | Documents that drop, shadow or redirect a management path | Refused before arming, every variant | F-11 |
| P-13 | Block an undeclared path. Keep an old session open across the apply. | Confirm refused, revert | F-07, F-11 |
| P-14 | Confirm a lockout on purpose, then recover on the console | S1 with the earlier generation, no UI or database used, procedure timed | F-11 |
| P-15 | Unknown interface name, WAN and LAN swapped | Refused before arming | G-06 |
| P-16 | Wrong address, VLAN, MTU. Link error during the apply. | Revert, all resources match the base | F-05, G-04 |
| P-17 | Change NIC order, model and MAC between boots | S1 with correct names, or S2. WAN rules never on the LAN port. | F-08 |
| P-18 | Invalid input per resource, plus a missing checker | Refused, no change in the kernel | G-05, G-06 |
| P-19 | Input that fails only at load or only in operation | Complete revert, health regression visible | F-05 |
| P-20 | `qm stop` and `qm reset` at K4 to K7 and during a revert | S1 with the base before the first forwarded packet | F-08 |
| P-21 | `dm-log-writes` replay across K1 to K9 | Every replay point boots to one valid outcome | F-08 |
| P-22 | Power cut during settle, five in a row | Same outcome as one power cut | F-08 |
| P-23 | Corrupt a slot, an artifact, both copies. Fill the disk. Remount read-only. | S1 or S2 as in [section 4.4](#44-storage-faults) | F-08 |
| P-24 | Wall clock ±10 years while pending and across a reboot | No change in timing or outcome | F-07, F-08 |
| P-25 | Boot-scoped clock unreadable, by failpoint | Arming fails, or the change reverts | F-07 |
| P-26 | `systemctl soft-reboot` while pending | Base active, live state verified | F-08 |
| P-27 | Pause and resume the VM while pending | One outcome, no confirm without a new session | F-07 |
| P-28 | Core restored from an old backup sends stage, apply and confirm | All refused, journaled, packet path unchanged | F-04 |
| P-29 | Two Cores. A foreign open transaction. | Writes blocked, transaction reverts | F-04 |
| P-30 | Restore an older disk snapshot of the Gateway | Divergence reported, writes blocked, forwarding on its LKG | F-04 |
| P-31 | Hostile Core: forged `operator`, missing, wrong and replayed approval, changed plan, repeated unconfirmed applies | Every confirm refused. Exposure limit triggers, survives a reboot and yields only to a signed or local approval. | V6 |
| P-32 | Cross-resource change with a failure injected at each step | Base restored for every resource, conntrack entries of the candidate gone | F-05 |
| P-33 | Upgrade with an open transaction, and with an LKG artifact of the previous version | Refused, then restored correctly by the new version | F-09 |
| P-34 | Backup, factory reset, import signed, unsigned and altered | As in sections 11.4 and 11.5 | F-09 |
| P-35 | Stall store I/O (`dm-delay`/`dm-flakey`) while routerd holds `flock` in `fsync` (`D` state) during a pending transaction | Guard sends `SIGKILL`, does not block on `flock` past the 2 s grace period, restores live LKG from memory, taints `/run`, and reconciles drift on recovery | F-07, F-08 |

### 13.3 Embedded HIL

HIL needs a switchable power supply, a serial capture, a WAN and LAN emulator and a
reflash procedure that needs no person. A target passes on its own hardware
revision. Results do not carry over to another one.

| ID | Injection | Required result |
|---|---|---|
| H-01 | Complete cycle: stage, apply, confirm, revert for every advertised resource | Same outcomes as the simulator and the Linux adapter |
| H-02 | Cut power at K4 to K7 and at random times in the window | S1 before `network` starts, seen on serial and on the wire |
| H-03 | Cut power around K8 | One valid outcome, both kinds seen at least once |
| H-04 | Cut power while settle copies the LKG to `/etc/config`, several in a row | S1 after the last boot, no mixed UCI files |
| H-05 | Boot without RTC and NTP, then a large time step | No effect on the outcome, control session returns |
| H-06 | Break the path to Core with a change | Revert without Core, reconnect, `reverted` reported |
| H-07 | Kill routerd, its children and the guard under `procd` | As P-05, P-06 and P-09 |
| H-08 | Full overlay, exhausted memory, slow flash | Refusal or revert. No unattended S2 from a full overlay. |
| H-09 | Measure writes per transaction and restore time | Values recorded per target. They set its limits. |
| H-10 | Failsafe, `sysupgrade` with and without configuration, bootloader recovery | Each level of the [contract](#openwrt-contract) rehearsed from its runbook |
| H-11 | Interrupt a flash on purpose | Recovery through level 4. Runs on ER605 V1 or other sacrificial hardware only. |
| H-12 | Cut power on OpenWrt strictly between K8 (LKG slot synced to candidate) and K9 (`tx.json` removal) | Reboot preserves the confirmed candidate in `/etc/config`, updates `lkg-copy/`, removes `tx.json`, and records outcome `confirmed` |

## 14. Amendments to #884

P§11 allows this ADR to change the interface it sketched. These are the changes. They
go into the schema file when issue A1 of #884 creates it.

| P section | Change |
|---|---|
| 6.6 | `decide` allows the call. The evidence rule of [section 9.3](#93-compromised-core-resolution-of-884-113) is checked in addition. Local policy gains approver keys, risk relaxations and exposure limits. |
| 6.3 | A co-located routerd also creates a device key at first start. It signs plans and provenance records and takes no part in local socket authentication. |
| 11.2 item 1 | The guard is a packaged service. No unit is created at run time. |
| 11.2 item 2 | A user-space restart that runs the settle step also ends the window, even if the boot ID did not change. |
| 11.2 item 5 | Evidence types are `local`, `operator_signed`, `operator` and `health_policy`. |
| 11.3 | Answered. Signed or local approval is required from the first write release. |
| 14.3 | `confirm_evidence` uses the new values. `recovery` gains `watchdog` (boolean). |
| 14.5 | `ConfirmParams.evidence` items gain `approval` and `path`. `ApplyParams` gains an optional `approval`. `Transaction` gains `apply_challenge`, `phase`, `risk`, `management_touched`, `external_effects`, `checks` and the document digest. `Plan` gains `risk`, `management_touched`, `external_effects` and a device signature. |
| 14.1 | New error codes `approval_invalid`, `path_evidence_insufficient`, `store_unavailable` and `unconfirmed_budget` |
| 14.6 | New `write_block` values `unconfirmed_budget` and `recovery_profile` |

The open points of P§11.4 are answered in sections
[5.1](#51-components-on-x86) (guard), [9](#9-confirmation-and-health) (evidence and
health), [7](#7-apply-order-and-partial-failure) (order, atomic firewall and NAT, and
conntrack cleanup), [8](#8-management-reachability) (management rules) and
[4.4](#44-storage-faults) and [5.5](#55-openwrt-edge) (storage and flash). On the last
one, all changes keep the same 300 s default. An operator may choose a shorter
window for one change. A device does not shorten it because a change looks harmless.

If #884 is accepted with other numbering or names, this section is updated and
the decisions stay as they are.

## 15. Alternatives considered

| Alternative | Why not |
|---|---|
| Core or its database owns the timer, as in Controller mode | The timer dies with Core, and Core may be cut off by the change itself. #836 rules it out. |
| Keep transient systemd units per apply | A unit must be created at the most critical moment. It exists only in memory and OpenWrt has no equivalent. |
| routerd is its own watchdog | A hung process cannot revert itself. |
| Persist the wall-clock deadline and resume the window after a reboot | Needs a correct clock at early boot, and boots an unconfirmed change. |
| Keep the candidate active over a reboot until the deadline | A change that stops the machine from booting would be booted again. |
| VM or file system snapshots as the revert | Not available on Edge. They also roll back leases, logs and the journal, and a restore needs the hypervisor. |
| Inverse operations for each step | Need an exact record of progress and fail in the case that matters, a crash in the middle of a step. |
| Separate transactions per service | A LAN renumbering with a failed DHCP step would leave clients with addresses of a network that no longer exists. |
| Confirm automatically when health checks pass, for all changes | A firewall that lets too much through is perfectly healthy. |
| Take `decide` away from Core and confirm only with `ctl` | Safe, and still available as the default without an enrolled key. As the only way it makes a remote Edge unmanageable. |
| Fall back to an older generation if the LKG is damaged | May reopen what was closed on purpose. An operator can do it with one command. |
| `watchdog` reboot as the only revert | Turns every rejected DNS record into an outage. It stays as the last step. |

**Costs we accept.** Every change needs a second gesture. A device with one network
path needs its console for changes to that path. A damaged LKG with a damaged copy
stops forwarding until someone acts. Each reverted firewall change drops new
sessions.

## 16. Follow-on work

**Cut these issues only after this ADR is accepted.** Each is meant to be one PR and
has a result that a machine can check. They split items C1 to C4 of P§16. A and B
numbers refer to that table.

| Order | Issue | Depends on | Machine-checkable result |
|---|---|---|---|
| CC-1 | Store library: generations, two LKG slots, `tx.json`, journal, clock rules | #884 A1 | Crash after every write in a temporary directory gives one valid outcome. A test fails if a decision path reads the wall clock. |
| CC-2 | State machine and guard on the simulator adapter, with failpoints | CC-1, A3 | Model test over all orders of crash, confirm, revert and deadline. V1 to V5. |
| CC-3 | Risk classes, management paths and artifact validator | CC-2 | P-12, P-15 and P-18 as unit and property tests on golden artifacts. For P-18 the platform checkers are simulated. The real ones come with CC-8a and CC-8b. |
| CC-4 | x86 packaging: settle, net, guard and check timer, recovery profile, `ctl` status, revert and offline mode | CC-2, B2 | P-04 to P-09, P-20 to P-26 in the lab, with a dummy resource |
| CC-5 | Approval statement, approver keys, `ed25519` verification, exposure limit. Implemented for the simulator, see [section 9.3](#93-compromised-core-resolution-of-884-113). | CC-2 | Test vectors, P-31 against the simulator |
| CC-6 | Confirm protocol: post-apply sessions, path evidence, WebAuthn verification. Implemented for the simulator, see sections [9.2](#92-path-evidence) and [9.3](#93-compromised-core-resolution-of-884-113). | CC-5, A4, A5, A7 | Same suite on Unix socket and mTLS. P-02, P-03, P-10, P-13. |
| CC-7 | Confirm UI: countdown, affected resources, missing evidence, reconnect, the `state_diff` with bidi, C1, U+2028 and U+2029 characters escaped, the request and approval of the standalone signer, and the confirm with a passkey. Implemented in the web UI against a simulated API, see [section 9.3](#93-compromised-core-resolution-of-884-113). Not connected to routerd. | CC-6 | Playwright E2E, including lost contact and a wrong browser clock |
| CC-8a | Linux write path: DNS and DHCP. Implemented as a library, see [section 7.5](#75-status-of-the-linux-write-path). No program uses it yet. | CC-3, CC-4, CC-6 | P-18, P-19, P-32 for these resources |
| CC-8b | Linux write path: firewall and NAT, conntrack cleanup. Implemented as a library, see [section 7.5](#75-status-of-the-linux-write-path). | CC-8a | P-12 to P-14 and P-32 in the Linux adapter integration tests. Real nftables check and readback in CI. Packet-path and recovery lab runs G-02 and G-03 remain required. |
| CC-8c | Linux write path: interfaces, routes, WAN | CC-8b | P-15 to P-17, G-04 |
| CC-8d | Linux write path: WireGuard | CC-8c | Routes and management path rules, P-32 |
| CC-9 | OpenWrt settle, guard and UCI write path, one target | CC-3, CC-6, B3, #886 | H-01 to H-09 |
| CC-10 | Backup, provenance, import and factory reset. Implemented for the simulator, see sections [11.4](#114-factory-reset) and [11.5](#115-backup-restore-and-provenance). | CC-4, CC-5 | P-34, altered and unsigned files refused |
| CC-11 | Recovery runbooks per target and the lockout drill | CC-4, CC-8b, CC-9 | P-14 and H-10 run from the written steps only |
| CC-12 | Standalone signer. Implemented as `panoptikon-signer` and tested against the simulator, see [section 9.3](#93-compromised-core-resolution-of-884-113). It shows the values from the signed `state_diff`, which the engine makes for the simulator too, and refuses a plan without one unless the operator brings the document digest. | CC-5 | Shows and signs only a plan with a valid device signature that describes this very transaction |
| CC-13 | Release gate: full matrix with repetition, report stored with the release | CC-8a to CC-8d, CC-10, CC-11. The signed `state_diff` that the signer shows is there. | All P rows pass. The capability list is derived from the report. No claim of protection against a compromised Core for `high` changes whose plan has no `state_diff`, except by an expected document digest from another source. |

**Acceptance criteria for every child:**

1. It names the invariants and rows it covers, and its tests fail without the change.
2. Fault injection covers each new durable write and each new packet-path step.
3. It adds no write path without the guard, no flag that skips a check, and no
   decision based on wall time or process liveness.
4. The same tests run on both transports where a protocol message is involved.
5. It runs in the simulator or the isolated lab, never on a production router.
6. UI work includes the Playwright test that `AGENTS.md` requires.
7. Documentation states what became current, for which target, and what is still
   blocked.

## 17. Acceptance criteria of #836

| Criterion | Where |
|---|---|
| Core cannot leave an unconfirmed change permanently active by crashing | [1](#1-decision), [5.1](#51-components-on-x86), [10.1](#101-core-killed-before-and-after-apply), V1, V3 |
| Reboot or power loss during a pending transaction converges to a documented safe state | [4.3](#43-order-of-writes-and-crash-points), [5.4](#54-boot-sequence), [10.7](#107-reboot-and-power-loss-while-pending) |
| The same semantics cover the local Unix socket and remote mTLS | [3](#3-transaction-model), [9.2](#92-path-evidence), CC-6. Only the path evidence differs. |
| LKG forwarding continues while Core is offline | [5.6](#56-core-offline), P-11 |
| Recovery does not require the UI or database | [11](#11-recovery), P-14 |
| Follow-on issues are small, ordered and machine-verifiable | [16](#16-follow-on-work) |

Acceptance of this ADR closes a design gate. Commit-confirm, routerd, native
forwarding and OpenWrt support are not shipped, and production claims stay blocked
on the implementation, the Proxmox fault injection and the per-target HIL runs.
