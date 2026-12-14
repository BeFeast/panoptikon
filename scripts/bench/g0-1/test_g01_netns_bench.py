#!/usr/bin/env python3
"""Unit tests for the Phase 0 · G0.1 benchmark harness."""

from __future__ import annotations

import json
import subprocess
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import g01_netns_bench as bench


class TestG01BenchParsers(unittest.TestCase):
    def test_parse_ping_output_percentiles_and_jitter(self) -> None:
        sample = "\n".join([
            "PING 203.0.113.2 (203.0.113.2) 56(84) bytes of data.",
            "64 bytes from 203.0.113.2: icmp_seq=1 ttl=63 time=0.100 ms",
            "64 bytes from 203.0.113.2: icmp_seq=2 ttl=63 time=0.200 ms",
            "64 bytes from 203.0.113.2: icmp_seq=3 ttl=63 time=0.500 ms",
            "64 bytes from 203.0.113.2: icmp_seq=4 ttl=63 time=0.300 ms",
            "64 bytes from 203.0.113.2: icmp_seq=5 ttl=63 time=1.000 ms",
            "--- 203.0.113.2 ping statistics ---",
            "5 packets transmitted, 5 received, 0% packet loss, time 82ms",
        ])
        parsed = bench.parse_ping_output(sample)
        self.assertEqual(parsed["transmitted"], 5)
        self.assertEqual(parsed["received"], 5)
        self.assertEqual(parsed["loss_pct"], 0.0)
        self.assertEqual(parsed["min_ms"], 0.1)
        self.assertEqual(parsed["p50_ms"], 0.3)
        self.assertEqual(parsed["max_ms"], 1.0)
        # Consecutive diffs: |0.2-0.1|=0.1, |0.5-0.2|=0.3, |0.3-0.5|=0.2, |1.0-0.3|=0.7 -> mean 0.325
        self.assertEqual(parsed["jitter_ms"], 0.325)

    def test_parse_iperf3_tcp(self) -> None:
        payload = json.dumps({
            "end": {
                "sum_sent": {"bits_per_second": 9_450_000_000.0, "seconds": 10.0, "retransmits": 3},
                "sum_received": {"bits_per_second": 9_420_000_000.0, "bytes": 11_775_000_000, "seconds": 10.0},
                "cpu_utilization_percent": {"host_total": 42.5, "remote_total": 31.0},
            }
        })
        parsed = bench.parse_iperf3_tcp(payload)
        self.assertEqual(parsed["sender_mbps"], 9450.0)
        self.assertEqual(parsed["receiver_mbps"], 9420.0)
        self.assertEqual(parsed["retransmits"], 3)
        self.assertEqual(parsed["host_cpu_pct"], 42.5)

    def test_parse_iperf3_udp(self) -> None:
        payload = json.dumps({
            "end": {
                "sum": {
                    "seconds": 5.0,
                    "bits_per_second": 128_000_000.0,
                    "packets": 1_000_000,
                    "lost_packets": 10_000,
                    "lost_percent": 1.0,
                    "jitter_ms": 0.042,
                }
            }
        })
        parsed = bench.parse_iperf3_udp(payload)
        self.assertEqual(parsed["mbps"], 128.0)
        self.assertEqual(parsed["sent_pps"], 200000.0)
        self.assertEqual(parsed["received_pps"], 198000.0)
        self.assertEqual(parsed["lost_pct"], 1.0)
        self.assertEqual(parsed["jitter_ms"], 0.042)

    def test_cpu_and_softnet_deltas(self) -> None:
        s1 = "cpu  100 0 50 800 10 5 30 5 0 0\ncpu0 100 0 50 800 10 5 30 5 0 0\n"
        s2 = "cpu  150 0 70 900 10 10 50 10 0 0\ncpu0 150 0 70 900 10 10 50 10 0 0\n"
        delta = bench.compute_cpu_delta(bench.parse_proc_stat_cpu(s1), bench.parse_proc_stat_cpu(s2))
        # Total delta = 50+20+100+0+5+20+5 = 200; idle=100 -> busy=50%
        self.assertEqual(delta["busy_pct"], 50.0)
        self.assertEqual(delta["softirq_pct"], 10.0)
        self.assertEqual(delta["steal_pct"], 2.5)

        sn1 = "00000010 00000001 00000002 00000000\n00000020 00000000 00000001 00000000\n"
        sn2 = "00000020 00000002 00000005 00000000\n00000030 00000000 00000002 00000000\n"
        snd = bench.compute_softnet_delta(bench.parse_softnet_stat(sn1), bench.parse_softnet_stat(sn2))
        self.assertEqual(snd, {"processed": 32, "dropped": 1, "time_squeeze": 4})

    def test_link_stats_delta(self) -> None:
        raw1 = json.dumps([
            {"ifname": "veth-gw-lan", "stats64": {"rx": {"bytes": 100, "packets": 10, "errors": 0, "dropped": 0}, "tx": {"bytes": 50, "packets": 5, "errors": 0, "dropped": 0}}},
            {"ifname": "veth-gw-wan", "stats64": {"rx": {"bytes": 200, "packets": 20, "errors": 0, "dropped": 1}, "tx": {"bytes": 100, "packets": 10, "errors": 0, "dropped": 0}}},
        ])
        raw2 = json.dumps([
            {"ifname": "veth-gw-lan", "stats64": {"rx": {"bytes": 500, "packets": 40, "errors": 0, "dropped": 0}, "tx": {"bytes": 250, "packets": 25, "errors": 0, "dropped": 0}}},
            {"ifname": "veth-gw-wan", "stats64": {"rx": {"bytes": 700, "packets": 50, "errors": 0, "dropped": 3}, "tx": {"bytes": 600, "packets": 30, "errors": 0, "dropped": 0}}},
        ])
        d = bench.compute_link_stats_delta(
            bench.parse_ip_link_stats(raw1, ["veth-gw-lan", "veth-gw-wan"]),
            bench.parse_ip_link_stats(raw2, ["veth-gw-lan", "veth-gw-wan"]),
        )
        self.assertEqual(d["veth-gw-lan"]["rx_packets"], 30)
        self.assertEqual(d["veth-gw-wan"]["rx_dropped"], 2)

    def test_evaluate_thresholds_and_markdown(self) -> None:
        results = {
            "ipv4": {
                "idle_latency": {"p50_ms": 0.05, "p95_ms": 0.1, "p99_ms": 0.2, "jitter_ms": 0.02, "loss_pct": 0.0},
                "saturated_latency": {"p50_ms": 0.4, "p95_ms": 1.2, "p99_ms": 2.5, "jitter_ms": 0.3, "loss_pct": 0.0},
                "tcp_single_upload": {"receiver_mbps": 5000.0, "retransmits": 0, "host_cpu_delta": {"busy_pct": 15.0, "softirq_pct": 3.0}},
                "tcp_single_download": {"receiver_mbps": 4800.0, "retransmits": 0, "host_cpu_delta": {"busy_pct": 16.0, "softirq_pct": 3.5}},
                "tcp_parallel_upload": {"receiver_mbps": 9500.0, "retransmits": 0, "host_cpu_delta": {"busy_pct": 40.0, "softirq_pct": 8.0}},
                "tcp_parallel_download": {"receiver_mbps": 9200.0, "retransmits": 0, "host_cpu_delta": {"busy_pct": 42.0, "softirq_pct": 9.0}},
                "udp_64b_upload": {"mbps": 120.0, "received_pps": 210000.0, "lost_pct": 0.0, "host_cpu_delta": {"busy_pct": 25.0, "softirq_pct": 10.0}},
            },
            "ipv6": None,
            "telemetry": {
                "gw_link_drops_total": 0,
                "softnet_delta": {"processed": 50000, "dropped": 0, "time_squeeze": 10},
                "conntrack_peak": 16,
                "conntrack_max": 262144,
            },
        }
        ev = bench.evaluate_thresholds(results, "software-baseline")
        self.assertEqual(ev["overall"], "PASS")
        report = {
            "metadata": {"arm_name": "test-arm", "timestamp_utc": "2026-12-14T00:00:00Z", "kernel": "7.0", "cpu_model": "Test CPU", "cpu_count": 8, "streams": 4, "udp_pkt_size": 64},
            "results": results,
            "evaluation": ev,
        }
        md = bench.render_markdown_summary(report)
        self.assertIn("G0.1 Benchmark Summary", md)
        self.assertIn("**PASS**", md)

    def test_evaluate_thresholds_checks_udp_download_and_ipv6(self) -> None:
        base_v4 = {
            "idle_latency": {"p50_ms": 0.05, "p95_ms": 0.1, "p99_ms": 0.2, "jitter_ms": 0.02, "loss_pct": 0.0},
            "saturated_latency": {"p50_ms": 0.4, "p95_ms": 1.2, "p99_ms": 2.5, "jitter_ms": 0.3, "loss_pct": 0.0},
            "tcp_single_upload": {"receiver_mbps": 5000.0},
            "tcp_single_download": {"receiver_mbps": 4800.0},
            "tcp_parallel_upload": {"receiver_mbps": 9500.0},
            "tcp_parallel_download": {"receiver_mbps": 9200.0},
            "udp_64b_upload": {"received_pps": 210000.0},
            "udp_64b_download": {"received_pps": 100.0},  # Below software-baseline threshold
        }
        ev_udp = bench.evaluate_thresholds(
            {"ipv4": base_v4, "ipv6": None, "telemetry": {"gw_link_drops_total": 0}},
            "software-baseline",
        )
        self.assertEqual(ev_udp["overall"], "FAIL")
        self.assertTrue(any(c["name"] == "ipv4_udp_64b_download_pps" and c["status"] == "FAIL" for c in ev_udp["checks"]))

        passing_v4 = dict(base_v4, udp_64b_download={"received_pps": 40000.0})
        broken_v6 = {
            "idle_latency": {"p99_ms": None, "loss_pct": 100.0},
            "tcp_single_upload": {"receiver_mbps": 0.0},
        }
        ev_v6 = bench.evaluate_thresholds(
            {"ipv4": passing_v4, "ipv6": broken_v6, "telemetry": {"gw_link_drops_total": 0}},
            "software-baseline",
        )
        self.assertEqual(ev_v6["overall"], "FAIL")
        self.assertTrue(any(c["name"] == "ipv6_tcp_single_upload" and c["status"] == "FAIL" for c in ev_v6["checks"]))
        self.assertTrue(any(c["name"] == "ipv6_idle_loss" and c["status"] == "FAIL" for c in ev_v6["checks"]))

    def test_parallel_dl_with_ping_surfaces_worker_exception(self) -> None:
        runner = bench.NetnsBench(duration=1, streams=1, ping_count=2, ping_interval=0.1, enable_ipv6=False)
        runner._measure_window = lambda fn: fn()  # type: ignore[method-assign]
        runner._run_iperf_tcp = lambda target, *, streams, reverse: {"receiver_mbps": 1000.0}  # type: ignore[method-assign]

        def _boom(target: str, *, ipv6: bool, count: int | None = None) -> dict[str, object]:
            raise FileNotFoundError("ping binary missing")

        runner._run_ping = _boom  # type: ignore[method-assign]
        with self.assertRaisesRegex(RuntimeError, "saturated ping probe failed: ping binary missing"):
            runner._run_parallel_dl_with_ping("203.0.113.2", ipv6=False)

    def test_dry_run_cli(self) -> None:
        script = Path(__file__).resolve().parent / "g01-netns-bench.sh"
        res = subprocess.run(
            ["bash", str(script), "--dry-run", "--duration", "5", "--streams", "4"],
            capture_output=True,
            text=True,
            check=True,
        )
        plan = json.loads(res.stdout)
        self.assertTrue(plan["dry_run"])
        self.assertEqual(len(plan["namespaces"]), 3)
        self.assertIn("masquerade", plan["nftables_ruleset"])


if __name__ == "__main__":
    unittest.main()
