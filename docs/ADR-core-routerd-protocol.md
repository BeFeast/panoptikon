# ADR: Core↔routerd privilege boundary and control protocol

> **Status:** Proposed. It takes effect when the PR that adds it is accepted.
>
> **Issue:** [#884](https://git.oklabs.uk/BeFeast/panoptikon/issues/884) (Phase 0, G0.3),
> part of [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834)
>
> **Depends on / feeds:** commit-confirm design
> [#836](https://git.oklabs.uk/BeFeast/panoptikon/issues/836) (G0.2)
>
> **Updated:** 2026-12-27

This record defines the contract between the unprivileged `panoptikon-core` and
the privileged `panoptikon-routerd`. It is design only and ships no code. Status
words (**current**, **planned**, **blocked**) have the meaning given in
[`GATEWAY-ARCHITECTURE.md`](./GATEWAY-ARCHITECTURE.md#status-language).
MUST, MUST NOT, SHOULD and MAY are normative for implementations.

Contents:
[1 Decision](#1-decision) ·
[2 Status](#2-current-planned-blocked) ·
[3 Components](#3-components) ·
[4 Core](#4-panoptikon-core) ·
[5 routerd](#5-panoptikon-routerd) ·
[6 Transport](#6-transport-identity-and-authorization) ·
[7 Session and versions](#7-session-and-versioning) ·
[8 Desired state](#8-desired-state-generations-and-reconciliation) ·
[9 Capabilities](#9-capabilities-and-adapters) ·
[10 Telemetry](#10-events-and-telemetry) ·
[11 Commit-confirm](#11-handoff-to-commit-confirm-836) ·
[12 Sequences](#12-sequence-diagrams) ·
[13 Threat model](#13-threat-model-and-invariants) ·
[14 Schemas](#14-schemas) ·
[15 Alternatives](#15-alternatives-considered) ·
[16 Follow-on work](#16-follow-on-work) ·
[17 Acceptance criteria](#17-acceptance-criteria-of-884)

## 1. Decision

1. **Two processes, one protocol.** Core decides what the network should be.
   routerd decides whether a request is safe on this device, applies it, and
   undoes it. The same frames, authorization function and transaction rules run
   over a local Unix socket and over remote mTLS.
2. **routerd owns the truth about itself.** It alone allocates generation
   numbers, runs the revert deadline, stores the last-known-good (LKG)
   configuration and keeps the audit journal of its writes. Core keeps intent,
   history and a cached copy.
3. **The API is a closed list of typed operations.** No operation, field or
   capability carries a command, script, argv, file path, unit name or raw
   daemon configuration text.
4. **Remote routerd dials Core.** An Edge opens no management listener for Core.
5. **Unknown input is refused before anything changes.** Unsupported versions,
   unknown fields, stale generations and missing capabilities all end in a
   typed error, with the active configuration untouched.
6. **No write without commit-confirm.** routerd advertises write operations only
   when its build and adapter provide the revert guarantees of #836. Until then
   it is a read-only component.

Gateway v0 (`panoptikon-gw`) already proves several parts of this: a closed
helper request enum, numbered generations, conditional writes, durable
idempotency receipts, boot-scoped deadlines and client key pins. This ADR keeps
those semantics where they fit and states where the new contract differs.

## 2. Current, planned, blocked

### 2.1 Status table

| Area | Current (in this repository) | Planned (this ADR) | Blocked on |
|---|---|---|---|
| Control process | `panoptikon-server`, the Controller. It proxies Gateway v0 through `server/src/gateway_api/` and manages MikroTik and pfSense. It is not `panoptikon-core`. | `panoptikon-core`, no capabilities, no root | Child issues, cut after acceptance |
| Privileged process | `panoptikon-gw _priv` (`gateway/src/privileged.rs`): one root process per request behind a systemd socket. It is not `panoptikon-routerd`. | `panoptikon-routerd`: long-lived, dedicated user, bounded capabilities | #836 for every write path |
| Local boundary | On the gateway, the unprivileged `panoptikon-gw serve` calls `_priv` over `priv.sock`. Mode `0660`, API user's group. No `SO_PEERCRED` check, no handshake. | `routerd.sock` with directory permissions, socket permissions and `SO_PEERCRED` | — |
| Remote boundary | Controller dials the gateway over mTLS HTTPS. CA + allowed CN + optional client key pins; the Controller can pin the server key ([runbook](./gateway-mtls-runbook.md)). Keys are issued and rotated by CLI. | routerd dials Core over TLS 1.3. Mandatory pins on both sides, enrollment, in-band rotation | #886 and per-target HIL for Edge |
| Contract | HTTP API `1.3.0`, [`gateway/api/openapi.yaml`](../gateway/api/openapi.yaml). Desired state `schema_version: 1`, modelled on one imported pfSense setup. | Session protocol major 1 and desired state `panoptikon.routerd/v1` ([section 14](#14-schemas)) | — |
| Capabilities | `GET /capabilities` returns a static operation list and limits. | Probed per device, per resource, with constraints and a digest | — |
| Generations | Gateway allocates `gen/N`. `If-Match`, `plan_digest` and `Idempotency-Key` guard writes (`store.rs`, `changes.rs`). | Same ownership, plus `store_epoch` and `head_generation` | — |
| Commit-confirm | Implemented in `gateway/src/apply.rs`. Deadline and power-off rollback passed in the isolated lab ([matrix](./GATEWAY-LAB.md#failure-and-recovery-matrix)). Not claimed as a shipped invariant. | routerd executes the state machine of #836 | **#836** design, then the lab failure matrix |
| Data plane on x86 | Standard Debian daemons and nftables, rendered as files ([`DATA-PLANE-STACK.md`](./DATA-PLANE-STACK.md)). | Same daemons behind a native Linux adapter, Netlink for reads first | #836 and the packet-path matrix |
| OpenWrt Edge | Nothing. | `ubus`/UCI adapter, separate package | #886, #836, HIL for reboot, power loss and recovery |
| Endpoint agent | `panoptikon-agent`: metrics from hosts over a WebSocket. | Unchanged. It never becomes routerd ([section 5.4](#54-not-the-endpoint-agent)). | — |

VyOS is not an adapter in any column. Migration 026 removed it.

### 2.2 What changes from Gateway v0

| v0 behaviour | routerd contract | Why |
|---|---|---|
| `host.wan_monitor.alert_command` is shell text in the desired state. A root unit runs it. Only the `PROTECTED` path list keeps the API from changing it. | The schema has no such field. Notifications are events that Core delivers. | A list of forbidden paths is one missed entry away from root execution by Core. A schema without the field is not. |
| `dns.custom_options` is Unbound text, clause-checked, also `PROTECTED`. | Not representable. Useful options become typed fields. | Same reason. |
| `_priv` runs as root. Its unit sets `NoNewPrivileges` and namespace limits but no `CapabilityBoundingSet`. | Dedicated user, one ambient capability ([section 5.2](#52-privileges)). | Smaller damage from a parser or renderer bug. |
| Idempotency is per key for at least 24 h. | Same, and `head_generation` rejects a replay after its record was pruned ([section 8.3](#83-idempotency-and-replay)). | A pruned receipt must not allow a second apply. |
| The confirm call may use the connection opened before the apply. | Confirm needs a session opened after the apply, and a challenge from it. | An established flow can survive a firewall change that blocks new ones. |
| Secrets are secret-manager references filled in by a deploy step. | Desired state names a secret slot on the device. Values never travel in it. | Diffs, exports and audit stay free of secrets. |

The v0 API stays supported for v0 gateways. Nothing in this ADR changes its
wire format. Moving a v0 gateway to routerd is a separate child issue.

## 3. Components

```mermaid
flowchart TB
    UI["Browser / API clients"]

    subgraph x86["Co-located x86-64 Gateway (planned)"]
        CORE["panoptikon-core<br/>unprivileged<br/>UI, API, DB, intent, history"]
        RD["panoptikon-routerd<br/>CAP_NET_ADMIN<br/>validate, apply, revert, observe"]
        LJ[("routerd store<br/>generations, LKG,<br/>journal, pending record")]
        GUARD["Independent revert guard<br/>and boot settle step (#836)"]
        LA["Linux adapter"]
        DP["Kernel + managed daemons<br/>nftables, pppd, unbound, dnsmasq"]
        CORE -->|"Unix socket<br/>SO_PEERCRED"| RD
        RD --> LJ
        GUARD --> LJ
        RD --> LA --> DP
        GUARD --> DP
    end

    subgraph edge["Panoptikon Edge / OpenWrt (planned)"]
        ERD["panoptikon-routerd<br/>same contract"]
        EJ[("routerd store<br/>on flash")]
        EA["OpenWrt adapter"]
        EDP["netifd, fw4, dnsmasq, odhcpd"]
        ERD --> EJ
        ERD --> EA -->|"ubus / UCI"| EDP
    end

    HOST["Any managed host"]
    AGENT["panoptikon-agent<br/>endpoint metrics only"]

    UI --> CORE
    ERD -->|"TLS 1.3 mTLS, routerd dials"| CORE
    HOST --- AGENT
    AGENT -.->|"WebSocket + API key<br/>separate endpoint and identity"| CORE
```

The trust boundary is the arrow into routerd. Everything Core sends across it
is untrusted input, on both transports.

The data plane depends on neither process. Core MUST NOT be a systemd
dependency of routerd, of the managed daemons or of the boot settle step.
Stopping routerd MUST NOT flush rules, routes, addresses or leases.

## 4. `panoptikon-core`

Core owns users and sessions, the UI and public API, inventory, policy intent,
change history, telemetry storage, alert delivery and device enrollment records.
It compiles intent into the desired-state document for one device and drives the
transaction. It never edits a device's network configuration itself.

### 4.1 Execution contract

- Core runs as its own user, never UID 0, with empty `CapabilityBoundingSet`
  and `AmbientCapabilities`, and `NoNewPrivileges=yes`. The hardening of the
  current `panoptikon-gw-api.service` unit is the starting point.
- Core has no sudo rule, polkit grant, setuid helper, container runtime socket
  or write access to `/etc`, systemd units or the routerd store.
- Core belongs to the one group that may open `routerd.sock`. That is its only
  link to privileged code on the host.
- Every Core feature MUST work, or degrade visibly, without `NET_ADMIN` and
  `NET_RAW`.

### 4.2 Gap to close

The current server does not meet this contract as packaged.
`docker-compose.yml` adds `NET_RAW` for nmap raw scans and `NET_ADMIN` for the
ARP table, and the scanner runs `ping`, `arp` and `nmap` as child processes.
Neither capability belongs in Core:

- **Neighbour table.** Reading it needs no capability. On a Gateway or Edge,
  Core uses the `neighbours` observation from routerd.
- **Raw scans.** Core falls back to connect scans, or a separate discovery
  helper with `CAP_NET_RAW` does the work. routerd does not become a scanner.

Controller mode keeps its current packaging until a child issue changes it.

## 5. `panoptikon-routerd`

### 5.1 Responsibilities

1. Authenticate and authorize the peer on every session.
2. Probe the platform and advertise capabilities.
3. Validate each document against schema, capabilities, device-local policy
   and the adapter's own checker (`nft -c`, `unbound-checkconf`,
   `dnsmasq --test`, UCI validation).
4. Allocate generations, persist them, and journal every write attempt,
   including refused ones.
5. Apply through the adapter and execute the #836 state machine.
6. Observe actual state, report drift, and stream events and telemetry.
7. Keep the LKG generation in applied form, so a boot or revert needs no
   network, no Core and no re-rendering.

routerd does not host a UI, resolve user roles, store telemetry history, scan
the network, deliver alerts or update itself on Core's command. Signed updates
are a separate design.

### 5.2 Privileges

routerd on x86 runs as user `panoptikon-routerd`, not as root.

| Capability | routerd | Reason |
|---|---|---|
| `CAP_NET_ADMIN` | Yes (ambient, and the whole bounding set) | rtnetlink, nftables, conntrack, `net.*` sysctls |
| `CAP_NET_RAW` | No | ICMP probes run in a separate one-shot probe helper that holds only this capability. |
| `CAP_NET_BIND_SERVICE` | No | DNS and DHCP daemons bind their own ports in their own units. |
| `CAP_SYS_MODULE` | No | Modules load at boot from a packaged `modules-load.d` file. |
| `CAP_SYS_ADMIN`, `CAP_DAC_OVERRIDE`, `CAP_DAC_READ_SEARCH`, `CAP_SETUID`, `CAP_SETGID`, `CAP_SYS_PTRACE`, `CAP_SYS_BOOT` | No | Not needed. A request that would need one is out of scope for routerd. |

Service reloads go through the service manager. On x86 a packaged polkit rule
grants this user `reload`, `restart`, `start` and `stop` for a fixed list of
units and nothing else. routerd writes only its own state directory. Packaged,
root-owned links lead from daemon configuration paths into the active
generation, as v0 does with `/etc/panoptikon-gw/active`.

On OpenWrt the target is the same: a dedicated user with a `ubus` ACL file and
a `procd` jail. Whether each target supports that is unverified. A target where
routerd must run as root needs a recorded exception and a capability-limited
jail.

The capability set is a design target. If the lab shows an operation that needs
more, that operation moves to a one-shot helper or this ADR changes. The unit
does not quietly gain a capability.

These limits do not make a compromised routerd harmless. It writes the
configuration of daemons that start as root, and some of them (pppd, dnsmasq)
can run programs named in their configuration. The capability set limits
accidents and simple exploits. The boundary against Core is the protocol, which
leads to two renderer rules:

- No value from Core may reach a directive that names a program, plugin,
  script, include or file. Those directives are constants in the renderer.
- Every string is typed (hostname, MAC, prefix, port, label) and checked before
  rendering. Control characters and newlines are refused, never escaped.

### 5.3 No command execution

- The operation set in [section 7.3](#73-operations) is closed. An unknown `op`
  returns `operation_unsupported`. There is no debug, passthrough, plugin or
  "raw" operation, in any build.
- Requests carry logical service names such as `dns`. routerd maps them to
  units. The mapping is not readable or writable through the protocol.
- routerd MAY start child processes. It uses absolute paths compiled into the
  adapter, a fixed argv shape, an empty environment, a timeout and an output
  limit. It never starts a shell. Arguments from Core are typed values, checked
  so that none can start with `-`.
- Firewall changes exist only as a transaction. There is no "restart firewall"
  action. v0 leaves nftables out of its restart list for the same reason.
- Log reads take a logical service name and a line limit, not a unit, path or
  match expression.

### 5.4 Not the endpoint agent

| | `panoptikon-agent` (current) | `panoptikon-routerd` (planned) |
|---|---|---|
| Runs on | Any host an operator wants metrics from | Only the device that owns the packet path |
| Purpose | CPU, memory, disk, interface and hardware reports | Validate, apply and revert network configuration |
| Privilege | None required, can run from a user's home directory | Dedicated user with `CAP_NET_ADMIN` |
| Direction | Sends a report every 30 s. Ignores server content apart from acknowledgement. | Two-way, accepts typed operations |
| Identity | Bearer API key issued at registration | OS peer credentials, or a device certificate with a pinned key |
| Endpoint | `/api/v1/agent/ws` | `routerd.sock`, or a dedicated TLS listener with its own ALPN |
| Loss means | A gap in graphs | No new changes. Forwarding continues. |

Rules that keep the two apart:

- The credentials are not interchangeable. The routerd listener rejects API
  keys and the agent endpoint rejects device certificates.
- Core stores them as different record types. An agent cannot be promoted to a
  router, and the word "agent" is not used for routerd in the UI, API, package
  or unit names.
- `panoptikon-agent` MUST NOT gain write operations.
- Both may run on one host. They share no key, socket, user or state directory,
  and Core links them only as two facts about one asset.

## 6. Transport, identity and authorization

### 6.1 One semantic contract

A transport adapter does two things: it authenticates the peer, and it hands
over a byte stream plus a `Principal {id, grants, transport}`. Everything after
that is shared code. `transport` may appear in audit records and MUST NOT
influence a decision. Certificate renewal and Core pin rotation have nothing to
act on over the local socket, so routerd does not advertise them there.

| | Local Unix socket | Remote mTLS |
|---|---|---|
| Who connects | Core connects to routerd | routerd connects to Core |
| Proves Core to routerd | `SO_PEERCRED` UID and GID equal the configured Core user | Chain to the pinned installation CA, name, and SPKI pin |
| Proves routerd to Core | Socket path in a directory only root and routerd can write, and `SO_PEERCRED` UID equals the routerd user | Device certificate, device record, and SPKI pin |
| Principal | `core:<core_id>` from routerd's local policy | `core:<core_id>` bound to the pin in routerd's local policy |
| Grants | Local policy | Local policy |
| Framing, handshake, operations, errors | Identical | Identical |

The dial direction differs, the roles do not. In both cases Core is the
requester and routerd is the executor that authorizes.

**Framing.** Each frame is a 4-byte big-endian length followed by one UTF-8 JSON
object. The default and absolute maximum is 8 MiB, the limit v0 uses for its
helper. A device MAY advertise less, but at least 64 KiB. A longer frame,
invalid JSON or a duplicate object key closes the session with `bad_frame`.
Integers stay within ±(2^53 − 1). Floats are not used in documents that are
hashed.

### 6.2 Local socket

- Path `/run/panoptikon-routerd/routerd.sock`. A packaged `tmpfiles.d` entry
  creates the directory as `2750`, owner `panoptikon-routerd`, group
  `panoptikon-core`. routerd creates the socket itself with mode `0660`, and the
  setgid bit gives it the group. routerd must be the process that listens,
  because `SO_PEERCRED` shows Core the credentials of the listener.
- routerd reads `SO_PEERCRED` once per connection, before it reads a byte. Both
  the UID and the GID must match local policy. The PID is logged and never used
  for a decision, because PIDs are reused.
- Being in the group is not enough: a wrong UID gets `peer_not_authorized` and
  a closed connection. UID 0 has no implicit access here.
- Break-glass access is a separate socket, `admin.sock`, mode `0600`, that
  accepts only peer UID 0. `panoptikon-routerd ctl` uses it. It runs the same operations through the same
  validation and the same transaction engine, as principal `local:admin`. Its
  sessions and those of Core never replace each other. `exposure.reset` is only
  for this principal. **Current** on the simulated device: `observe` and `decide`,
  see section 11.1 of the commit-confirm ADR. **Planned:** it also manages local
  policy and identity, which the Core socket cannot.
- If Core runs in a container, it needs a fixed UID mapping. routerd compares
  the UID the kernel reports in routerd's own namespace.

### 6.3 Remote identity

Each installation has a private CA. As in v0, a valid chain is necessary and
not sufficient. The key pin decides.

| Identity | Certificate | Bound to |
|---|---|---|
| Device | URI SAN `urn:panoptikon:routerd:<device_id>`, client auth, 90 days | Device record in Core: `device_id`, one or two active SPKI pins, revoked pins |
| Core | URI SAN `urn:panoptikon:core:<core_id>` plus DNS or IP name, server auth, 90 days | routerd local policy: `core_id`, endpoint list, one or two active SPKI pins, grants |

- TLS 1.3 only, ALPN `panoptikon-routerd/1`. No 0-RTT, because early data can be
  replayed. No session resumption, so every connection repeats the pin check.
- Pins use the v0 form, `sha256/<base64 of the SPKI digest>`.
- `device_id` and `core_id` in the handshake must equal the certificate names.
- Private keys are generated on the device that uses them and never leave it.
- Pin checks run at the handshake and again when a pin is removed. A removed
  pin closes the live session at once.

**Clocks.** Small routers often boot without a valid clock. If routerd has no
synchronized time since boot, it reports `clock_state: unsynced` and skips only
the validity-period check on Core's certificate. Chain, name and pin stay
mandatory. Core always checks the device certificate against its own clock.

### 6.4 Enrollment

Only the device can start enrollment. An unenrolled routerd accepts nothing
from the network.

1. An operator creates a device record. Core returns a one-time token with 256
   bits of randomness, valid for 15 minutes, and stores only its hash.
2. The operator gives the device the token, Core's endpoint, `core_id` and
   Core's SPKI pin through a local path: console, `ctl`, or first-boot image
   configuration.
3. routerd generates its key, connects to the enrollment listener (a separate
   ALPN, `panoptikon-routerd-enroll/1`), checks Core against the pin before it
   sends the token, then sends token, CSR and device facts.
4. Both sides show a fingerprint of the device key. The operator approves it in
   Core. Pre-approval is possible per token and is recorded.
5. Core issues the certificate and records the pin. routerd stores identity and
   Core policy atomically, then opens a normal control session.

The token is bound to the first CSR key it is used with. A retry with the same
key returns the same certificate until the token expires, which covers a lost
answer. A different key is refused and raises an event. Enrollment changes no
network configuration, and Core starts with the `observe`, `plan` and `identity`
grants only. Local policy on the device grants more.

### 6.5 Rotation and revocation

**Device key.** At two thirds of the lifetime routerd creates a new key and
sends `identity.renew` with a CSR. Core issues a certificate and accepts both
pins. The first session with the new key retires the old one. If the device
crashes in between, the old key still works and the request repeats with the
same CSR.

**Expired device certificate.** A device can be offline for longer than a
certificate lives. If its pin is still active, Core opens a session limited to
`identity.renew`. This works for 180 days after expiry. Later, the device must
enroll again. It keeps forwarding in both cases.

**Core key.** Core announces the next pin with `identity.core_pin`. routerd
stores it as the second pin, and promotes it after a full handshake with that
key. The old pin then expires within 24 hours. A Core that rotated without
overlap cannot connect and must be re-pinned locally.

**Revoking a device.** Core removes the pin, adds it to the revoked list and
closes the session. The list blocks re-adding it, as `clients.pins.revoked` does
today. No CRL or OCSP is involved. The device keeps its LKG configuration:
revocation removes control, it does not switch off a site's network.

**Revoking Core.** Only `ctl` on the device can do this. A device cannot learn
from a compromised Core that Core is compromised. CA replacement uses local
re-pinning per device and has v0's `pki cutover` as its model.

### 6.6 Authorization

Grants live in routerd's local policy. Core can read its own grants and cannot
change them.

| Grant | Allows |
|---|---|
| `observe` | Capabilities, status, observed state, generations, subscriptions, logs |
| `plan` | `config.plan`. No persistent effect. |
| `change` | `tx.stage`, `tx.apply` |
| `decide` | `tx.confirm`, `tx.revert`. For `local:admin` also `exposure.reset`. |
| `action` | `action.run` |
| `identity` | `identity.core_pin` |

Core authenticates people and enforces their roles. It passes an `actor` string
for the audit journal. routerd records it as a claim by Core and never
authorizes by it. The v0 `X-Panoptikon-Actor` header has the same standing.

**Device-local policy** also holds the rules that desired state cannot
override: the management interfaces and ports that must stay reachable, the
path routerd uses to reach Core, the lowest protocol minor accepted, and the
bounds of the confirm window. A document that conflicts with them fails
validation with `local_policy_violation`. Only `ctl` can edit local policy.

## 7. Session and versioning

### 7.1 Handshake

routerd speaks first on both transports, after the peer is authenticated.

1. routerd → Core: `hello` with `device_id`, `boot_id`, supported protocol
   ranges, frame limit, clock state and current revision.
2. Core → routerd: `welcome` with `core_id`, `core_instance_id` (random per Core
   start) and the selected version.
3. routerd → Core: `ready` with `session_id`, grants, capabilities and status.

Each step has 10 seconds. No other frame is valid before `ready`. The layout of
`hello`, `close` and the frame header never changes across major versions, so
two incompatible peers can still tell each other why they stop.

### 7.2 Version rules

There are two independent versions: the **protocol** (`major.minor`) and the
**desired-state schema** (`panoptikon.routerd/v1`).

- Core selects the highest common major, then the lower of the two highest
  minors. routerd checks that the selection is inside its own range and not
  below its local minimum.
- A minor adds optional fields, events or operations. Removing, renaming or
  changing meaning needs a new major. New behaviour is discovered through
  capabilities, not guessed from a minor number.
- Core supports the current and the previous major. Upgrade Core first, then
  the devices.

| Situation | Result | Forwarding |
|---|---|---|
| No common major, or below the local minimum | `close: protocol_unsupported` with both ranges. Core shows the device as incompatible. | LKG continues |
| Desired-state schema not in capabilities | `schema_unsupported`, nothing persisted | LKG continues |
| Unknown field in anything Core sends | `unknown_field` with its path | LKG continues |
| Resource or feature not advertised | `capability_missing` with the capability IDs | LKG continues |
| Unknown field or event type sent by routerd | Core ignores and counts it | Not affected |
| routerd upgraded and cannot parse the LKG document | It keeps the stored applied form, reports `lkg_schema_unsupported` and refuses writes until an operator stages a supported document | LKG continues |

The strictness is one-sided on purpose. An ignored field in a request could be a
firewall restriction that silently does not apply. An ignored field in a report
costs a label in the UI.

### 7.3 Operations

| Operation | Grant | Effect | Repeat-safe |
|---|---|---|---|
| `capabilities.get` | `observe` | Read | Yes |
| `status.get` | `observe` | Read | Yes |
| `state.observe` | `observe` | Read actual state and drift | Yes |
| `generation.get`, `generation.list` | `observe` | Read stored documents and metadata | Yes |
| `logs.read` | `observe` | Bounded read by logical service | Yes |
| `config.plan` | `plan` | Validate and diff. Allocates nothing. Refused with `transaction_open` while a change is applied and not decided. | Yes |
| `tx.stage` | `change` | Persist a candidate and validate it | By `transaction_id` |
| `tx.apply` | `change` | Arm the revert, then apply | By transaction state |
| `tx.get` | `observe` | Read a transaction | Yes |
| `tx.confirm`, `tx.revert` | `decide` | Decide | By transaction state |
| `exposure.reset` | `decide`, and only `local:admin` | Count the unconfirmed changes from zero again. The result is the status. The list of operations marks it as local only, and Core always gets `grant_missing`, whatever its grants are. No capability report lists it. | Yes |
| `action.run` | `action` | One of `service_restart`, `ddns_update`, `probe` | By `action_id` |
| `telemetry.subscribe` | `observe` | Start streams | Yes |
| `identity.core_pin` | `identity` | Announce Core's next pin, section 6.5 | By key |

One request goes the other way: routerd sends `identity.renew` and Core answers
with the certificate. Core authorizes it by the device record. It can only
renew the identity that authenticated the session.

`action.run` is refused while a transaction is open, as v0 does. `probe` is
limited to ping, traceroute and DNS lookup with fixed ceilings.

### 7.4 Liveness and reconnect

- Either side sends `ping` after 15 s without traffic. After 45 s without any
  frame the session is dead.
- The dialling side retries after 1 s, doubling to 60 s, with full jitter. The
  counter resets after a session has been `ready` for 60 s, not on connect.
- After an identity or version refusal the interval is 15 minutes, because fast
  retries cannot fix it. `ctl reconnect` retries at once.
- After a post-apply close ([section 11.2](#112-what-routerd-guarantees)) the
  first retry is immediate.
- routerd keeps one control session per `core_id`. A newly authenticated
  session replaces the old one, which gets `close: superseded`. That handles a
  crashed Core with a half-open connection. If a `core_instance_id` that was
  already replaced comes back three times in 10 minutes, two copies of Core are
  running. routerd raises `core_instance_conflict` and blocks writes until only
  one instance has connected for 10 minutes.
- Closing a session cancels no transaction and extends no deadline.

## 8. Desired state, generations and reconciliation

### 8.1 Document

A desired-state document describes everything routerd manages on one device. It
is complete, not a patch.

- `schema` names the version. `requires` lists the capability IDs it relies on.
- Every resource section the device advertises as writable must be present.
  Handing a section back to the platform is explicit: `{"managed": false}`. A
  missing section is an error. It could otherwise mean "empty", "unchanged" or
  "unmanaged", and one of those readings deletes a firewall.
- Unknown fields are refused, as v0 does with `deny_unknown_fields`.
- Secrets appear as `{"secret_ref": "<slot>"}`. The slot is provisioned on the
  device with `ctl`. A document that names an empty slot fails with
  `secret_missing`. Remote secret delivery is out of scope for v1.
- The digest is SHA-256 over the RFC 8785 canonical JSON form.

### 8.2 Generations

`Revision` identifies a point in the history of one device:

| Field | Meaning |
|---|---|
| `store_epoch` | Random UUID created with the routerd store. A factory reset or replaced device has a new one. |
| `confirmed_generation`, `confirmed_digest` | The LKG. `0` and `null` until the first confirm (rule 6). |
| `head_generation` | The highest number ever allocated, whatever became of it |

Rules:

1. Only routerd allocates generations. It persists the new `head_generation`
   and syncs it to disk before it uses the number. Numbers are never reused, not
   after a failure, a revert or cleanup.
2. `tx.stage` carries the full expected revision. If any field differs, routerd
   answers `stale_generation` with its current revision and allocates nothing.
3. `tx.apply` checks the revision, the plan digest, the capability digest and
   the observed drift again. Time passes between stage and apply.
4. At most one transaction is open per device. A second gets
   `transaction_open` with the ID of the first.
5. Restoring an old configuration stages a copy as a new generation. History
   only moves forward.
6. Generation 0 is the platform configuration that was running before routerd
   took over. `ctl adopt` captures it as a restorable artifact. Until then
   writes are blocked with `not_adopted`, because the first transaction would
   have nothing to revert to. v0 starts from an empty generation, which is why
   it allows fresh deploys only.
7. Retention keeps the LKG, any open candidate and its base, and at least five
   more generations. Cleanup never lowers `head_generation`.

The case #836 names, a stale Core that reconnects with an older desired state,
fails at rule 2. So does a Core restored from an old database backup.

### 8.3 Idempotency and replay

- Core creates `transaction_id` (UUID) and writes it to its database before it
  sends `tx.stage`.
- routerd stores the ID with a SHA-256 fingerprint of principal, operation and
  canonical parameters. The same ID and fingerprint return the current
  transaction without a second effect. The same ID with another fingerprint
  returns `idempotency_conflict`.
- Repeating `tx.apply`, `tx.confirm` or `tx.revert` returns the transaction as
  it is. A repeated `tx.apply` never restarts the deadline. The opposite of a
  decision already made returns `transaction_decided`.
- Authorization is checked on every repeat.
- Records of finished transactions stay for at least 24 hours of device uptime
  and the last 64 transactions, whichever keeps more.
- After a record is gone, a late copy of its `tx.stage` still fails. It carries
  the `head_generation` from before the first attempt, and that attempt moved
  it. This holds for reverted and failed attempts too, where the confirmed
  generation alone would still match.
- After an ambiguous result Core calls `tx.get` with the ID it stored. It MUST
  NOT send the same intent under a new ID until that answer is known.
  `transaction_unknown` together with an unchanged revision proves that nothing
  happened.

### 8.4 Reconciliation

Core runs this after every `ready`, before it enables writes. The first match
wins.

| # | Device reports | Core does |
|---|---|---|
| 1 | A different `store_epoch` | Marks the device reset or replaced. Blocks writes. The operator adopts the device state or re-provisions it. |
| 2 | `write_block` set (not adopted, failed restore, unreadable LKG) | Blocks writes, shows the recovery steps |
| 3 | An open transaction Core knows | Resumes it with `tx.get`. Never confirms by itself. |
| 4 | An open transaction Core does not know | Shows it as foreign or local, and waits for its end |
| 5 | Same generation and digest as Core's record | In sync. Resolves its own unfinished calls with `tx.get`. |
| 6 | A higher confirmed generation | Fetches the missing generations that are still retained and adopts the current one. A lost confirm answer or a `ctl` change ends here. |
| 7 | A lower confirmed generation, or the same number with another digest | Marks the histories diverged. Blocks writes until the operator picks one. |

Core never pushes automatically to make a device match its database. A change
queued while the device was offline is an operator's draft: after reconnect it
gets a new plan against current capabilities and revision, and needs a new
approval.

**A write block that ends.** There is no event for `write_block`. Core reads the status of
an idle device every 30 s, so it can show changes as blocked for up to that long, plus the
time of the answer, after the block has ended. This is safe in both directions: the device
checks the block again for every `tx.stage` and `tx.apply`, and after a refusal Core reads
the status at once. An event would add protocol surface for a delay that mostly matters once
after a boot. Checked for #1056 on the simulated device:

| `write_block` changes because | What makes Core read the status |
|---|---|
| The guard has verified the boot | The interval |
| A failed restore has worked later | The interval. The transaction was `failed` before and stays so. |
| The exposure budget is used up, or a confirm frees it | `tx.state`, or the end of the transaction that Core reads every 2 s |
| The exposure budget is reset on the device | The interval |
| A taint is resolved with `ctl --offline` | A new session, because routerd has to be stopped for it |
| A taint goes because the guard could record the revert | `tx.state` |
| The store can be read again | The interval. If it hung, routerd did not answer and there is a new session. |

`state.drift` does not help here. routerd looks for drift only every 5 minutes, and none of
these cases has to change it.

**Drift.** routerd compares observed state with the applied generation at
start, on platform events and every five minutes. A difference, for example an
edit in LuCI or a manual `nft` command, raises `state.drift` and is not
corrected automatically. The next `tx.stage` is refused with `drift_detected`
unless it carries the `drift_digest` the operator saw.

### 8.5 Offline and last-known-good behaviour

| Failure | Packet path | routerd | Core |
|---|---|---|---|
| Core stops or loses its database | Unchanged | Keeps observing, buffers events, reverts at the deadline if a transaction is pending | After restart, section 8.4 |
| Control channel drops | Unchanged | Same, retries per section 7.4 | Marks cached state stale with its timestamp, disables writes |
| routerd stops | Unchanged, kernel and daemons keep running | On start it reads and compares first. It flushes nothing and re-applies nothing. The guard of #836 handles a pending deadline meanwhile. | Same as a dropped channel |
| Device reboots | LKG comes up from local storage | The boot settle step reverts a pending candidate before networking starts | Sees a new `boot_id` |
| Certificate expired or revoked | Unchanged | Keeps retrying at the slow interval | Section 6.5 |

There is no lease or timeout after which a device without Core stops
forwarding, however long the outage lasts.

## 9. Capabilities and adapters

### 9.1 Capability contract

routerd builds the capability document from probes at start and when the
platform changes. Core uses it to decide what to offer. routerd uses the same
document to validate, so a forged request gains nothing.

- **Backend.** `linux_netlink` or `openwrt_uci`, adapter version, architecture,
  kernel, OS release.
- **Resources.** One entry per resource ID with `access` (`none`, `read`,
  `write`), feature names, numeric constraints, and `disruption`, what an apply
  interrupts (`none`, `sessions`, `link`).
- **Operations.** Only those this build and device can run.
- **Recovery.** Which events a pending revert survives, and the documented
  out-of-band paths.
- **Limits.** Frame size, confirm window, buffers.
- **Digest.** Over the whole document. A plan is valid only for the digest it
  was made with. A change raises `capabilities.changed`, and an apply with an
  old plan fails with `capability_changed`.

`tx.*` operations and `access: write` MUST be absent unless
`recovery.revert_survives` contains `core_crash`, `routerd_crash`, `reboot` and
`power_loss`. A device that cannot promise that is a read-only device.

Feature names are additive and are never reused with a new meaning. Core shows
an unknown feature as unsupported.

### 9.2 Linux and OpenWrt differences

| Resource ID | Linux adapter (planned) | OpenWrt adapter (planned) |
|---|---|---|
| `interfaces` | rtnetlink | UCI `network`, applied by `netifd`, observed with `ubus` |
| `routes` | rtnetlink | UCI `network` |
| `firewall.filter`, `firewall.nat` | One complete nftables ruleset, loaded with `nft -f` as one kernel transaction | UCI `firewall` through `fw4`. Zone model only. A rule `fw4` cannot express is not advertised. |
| `wan.pppoe` | pppd with the kernel module, `ppp@` unit | `netifd` proto `pppoe` |
| `dhcp.v4` | dnsmasq, DHCP only | UCI `dhcp`, dnsmasq |
| `dns.resolver` | unbound: validation, DNS over TLS, split horizon | dnsmasq by default. DNS over TLS and validation are features only if the package is present. |
| `vpn.wireguard` | rtnetlink and generic Netlink | UCI `network` proto `wireguard`, if `kmod-wireguard` is present |
| Service control | systemd units with a polkit allow-list | `procd` through `ubus` |
| Change events | rtnetlink multicast groups | `ubus` events and hotplug |
| Persistence | Generation directory on disk, atomic link switch | UCI files on flash. Write volume is a constraint. |
| Typical limits | 8 MiB frames, disk-backed buffer | Small frames, RAM buffer, few generations |

The table is design input, not a support statement. No adapter exists.

`rpcd` on OpenWrt offers `uci apply` with a rollback timer. The adapter MAY use
it and MUST NOT rely on it alone. Its timer lives in the `rpcd` process and its
snapshot under `/var/run`, so a power cut during the window leaves the
unconfirmed files on flash with nothing to revert them.

### 9.3 Adapter interface

The engine owns identity, generations, deadlines and the journal. Adapters own
platform calls. A new backend implements these functions and changes no
protocol code:

```text
probe()                          -> Capabilities
observe(resources)               -> ObservedState
validate(document, capabilities) -> Diagnostics
compile(document)                -> Artifact        # stored with the generation
plan(from_artifact, to_artifact) -> Steps, affected resources, disruption
apply(artifact, step_deadline)   -> per-step results
restore(artifact)                -> per-step results # needs no document and no Core
verify(artifact)                 -> Match | Drift(list)
```

`restore` must work from the stored artifact alone and must be repeatable after
an interruption at any step. Adapters cannot register operations, open sockets
or read the principal. Each adapter passes one shared conformance suite, first
against the simulator (roadmap phase 1).

## 10. Events and telemetry

### 10.1 Classes

| Class | Examples | Delivery | When buffers fill |
|---|---|---|---|
| **Transaction outcome** | Every state change of a transaction | From the journal on persistent storage. Core can always read it with `tx.get`. | Never dropped |
| **Event** | Link up/down, WAN state, drift, service failure, DHCP lease change, identity events | At least once while buffered, ordered by `seq`, acknowledged by Core | Oldest dropped, one `gap` record per range |
| **Sample** | Interface counters, conntrack summary, WAN latency and loss, load | Best effort, batched, not acknowledged | Oldest dropped, count reported |

Core removes duplicates by `(device_id, stream_id, seq)`. A stream gets a new
random `stream_id` whenever its buffer is lost, for example at a reboot of a
RAM-buffered device, so Core can tell a gap from a counter reset. Timestamps
carry `boot_id` and boot-relative milliseconds. Wall time is added when the
clock is synchronized.

### 10.2 Backpressure

- `telemetry.subscribe` selects topics and minimum intervals. routerd sends
  nothing unasked except transaction and identity events.
- Core grants credit in bytes with `credit` frames. Without credit routerd
  sends no events or samples. Responses, `ping` and transaction frames need no
  credit.
- A telemetry frame is at most 64 KiB. The writer always picks control frames
  first, so telemetry delays a control frame by at most one such frame.
- Core reads the connection continuously and uses credit, not TCP, to slow
  telemetry down. If routerd cannot write for 30 s it closes the session with
  `slow_consumer` and buffers.
- Buffering never blocks an apply, a revert, or the packet path.

### 10.3 Offline buffering

| Limit (proposed default) | x86 Gateway | Edge |
|---|---|---|
| Event buffer | 64 MiB on disk, up to 7 days | 1 MiB in RAM |
| Sample buffer | 16 MiB on disk, up to 24 h | 256 KiB in RAM |
| Sampling while offline | Unchanged | Interval at least 60 s |
| Replay rate after reconnect | At most 1 MiB/s, newest samples first | At most 128 KiB/s |

routerd advertises the real limits. The numbers are starting values, not
measurements. The Edge values need HIL results on the target. Edge keeps
events in RAM to spare flash. The transaction journal is the only regular flash
write.

After a reconnect routerd sends current status, then unacknowledged events in
order, then samples. Core shows a `gap` as missing data and never interpolates.

## 11. Handoff to commit-confirm (#836)

#836 owns the transaction design: the persistence model, the guard mechanism,
ordering across services, health policy and recovery. This section fixes the
interface so both can proceed. If the #836 ADR needs a change here, that ADR
amends this one.

### 11.1 State machine

```mermaid
stateDiagram-v2
    [*] --> staged: tx.stage, generation allocated and synced
    staged --> validated: schema, capability, policy and adapter checks pass
    staged --> failed: a check fails
    validated --> applied_pending: tx.apply, revert armed before the first step
    validated --> reverted: tx.revert, or 300 s without apply
    applied_pending --> confirmed: tx.confirm in time with valid challenge and evidence
    applied_pending --> reverted: deadline, tx.revert, apply error, reboot
    applied_pending --> failed: the restore itself failed
    confirmed --> [*]
    reverted --> [*]
    failed --> [*]
```

The states are those of #836. On the wire `applied-pending` is
`applied_pending`.

| #836 state | Gateway v0 status today | Packet path |
|---|---|---|
| `staged` | `validating` | Base |
| `validated` | A valid dry run with its ticket | Base |
| `applied_pending`, `applied: false` | `applying` | Changing, revert armed |
| `applied_pending`, `applied: true` | `pending` | Candidate, revert armed |
| `confirmed` | `confirmed` | Candidate, now the LKG |
| `reverted` | `rolled_back` | Base |
| `failed` before apply | `failed` | Base |
| `failed` after apply | `failed` with a retained restore record | Unknown. `write_block` is set and the restore is retried. |

`unknown` in the architecture document is Core's view while it cannot reach the
device. It is not a routerd state.

### 11.2 What routerd guarantees

1. **Revert first.** The pending record (candidate, base, deadline, `boot_id`)
   and a guard that works without routerd are durable before the first change.
   If arming fails, nothing is applied.
2. **The device's clock decides.** Core sends a duration. routerd checks it
   against local bounds (10 to 1800 s, default 300 s, the v0 values) and
   measures it with the boot-scoped clock. Apply time counts. The wire carries
   `remaining_ms`, never a deadline for Core to compute. A reboot ends the
   window and reverts.
3. **Confirm is explicit.** routerd never confirms because a process is alive or
   a session is open. It checks transaction, generation, `applied: true`, same
   boot, time left, challenge and evidence, under the lock the guard uses.
4. **Confirm needs a new session.** When the apply finishes, routerd closes all
   control sessions with `post_apply`. The `confirm_challenge` (128 random bits)
   is shown only in sessions whose handshake finished after that. On a remote
   Edge this proves that a new connection to Core works under the new rules. On
   the local socket it proves only that both processes run, so it never counts
   as evidence for the management path.
5. **Evidence is typed.** `operator` or `health_policy`. The capability document
   lists what the device accepts, and a transaction lists what it requires.
   #836 defines the content, including the rule that co-located confirmation
   must not depend only on the changed interface.
6. **Core cannot shorten the path.** No flag skips validation, plan, arming or
   confirmation. The first configuration and restores take the same path.

### 11.3 What this does not stop

A compromised Core with `change` and `decide` grants can stage a valid but
harmful policy, apply it, reconnect and confirm it. It can also lie about the
actor. Local policy, the typed schema and the device's own journal limit and
expose that. They do not prevent it.

Two controls are available. Local policy can withhold `decide` from Core, so
only `ctl` confirms. And evidence is extensible: a later `operator_signed` type
could need a signature from a key that Core does not hold. Whether that is
needed for the first release is an open question for #836.

### 11.4 Open for #836

- Guard mechanism per platform. v0 uses transient systemd units plus a boot
  unit. A static packaged guard that reads the pending record would avoid
  creating units at run time.
- Health policy content and required evidence per affected resource.
- Order and partial failure across interface, firewall, WAN, DNS and DHCP.
- Persistence on flash, and behaviour with a full or read-only store.
- Whether low-disruption changes such as one DNS record may use a shorter
  default window. They still use a transaction.

## 12. Sequence diagrams

### 12.1 Local socket: apply and confirm

```mermaid
sequenceDiagram
    autonumber
    actor Op as Operator
    participant C as panoptikon-core
    participant R as panoptikon-routerd
    participant G as Revert guard
    participant K as Linux adapter

    C->>R: connect routerd.sock
    R->>R: SO_PEERCRED UID and GID match local policy
    R->>C: hello (epoch, revision, protocol ranges)
    C->>R: welcome (core_id, protocol 1.0)
    R->>C: ready (grants, capabilities, status)

    Op->>C: edit configuration
    C->>R: config.plan (document)
    R->>K: validate, compile, diff
    R-->>C: plan (plan_digest, affected resources, disruption)
    C-->>Op: show the diff
    Op->>C: apply
    C->>C: store transaction_id
    C->>R: tx.stage (transaction_id, expected revision, document)
    R->>R: allocate and sync generation 42, validate
    R-->>C: validated (generation 42)
    C->>R: tx.apply (generation 42, plan_digest, 300 s)
    R->>G: persist the pending record, arm the guard
    R-->>C: applied_pending, applied false
    R->>K: apply steps, WAN last
    R-->>C: close post_apply

    C->>R: new connection and handshake
    C->>R: tx.get
    R-->>C: applied_pending, applied true, confirm_challenge, remaining_ms
    C-->>Op: countdown and affected resources
    alt operator confirms in time
        Op->>C: confirm after checking access
        C->>R: tx.confirm (generation 42, challenge, evidence)
        R->>R: check under the engine lock, generation 42 is the LKG
        R->>G: disarm
        R-->>C: confirmed
    else deadline passes, or Core or routerd dies
        G->>K: restore generation 41
        G->>G: record reverted
        Note over C,G: Core reads the outcome at its next session
    end
```

### 12.2 Remote mTLS: enroll, reconcile, survive offline

```mermaid
sequenceDiagram
    autonumber
    actor Op as Operator
    participant C as panoptikon-core
    participant E as routerd on Edge
    participant N as Packet path

    Op->>C: create device record
    C-->>Op: one-time token, core_id, Core SPKI pin
    Op->>E: enter them on the console
    E->>E: generate the device key
    E->>C: TLS 1.3, ALPN routerd-enroll, check the Core pin
    E->>C: token, CSR, device facts
    C-->>Op: device key fingerprint
    Op->>C: approve
    C-->>E: device certificate
    E->>E: store identity and Core policy

    E->>C: mTLS control session
    C->>C: check chain, SAN, device pin, revoked list
    E->>C: hello
    C->>E: welcome
    E->>C: ready (capabilities openwrt_uci, status)
    C->>C: reconcile, enable writes if in sync
    C->>E: telemetry.subscribe, credit

    Note over C,E: control channel lost
    N->>N: keeps forwarding on the LKG
    E->>E: buffer events, drop oldest samples when full
    C->>C: mark state stale, disable writes
    loop 1 s doubling to 60 s, with jitter
        E--xC: connect
    end
    E->>C: mTLS session, hello with the current revision
    C->>E: welcome
    E->>C: ready
    C->>C: reconcile by table 8.4
    E->>C: status, buffered events by seq, gap records, samples
    C->>E: ack, credit
    opt operator queued a change while offline
        C-->>Op: new plan against the current revision
        Op->>C: approve again
        C->>E: tx.stage
    end
```

### 12.3 Refusals: stale generation and version mismatch

```mermaid
sequenceDiagram
    autonumber
    participant C as Core restored from an old backup
    participant R as panoptikon-routerd
    participant N as Packet path

    rect rgba(128, 128, 128, 0.12)
    Note over C,R: stale generation
    C->>R: tx.stage (expected confirmed 38, head 40)
    R->>R: device has confirmed 42, head 45
    R->>R: journal the refusal, allocate nothing
    R-->>C: error stale_generation (current revision)
    C->>C: reconcile, row 6, fetch 39 to 42
    end

    rect rgba(128, 128, 128, 0.12)
    Note over C,R: unsupported content
    C->>R: tx.stage (schema panoptikon.routerd/v2)
    R-->>C: error schema_unsupported (supported v1)
    C->>R: tx.stage (v1 with an unknown firewall field)
    R-->>C: error unknown_field (path)
    end

    rect rgba(128, 128, 128, 0.12)
    Note over C,R: protocol mismatch
    R->>C: hello (protocol 2.0 to 2.3)
    C->>R: close protocol_unsupported (Core supports 1.0 to 1.4)
    C->>C: show the device as incompatible
    R->>R: retry every 15 minutes
    end

    N->>N: forwards on generation 42 throughout
```

## 13. Threat model and invariants

Protected: the packet path, root on the device, management access, device and
Core keys, and the audit history. In scope: a compromised Core, a compromised
LAN or WAN host, a stolen or cloned device, crashes and power loss. Out of
scope: a compromised kernel or root on the device, attacks on the update supply
chain (separate design), and physical attacks beyond making a stolen identity
revocable.

| # | Threat | Control | Remaining risk |
|---|---|---|---|
| T1 | Compromised Core tries to run commands | I1: closed operations, typed fields, no shell, constant exec directives | A bug in routerd's parser or renderer. Fuzz both. |
| T2 | Compromised Core skips validation or confirm | I2, I3: routerd enforces the state machine and holds the deadline | Valid but harmful policy, confirmed by Core (section 11.3) |
| T3 | Compromised Core locks out management | Local policy cannot be changed by Core. Unconfirmed changes revert. | Access paths not covered by local policy |
| T4 | Another local user opens the socket | Directory and socket modes, `SO_PEERCRED` UID and GID | Processes that run as the Core user |
| T5 | Network attacker imitates Core or a device | TLS 1.3, chain, name and pin on both sides | Theft of a private key, until revoked |
| T6 | CA key stolen | A certificate without a pinned key is refused | The pins are then the only layer. Replace the CA. |
| T7 | Token intercepted | One use, 15 minutes, bound to the first key, Core pinned before sending, approval by fingerprint | Pre-approved tokens |
| T8 | Replayed or reordered request | TLS, transaction ID and fingerprint, I4 revision check | — |
| T9 | Old or cloned Core pushes old state | I4, `store_epoch`, `core_instance_conflict` | — |
| T10 | Downgrade to a weaker protocol | Local minimum, TLS 1.3 only, no fallback | — |
| T11 | Telemetry floods Core or fills the device | Credit, frame limit, bounded buffers, control first | Lost samples, reported as gaps |
| T12 | Oversized or slow requests exhaust routerd | Frame limit, handshake timeout, one transaction, bounded reads | Slow answers. The guard is independent. |
| T13 | Agent credentials used against routerd | Separate listener, ALPN, credential and record type | — |
| T14 | Core or channel lost | I5, I6 | No new changes until it returns |
| T15 | Audit history erased by Core | The journal is written by routerd. No protocol operation deletes or edits it. | Root on the device. Bounded retention. |
| T16 | Secret leaks through diff, log or telemetry | Slots instead of values, adapter output redacted | Bugs in redaction. Test with marker secrets. |

**Invariants.** Each one needs an automated test before the feature it protects
may be called current.

| # | Invariant | How to verify |
|---|---|---|
| I1 | No protocol input reaches a shell, a program path or raw daemon configuration. | Schema review rule, fuzzing, renderer tests with hostile strings |
| I2 | No packet-path change without a validated transaction and a durable armed revert. | Fault injection before and after each step |
| I3 | Only routerd's boot-scoped clock and explicit evidence decide a transaction. | Wall-clock steps, killed Core, killed routerd, reboot |
| I4 | A write with a stale or foreign revision changes nothing and allocates nothing. | Property test over interleavings, replay after pruning |
| I5 | Losing Core, the channel or routerd does not change forwarding. | F-01, F-02 and F-03 in the [test plan](./test-plan.md) |
| I6 | Boot reaches the LKG without Core, network or database. | F-08 in the test plan |
| I7 | Authorization gives the same result on both transports. | One conformance suite run over both |
| I8 | Core works with an empty capability set. | Start and run the E2E suite with no capabilities |
| I9 | Unsupported input is refused and the LKG stays active. | Version matrix N/N-1 in both directions, unknown-field fuzzing |

## 14. Schemas

The blocks below are fragments of one OpenAPI 3.1 `components.schemas` map
(JSON Schema 2020-12). Joined in order they form a valid set. The first
implementation issue moves them to a file, which then becomes the source of
truth. Objects that Core sends are closed. Objects that routerd sends stay open
for additive minors.

### 14.1 Common types

```yaml
Uuid: { type: string, pattern: '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$' }
Sha256: { type: string, pattern: '^[0-9a-f]{64}$' }
Generation: { type: integer, minimum: 0, maximum: 9007199254740991 }
CapabilityId: { type: string, pattern: '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*$', maxLength: 96 }
Label: { type: string, maxLength: 256, pattern: '^[^\u0000-\u001f\u007f]*$' }
IfName: { type: string, pattern: '^[A-Za-z0-9][A-Za-z0-9_.-]{0,14}$' }
Prefix: { type: string, maxLength: 43, pattern: '^[0-9A-Fa-f:.]+/[0-9]{1,3}$' }
Ip: { type: string, maxLength: 39, pattern: '^[0-9A-Fa-f:.]+$' }
Port: { type: integer, minimum: 1, maximum: 65535 }
Actor:
  description: The person or automation Core names. Audit only, never authorization.
  type: string
  minLength: 1
  maxLength: 128
  pattern: '^[^\u0000-\u001f\u007f]+$'
Revision:
  type: object
  additionalProperties: false
  required: [store_epoch, confirmed_generation, confirmed_digest, head_generation]
  properties:
    store_epoch: { $ref: '#/components/schemas/Uuid' }
    confirmed_generation: { $ref: '#/components/schemas/Generation' }
    confirmed_digest:
      oneOf: [{ $ref: '#/components/schemas/Sha256' }, { type: 'null' }]
    head_generation: { $ref: '#/components/schemas/Generation' }
Error:
  type: object
  required: [code, message, retryable]
  properties:
    code:
      type: string
      description: Core treats an unknown code as a non-retryable failure.
      x-known-codes:
        [bad_frame, peer_not_authorized, identity_mismatch, grant_missing, protocol_unsupported,
         operation_unsupported, unknown_field, schema_unsupported, schema_invalid, capability_missing,
         capability_changed, local_policy_violation, secret_missing, stale_generation, plan_changed,
         drift_detected, idempotency_conflict, transaction_open, transaction_unknown, transaction_decided,
         transaction_expired, confirm_not_ready, confirm_challenge_invalid, evidence_insufficient,
         confirm_window_out_of_range, write_blocked, adapter_check_failed, arm_failed, apply_failed,
         restore_failed, too_large, busy, timeout, internal]
    message: { type: string, maxLength: 1024 }
    retryable: { type: boolean, description: The same request with the same IDs may be sent again. }
    details:
      type: array
      maxItems: 100
      items:
        type: object
        required: [message]
        properties:
          path: { type: string, description: JSON Pointer into the request. }
          capability: { $ref: '#/components/schemas/CapabilityId' }
          message: { type: string, maxLength: 1024 }
    revision: { $ref: '#/components/schemas/Revision' }
```

### 14.2 Handshake and session frames

```yaml
ProtocolRange:
  type: object
  additionalProperties: false
  required: [major, min_minor, max_minor]
  properties:
    major: { type: integer, minimum: 1 }
    min_minor: { type: integer, minimum: 0 }
    max_minor: { type: integer, minimum: 0 }
ProtocolVersion:
  type: object
  additionalProperties: false
  required: [major, minor]
  properties:
    major: { type: integer, minimum: 1 }
    minor: { type: integer, minimum: 0 }
Hello:
  description: routerd to Core, first frame. The layout is frozen across majors.
  type: object
  required: [kind, device_id, boot_id, protocols, max_frame_bytes, clock_state, software, revision]
  properties:
    kind: { const: hello }
    device_id: { $ref: '#/components/schemas/Uuid' }
    boot_id: { $ref: '#/components/schemas/Uuid' }
    protocols: { type: array, minItems: 1, maxItems: 8, items: { $ref: '#/components/schemas/ProtocolRange' } }
    max_frame_bytes: { type: integer, minimum: 65536, maximum: 8388608 }
    clock_state: { enum: [synced, unsynced] }
    software: { type: string, maxLength: 64 }
    revision: { $ref: '#/components/schemas/Revision' }
Welcome:
  type: object
  additionalProperties: false
  required: [kind, core_id, core_instance_id, protocol, max_frame_bytes]
  properties:
    kind: { const: welcome }
    core_id: { $ref: '#/components/schemas/Uuid' }
    core_instance_id: { $ref: '#/components/schemas/Uuid' }
    protocol: { $ref: '#/components/schemas/ProtocolVersion' }
    max_frame_bytes: { type: integer, minimum: 65536, maximum: 8388608 }
Ready:
  type: object
  required: [kind, session_id, grants, capabilities, status]
  properties:
    kind: { const: ready }
    session_id: { $ref: '#/components/schemas/Uuid' }
    grants:
      type: array
      uniqueItems: true
      items: { enum: [observe, plan, change, decide, action, identity] }
    capabilities: { $ref: '#/components/schemas/Capabilities' }
    status: { $ref: '#/components/schemas/Status' }
Close:
  description: Either side. The layout is frozen across majors.
  type: object
  required: [kind, code]
  properties:
    kind: { const: close }
    code:
      enum: [bad_frame, peer_not_authorized, identity_mismatch, protocol_unsupported, superseded,
             post_apply, slow_consumer, shutdown, timeout]
    message: { type: string, maxLength: 1024 }
    protocols: { type: array, maxItems: 8, items: { $ref: '#/components/schemas/ProtocolRange' } }
Ping:
  type: object
  additionalProperties: false
  required: [kind, nonce]
  properties:
    kind: { enum: [ping, pong] }
    nonce: { type: integer, minimum: 0, maximum: 9007199254740991 }
Request:
  description: Core to routerd. `params` is the schema named for `op` in OperationParams.
  type: object
  additionalProperties: false
  required: [kind, id, op, params]
  properties:
    kind: { const: request }
    id: { type: integer, minimum: 1, maximum: 9007199254740991, description: Unique in the session. Not an idempotency key. }
    op:
      enum: [capabilities.get, status.get, state.observe, generation.get, generation.list, logs.read,
             config.plan, tx.stage, tx.apply, tx.get, tx.confirm, tx.revert, exposure.reset,
             action.run,
             telemetry.subscribe, identity.core_pin]
    params: { type: object }
Response:
  type: object
  required: [kind, id]
  properties:
    kind: { const: response }
    id: { type: integer, minimum: 1 }
    result: { type: object }
    error: { $ref: '#/components/schemas/Error' }
  oneOf:
    - required: [result]
    - required: [error]
```

### 14.3 Capabilities

```yaml
Capabilities:
  type: object
  required: [digest, backend, desired_state_schemas, operations, resources, recovery, limits]
  properties:
    digest: { $ref: '#/components/schemas/Sha256', description: Over this object without `digest`. }
    backend:
      type: object
      required: [family, adapter_version, arch, os, kernel]
      properties:
        family: { type: string, examples: [linux_netlink, openwrt_uci, simulator] }
        adapter_version: { type: string }
        arch: { type: string }
        os: { type: string }
        kernel: { type: string }
    desired_state_schemas: { type: array, items: { type: string }, uniqueItems: true }
    operations: { type: array, items: { type: string }, uniqueItems: true }
    resources:
      type: array
      items:
        type: object
        required: [id, access, features, constraints, disruption]
        properties:
          id: { $ref: '#/components/schemas/CapabilityId' }
          access: { enum: [none, read, write] }
          features: { type: array, items: { $ref: '#/components/schemas/CapabilityId' }, uniqueItems: true }
          constraints: { type: object, additionalProperties: { type: integer } }
          disruption: { enum: [none, sessions, link] }
          reason: { type: string, description: Why access is reduced on this device. }
    recovery:
      type: object
      required: [revert_survives, out_of_band, confirm_evidence]
      properties:
        revert_survives:
          type: array
          uniqueItems: true
          items: { enum: [core_crash, routerd_crash, reboot, power_loss] }
        out_of_band: { type: array, items: { enum: [serial, hypervisor_console, local_console, failsafe] } }
        confirm_evidence: { type: array, items: { enum: [operator, health_policy] } }
    limits:
      type: object
      required: [max_frame_bytes, confirm_window_seconds, event_buffer_bytes, sample_buffer_bytes, generations_kept, max_open_transactions]
      properties:
        max_frame_bytes: { type: integer }
        confirm_window_seconds:
          type: object
          required: [min, default, max]
          properties: { min: { type: integer }, default: { type: integer }, max: { type: integer } }
        event_buffer_bytes: { type: integer }
        sample_buffer_bytes: { type: integer }
        generations_kept: { type: integer, minimum: 5 }
        max_open_transactions: { const: 1 }
  if:
    properties: { operations: { contains: { const: tx.apply } } }
  then:
    properties:
      recovery:
        properties:
          revert_survives: { minItems: 4 }
```

Example of an Edge that can only be read, as #836 has not landed for it:

```json
{
  "digest": "9f2c1f0e6b7a4d3c8e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5",
  "backend": {"family": "openwrt_uci", "adapter_version": "0.1.0", "arch": "mipsel_24kc", "os": "OpenWrt", "kernel": "6.6"},
  "desired_state_schemas": ["panoptikon.routerd/v1"],
  "operations": ["capabilities.get", "status.get", "state.observe", "logs.read", "telemetry.subscribe", "identity.core_pin"],
  "resources": [
    {"id": "interfaces", "access": "read", "features": ["vlan"], "constraints": {"max_vlans": 16}, "disruption": "link"},
    {"id": "firewall.filter", "access": "read", "features": ["zones"], "constraints": {"max_rules": 200}, "disruption": "none"},
    {"id": "dns.resolver", "access": "read", "features": ["host_overrides"], "constraints": {}, "disruption": "none"},
    {"id": "vpn.wireguard", "access": "none", "features": [], "constraints": {}, "disruption": "none", "reason": "kernel module not installed"}
  ],
  "recovery": {"revert_survives": [], "out_of_band": ["serial", "failsafe"], "confirm_evidence": []},
  "limits": {"max_frame_bytes": 262144, "confirm_window_seconds": {"min": 10, "default": 300, "max": 1800}, "event_buffer_bytes": 1048576, "sample_buffer_bytes": 262144, "generations_kept": 5, "max_open_transactions": 1}
}
```

### 14.4 Desired state

This covers the resources v0 manages today, without its pfSense import fields.
IPv6 and WireGuard sections are additive and need their own issues. Rule order
is list order. Semantic checks (address in prefix, unique names, existing
interfaces) belong to `config.plan`.

```yaml
Unmanaged:
  type: object
  additionalProperties: false
  required: [managed]
  properties: { managed: { const: false } }
SecretRef:
  type: object
  additionalProperties: false
  required: [secret_ref]
  properties: { secret_ref: { type: string, pattern: '^[a-z][a-z0-9-]{0,62}$' } }
DesiredState:
  type: object
  additionalProperties: false
  required: [schema, requires, resources]
  properties:
    schema: { const: panoptikon.routerd/v1 }
    requires: { type: array, items: { $ref: '#/components/schemas/CapabilityId' }, uniqueItems: true }
    resources:
      type: object
      additionalProperties: false
      description: Each writable resource of the device is present, managed or not.
      properties:
        interfaces: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/Interfaces' }] }
        routes: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/Routes' }] }
        wan.pppoe: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/Pppoe' }] }
        firewall.filter: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/Filter' }] }
        firewall.nat: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/Nat' }] }
        dhcp.v4: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/DhcpV4' }] }
        dns.resolver: { oneOf: [{ $ref: '#/components/schemas/Unmanaged' }, { $ref: '#/components/schemas/DnsResolver' }] }
Interfaces:
  type: object
  additionalProperties: false
  required: [managed, items]
  properties:
    managed: { const: true }
    items:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [name, zone, addresses, enabled]
        properties:
          name: { $ref: '#/components/schemas/IfName' }
          parent: { $ref: '#/components/schemas/IfName' }
          vlan: { type: integer, minimum: 1, maximum: 4094 }
          zone: { type: string, pattern: '^[a-z][a-z0-9_]{0,15}$' }
          addresses: { type: array, items: { $ref: '#/components/schemas/Prefix' } }
          mtu: { type: integer, minimum: 576, maximum: 9216 }
          enabled: { type: boolean }
Routes:
  type: object
  additionalProperties: false
  required: [managed, items]
  properties:
    managed: { const: true }
    items:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [destination]
        properties:
          destination: { $ref: '#/components/schemas/Prefix' }
          via: { $ref: '#/components/schemas/Ip' }
          interface: { $ref: '#/components/schemas/IfName' }
          metric: { type: integer, minimum: 0, maximum: 4294967295 }
        anyOf: [{ required: [via] }, { required: [interface] }]
Pppoe:
  type: object
  additionalProperties: false
  required: [managed, parent, interface, username, password, mtu]
  properties:
    managed: { const: true }
    parent: { $ref: '#/components/schemas/IfName' }
    interface: { $ref: '#/components/schemas/IfName' }
    username: { $ref: '#/components/schemas/SecretRef' }
    password: { $ref: '#/components/schemas/SecretRef' }
    service_name: { type: string, pattern: '^[A-Za-z0-9._-]{1,64}$' }
    mtu: { type: integer, minimum: 576, maximum: 1500 }
Match:
  type: object
  additionalProperties: false
  properties:
    from_zone: { type: string, pattern: '^[a-z][a-z0-9_]{0,15}$' }
    to_zone: { type: string, pattern: '^([a-z][a-z0-9_]{0,15}|self)$' }
    protocol: { enum: [tcp, udp, icmp, icmpv6] }
    source: { type: array, minItems: 1, items: { $ref: '#/components/schemas/Prefix' } }
    destination: { type: array, minItems: 1, items: { $ref: '#/components/schemas/Prefix' } }
    destination_ports: { type: array, minItems: 1, items: { $ref: '#/components/schemas/Port' } }
Filter:
  type: object
  additionalProperties: false
  required: [managed, default_forward, default_input, rules]
  properties:
    managed: { const: true }
    default_forward: { const: drop }
    default_input: { const: drop }
    rules:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [id, match, action]
        properties:
          id: { $ref: '#/components/schemas/Uuid' }
          match: { $ref: '#/components/schemas/Match' }
          action: { enum: [accept, drop, reject] }
          log: { type: boolean }
          description: { $ref: '#/components/schemas/Label' }
Nat:
  type: object
  additionalProperties: false
  required: [managed, masquerade_zones, port_forwards]
  properties:
    managed: { const: true }
    masquerade_zones: { type: array, items: { type: string, pattern: '^[a-z][a-z0-9_]{0,15}$' } }
    port_forwards:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [id, from_zone, protocol, port, target, target_port]
        properties:
          id: { $ref: '#/components/schemas/Uuid' }
          from_zone: { type: string, pattern: '^[a-z][a-z0-9_]{0,15}$' }
          protocol: { enum: [tcp, udp] }
          port: { $ref: '#/components/schemas/Port' }
          target: { $ref: '#/components/schemas/Ip' }
          target_port: { $ref: '#/components/schemas/Port' }
          description: { $ref: '#/components/schemas/Label' }
DhcpV4:
  type: object
  additionalProperties: false
  required: [managed, scopes]
  properties:
    managed: { const: true }
    scopes:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [interface, range_start, range_end, lease_seconds, reservations]
        properties:
          interface: { $ref: '#/components/schemas/IfName' }
          range_start: { $ref: '#/components/schemas/Ip' }
          range_end: { $ref: '#/components/schemas/Ip' }
          lease_seconds: { type: integer, minimum: 120 }
          gateway: { $ref: '#/components/schemas/Ip' }
          dns_servers: { type: array, items: { $ref: '#/components/schemas/Ip' } }
          domain: { $ref: '#/components/schemas/DnsName' }
          reservations:
            type: array
            items:
              type: object
              additionalProperties: false
              required: [mac, ip]
              properties:
                mac: { type: string, pattern: '^([0-9a-f]{2}:){5}[0-9a-f]{2}$' }
                ip: { $ref: '#/components/schemas/Ip' }
                hostname: { type: string, pattern: '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' }
DnsName:
  type: string
  maxLength: 253
  pattern: '^([a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?\.)*[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
DnsResolver:
  type: object
  additionalProperties: false
  required: [managed, listen, upstreams, host_overrides, domain_overrides]
  properties:
    managed: { const: true }
    listen: { type: array, items: { $ref: '#/components/schemas/IfName' } }
    dnssec: { type: boolean }
    upstreams:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [address]
        properties:
          address: { $ref: '#/components/schemas/Ip' }
          port: { $ref: '#/components/schemas/Port' }
          tls_name: { $ref: '#/components/schemas/DnsName' }
    host_overrides:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [name, addresses]
        properties:
          name: { $ref: '#/components/schemas/DnsName' }
          addresses: { type: array, minItems: 1, items: { $ref: '#/components/schemas/Ip' } }
    domain_overrides:
      type: array
      items:
        type: object
        additionalProperties: false
        required: [domain, server]
        properties:
          domain: { $ref: '#/components/schemas/DnsName' }
          server: { $ref: '#/components/schemas/Ip' }
          port: { $ref: '#/components/schemas/Port' }
```

### 14.5 Transactions

```yaml
PlanParams:
  type: object
  additionalProperties: false
  required: [expected, desired]
  properties:
    expected: { $ref: '#/components/schemas/Revision' }
    desired: { $ref: '#/components/schemas/DesiredSource' }
DesiredSource:
  oneOf:
    - type: object
      additionalProperties: false
      required: [state, digest]
      properties:
        state: { $ref: '#/components/schemas/DesiredState' }
        digest: { $ref: '#/components/schemas/Sha256' }
    - type: object
      additionalProperties: false
      required: [restore_generation]
      properties:
        restore_generation: { type: integer, minimum: 1, maximum: 9007199254740991 }
Plan:
  type: object
  required: [plan_digest, capability_digest, base, valid, no_change, affected, diagnostics]
  properties:
    plan_digest: { $ref: '#/components/schemas/Sha256', description: Over base revision, document digest, capability digest, affected, risk, management_touched, external_effects and state_diff. }
    capability_digest: { $ref: '#/components/schemas/Sha256' }
    base: { $ref: '#/components/schemas/Revision' }
    valid: { type: boolean }
    no_change: { type: boolean }
    affected:
      type: array
      items:
        type: object
        required: [resource, disruption]
        properties:
          resource: { $ref: '#/components/schemas/CapabilityId' }
          disruption: { enum: [none, sessions, link] }
          summary: { type: string }
    diagnostics: { type: array, items: { $ref: '#/components/schemas/Error' } }
    state_diff: { type: string, maxLength: 262144, description: Every value that the change adds, removes and replaces, as text without secrets. Empty if there is no difference. Absent if the document is not valid, or if the device cannot tell all of it. Escape it before it is shown. }
StageParams:
  type: object
  additionalProperties: false
  required: [transaction_id, expected, desired, actor]
  properties:
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    expected: { $ref: '#/components/schemas/Revision' }
    desired: { $ref: '#/components/schemas/DesiredSource' }
    drift_digest: { $ref: '#/components/schemas/Sha256' }
    actor: { $ref: '#/components/schemas/Actor' }
    comment: { $ref: '#/components/schemas/Label' }
ApplyParams:
  type: object
  additionalProperties: false
  required: [transaction_id, generation, plan_digest, confirm_window_seconds, actor]
  properties:
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    generation: { $ref: '#/components/schemas/Generation' }
    plan_digest: { $ref: '#/components/schemas/Sha256' }
    confirm_window_seconds: { type: integer, minimum: 10, maximum: 1800 }
    actor: { $ref: '#/components/schemas/Actor' }
ConfirmParams:
  type: object
  additionalProperties: false
  required: [transaction_id, generation, confirm_challenge, evidence, actor]
  properties:
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    generation: { $ref: '#/components/schemas/Generation' }
    confirm_challenge: { type: string, pattern: '^[0-9a-f]{32}$' }
    evidence:
      type: array
      minItems: 1
      items:
        type: object
        additionalProperties: false
        required: [type]
        properties:
          type: { enum: [operator, health_policy] }
          policy_id: { $ref: '#/components/schemas/CapabilityId' }
    actor: { $ref: '#/components/schemas/Actor' }
RevertParams:
  type: object
  additionalProperties: false
  required: [transaction_id, generation, actor]
  properties:
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    generation: { $ref: '#/components/schemas/Generation' }
    comment: { $ref: '#/components/schemas/Label' }
    actor: { $ref: '#/components/schemas/Actor' }
TransactionRef:
  type: object
  additionalProperties: false
  required: [transaction_id]
  properties: { transaction_id: { $ref: '#/components/schemas/Uuid' } }
StageResult:
  description: No transaction exists when the document equals the confirmed state.
  type: object
  required: [no_change, transaction]
  properties:
    no_change: { type: boolean }
    transaction:
      oneOf: [{ $ref: '#/components/schemas/Transaction' }, { type: 'null' }]
Transaction:
  type: object
  required: [transaction_id, generation, base_generation, state, applied, principal, actor, plan_digest, affected, remaining_ms, confirm_challenge, required_evidence, reason]
  properties:
    transaction_id: { $ref: '#/components/schemas/Uuid' }
    generation: { $ref: '#/components/schemas/Generation' }
    base_generation: { $ref: '#/components/schemas/Generation' }
    state: { enum: [staged, validated, applied_pending, confirmed, reverted, failed] }
    applied: { type: boolean, description: All apply steps finished. Confirm is refused before that. }
    principal: { type: string, examples: ['core:3b0a5b9e-0d5c-4a54-9d38-5a9f3c1b7e21', 'local:admin'] }
    actor: { $ref: '#/components/schemas/Actor' }
    plan_digest:
      oneOf: [{ $ref: '#/components/schemas/Sha256' }, { type: 'null' }]
    affected: { type: array, items: { $ref: '#/components/schemas/CapabilityId' } }
    remaining_ms: { type: [integer, 'null'], minimum: 0, description: Set only while applied_pending. }
    confirm_challenge: { type: [string, 'null'], description: Set only in a session opened after the apply finished. }
    required_evidence: { type: array, items: { enum: [operator, health_policy] } }
    reason:
      description: Why the transaction was reverted or failed.
      oneOf:
        - { type: 'null' }
        - enum: [requested, deadline, stage_expired, apply_error, reboot, validation, arm_failed, restore_failed]
    error: { $ref: '#/components/schemas/Error' }
OperationParams:
  description: Params schema per write operation. Read operations define theirs in the schema file.
  type: object
  properties:
    config.plan: { $ref: '#/components/schemas/PlanParams' }
    tx.stage: { $ref: '#/components/schemas/StageParams' }
    tx.apply: { $ref: '#/components/schemas/ApplyParams' }
    tx.get: { $ref: '#/components/schemas/TransactionRef' }
    tx.confirm: { $ref: '#/components/schemas/ConfirmParams' }
    tx.revert: { $ref: '#/components/schemas/RevertParams' }
    action.run: { $ref: '#/components/schemas/ActionParams' }
    telemetry.subscribe: { $ref: '#/components/schemas/SubscribeParams' }
    identity.core_pin: { $ref: '#/components/schemas/CorePinParams' }
ActionParams:
  type: object
  additionalProperties: false
  required: [action_id, action, actor]
  properties:
    action_id: { $ref: '#/components/schemas/Uuid' }
    actor: { $ref: '#/components/schemas/Actor' }
    action:
      oneOf:
        - type: object
          additionalProperties: false
          required: [type, service]
          properties:
            type: { const: service_restart }
            service: { enum: [dns, dhcp, ntp, wan] }
        - type: object
          additionalProperties: false
          required: [type]
          properties: { type: { const: ddns_update } }
        - type: object
          additionalProperties: false
          required: [type, probe, target]
          properties:
            type: { const: probe }
            probe: { enum: [ping, traceroute, dns] }
            target: { anyOf: [{ $ref: '#/components/schemas/Ip' }, { $ref: '#/components/schemas/DnsName' }] }
RenewRequest:
  description: routerd to Core, the only request that Core serves. Core answers with a Response whose result is RenewResult.
  type: object
  required: [kind, id, op, params]
  properties:
    kind: { const: request }
    id: { type: integer, minimum: 1, maximum: 9007199254740991 }
    op: { const: identity.renew }
    params:
      type: object
      required: [csr_pem]
      properties: { csr_pem: { type: string, maxLength: 8192 } }
RenewResult:
  type: object
  additionalProperties: false
  required: [certificate_chain_pem]
  properties: { certificate_chain_pem: { type: string, maxLength: 32768 } }
CorePinParams:
  type: object
  additionalProperties: false
  required: [next_pin]
  properties: { next_pin: { type: string, pattern: '^sha256/[A-Za-z0-9+/]{43}=$' } }
```

Example of `tx.stage` for a new port forward (other resources unmanaged on this
device):

```json
{
  "kind": "request",
  "id": 7,
  "op": "tx.stage",
  "params": {
    "transaction_id": "5f0f6f0e-6b1b-4f7e-9a39-0c6f0f1f2a3b",
    "expected": {
      "store_epoch": "0c7f2a52-55a0-4f0a-8b43-3d9a6b1f7c10",
      "confirmed_generation": 41,
      "confirmed_digest": "1111111111111111111111111111111111111111111111111111111111111111",
      "head_generation": 41
    },
    "desired": {
      "digest": "2222222222222222222222222222222222222222222222222222222222222222",
      "state": {
        "schema": "panoptikon.routerd/v1",
        "requires": ["firewall.nat"],
        "resources": {
          "firewall.nat": {
            "managed": true,
            "masquerade_zones": ["wan"],
            "port_forwards": [
              {"id": "8d6a3f0c-1c1d-4c55-8a5b-7e0f1a2b3c4d", "from_zone": "wan", "protocol": "tcp", "port": 443, "target": "192.0.2.20", "target_port": 8443}
            ]
          },
          "firewall.filter": {"managed": false}
        }
      }
    },
    "actor": "operator@example.test"
  }
}
```

### 14.6 Status, events and telemetry

```yaml
Status:
  type: object
  required: [revision, applied_generation, open_transaction, write_block, drift, boot_id, uptime_ms]
  properties:
    revision: { $ref: '#/components/schemas/Revision' }
    applied_generation: { $ref: '#/components/schemas/Generation', description: Differs from confirmed only while a transaction is applied_pending. }
    open_transaction:
      oneOf: [{ $ref: '#/components/schemas/Transaction' }, { type: 'null' }]
    write_block:
      oneOf:
        - { type: 'null' }
        - enum: [not_adopted, restore_failed, lkg_schema_unsupported, core_instance_conflict, store_unavailable]
    drift:
      type: object
      required: [state, digest, items]
      properties:
        state: { enum: [none, detected, unknown] }
        digest:
          oneOf: [{ $ref: '#/components/schemas/Sha256' }, { type: 'null' }]
        items:
          type: array
          items:
            type: object
            required: [resource, message]
            properties:
              resource: { $ref: '#/components/schemas/CapabilityId' }
              message: { type: string }
    boot_id: { $ref: '#/components/schemas/Uuid' }
    uptime_ms: { type: integer, minimum: 0 }
SubscribeParams:
  type: object
  additionalProperties: false
  required: [topics]
  properties:
    topics:
      type: array
      minItems: 1
      items:
        type: object
        additionalProperties: false
        required: [topic]
        properties:
          topic: { enum: [events, interface_counters, conntrack_summary, wan_quality, neighbours, dhcp_leases, service_state, system_load] }
          min_interval_ms: { type: integer, minimum: 1000 }
    resume:
      type: object
      additionalProperties: false
      required: [stream_id, after_seq]
      properties:
        stream_id: { $ref: '#/components/schemas/Uuid' }
        after_seq: { type: integer, minimum: 0 }
Timestamp:
  type: object
  required: [boot_id, boot_ms]
  properties:
    boot_id: { $ref: '#/components/schemas/Uuid' }
    boot_ms: { type: integer, minimum: 0 }
    unix_ms: { type: integer, minimum: 0, description: Present only when the clock is synchronized. }
Event:
  type: object
  required: [kind, stream_id, seq, type, at, data]
  properties:
    kind: { const: event }
    stream_id: { $ref: '#/components/schemas/Uuid' }
    seq: { type: integer, minimum: 1 }
    type:
      type: string
      examples: [tx.state, capabilities.changed, state.drift, link.state, wan.state, service.state, dhcp.lease, identity.changed, gap]
    at: { $ref: '#/components/schemas/Timestamp' }
    data: { type: object, description: 'For gap: first_seq, last_seq and dropped.' }
Samples:
  type: object
  required: [kind, stream_id, seq, topic, dropped, items]
  properties:
    kind: { const: samples }
    stream_id: { $ref: '#/components/schemas/Uuid' }
    seq: { type: integer, minimum: 1 }
    topic: { type: string }
    dropped: { type: integer, minimum: 0, description: Samples of this topic lost since the previous frame. }
    items:
      type: array
      items:
        type: object
        required: [at, values]
        properties:
          at: { $ref: '#/components/schemas/Timestamp' }
          labels: { type: object, additionalProperties: { type: string } }
          values: { type: object, additionalProperties: { type: number } }
Ack:
  type: object
  additionalProperties: false
  required: [kind, stream_id, seq]
  properties:
    kind: { const: ack }
    stream_id: { $ref: '#/components/schemas/Uuid' }
    seq: { type: integer, minimum: 1, description: Every event up to and including this one is stored. }
Credit:
  type: object
  additionalProperties: false
  required: [kind, bytes]
  properties:
    kind: { const: credit }
    bytes: { type: integer, minimum: 1, maximum: 16777216, description: Added to the remaining credit. }
```

Example of a dropped range after a long outage:

```json
{"kind": "event", "stream_id": "c1b2a3d4-0000-4000-8000-000000000001", "seq": 9120, "type": "gap", "at": {"boot_id": "c1b2a3d4-0000-4000-8000-0000000000aa", "boot_ms": 86400000}, "data": {"first_seq": 1200, "last_seq": 8044, "dropped": 6845}}
```

## 15. Alternatives considered

| Alternative | Why not |
|---|---|
| Keep the v0 HTTP API as the Core↔routerd contract | It fits a gateway that Core dials. Edge would need an inbound listener, and events with backpressure would need a second mechanism. It remains the contract for v0 gateways. |
| Core dials Edge | Exposes a privileged daemon on the router and fails behind NAT. A connection opened by Edge also proves the direction that matters for recovery. |
| gRPC and Protobuf | A larger runtime on small targets, and Protobuf ignores unknown fields by default, the opposite of what requests need here. Length-prefixed JSON is inspectable and v0 already uses Rust types with `serde`. A binary encoding can be a later major if Edge measurements call for it. |
| MQTT or another broker | Adds a component between Core and a privileged daemon and does not give request authorization or transactions. |
| Core runs with `NET_ADMIN`, no routerd | A bug in the web application becomes control of the packet path. Rejected in #834. |
| Core allocates generations | A restored or second Core would reuse numbers. The device is the only place where the order of applies is known. |
| Imperative RPC (`add_rule`, `del_route`) | No atomic base for a revert, and partial sequences after a crash. |
| Automatic drift correction | Overwrites an emergency fix made on the console, possibly the one that restored access. |

**Costs we accept.** routerd needs an engine, a store and a journal on every
platform, including small ones. A complete document per change is larger than a
patch. The extra reconnect adds a short delay to every apply. Requiring #836
before any write means the first releases of routerd can only observe.

## 16. Follow-on work

**Do not open these issues before this ADR is accepted.** Items marked with #836
also wait for that ADR. Sizes are meant to be one PR each.

| # | Issue | Depends on | Machine-checkable result |
|---|---|---|---|
| A1 | Move the schemas to a contract crate with Rust types and fixtures | — | Every example and negative fixture in CI |
| A2 | Framing, handshake and version selection as a transport-free library | A1 | Version matrix, unknown-field and frame fuzz tests |
| A3 | Simulator adapter and routerd engine: generations, idempotency, `config.plan`, no privileges | A2 | I4 property tests |
| A4 | Unix socket transport with `SO_PEERCRED` and local policy | A2 | Wrong UID, wrong GID and root refused |
| A5 | mTLS transport with pins, and the shared conformance suite | A2 | I7: same suite on both transports |
| A6 | Enrollment, renewal and revocation | A5 | Lost answer, expired certificate, revoked pin, reused token |
| A7 | Core session manager and reconciliation table | A3, A4 | One test per row of section 8.4 |
| A8 | Event and telemetry streams with credit and buffers | A3 | Slow consumer, gap, resume after restart |
| A9 | Core with an empty capability set, neighbour data and scans without `NET_ADMIN` | — | I8 in CI |
| B1 | Linux adapter, read-only: probe and observe | A3, A4 | Compared with kernel state in the lab |
| B2 | routerd packaging on x86: user, unit, polkit rule, links | B1 | Capability set read from `/proc`, F-03 |
| B3 | OpenWrt adapter, read-only, within #886 | A5 | Per-target capability report |
| C1 | Commit-confirm engine and guard on the simulator | #836, A3 | Fault injection at every step |
| C2 | Linux write path, one resource at a time, starting with `dns.resolver` | C1, B2 | F-04 to F-08 and F-11 in the lab |
| C3 | Confirm UI: countdown, affected resources, reconnect | C1, A7 | Playwright E2E |
| C4 | OpenWrt write path | C1, B3, #886 | HIL power-loss runs |
| D1 | Migration of a v0 gateway to routerd | C2 | Rehearsal in the lab, no production target |

## 17. Acceptance criteria of #884

| Criterion | Where |
|---|---|
| Core can run without `NET_ADMIN` | [4.1](#41-execution-contract), [4.2](#42-gap-to-close), I8, A9 |
| routerd has a bounded privileged API | [5.2](#52-privileges), [5.3](#53-no-command-execution), [7.3](#73-operations), I1 |
| Local and remote transports share one semantic contract | [6.1](#61-one-semantic-contract), [6.6](#66-authorization), I7 |
| Native Linux and OpenWrt differences are representable | [9](#9-capabilities-and-adapters), [14.3](#143-capabilities) |
| Endpoint agent and routerd cannot be confused | [5.4](#54-not-the-endpoint-agent), T13 |
| Failure, reconnect and versioning are deterministic | [7.2](#72-version-rules), [7.4](#74-liveness-and-reconnect), [8.3](#83-idempotency-and-replay), [8.4](#84-reconciliation), [8.5](#85-offline-and-last-known-good-behaviour) |
| Implementation is decomposed only after acceptance | [16](#16-follow-on-work) |

Acceptance of this ADR closes a design gate. It does not make routerd, native
forwarding, OpenWrt support or commit-confirm current.
