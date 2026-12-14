# Phase 0 · G0.1 — x86-64 Gateway Benchmark Harness

> **Roadmap status:** G0.1 hardware/substrate selection is **blocked** on multi-NIC
> 2.5GbE / 10GbE physical lab hardware. This harness provides the **current**
> reproducible software-forwarding benchmark and threshold template defined in
> [#835](https://git.oklabs.uk/BeFeast/panoptikon/issues/835) (part of
> [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834) and
> [`docs/GATEWAY-ARCHITECTURE.md`](../../../docs/GATEWAY-ARCHITECTURE.md)).

## Purpose

`g01-netns-bench.sh` creates an ephemeral, fully isolated 3-namespace Linux topology
(`lan` ↔ `gw` ↔ `wan`) using `veth` pairs and measures Linux kernel forwarding with
stateful `nftables` firewalling and IPv4 `masquerade` NAT (plus IPv6 stateful
forwarding):

```text
  [g01-<id>-lan]                 [g01-<id>-gw]                 [g01-<id>-wan]
  198.51.100.2/24 <== veth ==> 198.51.100.1/24   203.0.113.1/24 <== veth ==> 203.0.113.2/24
  fd00:100::2/64               fd00:100::1/64    fd00:200::1/64              fd00:200::2/64
                               (ip_forward=1, nftables filter + IPv4 masquerade)
```

All state (namespaces, veth interfaces, sysctls, `nftables` tables, `iperf3` server) is
confined to the ephemeral namespaces and torn down automatically on exit or signal. The
host's management interfaces, bridges, firewall rules, and sysctls are never modified.

## Requirements

- Linux x86-64 host with `iproute2` (`ip`), `nftables` (`nft`), `iperf3`, `ping`,
  `sysctl`, and `python3` (stdlib only, no third-party Python dependencies).
- `root` / `sudo` for live runs (`--dry-run` and unit tests require no privileges).

## Quick start

```bash
# 1. Validate syntax and unit tests (no root required)
bash -n scripts/bench/g0-1/g01-netns-bench.sh
python3 -m unittest discover -s scripts/bench/g0-1 -v

# 2. Preview topology, nftables ruleset, and workloads without touching the kernel
scripts/bench/g0-1/g01-netns-bench.sh --dry-run

# 3. Run the isolated software-forwarding arm (non-destructive)
sudo scripts/bench/g0-1/g01-netns-bench.sh \
  --duration 10 \
  --streams 4 \
  --profile software-baseline \
  --json-out g01-results.json \
  --md-out g01-summary.md
```

Use `--redact-host` when generating output intended for public issues or PRs.

## Comparing all G0.1 deployment arms

Issue `#835` compares five deployment arms on dedicated lab x86-64 hardware with at least
two physical NICs (2.5GbE and 10GbE classes):

| Arm | Substrate | How to run on a dual-NIC lab host | Status |
|---|---|---|---|
| **Arm 1** | Bare-metal Linux / netns baseline | Run `g01-netns-bench.sh` for kernel/nftables upper-bound ceiling; on dual-NIC hardware, bind physical LAN/WAN NICs directly to the gateway host with the same `nftables` ruleset and run `iperf3` + `ping` from external traffic generators. | **Current** (netns software ceiling) / **Blocked** (physical 2.5/10GbE NICs) |
| **Arm 2** | KVM + PCIe passthrough | Bind dual physical NICs via `vfio-pci` to an isolated Gateway VM (pinned vCPUs, matching `nftables` ruleset) and drive traffic from external LAN/WAN generators with the same `iperf3` + `ping` parameters. | **Blocked** (requires IOMMU + dual physical NICs) |
| **Arm 3** | KVM + SR-IOV VF | Create VFs on an SR-IOV-capable 10GbE NIC (`sriov_numvfs`), pass one LAN VF and one WAN VF to the Gateway VM, and run the same workload matrix. | **Blocked** (requires SR-IOV-capable NIC) |
| **Arm 4** | KVM + VirtIO / bridge | Attach multi-queue `virtio-net` (`vhost=on`, vhost threads isolated from DUT vCPU SMT siblings) to isolated bridges/TAPs and run the same workload matrix. | **Current** (lab virtual fabric) |
| **Arm 5** | LXC / netns with physical NIC move | Move physical LAN/WAN interfaces into an isolated network namespace (`ip link set <nic> netns <gw-ns>`) and apply the exact `nftables` ruleset from `--dry-run`. | **Blocked** (requires dual physical NICs) |

### Mandatory pre/post host state verification

Before running on any shared or lab host, capture baseline state and verify zero leftover
artifacts after teardown:

```bash
# Capture before run
{ ip -br link; ip netns list; sysctl net.ipv4.ip_forward net.ipv6.conf.all.forwarding; } > pre.txt
# Run benchmark ...
# Capture after run and compare
{ ip -br link; ip netns list; sysctl net.ipv4.ip_forward net.ipv6.conf.all.forwarding; } > post.txt
diff -u pre.txt post.txt
```

## Explicit G0.1 pass/fail threshold template

| Metric | `software-baseline` (netns) | `2.5gbe` target | `10gbe` target |
|---|---:|---:|---:|
| TCP single-stream (UL & DL) | ≥ 1,000 Mbps | ≥ 2,100 Mbps | ≥ 6,000 Mbps |
| TCP parallel-stream (UL & DL) | ≥ 2,000 Mbps | ≥ 2,300 Mbps | ≥ 9,000 Mbps |
| UDP 64B payload packet rate | ≥ 50,000 pps | ≥ 150,000 pps | ≥ 500,000 pps |
| Idle latency p99 | ≤ 2.0 ms | ≤ 1.0 ms | ≤ 1.0 ms |
| Saturated latency p99 | ≤ 15.0 ms | ≤ 5.0 ms | ≤ 5.0 ms |
| ICMP packet loss (idle & sat.) | 0.0% | 0.0% | 0.0% |
| Gateway interface RX/TX drops | 0 | 0 | 0 |
| Host/guest CPU headroom (physical arms) | recorded | < 70% at line rate | < 70% at line rate |
| Cold boot / link-flap recovery (physical arms) | n/a | ≤ 60 s boot / ≤ 5 s flap | ≤ 60 s boot / ≤ 5 s flap |

## Safety rules

- Never run benchmarks against a working production router or active controller instance.
- Record CPU model, kernel, NIC driver/firmware, offloads (`ethtool -k`), load average,
  and thermals alongside every result.
- Keep private hostnames, LAN IPs, and lab-host inventory out of public commits and PRs.
