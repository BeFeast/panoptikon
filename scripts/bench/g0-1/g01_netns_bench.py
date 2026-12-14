#!/usr/bin/env python3
"""Phase 0 · G0.1 reproducible Linux network-namespace gateway benchmark harness.

Creates three ephemeral, isolated network namespaces (lan <-> gw <-> wan) connected
by veth pairs, configures stateful nftables firewall + IPv4 NAT (masquerade) and
IPv6 stateful forwarding inside the gateway namespace, and runs:
  - Idle RTT latency (p50/p95/p99, jitter, loss) for IPv4 and IPv6
  - iperf3 TCP single-stream and parallel-stream throughput (upload and download)
  - Concurrent saturated RTT latency + jitter during parallel download
  - iperf3 UDP small-packet (default 64B payload) PPS, jitter, and loss
  - Host CPU (/proc/stat), /proc/net/softnet_stat drops/squeezes, gateway veth
    RX/TX drops, TCP retransmits, and gateway conntrack counts

All state is scoped to the ephemeral namespaces and cleaned up on exit or signal.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import platform
import re
import signal
import subprocess
import sys
import threading
import time
import uuid
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable


# RFC 5737 documentation/test subnets and ULA IPv6 prefixes (no collision with host LANs)
LAN_V4_CIDR = "198.51.100.2/24"
GW_LAN_V4_CIDR = "198.51.100.1/24"
GW_LAN_V4_IP = "198.51.100.1"
GW_WAN_V4_CIDR = "203.0.113.1/24"
WAN_V4_CIDR = "203.0.113.2/24"
WAN_V4_IP = "203.0.113.2"

LAN_V6_CIDR = "fd00:100::2/64"
GW_LAN_V6_CIDR = "fd00:100::1/64"
GW_LAN_V6_IP = "fd00:100::1"
GW_WAN_V6_CIDR = "fd00:200::1/64"
WAN_V6_CIDR = "fd00:200::2/64"
WAN_V6_IP = "fd00:200::2"

VETH_LAN = "veth-lan"
VETH_GW_LAN = "veth-gw-lan"
VETH_GW_WAN = "veth-gw-wan"
VETH_WAN = "veth-wan"

THRESHOLD_PROFILES: dict[str, dict[str, float]] = {
    "software-baseline": {
        "min_tcp_single_mbps": 1000.0,
        "min_tcp_parallel_mbps": 2000.0,
        "min_udp_64b_pps": 50000.0,
        "max_idle_p99_ms": 2.0,
        "max_saturated_p99_ms": 15.0,
        "max_ping_loss_pct": 0.0,
        "max_gw_link_drops": 0.0,
    },
    "2.5gbe": {
        "min_tcp_single_mbps": 2100.0,
        "min_tcp_parallel_mbps": 2300.0,
        "min_udp_64b_pps": 150000.0,
        "max_idle_p99_ms": 1.0,
        "max_saturated_p99_ms": 5.0,
        "max_ping_loss_pct": 0.0,
        "max_gw_link_drops": 0.0,
    },
    "10gbe": {
        "min_tcp_single_mbps": 6000.0,
        "min_tcp_parallel_mbps": 9000.0,
        "min_udp_64b_pps": 500000.0,
        "max_idle_p99_ms": 1.0,
        "max_saturated_p99_ms": 5.0,
        "max_ping_loss_pct": 0.0,
        "max_gw_link_drops": 0.0,
    },
}


# ---------------------------------------------------------------------------
# Pure parsing & metrics helpers (unit-tested)
# ---------------------------------------------------------------------------

def percentile(sorted_values: list[float], pct: float) -> float | None:
    """Linear-interpolated percentile on a pre-sorted list."""
    if not sorted_values:
        return None
    if len(sorted_values) == 1:
        return round(sorted_values[0], 4)
    k = (len(sorted_values) - 1) * (pct / 100.0)
    lo = math.floor(k)
    hi = math.ceil(k)
    if lo == hi:
        return round(sorted_values[lo], 4)
    val = sorted_values[lo] + (sorted_values[hi] - sorted_values[lo]) * (k - lo)
    return round(val, 4)


def parse_ping_output(stdout: str) -> dict[str, Any]:
    """Parse GNU/iputils ping output into latency percentiles, jitter, and loss."""
    rtts: list[float] = []
    for line in stdout.splitlines():
        m = re.search(r"time=([0-9]+(?:\.[0-9]+)?)\s*ms", line)
        if m:
            rtts.append(float(m.group(1)))

    transmitted = 0
    received = len(rtts)
    loss_pct = 100.0 if received == 0 else 0.0
    m_stat = re.search(
        r"(\d+)\s+packets transmitted,\s+(\d+)\s+received.*?([0-9]+(?:\.[0-9]+)?)%\s+packet loss",
        stdout,
    )
    if m_stat:
        transmitted = int(m_stat.group(1))
        received = int(m_stat.group(2))
        loss_pct = float(m_stat.group(3))

    sorted_rtts = sorted(rtts)
    jitter_ms: float | None = None
    if len(rtts) >= 2:
        diffs = [abs(rtts[i] - rtts[i - 1]) for i in range(1, len(rtts))]
        jitter_ms = round(sum(diffs) / len(diffs), 4)
    elif len(rtts) == 1:
        jitter_ms = 0.0

    return {
        "transmitted": transmitted,
        "received": received,
        "loss_pct": round(loss_pct, 3),
        "samples": len(rtts),
        "min_ms": round(sorted_rtts[0], 4) if sorted_rtts else None,
        "mean_ms": round(sum(rtts) / len(rtts), 4) if rtts else None,
        "p50_ms": percentile(sorted_rtts, 50.0),
        "p95_ms": percentile(sorted_rtts, 95.0),
        "p99_ms": percentile(sorted_rtts, 99.0),
        "max_ms": round(sorted_rtts[-1], 4) if sorted_rtts else None,
        "jitter_ms": jitter_ms,
    }


def parse_iperf3_tcp(raw_json: str) -> dict[str, Any]:
    """Parse iperf3 -J TCP output."""
    data = json.loads(raw_json)
    if data.get("error"):
        raise RuntimeError(f"iperf3 error: {data['error']}")
    end = data.get("end", {})
    sum_sent = end.get("sum_sent", {})
    sum_recv = end.get("sum_received", {})
    cpu = end.get("cpu_utilization_percent", {})

    sent_bps = float(sum_sent.get("bits_per_second", 0.0))
    recv_bps = float(sum_recv.get("bits_per_second", 0.0))
    retransmits = sum_sent.get("retransmits")
    if retransmits is None:
        retransmits = sum(
            int(s.get("sender", {}).get("retransmits", 0))
            for s in end.get("streams", [])
        )

    return {
        "sender_mbps": round(sent_bps / 1_000_000.0, 2),
        "receiver_mbps": round(recv_bps / 1_000_000.0, 2),
        "bytes_received": int(sum_recv.get("bytes", 0)),
        "duration_s": round(float(sum_recv.get("seconds", sum_sent.get("seconds", 0.0))), 3),
        "retransmits": int(retransmits),
        "host_cpu_pct": round(float(cpu.get("host_total", 0.0)), 2),
        "remote_cpu_pct": round(float(cpu.get("remote_total", 0.0)), 2),
    }


def parse_iperf3_udp(raw_json: str) -> dict[str, Any]:
    """Parse iperf3 -J UDP output for small-packet PPS, jitter, and loss."""
    data = json.loads(raw_json)
    if data.get("error"):
        raise RuntimeError(f"iperf3 error: {data['error']}")
    end = data.get("end", {})
    summary = end.get("sum", {})
    if not summary and end.get("streams"):
        summary = end["streams"][0].get("udp", {})

    seconds = float(summary.get("seconds", 0.0))
    packets = int(summary.get("packets", 0))
    lost_packets = int(summary.get("lost_packets", 0))
    received_packets = max(0, packets - lost_packets)
    bps = float(summary.get("bits_per_second", 0.0))

    sent_pps = (packets / seconds) if seconds > 0 else 0.0
    recv_pps = (received_packets / seconds) if seconds > 0 else 0.0

    return {
        "mbps": round(bps / 1_000_000.0, 2),
        "duration_s": round(seconds, 3),
        "packets_sent": packets,
        "packets_received": received_packets,
        "lost_packets": lost_packets,
        "lost_pct": round(float(summary.get("lost_percent", 0.0)), 3),
        "sent_pps": round(sent_pps, 1),
        "received_pps": round(recv_pps, 1),
        "jitter_ms": round(float(summary.get("jitter_ms", 0.0)), 4),
    }


def parse_proc_stat_cpu(content: str) -> dict[str, int]:
    """Parse aggregate cpu line from /proc/stat."""
    for line in content.splitlines():
        if line.startswith("cpu "):
            parts = line.split()[1:]
            vals = [int(x) for x in parts]
            while len(vals) < 8:
                vals.append(0)
            return {
                "user": vals[0],
                "nice": vals[1],
                "system": vals[2],
                "idle": vals[3],
                "iowait": vals[4],
                "irq": vals[5],
                "softirq": vals[6],
                "steal": vals[7],
            }
    raise ValueError("Missing aggregate 'cpu ' line in /proc/stat")


def compute_cpu_delta(before: dict[str, int], after: dict[str, int]) -> dict[str, float]:
    """Compute percentage breakdown between two /proc/stat snapshots."""
    deltas = {k: max(0, after[k] - before[k]) for k in before}
    total = sum(deltas.values())
    if total == 0:
        return {
            "busy_pct": 0.0,
            "user_pct": 0.0,
            "system_pct": 0.0,
            "softirq_pct": 0.0,
            "irq_pct": 0.0,
            "iowait_pct": 0.0,
            "steal_pct": 0.0,
            "idle_pct": 100.0,
        }
    idle_total = deltas["idle"] + deltas["iowait"]
    busy = total - idle_total
    return {
        "busy_pct": round(100.0 * busy / total, 2),
        "user_pct": round(100.0 * (deltas["user"] + deltas["nice"]) / total, 2),
        "system_pct": round(100.0 * deltas["system"] / total, 2),
        "softirq_pct": round(100.0 * deltas["softirq"] / total, 2),
        "irq_pct": round(100.0 * deltas["irq"] / total, 2),
        "iowait_pct": round(100.0 * deltas["iowait"] / total, 2),
        "steal_pct": round(100.0 * deltas["steal"] / total, 2),
        "idle_pct": round(100.0 * deltas["idle"] / total, 2),
    }


def parse_softnet_stat(content: str) -> dict[str, int]:
    """Aggregate processed, dropped, and time_squeeze columns across all CPUs."""
    processed = 0
    dropped = 0
    time_squeeze = 0
    for line in content.splitlines():
        cols = line.strip().split()
        if len(cols) >= 3:
            processed += int(cols[0], 16)
            dropped += int(cols[1], 16)
            time_squeeze += int(cols[2], 16)
    return {
        "processed": processed,
        "dropped": dropped,
        "time_squeeze": time_squeeze,
    }


def compute_softnet_delta(before: dict[str, int], after: dict[str, int]) -> dict[str, int]:
    return {
        "processed": max(0, after["processed"] - before["processed"]),
        "dropped": max(0, after["dropped"] - before["dropped"]),
        "time_squeeze": max(0, after["time_squeeze"] - before["time_squeeze"]),
    }


def parse_ip_link_stats(raw_json: str, iface_names: list[str]) -> dict[str, dict[str, int]]:
    """Parse `ip -j -s link show` JSON for named interfaces."""
    items = json.loads(raw_json)
    out: dict[str, dict[str, int]] = {}
    wanted = set(iface_names)
    for item in items:
        name = item.get("ifname")
        if name not in wanted:
            continue
        stats = item.get("stats64") or item.get("stats") or {}
        rx = stats.get("rx", {})
        tx = stats.get("tx", {})
        out[name] = {
            "rx_bytes": int(rx.get("bytes", 0)),
            "rx_packets": int(rx.get("packets", 0)),
            "rx_errors": int(rx.get("errors", 0)),
            "rx_dropped": int(rx.get("dropped", 0)),
            "tx_bytes": int(tx.get("bytes", 0)),
            "tx_packets": int(tx.get("packets", 0)),
            "tx_errors": int(tx.get("errors", 0)),
            "tx_dropped": int(tx.get("dropped", 0)),
        }
    return out


def compute_link_stats_delta(
    before: dict[str, dict[str, int]],
    after: dict[str, dict[str, int]],
) -> dict[str, dict[str, int]]:
    out: dict[str, dict[str, int]] = {}
    for name, a_vals in after.items():
        b_vals = before.get(name, {})
        out[name] = {k: max(0, a_vals[k] - b_vals.get(k, 0)) for k in a_vals}
    return out


def evaluate_thresholds(results: dict[str, Any], profile_name: str) -> dict[str, Any]:
    """Evaluate benchmark results against a named G0.1 threshold profile."""
    profile = THRESHOLD_PROFILES[profile_name]
    checks: list[dict[str, Any]] = []

    def add_check(name: str, observed: float | None, op: str, threshold: float, unit: str) -> None:
        if observed is None:
            passed = False
        elif op == ">=":
            passed = observed >= threshold
        else:
            passed = observed <= threshold
        checks.append({
            "name": name,
            "observed": observed,
            "operator": op,
            "threshold": threshold,
            "unit": unit,
            "status": "PASS" if passed else "FAIL",
        })

    def eval_family(prefix: str, family: dict[str, Any]) -> None:
        if "tcp_single_upload" in family:
            add_check(f"{prefix}_tcp_single_upload", family["tcp_single_upload"]["receiver_mbps"], ">=", profile["min_tcp_single_mbps"], "Mbps")
        if "tcp_single_download" in family:
            add_check(f"{prefix}_tcp_single_download", family["tcp_single_download"]["receiver_mbps"], ">=", profile["min_tcp_single_mbps"], "Mbps")
        if "tcp_parallel_upload" in family:
            add_check(f"{prefix}_tcp_parallel_upload", family["tcp_parallel_upload"]["receiver_mbps"], ">=", profile["min_tcp_parallel_mbps"], "Mbps")
        if "tcp_parallel_download" in family:
            add_check(f"{prefix}_tcp_parallel_download", family["tcp_parallel_download"]["receiver_mbps"], ">=", profile["min_tcp_parallel_mbps"], "Mbps")
        if "udp_64b_upload" in family:
            add_check(f"{prefix}_udp_64b_upload_pps", family["udp_64b_upload"]["received_pps"], ">=", profile["min_udp_64b_pps"], "pps")
        if "udp_64b_download" in family:
            add_check(f"{prefix}_udp_64b_download_pps", family["udp_64b_download"]["received_pps"], ">=", profile["min_udp_64b_pps"], "pps")
        if "idle_latency" in family:
            add_check(f"{prefix}_idle_p99", family["idle_latency"]["p99_ms"], "<=", profile["max_idle_p99_ms"], "ms")
            add_check(f"{prefix}_idle_loss", family["idle_latency"]["loss_pct"], "<=", profile["max_ping_loss_pct"], "%")
        if "saturated_latency" in family:
            add_check(f"{prefix}_saturated_p99", family["saturated_latency"]["p99_ms"], "<=", profile["max_saturated_p99_ms"], "ms")
            add_check(f"{prefix}_saturated_loss", family["saturated_latency"]["loss_pct"], "<=", profile["max_ping_loss_pct"], "%")

    v4 = results.get("ipv4")
    if isinstance(v4, dict) and v4:
        eval_family("ipv4", v4)

    v6 = results.get("ipv6")
    if isinstance(v6, dict) and v6:
        eval_family("ipv6", v6)

    gw_drops = results.get("telemetry", {}).get("gw_link_drops_total", 0)
    add_check("gw_link_drops_total", float(gw_drops), "<=", profile["max_gw_link_drops"], "pkts")

    overall = "PASS" if checks and all(c["status"] == "PASS" for c in checks) else "FAIL"
    return {
        "profile": profile_name,
        "overall": overall,
        "checks": checks,
    }


def render_markdown_summary(report: dict[str, Any]) -> str:
    """Render a concise Markdown summary table from a G0.1 benchmark JSON report."""
    meta = report.get("metadata", {})
    res = report.get("results", {})
    ev = report.get("evaluation", {})
    lines = [
        f"# G0.1 Benchmark Summary — {meta.get('arm_name', 'netns-software-forwarding')}",
        "",
        f"- **Timestamp (UTC):** {meta.get('timestamp_utc', 'n/a')}",
        f"- **Kernel:** `{meta.get('kernel', 'n/a')}`",
        f"- **CPU:** `{meta.get('cpu_model', 'n/a')}` ({meta.get('cpu_count', 'n/a')} logical CPUs)",
        f"- **Profile / Verdict:** `{ev.get('profile', 'n/a')}` -> **{ev.get('overall', 'n/a')}**",
        "",
        "## Throughput & Packet Rate",
        "",
        "| Workload | Family | Direction | Throughput (Mbps) | PPS (recv) | Retrans / Loss | Host CPU busy % | SoftIRQ % |",
        "|---|---|---|---:|---:|---:|---:|---:|",
    ]

    for fam in ("ipv4", "ipv6"):
        fdata = res.get(fam)
        if not isinstance(fdata, dict):
            continue
        for key, label, direction in (
            ("tcp_single_upload", "TCP 1-stream", "LAN->WAN"),
            ("tcp_single_download", "TCP 1-stream", "WAN->LAN"),
            ("tcp_parallel_upload", f"TCP {meta.get('streams', 4)}-stream", "LAN->WAN"),
            ("tcp_parallel_download", f"TCP {meta.get('streams', 4)}-stream", "WAN->LAN"),
        ):
            item = fdata.get(key)
            if not item:
                continue
            cpu = item.get("host_cpu_delta", {})
            lines.append(
                f"| {label} | {fam.upper()} | {direction} | {item['receiver_mbps']:.2f} | — | {item['retransmits']} retr | "
                f"{cpu.get('busy_pct', 0.0):.1f}% | {cpu.get('softirq_pct', 0.0):.1f}% |"
            )
        for key, label, direction in (
            ("udp_64b_upload", f"UDP {meta.get('udp_pkt_size', 64)}B", "LAN->WAN"),
            ("udp_64b_download", f"UDP {meta.get('udp_pkt_size', 64)}B", "WAN->LAN"),
        ):
            item = fdata.get(key)
            if not item:
                continue
            cpu = item.get("host_cpu_delta", {})
            lines.append(
                f"| {label} | {fam.upper()} | {direction} | {item['mbps']:.2f} | {item['received_pps']:.0f} | "
                f"{item['lost_pct']:.2f}% loss | {cpu.get('busy_pct', 0.0):.1f}% | {cpu.get('softirq_pct', 0.0):.1f}% |"
            )

    lines.extend([
        "",
        "## Latency & Jitter",
        "",
        "| Condition | Family | p50 (ms) | p95 (ms) | p99 (ms) | Jitter (ms) | Loss (%) |",
        "|---|---|---:|---:|---:|---:|---:|",
    ])
    for fam in ("ipv4", "ipv6"):
        fdata = res.get(fam)
        if not isinstance(fdata, dict):
            continue
        for key, label in (("idle_latency", "Idle"), ("saturated_latency", "Saturated (parallel DL)")):
            item = fdata.get(key)
            if not item:
                continue
            lines.append(
                f"| {label} | {fam.upper()} | {item.get('p50_ms')} | {item.get('p95_ms')} | "
                f"{item.get('p99_ms')} | {item.get('jitter_ms')} | {item.get('loss_pct')} |"
            )

    tel = res.get("telemetry", {})
    softnet = tel.get("softnet_delta", {})
    lines.extend([
        "",
        "## Host & Gateway Telemetry",
        "",
        f"- **Gateway link drops (RX+TX):** {tel.get('gw_link_drops_total', 0)}",
        f"- **softnet_stat delta:** processed={softnet.get('processed', 0)}, dropped={softnet.get('dropped', 0)}, time_squeeze={softnet.get('time_squeeze', 0)}",
        f"- **Gateway conntrack peak / max:** {tel.get('conntrack_peak', 'n/a')} / {tel.get('conntrack_max', 'n/a')}",
        "",
        "## Threshold Evaluation",
        "",
        "| Check | Observed | Rule | Result |",
        "|---|---:|---|---|",
    ])
    for chk in ev.get("checks", []):
        lines.append(
            f"| `{chk['name']}` | {chk['observed']} {chk['unit']} | {chk['operator']} {chk['threshold']} {chk['unit']} | **{chk['status']}** |"
        )
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Runtime execution & netns lifecycle
# ---------------------------------------------------------------------------

def _run(cmd: list[str], *, check: bool = True, input_text: str | None = None, timeout: int | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        input=input_text,
        text=True,
        capture_output=True,
        check=check,
        timeout=timeout,
    )


def _read_text(path: str) -> str:
    return Path(path).read_text(encoding="utf-8")


def _cpu_model() -> str:
    try:
        for line in _read_text("/proc/cpuinfo").splitlines():
            if line.lower().startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def _cmd_version(cmd: list[str]) -> str:
    try:
        res = _run(cmd, check=False, timeout=5)
        first = (res.stdout or res.stderr).strip().splitlines()
        return first[0] if first else "unknown"
    except OSError:
        return "missing"


def _thermal_max_c() -> float | None:
    temps: list[float] = []
    thermal_dir = Path("/sys/class/thermal")
    if not thermal_dir.exists():
        return None
    for zone in thermal_dir.glob("thermal_zone*/temp"):
        try:
            raw = int(zone.read_text(encoding="utf-8").strip())
            if 0 < raw < 200_000:
                temps.append(raw / 1000.0)
        except (OSError, ValueError):
            continue
    return round(max(temps), 1) if temps else None


@dataclass
class NetnsBench:
    duration: int = 10
    streams: int = 4
    udp_pkt_size: int = 64
    udp_bitrate: str = "0"
    ping_count: int = 100
    ping_interval: float = 0.02
    enable_ipv6: bool = True
    ipv6_nat: bool = False
    arm_name: str = "netns-software-forwarding"
    profile: str = "software-baseline"
    redact_host: bool = False
    run_id: str = field(default_factory=lambda: uuid.uuid4().hex[:8])

    def __post_init__(self) -> None:
        self.ns_lan = f"g01-{self.run_id}-lan"
        self.ns_gw = f"g01-{self.run_id}-gw"
        self.ns_wan = f"g01-{self.run_id}-wan"
        self.namespaces = [self.ns_lan, self.ns_gw, self.ns_wan]
        self._iperf_servers: list[subprocess.Popen[str]] = []
        self._cleaned = False

    def nft_ruleset(self) -> str:
        rules = f"""
table inet g01_filter {{
    chain forward {{
        type filter hook forward priority filter; policy drop;
        ct state established,related accept
        ct state invalid drop
        iifname "{VETH_GW_LAN}" oifname "{VETH_GW_WAN}" accept
    }}
}}
table ip g01_nat {{
    chain postrouting {{
        type nat hook postrouting priority srcnat; policy accept;
        oifname "{VETH_GW_WAN}" masquerade
    }}
}}
"""
        if self.enable_ipv6 and self.ipv6_nat:
            rules += f"""
table ip6 g01_nat6 {{
    chain postrouting {{
        type nat hook postrouting priority srcnat; policy accept;
        oifname "{VETH_GW_WAN}" masquerade
    }}
}}
"""
        return rules.strip() + "\n"

    def dry_run_plan(self) -> dict[str, Any]:
        return {
            "dry_run": True,
            "run_id": self.run_id,
            "arm_name": self.arm_name,
            "profile": self.profile,
            "namespaces": self.namespaces,
            "topology": {
                "lan": {"ns": self.ns_lan, "iface": VETH_LAN, "ipv4": LAN_V4_CIDR, "ipv6": LAN_V6_CIDR if self.enable_ipv6 else None},
                "gw": {
                    "ns": self.ns_gw,
                    "lan_iface": VETH_GW_LAN,
                    "lan_ipv4": GW_LAN_V4_CIDR,
                    "lan_ipv6": GW_LAN_V6_CIDR if self.enable_ipv6 else None,
                    "wan_iface": VETH_GW_WAN,
                    "wan_ipv4": GW_WAN_V4_CIDR,
                    "wan_ipv6": GW_WAN_V6_CIDR if self.enable_ipv6 else None,
                },
                "wan": {"ns": self.ns_wan, "iface": VETH_WAN, "ipv4": WAN_V4_CIDR, "ipv6": WAN_V6_CIDR if self.enable_ipv6 else None},
            },
            "workloads": [
                "ipv4_idle_latency",
                "ipv4_tcp_single_upload",
                "ipv4_tcp_single_download",
                "ipv4_tcp_parallel_upload",
                "ipv4_tcp_parallel_download_with_saturated_latency",
                "ipv4_udp_64b_upload",
                "ipv4_udp_64b_download",
            ] + (
                [
                    "ipv6_idle_latency",
                    "ipv6_tcp_single_upload",
                    "ipv6_tcp_single_download",
                    "ipv6_tcp_parallel_upload",
                    "ipv6_tcp_parallel_download_with_saturated_latency",
                    "ipv6_udp_64b_upload",
                    "ipv6_udp_64b_download",
                ]
                if self.enable_ipv6
                else []
            ),
            "nftables_ruleset": self.nft_ruleset(),
            "thresholds": THRESHOLD_PROFILES[self.profile],
        }

    def _ns(self, ns: str, cmd: list[str], *, check: bool = True, input_text: str | None = None, timeout: int | None = None) -> subprocess.CompletedProcess[str]:
        return _run(["ip", "netns", "exec", ns, *cmd], check=check, input_text=input_text, timeout=timeout)

    def setup(self) -> None:
        for ns in self.namespaces:
            _run(["ip", "netns", "add", ns])
            self._ns(ns, ["ip", "link", "set", "lo", "up"])

        # Create veth pairs inside gw first, then move peers to lan and wan so host netns stays clean.
        self._ns(self.ns_gw, ["ip", "link", "add", VETH_GW_LAN, "type", "veth", "peer", "name", VETH_LAN])
        self._ns(self.ns_gw, ["ip", "link", "set", VETH_LAN, "netns", self.ns_lan])
        self._ns(self.ns_gw, ["ip", "link", "add", VETH_GW_WAN, "type", "veth", "peer", "name", VETH_WAN])
        self._ns(self.ns_gw, ["ip", "link", "set", VETH_WAN, "netns", self.ns_wan])

        # Configure IPv4 addresses & links
        self._ns(self.ns_lan, ["ip", "addr", "add", LAN_V4_CIDR, "dev", VETH_LAN])
        self._ns(self.ns_lan, ["ip", "link", "set", VETH_LAN, "up"])
        self._ns(self.ns_lan, ["ip", "route", "add", "default", "via", GW_LAN_V4_IP])

        self._ns(self.ns_gw, ["ip", "addr", "add", GW_LAN_V4_CIDR, "dev", VETH_GW_LAN])
        self._ns(self.ns_gw, ["ip", "addr", "add", GW_WAN_V4_CIDR, "dev", VETH_GW_WAN])
        self._ns(self.ns_gw, ["ip", "link", "set", VETH_GW_LAN, "up"])
        self._ns(self.ns_gw, ["ip", "link", "set", VETH_GW_WAN, "up"])

        self._ns(self.ns_wan, ["ip", "addr", "add", WAN_V4_CIDR, "dev", VETH_WAN])
        self._ns(self.ns_wan, ["ip", "link", "set", VETH_WAN, "up"])
        # WAN intentionally has NO route back to LAN_V4_CIDR so IPv4 traffic MUST be NATted by gw.

        # Enable forwarding inside gw netns only
        self._ns(self.ns_gw, ["sysctl", "-qw", "net.ipv4.ip_forward=1"])

        if self.enable_ipv6:
            self._ns(self.ns_lan, ["ip", "-6", "addr", "add", LAN_V6_CIDR, "dev", VETH_LAN, "nodad"])
            self._ns(self.ns_lan, ["ip", "-6", "route", "add", "default", "via", GW_LAN_V6_IP])
            self._ns(self.ns_gw, ["ip", "-6", "addr", "add", GW_LAN_V6_CIDR, "dev", VETH_GW_LAN, "nodad"])
            self._ns(self.ns_gw, ["ip", "-6", "addr", "add", GW_WAN_V6_CIDR, "dev", VETH_GW_WAN, "nodad"])
            self._ns(self.ns_wan, ["ip", "-6", "addr", "add", WAN_V6_CIDR, "dev", VETH_WAN, "nodad"])
            if not self.ipv6_nat:
                # Standard IPv6 routing (stateful firewall without NAT66): WAN needs route back to LAN prefix
                self._ns(self.ns_wan, ["ip", "-6", "route", "add", "fd00:100::/64", "via", "fd00:200::1"])
            self._ns(self.ns_gw, ["sysctl", "-qw", "net.ipv6.conf.all.forwarding=1"])

        # Apply stateful nftables firewall + IPv4 NAT inside gw netns
        self._ns(self.ns_gw, ["nft", "-f", "-"], input_text=self.nft_ruleset())

        # Start iperf3 server in WAN namespace (listens on dual-stack :: / 0.0.0.0)
        srv = subprocess.Popen(
            ["ip", "netns", "exec", self.ns_wan, "iperf3", "-s", "-p", "5201"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        self._iperf_servers.append(srv)
        time.sleep(0.4)

    def cleanup(self) -> None:
        if self._cleaned:
            return
        self._cleaned = True
        for proc in self._iperf_servers:
            try:
                proc.terminate()
                proc.wait(timeout=3)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
        self._iperf_servers.clear()

        for ns in self.namespaces:
            pids_res = _run(["ip", "netns", "pids", ns], check=False)
            for pid_str in pids_res.stdout.split():
                try:
                    os.kill(int(pid_str), signal.SIGKILL)
                except OSError:
                    pass
            _run(["ip", "netns", "del", ns], check=False)

    def _gw_conntrack(self) -> tuple[int | None, int | None]:
        cnt = self._ns(self.ns_gw, ["cat", "/proc/sys/net/netfilter/nf_conntrack_count"], check=False)
        mx = self._ns(self.ns_gw, ["cat", "/proc/sys/net/netfilter/nf_conntrack_max"], check=False)
        c_val = int(cnt.stdout.strip()) if cnt.returncode == 0 and cnt.stdout.strip().isdigit() else None
        m_val = int(mx.stdout.strip()) if mx.returncode == 0 and mx.stdout.strip().isdigit() else None
        return c_val, m_val

    def _gw_link_stats(self) -> dict[str, dict[str, int]]:
        res = self._ns(self.ns_gw, ["ip", "-j", "-s", "link", "show"])
        return parse_ip_link_stats(res.stdout, [VETH_GW_LAN, VETH_GW_WAN])

    def _measure_window(self, fn: Callable[[], dict[str, Any]]) -> dict[str, Any]:
        cpu_before = parse_proc_stat_cpu(_read_text("/proc/stat"))
        softnet_before = parse_softnet_stat(_read_text("/proc/net/softnet_stat"))
        links_before = self._gw_link_stats()

        result = fn()

        cpu_after = parse_proc_stat_cpu(_read_text("/proc/stat"))
        softnet_after = parse_softnet_stat(_read_text("/proc/net/softnet_stat"))
        links_after = self._gw_link_stats()
        ct_count, _ = self._gw_conntrack()

        result["host_cpu_delta"] = compute_cpu_delta(cpu_before, cpu_after)
        result["softnet_delta"] = compute_softnet_delta(softnet_before, softnet_after)
        result["gw_links_delta"] = compute_link_stats_delta(links_before, links_after)
        if ct_count is not None:
            result["conntrack_count_end"] = ct_count
        return result

    def _run_ping(self, target: str, *, ipv6: bool = False, count: int | None = None) -> dict[str, Any]:
        n = count if count is not None else self.ping_count
        cmd = ["ping", "-6" if ipv6 else "-4", "-c", str(n), "-i", str(self.ping_interval), "-W", "2", target]
        res = self._ns(self.ns_lan, cmd, check=False, timeout=max(30, int(n * self.ping_interval) + 20))
        return parse_ping_output(res.stdout)

    def _run_iperf_tcp(self, target: str, *, streams: int, reverse: bool) -> dict[str, Any]:
        cmd = ["iperf3", "-c", target, "-p", "5201", "-t", str(self.duration), "-P", str(streams), "-J"]
        if reverse:
            cmd.append("-R")
        res = self._ns(self.ns_lan, cmd, timeout=self.duration + 30)
        return parse_iperf3_tcp(res.stdout)

    def _run_iperf_udp(self, target: str, *, reverse: bool) -> dict[str, Any]:
        cmd = [
            "iperf3", "-c", target, "-p", "5201", "-u",
            "-l", str(self.udp_pkt_size),
            "-b", self.udp_bitrate,
            "-t", str(self.duration),
            "-J",
        ]
        if reverse:
            cmd.append("-R")
        res = self._ns(self.ns_lan, cmd, timeout=self.duration + 30)
        return parse_iperf3_udp(res.stdout)

    def _run_parallel_dl_with_ping(self, target: str, *, ipv6: bool) -> tuple[dict[str, Any], dict[str, Any]]:
        ping_holder: dict[str, Any] = {}
        sat_count = max(20, min(self.ping_count, int((self.duration - 1) / max(self.ping_interval, 0.01))))

        def _ping_worker() -> None:
            try:
                time.sleep(0.5)
                ping_holder["result"] = self._run_ping(target, ipv6=ipv6, count=sat_count)
            except BaseException as exc:  # noqa: BLE001 - surface worker error to caller
                ping_holder["error"] = exc

        t = threading.Thread(target=_ping_worker, daemon=True)
        t.start()
        iperf_res = self._measure_window(lambda: self._run_iperf_tcp(target, streams=self.streams, reverse=True))
        t.join(timeout=self.duration + 30)
        if "error" in ping_holder:
            raise RuntimeError(f"saturated ping probe failed: {ping_holder['error']}") from ping_holder["error"]
        return iperf_res, ping_holder.get("result", {"transmitted": 0, "received": 0, "loss_pct": 100.0, "p99_ms": None})

    def run(self) -> dict[str, Any]:
        softnet_start = parse_softnet_stat(_read_text("/proc/net/softnet_stat"))
        load_start = os.getloadavg()
        temp_start = _thermal_max_c()
        conntrack_peak = 0
        conntrack_max: int | None = None

        self.setup()
        links_start = self._gw_link_stats()

        def _track_ct(window_res: dict[str, Any]) -> None:
            nonlocal conntrack_peak, conntrack_max
            c, m = self._gw_conntrack()
            if c is not None:
                conntrack_peak = max(conntrack_peak, c)
            if m is not None:
                conntrack_max = m
            if "conntrack_count_end" in window_res:
                conntrack_peak = max(conntrack_peak, int(window_res["conntrack_count_end"]))

        ipv4_res: dict[str, Any] = {}
        ipv4_res["idle_latency"] = self._run_ping(WAN_V4_IP, ipv6=False)
        ipv4_res["tcp_single_upload"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V4_IP, streams=1, reverse=False))
        _track_ct(ipv4_res["tcp_single_upload"])
        ipv4_res["tcp_single_download"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V4_IP, streams=1, reverse=True))
        _track_ct(ipv4_res["tcp_single_download"])
        ipv4_res["tcp_parallel_upload"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V4_IP, streams=self.streams, reverse=False))
        _track_ct(ipv4_res["tcp_parallel_upload"])
        dl_res, sat_lat = self._run_parallel_dl_with_ping(WAN_V4_IP, ipv6=False)
        ipv4_res["tcp_parallel_download"] = dl_res
        ipv4_res["saturated_latency"] = sat_lat
        _track_ct(dl_res)
        ipv4_res["udp_64b_upload"] = self._measure_window(lambda: self._run_iperf_udp(WAN_V4_IP, reverse=False))
        _track_ct(ipv4_res["udp_64b_upload"])
        ipv4_res["udp_64b_download"] = self._measure_window(lambda: self._run_iperf_udp(WAN_V4_IP, reverse=True))
        _track_ct(ipv4_res["udp_64b_download"])

        ipv6_res: dict[str, Any] | None = None
        if self.enable_ipv6:
            ipv6_res = {}
            ipv6_res["idle_latency"] = self._run_ping(WAN_V6_IP, ipv6=True)
            ipv6_res["tcp_single_upload"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V6_IP, streams=1, reverse=False))
            _track_ct(ipv6_res["tcp_single_upload"])
            ipv6_res["tcp_single_download"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V6_IP, streams=1, reverse=True))
            _track_ct(ipv6_res["tcp_single_download"])
            ipv6_res["tcp_parallel_upload"] = self._measure_window(lambda: self._run_iperf_tcp(WAN_V6_IP, streams=self.streams, reverse=False))
            _track_ct(ipv6_res["tcp_parallel_upload"])
            dl6_res, sat6_lat = self._run_parallel_dl_with_ping(WAN_V6_IP, ipv6=True)
            ipv6_res["tcp_parallel_download"] = dl6_res
            ipv6_res["saturated_latency"] = sat6_lat
            _track_ct(dl6_res)
            ipv6_res["udp_64b_upload"] = self._measure_window(lambda: self._run_iperf_udp(WAN_V6_IP, reverse=False))
            _track_ct(ipv6_res["udp_64b_upload"])
            ipv6_res["udp_64b_download"] = self._measure_window(lambda: self._run_iperf_udp(WAN_V6_IP, reverse=True))
            _track_ct(ipv6_res["udp_64b_download"])

        links_end = self._gw_link_stats()
        links_delta = compute_link_stats_delta(links_start, links_end)
        gw_drops_total = sum(
            v["rx_dropped"] + v["tx_dropped"] + v["rx_errors"] + v["tx_errors"]
            for v in links_delta.values()
        )
        softnet_end = parse_softnet_stat(_read_text("/proc/net/softnet_stat"))

        results = {
            "ipv4": ipv4_res,
            "ipv6": ipv6_res,
            "telemetry": {
                "gw_links_total_delta": links_delta,
                "gw_link_drops_total": gw_drops_total,
                "softnet_delta": compute_softnet_delta(softnet_start, softnet_end),
                "conntrack_peak": conntrack_peak,
                "conntrack_max": conntrack_max,
                "loadavg_start": [round(x, 2) for x in load_start],
                "loadavg_end": [round(x, 2) for x in os.getloadavg()],
                "thermal_max_c_start": temp_start,
                "thermal_max_c_end": _thermal_max_c(),
            },
        }
        evaluation = evaluate_thresholds(results, self.profile)

        return {
            "schema_version": "g01-bench/v1",
            "metadata": {
                "run_id": self.run_id,
                "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "arm_name": self.arm_name,
                "host": "redacted" if self.redact_host else platform.node(),
                "kernel": platform.release(),
                "arch": platform.machine(),
                "cpu_model": _cpu_model(),
                "cpu_count": os.cpu_count(),
                "iperf3_version": _cmd_version(["iperf3", "--version"]),
                "nft_version": _cmd_version(["nft", "--version"]),
                "duration_s": self.duration,
                "streams": self.streams,
                "udp_pkt_size": self.udp_pkt_size,
                "udp_bitrate": self.udp_bitrate,
                "ping_count": self.ping_count,
                "ping_interval_s": self.ping_interval,
                "ipv6_enabled": self.enable_ipv6,
                "ipv6_nat": self.ipv6_nat,
            },
            "results": results,
            "evaluation": evaluation,
        }


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="Panoptikon Gateway Phase 0 · G0.1 isolated netns + nftables benchmark harness."
    )
    p.add_argument("--duration", type=int, default=10, help="Duration in seconds per iperf3 window (default: 10)")
    p.add_argument("--streams", type=int, default=4, help="Parallel TCP stream count (default: 4)")
    p.add_argument("--udp-pkt-size", type=int, default=64, help="UDP payload size in bytes (default: 64)")
    p.add_argument("--udp-bitrate", default="0", help="iperf3 UDP target bitrate, 0=unlimited (default: 0)")
    p.add_argument("--ping-count", type=int, default=100, help="ICMP ping count for latency windows (default: 100)")
    p.add_argument("--ping-interval", type=float, default=0.02, help="ICMP ping interval in seconds (default: 0.02)")
    p.add_argument("--skip-ipv6", action="store_true", help="Skip IPv6 benchmark suite")
    p.add_argument("--ipv6-nat", action="store_true", help="Enable IPv6 masquerade (default: stateful IPv6 routing without NAT66)")
    p.add_argument("--arm-name", default="netns-software-forwarding", help="Label for this benchmark arm")
    p.add_argument("--profile", choices=sorted(THRESHOLD_PROFILES.keys()), default="software-baseline", help="G0.1 pass/fail threshold profile")
    p.add_argument("--redact-host", action="store_true", help="Redact hostname in JSON/Markdown output")
    p.add_argument("--json-out", type=Path, help="Write machine-readable JSON report to this path")
    p.add_argument("--md-out", type=Path, help="Write Markdown summary table to this path")
    p.add_argument("--dry-run", action="store_true", help="Print planned topology, nftables ruleset, and workloads as JSON without touching the kernel")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    bench = NetnsBench(
        duration=args.duration,
        streams=args.streams,
        udp_pkt_size=args.udp_pkt_size,
        udp_bitrate=args.udp_bitrate,
        ping_count=args.ping_count,
        ping_interval=args.ping_interval,
        enable_ipv6=not args.skip_ipv6,
        ipv6_nat=args.ipv6_nat,
        arm_name=args.arm_name,
        profile=args.profile,
        redact_host=args.redact_host,
    )

    if args.dry_run:
        plan = bench.dry_run_plan()
        out = json.dumps(plan, indent=2)
        if args.json_out:
            args.json_out.parent.mkdir(parents=True, exist_ok=True)
            args.json_out.write_text(out + "\n", encoding="utf-8")
        else:
            print(out)
        return 0

    if os.geteuid() != 0:
        print("Error: live netns benchmark requires root privileges (run via sudo).", file=sys.stderr)
        return 2

    def _handle_signal(signum: int, _frame: Any) -> None:
        bench.cleanup()
        sys.exit(128 + signum)

    signal.signal(signal.SIGINT, _handle_signal)
    signal.signal(signal.SIGTERM, _handle_signal)

    try:
        report = bench.run()
    finally:
        bench.cleanup()

    json_text = json.dumps(report, indent=2) + "\n"
    md_text = render_markdown_summary(report)

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json_text, encoding="utf-8")
    if args.md_out:
        args.md_out.parent.mkdir(parents=True, exist_ok=True)
        args.md_out.write_text(md_text, encoding="utf-8")

    if not args.md_out:
        print(md_text)
    if not args.json_out:
        print(json_text)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
