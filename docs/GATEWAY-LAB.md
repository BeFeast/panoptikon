# Isolated Proxmox Gateway lab

The Proxmox lab is required for Gateway packet-path, failure, and recovery
verification. Run it on a dedicated virtual fabric with console access through
Proxmox. See the [Gateway architecture](GATEWAY-ARCHITECTURE.md#blocking-safety-invariants)
and [cutover record](CUTOVER.md#2-lab).

- **Current:** Controller mode and the supported MikroTik and pfSense integrations
  remain available. Gateway v0 uses standard Linux daemons. This baseline uses
  Linux forwarding, nftables, dnsmasq, and the actual Gateway v0 mTLS API in
  scratch mode. The fixture owns the packet path directly.
- **Planned:** the x86-64 Gateway splits unprivileged Core from privileged routerd.
  The local transport is a restricted Unix socket and remote transport is mTLS.
  Both use the shared capability, desired-state, and transaction contract.
  Panoptikon Edge uses target-specific OpenWrt packaging and ubus/UCI.
- **Blocked:** native forwarding, routerd, OpenWrt firmware, and production
  commit-confirm claims require the architecture's packet-path and failure gates.
  Commit-confirm and tested out-of-band recovery are release gates.

## Topology

```text
                         Proxmox console / guest agent
                           |                     |
WAN emulator ---- vmbr20 ---- Gateway VM ---- vmbr21 ---- clients, server, fault CT
  no uplink                   |
                              +------ vmbr22 ------ transient management probe, Controller CT
```

| Network | Addressing | Checks |
| --- | --- | --- |
| WAN, `vmbr20` | `198.51.100.0/24`, emulator `.1`, Gateway `.2` | IPv4 and source NAT use emulator TCP 18080. Gateway WAN TCP 18080 forwards to the server and TCP 18081 is dropped. |
| LAN, `vmbr21` | `192.0.2.0/24`, Gateway `.1`, server `.10`, fault CT `.20`, DHCP pool `.100–.119` | Clients receive router and DNS options and resolve `server.lab.test`. The server responds on TCP 8080. |
| Management, `vmbr22` | `203.0.113.0/24`, Gateway `.1`, transient probe `.2`, Controller `.10` | A TCP relay on `.1:8443` forwards mTLS intact to the loopback scratch API; the Gateway firewall allows only `.2` and `.10`. The probe and Controller (`panoptikon-server`) must authenticate with an allowed client CN. A missing client certificate fails TLS and a trusted certificate with the wrong CN gets HTTP 403. `verify` also checks that the Controller returns live Gateway capabilities and status over mTLS. |
| Synthetic off-lab target | `203.0.113.250/32` on the emulator loopback, with a host route from the Gateway via WAN | The emulator proves the endpoint is answering locally and the client proves the Gateway drops the attempt. |

All three bridges use `bridge-ports none` and accept only allow-listed virtual
peers. The host keeps them free of IP addresses, including IPv6 link-local
addresses, disables IPv6 and IPv4 forwarding on each bridge, and drops host-bound
IPv4, IPv6 and ARP frames at the bridge input hook. These rules are installed by
a lab-owned ifupdown2 hook when a lab bridge comes up. Guest-to-guest traffic
stays on the bridge forwarding path. The ISP emulator has IP forwarding disabled
and no default route.

The suite checks the L2 topology and L3 host controls before sending packets.
The fault CT then attempts IPv6 neighbor discovery for the LAN bridge's
link-local address and sends IPv4 directly to the bridge MAC at a synthetic
TEST-NET address. It requires unresolved IPv6 neighbor solicitation and an
increment in the host IPv4 drop counter. The separate Gateway policy check uses
the emulator's synthetic off-lab endpoint. Neither case sends a probe to a real
production LAN address. This evidence covers the isolated virtual fabric and
host IP plane.

The existing MikroTik integration lab tests a Controller talking to a managed
router. The Gateway lab instead tests the Gateway VM's forwarding and management
paths. Use dedicated guests and bridges for each. Never use the production router
or Controller container for Gateway experiments.

## Run the baseline

Use a dedicated Proxmox node or its root SSH alias. The baseline adopts two
Debian VMs with QEMU Guest Agent and two Debian DHCP client containers. It
expects the WAN and LAN bridges to exist. The ISP WAN NIC is `net1`, Gateway
WAN and LAN are `net0` and `net1`, and both clients use `net0`/`eth0` for LAN.
`create` reserves Gateway `net2` for management. Before first adoption it
takes a recovery snapshot of each VM and removes the ISP uplink if the old
layout still attaches ISP `net0` to `vmbr0`.

The VMs need Bash, iproute2 and systemd. The Gateway needs nftables, dnsmasq,
OpenSSL and the Gateway CLI with `serve` support. The clients need `dhclient`,
`curl`, and `getent`; the fault CT needs IPv4/IPv6 `ping`; the Controller CT
needs `openssl`, `python3`, and `panoptikon-server`. The ISP and Proxmox
host need `curl` for probes. The host also needs Python 3.11 or newer, iproute2,
nftables 1.0.7 or newer (for `destroy table`; Proxmox VE 9 ships it), and
ifupdown2 with its hook scripts enabled. Resolve any pending
Proxmox network configuration before running the lab commands. Cache a Debian container template
on the host before provisioning. The script uses it to create the server,
fault, and Controller guests without package downloads. Build the compatible Gateway CLI
with `cargo build --release -p panoptikon-gw` on a build host or use a
compatible prebuilt binary, and supply a prebuilt `panoptikon-server` binary
(for example from the `panoptikon-server-linux-x86_64` CI artifact).

Put the following assignments in the ignored `lab/.env` file or export them
in the calling environment. Fill in the VMIDs for the adopted lab, plus three
unused VMIDs for server, fault, and Controller. All seven IDs must be distinct
and in 9100–9199. The example addresses above are fixed TEST-NET addresses.

```sh
PROXMOX_HOST=<ssh-alias>
LAB_ISP=<isp-vmid>
LAB_GATEWAY=<gateway-vmid>
LAB_CLIENT=<first-client-vmid>
LAB_CLIENT2=<second-client-vmid>
LAB_SERVER=<unused-server-vmid>
LAB_FAULT=<unused-fault-vmid>
LAB_CONTROLLER=<unused-controller-vmid>
LAB_CT_TEMPLATE=<storage:vztmpl/debian-template.tar.zst>
LAB_CT_STORAGE=<container-storage>
LAB_GATEWAY_BINARY=<local-path-to-panoptikon-gw>
LAB_CONTROLLER_BINARY=<local-path-to-panoptikon-server>
```

| Command | Effect |
| --- | --- |
| `lab/lab create` | Validates the lab, provisions the management bridge and owned CTs (server, fault, Controller), installs the fixture and Controller mTLS config, renews client leases, and verifies. After verification it points `baseline` to the VM checkpoint for the active fixture, Gateway binary, and CA. Unchanged inputs reuse the checkpoint. Changed inputs create a new checkpoint and preserve earlier snapshots. Both binaries can be omitted after they are installed. |
| `lab/lab verify` | Emits schema-versioned JSON with pass/fail per check (including `controller_gateway_mtls`). A failure returns a nonzero exit code. Diagnostics go to stderr. Packet drops require matching counter increments or unresolved neighbor discovery. Authentication refusals require the matching TLS alert or HTTP 403 error. |
| `lab/lab snapshot NAME` | Records a named disk checkpoint of the two isolated router VMs. Take one before destructive experiments. |
| `lab/lab restore NAME`, `lab/lab reset NAME` | Validate both snapshot layouts and the expected Gateway binary digest, roll back both VMs, confirm the restored binary digest, re-sync the Controller CT's baseline TLS material and Gateway settings, renew client leases, and rerun the checks. CT disks are outside the VM checkpoint. |
| `lab/lab scenario NAME\|all` | Reset to `baseline`, run one named failure/recovery scenario (or `all` sequentially), emit schema-versioned JSON with per-scenario status and probe evidence, and restore `baseline` on exit. Returns nonzero if any scenario fails. |
| `lab/lab live-root on\|verify\|exercise\|kill-helper\|off` | Switch the Gateway VM between the scratch fixture and the live-root profile, check it, prove Controller changes on the real daemons, and kill the privileged helper mid-apply. See [Live-root profile](#live-root-profile). |
| `lab/lab teardown` | Shuts down the lab guests, removes only the three owned CTs, detaches the lab management NIC, removes the `vmbr22` stanza and host-plane hook/rules, and restores the prior WAN/LAN bridge sysctls. The adopted guests, WAN/LAN bridges, and snapshots are retained. |

## Recover a failed run

- If bridge validation or reload fails, the command restores its timestamped
  `/root/interfaces.bak.<timestamp>` copy and stops. Use the Proxmox console
  if the host loses connectivity. Check interface syntax and compare the state
  of all pre-existing bridges before retrying.
- Guest operations run through QEMU Guest Agent or `pct exec` on the host.
  If one guest times out, use its Proxmox console to inspect its services and
  link assignments. Retry `create` to finish interrupted provisioning.
- For a failed experiment, run `lab/lab reset baseline` or restore a named
  checkpoint. If only one VM rolls back, keep the lab isolated and repeat
  the same restore after fixing the reported failure.
- The pre-adoption snapshots are recovery archives. Historical snapshots may
  contain the old production-facing NIC. For manual recovery, keep the restored
  VMs stopped until every NIC and passthrough device has been checked, remove
  any production-facing attachment, then boot via the isolated fabric.
  The automated restore accepts only managed, isolated VM checkpoints.
- If an interrupted management probe left a `plh<SUFFIX>` veth on `vmbr22`
  or a `plns<SUFFIX>` network namespace, wait until all lab commands have
  stopped. Check the bridge and namespace with `ip link show master vmbr22`
  and `ip netns list`. After confirming the matching eight-hex-digit suffix
  and veth ownership, delete that specific link with `ip link delete plh<SUFFIX>`
  and that namespace with `ip netns delete plns<SUFFIX>`. Then rerun verification.
- The CA and leaf keys are generated inside the Gateway VM. The temporary
  management probe stages the client identity in a root-only directory and
  deletes it when the SSH command exits. Keep that material out of evidence.

## Live-root profile

The baseline runs the management API against a scratch root, so an applied
generation never reaches the daemons. The live-root profile hands the same
Gateway VM to Gateway v0 itself. A Controller change then reloads the real
nftables, unbound, dnsmasq and PPPoE configuration. Use it only in this
isolated fabric. It is not a production profile.

| Command | Effect |
| --- | --- |
| `lab/lab live-root on` | Restore and check `baseline`, then record it as the `lab_live_root_pre` checkpoint. Start a PPPoE access concentrator on the emulator (`198.51.100.1` to `198.51.100.2`, lab-only CHAP identity). On the Gateway, stop the scratch API and fixture DHCP/DNS, then run `panoptikon-gw apply-state --root /` with the fixture's TEST-NET seed plus `management.api`. The overlay sets the Controller to `192.0.2.30` and the CN to `panoptikon-lab-controller`. Confirm the bootstrap only after the PPPoE WAN is up. Enable the units the generation lists, then start `panoptikon-gw-api.service` and `panoptikon-gw-priv.socket`. Give the Controller CT a LAN leg (`net1`, `192.0.2.30`) and point it at `https://192.0.2.1:8443` with a fresh lab CA. Finish with `live-root verify`. The CA is made on the Proxmox host and its key is deleted when the command exits. Both binaries are optional, as in `create`. |
| `lab/lab live-root verify` | JSON pass/fail: live units active and enabled, API unit without `--root` and with the helper socket, running as `panoptikon-gw-api`, bound to `192.0.2.1:8443` only, confirmed generation; PPPoE WAN and default route; DHCP lease and DNS on both clients; LAN-to-WAN SNAT, rendered DNAT, and non-forwarded WAN drop; API unreachable from another LAN host and from WAN, wrong CN gets HTTP 403, no client certificate fails TLS; Controller mTLS status. |
| `lab/lab live-root exercise` | Through the Controller, using the same calls as the UI: add a DHCP reservation and renew the client onto it; add a host override and check that a client resolves it; add a port forward, check `nft list ruleset` and probe it from WAN, then delete it and check both again. Submit an unconfirmed change with a 30 s window, check that it resolves while pending, then check `rolled_back` at the deadline: the name is gone and the previous generation is active. |
| `lab/lab live-root kill-helper` | Through the Controller, submit a host override with a 30 s window and `kill -9` the root helper (`panoptikon-gw _priv`, one `panoptikon-gw-priv@` instance per request). **activate** (killed while the switched-in generation reloads the daemons): the guards must exist and roll it back by themselves at the deadline, with no later write; the change record must end `rolled_back`. **arm** (killed while it starts the guards, before any exists; retried up to 3 times when the kill lands after a guard exists): the engine generation is pending, `active` still names the previous generation, and there is no guard unit and no store record. A write inside the grace gets 409 `transaction_pending`. The record is still pending after deadline + 60 s, and the first write after that succeeds. Both phases: a retry with the same idempotency key returns the same change (or the same failure), no `panoptikon-gw*` unit is left failed, the name never resolves, the Controller still reads the Gateway, and the next change applies and confirms. Then `live-root verify`. |
| `lab/lab live-root off` | Same as `lab/lab reset baseline`. |

Every `restore`, `reset`, `scenario` and `live-root on` first leaves the
profile. The Controller CT is outside the VM checkpoints, so this removes its
LAN leg and the live TLS files, and puts back its database and binary from the
copy taken by `live-root on`. Then the VMs roll back to the scratch baseline.
While the profile is active, `verify`, `create` and `teardown` refuse to run.

Differences from the baseline, all lab-only:

- WAN is PPPoE, the only WAN the desired-state model supports. The emulator
  side is TEST-NET-2, which the bogon filter drops as a forwarded source, so
  the lab state sets `wan.block_bogons=false`. The private-source filter stays
  on.
- The API listens on the Gateway LAN address. The desired state allows no
  other listen address. The management NIC keeps its address, but the rendered
  firewall drops traffic on it.
- `apply` refuses paths it does not manage and generations without manifests
  ("fresh deploy only"). If the VM still has a pre-manifest generation store,
  `on` moves it and its links into `/usr/local/lib/panoptikon-lab/pre-live/`.
  It moves unmanaged `/etc/hostname` and `/etc/hosts` there too. The VM
  rollback brings them back.
- `apply` starts units but never enables them. Enabling them is a deploy step.
  Without it the Gateway boots without DNS and DHCP: the Controller reports
  `inactive_unit` drift, and `verify` fails while any listed unit is not
  enabled.

## Failure and recovery matrix

- **Current (slices 1–2, Gateway v0):** `lab/lab scenario NAME|all` exercises the
  shipped Gateway v0 (`panoptikon-gw`) management API through the lab Controller
  over mTLS (using a persistent scratch root `/var/lib/panoptikon-lab-api`
  seeded with a TEST-NET desired state), toggles the Gateway VM's isolated WAN
  NIC (`net0` on `vmbr20`), verifies Gateway v0's explicitly-disabled IPv6
  posture, and collects a cross-Gateway performance baseline. Every run starts
  from `baseline`, verifies real fault and recovery probes, emits JSON, and
  restores `baseline` on exit.
- **Planned:** IPv6 forwarding/RA/DHCPv6, static routes, VLANs, API-driven
  interface/link changes, and WireGuard are not shipped in Gateway v0 and are
  tracked as **planned** rows below.
- **Current (live-root lab profile):** `lab/lab live-root on|verify|exercise|kill-helper`
  runs the management API at `/` with the `panoptikon-gw-priv.socket` helper.
  It applies Controller changes to the real daemons and rolls back an
  unconfirmed change through the systemd watcher, or after a hard power-off
  through `panoptikon-gw-boot.service`, and survives `kill -9` of the
  separate privileged helper during an apply. These are lab results, not
  production claims.
- **Blocked:** live-root management lockout and out-of-band recovery, native forwarding,
  `panoptikon-routerd`, and production commit-confirm claims remain
  **blocked** until the architecture's packet-path and recovery gates pass.

| Scenario | Command | Fault and probes | Status |
| --- | --- | --- | --- |
| Commit-confirm timeout | `lab/lab scenario commit_confirm_timeout` | Submit `apply_desired_state` via Controller (12 s window), verify pending gen on API + disk symlink, wait past deadline without confirming; assert `rolled_back`, previous gen restored on API + disk, late confirm HTTP 409, packet-path checks pass. | **pass** |
| Commit-confirm persist | `lab/lab scenario commit_confirm_persist` | Submit `apply_desired_state` via Controller (12 s window), confirm within window (HTTP 200), wait past original deadline; assert new gen + ETag persist on API + disk, packet-path checks pass. | **pass** |
| Hard power-off while pending | `lab/lab scenario poweroff_while_pending` | Submit `apply_desired_state` (180 s window), verify kernel `boot_id` recorded in `state.json`, execute `qm stop` + `qm start`, verify new `boot_id`; assert change reverts and `verify` passes. | **pass** (#1002, fixed in #1004: the first read after a boot_id change reconciles the pending change) |
| Gateway API crash while pending | `lab/lab scenario api_crash_while_pending` | Submit `apply_desired_state` (16 s window), `kill -9` `panoptikon-lab-api.service` PID; assert systemd restarts with a new PID, pending state survives crash, and automatic rollback to previous gen completes after deadline with packet-path pass. | **pass** (in-process scratch helper; the separate `panoptikon-gw-priv.socket` helper crash is the live-root `kill-helper` row) |
| WAN loss, recovery, and link flap | `lab/lab scenario wan_loss_and_flap` | Set `link_down=1` on Gateway `net0` (`vmbr20`) only; assert WAN carrier 0 and WAN HTTP fails while LAN DNS, LAN HTTP, `client2` DHCP renewal, and Controller mTLS stay healthy; restore link, run 2 down/up flap cycles, assert full packet-path resumes. | **pass** |
| Invalid policy rejection | `lab/lab scenario invalid_policy` | Submit three invalid desired states (DHCP range outside `192.0.2.0/24`, overlapping DHCP reservation IP, malformed port forward `external_port=0` with off-LAN target); assert `dry-run` returns `valid=false` with matching errors, `POST /changes` is refused (HTTP 409 `plan_changed`), generation/ETag/disk symlink and packet-path stay unchanged. | **pass** |
| Management lockout attempt (API protected fields) | `lab/lab scenario management_lockout_attempt` | Submit desired states changing `management.api` (port/Controller IP/CN), `lan.address`, and `host.interfaces.lan_nic`; assert `dry-run` flags `protected_fields`, `POST /changes` is refused (HTTP 409), Controller mTLS and management API survive every attempt, generation/ETag/disk and packet-path stay unchanged. | **pass** (API protected-field guard; live-root firewall lockout & out-of-band recovery remain **blocked**) |
| IPv6 disabled-by-design policy | `lab/lab scenario ipv6_disabled_policy` | Verify rendered `90-panoptikon-gw.conf` (`disable_ipv6=1`, `forwarding=0`, `accept_ra=0`), `nftables.conf` (`meta nfproto ipv6 drop`), and `ppp/peers/wan` (`noipv6`); verify live Gateway `forwarding=0`, no global IPv6 or default route on LAN clients, and probe-specific nft counters see all three RFC 3849 echo requests from the fault CT on Gateway LAN ingress and zero on Gateway WAN egress (100% loss). | **pass** (Gateway v0 shipped policy; IPv6 forwarding/RA/DHCPv6 is **planned**) |
| Performance baseline | `lab/lab scenario performance_baseline` | Install `iperf3` from Debian packages in lab CTs (`client`, `server`) only; run TCP (8 s) and UDP (50 Mbps, 5 s) `client -> gateway (198.51.100.2:5201 DNAT+SNAT) -> server` with concurrent cross-Gateway ICMP ping (`client -> 198.51.100.1`), Gateway `/proc/stat` CPU, and NIC/nftables drop counters; prove Gateway `perf_fwd` counter matches forwarded bytes. | **baseline** (no pass/fail threshold yet; recorded: TCP ~16.2 Gbps, 2 retransmits, UDP 0.02 ms jitter / 0% loss, ICMP avg 0.70 ms idle -> 1.23 ms under load, Gateway CPU 11.9%, 0 NIC/nft drops) |
| IPv6 forwarding, RA, and DHCPv6 | — | Dual-stack forwarding, Router Advertisements, and DHCPv6 delegation. | **planned** (Gateway v0 explicitly disables IPv6 in sysctl, nftables, and pppd) |
| Static routes, VLANs, and API interface/link changes | — | Static route CRUD, 802.1Q VLAN subinterfaces, and remote interface/link state changes. | **planned** (not in Gateway v0 `DesiredState`/OpenAPI; VLAN NICs are rejected by validation and `host`/`lan`/`wan.*_nic` are CLI-only protected fields) |
| WireGuard | — | WireGuard interface, peers, and forwarding rules managed by Gateway. | **planned** (not modeled or rendered by Gateway v0 `panoptikon-gw`) |
| Live-root apply, confirm and deadline rollback | `lab/lab live-root exercise` | Controller changes (DHCP reservation, host override, port forward add/delete) reach dnsmasq, unbound and nftables. The client renews onto the reservation and resolves the name, the DNAT rule appears in and leaves `nft list ruleset`, and the WAN probe follows. An unconfirmed change resolves while pending and is `rolled_back` at its 30 s deadline, with the previous generation active. | **pass** (2026-12-07, 0.6.171; repeated through the UI with the default 300 s window) |
| Live-root boot recovery (`panoptikon-gw-boot.service`) | manual: pending change, then `qm stop` + `qm start` of the Gateway | The pending generation is switched back to its predecessor before the gated daemons start. The units come up, the name is gone, the Controller reports the change `rolled_back`, and `live-root verify` passes. | **pass** (2026-12-07, manual run; not yet a `scenario`) |
| Separate privileged helper crash | `lab/lab live-root kill-helper` | `kill -9` on the `panoptikon-gw-priv@` instance of a Controller change, (1) while it arms the rollback guards and (2) while the new generation reloads the daemons. | **pass** (2026-12-07, 0.6.172 on a gateway deployed with the production-derived state). Phase 2: the guards rolled back at the 30 s deadline. Phase 1 had found a wedge: the generation was recorded pending before any guard existed and before the store recorded the transaction, so nothing decided it and every later write got 409 `transaction_pending` (0.6.171). Since #1017 the next write after deadline + 60 s grace rolls it back first; nothing was switched in that window. |
| Core / `panoptikon-routerd` crashes, live-root management lockout, out-of-band recovery | — | Split-process crash, live-root firewall lockout, and production commit-confirm gates. | **blocked** (planned architecture; see [GATEWAY-ARCHITECTURE.md](GATEWAY-ARCHITECTURE.md#blocking-safety-invariants)) |

## Planned coverage

The baseline uses static IPv4 on WAN and a local emulator. Further packet-path
work must cover IPv6, PPPoE, hairpin NAT, routes, VLANs, interface/link changes,
WireGuard, WAN loss and recovery, and throughput, latency/jitter, packet rate,
CPU and drops. Failure and recovery gates include invalid policy, management
lockout, Core and routerd crashes, control-channel loss, commit-confirm expiry,
and reboot or power loss during pending apply.
