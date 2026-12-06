"""Failure and recovery test scenarios for the isolated Proxmox Gateway lab.

Every scenario starts from a verified baseline restore, runs real faults and
probes against the isolated lab guests (VMIDs 9100-9199 on vmbr20-vmbr22),
emits structured JSON results, and restores the baseline on exit.
"""

import copy
import glob
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
import uuid

from host import GUEST_DIR, LabError, WAN, bridge_for, require, run

PERSISTENT_ROOT = "/var/lib/panoptikon-lab-api"
DROPIN_DIR = "/etc/systemd/system/panoptikon-lab-api.service.d"
DROPIN_PATH = f"{DROPIN_DIR}/10-matrix-persistent.conf"
SEED_STATE_PATH = f"{GUEST_DIR}/matrix-seed-state.json"


def seed_state():
    """Minimal TEST-NET-only DesiredState matching the lab topology."""
    return {
        "schema_version": 1,
        "source": {
            "kind": "pfsense-config-xml",
            "pfsense_config_version": "24.0",
            "config_sha256": "0" * 64,
            "api_cross_checked": [],
            "warnings": [],
        },
        "system": {
            "hostname": "gw-lab",
            "domain": "lab.test",
        },
        "wan": {
            "pfsense_nic": "vtnet0",
            "ppp_ifname": "ppp0",
            "pppoe": {
                "username_ref": "infisical://infrastructure/prod/pfsense/pppoe-user",
                "password_ref": "infisical://infrastructure/prod/pfsense/pppoe-password",
                "service_name": None,
            },
            "mtu": 1492,
            "mss_clamp": True,
            "block_private": True,
            "block_bogons": True,
            "monitor": {
                "ip": "198.51.100.1",
                "disabled": False,
            },
        },
        "lan": {
            "pfsense_nic": "vtnet1",
            "address": "192.0.2.1",
            "prefix": 24,
        },
        "firewall": {
            "lan_to_wan_allowed": True,
            "log_drops": True,
        },
        "dhcp": {
            "range_start": "192.0.2.100",
            "range_end": "192.0.2.119",
            "default_lease_secs": 3600,
            "max_lease_secs": 7200,
            "gateway": "192.0.2.1",
            "dns_servers": ["192.0.2.1"],
            "domain": "lab.test",
            "reservations": [],
        },
        "dns": {
            "dnssec": True,
            "hide_identity": True,
            "hide_version": True,
            "harden_dnssec_stripped": True,
            "forwarding": True,
            "forward_tls_upstream": False,
            "register_dhcp": True,
            "register_dhcp_static": True,
            "register_system_host": True,
            "rebind_protection": True,
            "system_domain_local_zone_type": "transparent",
            "upstream_servers": ["198.51.100.1"],
            "host_overrides": [
                {
                    "host": "server",
                    "domain": "lab.test",
                    "ips": ["192.0.2.10"],
                    "description": "Lab HTTP server",
                    "aliases": [],
                }
            ],
            "custom_options": None,
        },
        "nat": {
            "outbound_mode": "automatic",
            "outbound_mappings": [],
            "port_forwards": [
                {
                    "protocol": "tcp",
                    "external_port": 18080,
                    "target": "192.0.2.10",
                    "target_port": 8080,
                    "description": "Lab HTTP forward",
                    "filter": "associated_rule",
                }
            ],
            "reflection": False,
        },
        "ddns": [],
    }


def wait_gateway_api(lab, *, expect_state=True, attempts=25):
    """Wait until Controller can query live Gateway status (and desired state)."""
    path = "/api/v1/gateway/desired-state" if expect_state else "/api/v1/gateway/status"
    last = None
    for _ in range(attempts):
        try:
            reply = lab.controller_api("GET", path)
            last = reply
            if reply["status"] == 200:
                return reply
        except (LabError, ValueError, OSError, subprocess.SubprocessError) as err:
            last = str(err)
        time.sleep(1)
    raise LabError(f"Gateway API did not become ready on {path}: {last}")


def prepare_persistent_api(lab):
    """Switch the lab Gateway API to a persistent scratch root seeded with a confirmed generation.

    Uses StateDirectory=panoptikon-lab-api (persistent ext4 under /var/lib/private)
    and Restart=on-failure so pending transactions survive process crashes and
    hard VM power-offs and are reconciled by Gateway v0's boot_id/deadline rules.
    """
    lab.write("gateway", SEED_STATE_PATH, json.dumps(seed_state(), indent=2).encode(), "0644")
    seed_cmd = (
        f"if [ ! -f {PERSISTENT_ROOT}/var/lib/panoptikon-gw/state.json ]; then "
        f"{GUEST_DIR}/panoptikon-gw apply-state --root {PERSISTENT_ROOT} "
        f"--state {SEED_STATE_PATH} --confirm-timeout 30 >/dev/null && "
        f"{GUEST_DIR}/panoptikon-gw confirm --root {PERSISTENT_ROOT} >/dev/null; "
        f"fi"
    )
    dropin = f"""[Service]
ExecStart=
ExecStartPre=/bin/bash -ec {shlex.quote(seed_cmd)}
ExecStart={GUEST_DIR}/panoptikon-gw serve --root {PERSISTENT_ROOT} --listen 127.0.0.1:18443 --tls-dir %d --allow-cn panoptikon-lab-client --allow-cn panoptikon-lab-controller
StateDirectory=panoptikon-lab-api
Restart=on-failure
RestartSec=1
"""
    lab.guest("gateway", f"install -d -m 0755 {DROPIN_DIR}")
    lab.write("gateway", DROPIN_PATH, dropin.encode(), "0644")
    lab.guest(
        "gateway",
        "systemctl daemon-reload; "
        "systemctl stop panoptikon-lab-api.service || true; "
        "rm -rf /var/lib/private/panoptikon-lab-api /var/lib/panoptikon-lab-api; "
        "systemctl start panoptikon-lab-api.service",
    )
    return wait_gateway_api(lab, expect_state=True)


def disk_state(lab):
    """Read active symlink target and apply state.json from the persistent root."""
    script = f"""python3 - {shlex.quote(PERSISTENT_ROOT)} <<'PY'
import json, os, sys
root = sys.argv[1]
active = os.readlink(root + "/etc/panoptikon-gw/active")
with open(root + "/var/lib/panoptikon-gw/state.json", encoding="utf-8") as fh:
    st = json.load(fh)
print(json.dumps({{"active": active, "state": st}}))
PY"""
    return json.loads(lab.guest("gateway", script))


def submit_host_change(lab, scenario_tag, host_label, host_ip, timeout_seconds):
    """Run GET desired-state -> POST dry-run -> POST changes via Controller."""
    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']}): {cur['body'][:200]}")
    etag_before = cur["headers"].get("etag")
    require(etag_before, "GET desired-state returned no ETag")
    gen_before = int(cur["headers"]["x-panoptikon-generation"])
    state = json.loads(cur["body"])

    candidate = copy.deepcopy(state)
    candidate["dns"]["host_overrides"].append({
        "host": host_label,
        "domain": "lab.test",
        "ips": [host_ip],
        "description": f"Matrix probe ({scenario_tag})",
        "aliases": [],
    })

    dry = lab.controller_api(
        "POST",
        "/api/v1/gateway/dry-run",
        candidate,
        headers={"If-Match": etag_before},
    )
    require(dry["status"] == 200, f"POST dry-run failed ({dry['status']}): {dry['body'][:300]}")
    dry_body = json.loads(dry["body"])
    require(dry_body.get("valid") is True, f"dry-run invalid: {dry_body.get('errors')}")
    require(dry_body.get("files_changed"), "dry-run reported no changed files")
    plan_digest = dry_body["plan_digest"]

    idem = f"matrix-{scenario_tag}-{uuid.uuid4().hex[:12]}"
    submit = lab.controller_api(
        "POST",
        "/api/v1/gateway/changes",
        {
            "operation": "apply_desired_state",
            "state": candidate,
            "plan_digest": plan_digest,
            "confirm_timeout_seconds": timeout_seconds,
        },
        headers={"If-Match": etag_before, "Idempotency-Key": idem},
    )
    require(submit["status"] == 202, f"POST changes failed ({submit['status']}): {submit['body'][:300]}")
    submit_body = json.loads(submit["body"])
    change_id = submit_body["id"]
    gen_pending = int(submit_body["generation"])
    require(submit_body.get("status") in ("applying", "pending"),
            f"Expected applying/pending status on 202, got {submit_body.get('status')}")
    require(gen_pending > gen_before, f"Expected new generation > {gen_before}, got {gen_pending}")

    # Poll GET /changes/{id} until it settles in pending (applied=true).
    chg_status = None
    for _ in range(10):
        chg = lab.controller_api("GET", f"/api/v1/gateway/changes/{change_id}")
        require(chg["status"] == 200, f"GET change {change_id} failed ({chg['status']})")
        chg_status = json.loads(chg["body"]).get("status")
        if chg_status == "pending":
            break
        time.sleep(0.5)
    require(chg_status == "pending", f"Change {change_id} did not reach pending status (got {chg_status})")

    # Prove the pending change is actually live on both API and disk.
    status = lab.controller_api("GET", "/api/v1/gateway/status")
    require(status["status"] == 200, f"GET status failed ({status['status']})")
    status_body = json.loads(status["body"])
    require(status_body.get("pending_change_id") == change_id, "status does not report pending_change_id")
    require(status_body["applied"]["generation"] == gen_pending, "applied.generation is not gen_pending")
    require(status_body["desired"]["generation"] == gen_before, "desired.generation advanced before confirm")

    hosts = lab.controller_api("GET", "/api/v1/gateway/dns/hosts")
    require(hosts["status"] == 200, f"GET dns/hosts failed ({hosts['status']})")
    require(hosts["headers"].get("x-panoptikon-generation") == str(gen_pending),
            "dns/hosts did not serve the pending generation")
    require(any(h["host"] == host_label for h in json.loads(hosts["body"])),
            f"Pending host override {host_label} missing from dns/hosts")

    on_disk = disk_state(lab)
    require(on_disk["active"].endswith(f"/gen/{gen_pending}"), f"active symlink not at gen/{gen_pending}: {on_disk['active']}")
    require(on_disk["state"].get("pending") == gen_pending and on_disk["state"].get("prev") == gen_before,
            f"Unexpected on-disk state.json while pending: {on_disk['state']}")

    return {
        "change_id": change_id,
        "etag_before": etag_before,
        "gen_before": gen_before,
        "gen_pending": gen_pending,
        "host_label": host_label,
        "disk_boot_id": on_disk["state"].get("boot_id"),
    }


def assert_packet_path(lab):
    """Run core packet-path probes (forwarding, DHCP/DNS, port-forward, firewall)."""
    lab.ipv4()
    lab.dhcp_dns()
    lab.port_forward()
    lab.firewall()


def assert_reverted(lab, ctx):
    """Assert that a pending change rolled back cleanly on API, disk, and packet path."""
    chg = lab.controller_api("GET", f"/api/v1/gateway/changes/{ctx['change_id']}")
    require(chg["status"] == 200, f"GET change failed ({chg['status']})")
    chg_body = json.loads(chg["body"])
    require(chg_body.get("status") == "rolled_back",
            f"Expected change status rolled_back, got {chg_body.get('status')}")

    status = lab.controller_api("GET", "/api/v1/gateway/status")
    require(status["status"] == 200, f"GET status failed ({status['status']})")
    status_body = json.loads(status["body"])
    require(status_body.get("pending_change_id") is None, "pending_change_id not cleared after rollback")
    require(status_body["applied"]["generation"] == ctx["gen_before"],
            f"applied.generation did not revert to {ctx['gen_before']}")
    require(status_body["desired"]["generation"] == ctx["gen_before"],
            f"desired.generation changed from {ctx['gen_before']}")

    hosts = lab.controller_api("GET", "/api/v1/gateway/dns/hosts")
    require(hosts["status"] == 200, f"GET dns/hosts failed ({hosts['status']})")
    require(hosts["headers"].get("x-panoptikon-generation") == str(ctx["gen_before"]),
            "dns/hosts generation did not revert")
    require(not any(h["host"] == ctx["host_label"] for h in json.loads(hosts["body"])),
            f"Reverted host override {ctx['host_label']} still present in dns/hosts")

    on_disk = disk_state(lab)
    require(on_disk["active"].endswith(f"/gen/{ctx['gen_before']}"),
            f"active symlink did not revert to gen/{ctx['gen_before']}: {on_disk['active']}")
    require(on_disk["state"].get("confirmed") == ctx["gen_before"] and "pending" not in on_disk["state"],
            f"state.json not reverted: {on_disk['state']}")

    # Late confirm must be refused with 409.
    late = lab.controller_api(
        "POST",
        f"/api/v1/gateway/changes/{ctx['change_id']}/confirm",
        headers={"Idempotency-Key": f"matrix-late-{uuid.uuid4().hex[:12]}"},
    )
    require(late["status"] == 409, f"Expected 409 on late confirm, got {late['status']}: {late['body'][:200]}")

    return {
        "change_status": chg_body["status"],
        "applied_generation": status_body["applied"]["generation"],
        "desired_generation": status_body["desired"]["generation"],
        "active_symlink": on_disk["active"],
        "late_confirm_http_status": late["status"],
    }


def scenario_commit_confirm_timeout(lab):
    prepare_persistent_api(lab)
    timeout_secs = 12
    ctx = submit_host_change(lab, "timeout", "matrix-timeout", "192.0.2.50", timeout_secs)
    time.sleep(timeout_secs + 3)
    reverted = assert_reverted(lab, ctx)
    assert_packet_path(lab)
    return {**ctx, "timeout_seconds": timeout_secs, **reverted, "packet_path": "pass"}


def scenario_commit_confirm_persist(lab):
    prepare_persistent_api(lab)
    timeout_secs = 12
    ctx = submit_host_change(lab, "confirm", "matrix-confirm", "192.0.2.51", timeout_secs)

    confirm = lab.controller_api(
        "POST",
        f"/api/v1/gateway/changes/{ctx['change_id']}/confirm",
        headers={"Idempotency-Key": f"matrix-confirm-{uuid.uuid4().hex[:12]}"},
    )
    require(confirm["status"] == 200, f"POST confirm failed ({confirm['status']}): {confirm['body'][:300]}")
    confirm_body = json.loads(confirm["body"])
    require(confirm_body.get("status") == "confirmed",
            f"Expected confirmed status, got {confirm_body.get('status')}")

    # Wait past the original deadline to prove the confirmed change does not roll back.
    time.sleep(timeout_secs + 2)

    status = lab.controller_api("GET", "/api/v1/gateway/status")
    require(status["status"] == 200, f"GET status failed ({status['status']})")
    status_body = json.loads(status["body"])
    require(status_body.get("pending_change_id") is None, "pending_change_id remained after confirm")
    require(status_body["applied"]["generation"] == ctx["gen_pending"], "applied.generation did not persist")
    require(status_body["desired"]["generation"] == ctx["gen_pending"], "desired.generation did not persist")

    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']})")
    etag_after = cur["headers"].get("etag")
    require(etag_after and etag_after != ctx["etag_before"], "ETag did not advance after confirm")
    require(any(h["host"] == ctx["host_label"] for h in json.loads(cur["body"])["dns"]["host_overrides"]),
            "Confirmed host override missing from desired-state")

    on_disk = disk_state(lab)
    require(on_disk["active"].endswith(f"/gen/{ctx['gen_pending']}"),
            f"active symlink not at gen/{ctx['gen_pending']}: {on_disk['active']}")
    require(on_disk["state"].get("confirmed") == ctx["gen_pending"] and "pending" not in on_disk["state"],
            f"state.json not confirmed: {on_disk['state']}")

    assert_packet_path(lab)
    return {
        **ctx,
        "etag_after": etag_after,
        "confirm_status": confirm_body["status"],
        "applied_generation": status_body["applied"]["generation"],
        "desired_generation": status_body["desired"]["generation"],
        "active_symlink": on_disk["active"],
        "packet_path": "pass",
    }


def scenario_poweroff_while_pending(lab):
    prepare_persistent_api(lab)
    boot_id_before = lab.guest("gateway", "cat /proc/sys/kernel/random/boot_id")
    # Use a long confirm window so rollback is proven to come from boot_id mismatch, not timeout.
    ctx = submit_host_change(lab, "poweroff", "matrix-poweroff", "192.0.2.52", 180)
    require(ctx["disk_boot_id"] == boot_id_before,
            f"state.json boot_id {ctx['disk_boot_id']} != kernel boot_id {boot_id_before}")

    # Hard power-off (qm stop, NOT graceful shutdown).
    run("qm", "stop", lab.ids["gateway"], "--timeout", "30")
    require(run("qm", "status", lab.ids["gateway"]).strip() == "status: stopped",
            "Gateway VM did not reach stopped state after qm stop")

    lab.start("gateway")
    boot_id_after = lab.guest("gateway", "cat /proc/sys/kernel/random/boot_id")
    require(boot_id_after != boot_id_before, "Gateway kernel boot_id did not change after hard power-off")

    wait_gateway_api(lab, expect_state=False)
    # Inspect on-disk state before triggering API reconciliation to record exact shipped behaviour.
    before_sync = disk_state(lab)
    reverted = assert_reverted(lab, ctx)
    lab.renew_clients()
    verify_checks = lab.verify(quiet=True)

    return {
        **ctx,
        "boot_id_before": boot_id_before,
        "boot_id_after": boot_id_after,
        "pre_sync_pending_on_disk": before_sync["state"].get("pending"),
        **reverted,
        "verify_checks": verify_checks,
    }


def scenario_api_crash_while_pending(lab):
    prepare_persistent_api(lab)
    timeout_secs = 16
    ctx = submit_host_change(lab, "apicrash", "matrix-crash", "192.0.2.53", timeout_secs)

    pid_before = int(lab.guest("gateway", "systemctl show -p MainPID --value panoptikon-lab-api.service"))
    require(pid_before > 0, "API service MainPID was 0 before kill")
    lab.guest("gateway", f"kill -9 {pid_before}")

    # Wait for systemd Restart=on-failure to spawn a fresh API process.
    pid_after = 0
    for _ in range(15):
        out = lab.guest("gateway", "systemctl show -p MainPID --value panoptikon-lab-api.service")
        pid_after = int(out) if out.isdigit() else 0
        if pid_after > 0 and pid_after != pid_before:
            active = lab.guest("gateway", "systemctl is-active panoptikon-lab-api.service || true")
            if active == "active":
                break
        time.sleep(0.5)
    require(pid_after > 0 and pid_after != pid_before,
            f"API service did not restart with a new PID (before={pid_before}, after={pid_after})")

    wait_gateway_api(lab, expect_state=False)
    mid = lab.controller_api("GET", "/api/v1/gateway/status")
    require(mid["status"] == 200, f"GET status after API crash failed ({mid['status']})")
    mid_body = json.loads(mid["body"])
    require(mid_body.get("pending_change_id") == ctx["change_id"],
            "Pending change was lost across API SIGKILL restart")
    require(mid_body["applied"]["generation"] == ctx["gen_pending"],
            "Applied pending generation did not survive API SIGKILL restart")

    # Wait past the confirm deadline and prove automatic rollback still completes.
    time.sleep(timeout_secs + 2)
    reverted = assert_reverted(lab, ctx)
    assert_packet_path(lab)

    return {
        **ctx,
        "pid_before": pid_before,
        "pid_after": pid_after,
        "pending_preserved_after_restart": True,
        **reverted,
        "packet_path": "pass",
    }


def wan_interface_name(lab):
    cfg = lab.cfg("gateway", "--current")
    mac = cfg["net0"].split(",", 1)[0].split("=", 1)[1].lower()
    links = json.loads(lab.guest("gateway", "ip -j link show"))
    for link in links:
        if link.get("address", "").lower() == mac:
            return link["ifname"]
    raise LabError(f"Could not find Gateway WAN interface for MAC {mac}")


def wait_carrier(lab, ifname, expected, *, attempts=20):
    for _ in range(attempts):
        val = lab.guest("gateway", f"cat /sys/class/net/{shlex.quote(ifname)}/carrier 2>/dev/null || echo 0")
        if val == str(expected):
            return
        time.sleep(0.5)
    raise LabError(f"Gateway WAN {ifname} carrier did not reach {expected}")


def scenario_wan_loss_and_flap(lab):
    cfg = lab.cfg("gateway", "--current")
    net0_orig = cfg["net0"]
    require(bridge_for(net0_orig) == WAN, f"Refusing to toggle non-WAN NIC: {net0_orig}")
    net0_base = re.sub(r",link_down=[01]", "", net0_orig)
    wan_if = wan_interface_name(lab)

    # Confirm baseline forwarding and LAN services work before fault injection.
    assert_packet_path(lab)
    wait_carrier(lab, wan_if, 1)

    try:
        # 1. Sustained WAN link loss on Gateway net0 (vmbr20) only.
        run("qm", "set", lab.ids["gateway"], "--net0", f"{net0_base},link_down=1")
        wait_carrier(lab, wan_if, 0)

        # Prove WAN forwarding actually fails while link is down.
        wan_rc = int(lab.guest(
            "client",
            "rc=0; curl --noproxy '*' -fsS --connect-timeout 2 --max-time 3 "
            "http://198.51.100.1:18080 >/dev/null 2>&1 || rc=$?; echo $rc",
        ))
        require(wan_rc != 0, "Client unexpectedly reached WAN emulator while WAN link was down")

        # Prove LAN DNS, LAN server reachability, DHCP renewal, and Management API are unaffected.
        dns_answer = lab.guest("client", "getent ahostsv4 server.lab.test | awk '{print $1}' | sort -u")
        require(dns_answer == "192.0.2.10", f"LAN DNS failed during WAN outage: {dns_answer!r}")
        lan_http = lab.curl("client", "http://192.0.2.10:8080")
        require(lan_http.startswith("server 192.0.2."), f"LAN HTTP failed during WAN outage: {lan_http!r}")
        lab.guest(
            "client2",
            "pkill -x dhclient || true; "
            "ip -4 addr flush dev eth0 scope global; "
            "rm -f /run/dhclient.panoptikon-lab.pid /var/lib/dhcp/panoptikon-lab.leases; "
            "timeout 20 dhclient -1 -pf /run/dhclient.panoptikon-lab.pid "
            "-lf /var/lib/dhcp/panoptikon-lab.leases eth0",
        )
        c2_addr = lab.guest("client2", "ip -4 -o addr show dev eth0 scope global")
        require("192.0.2.101/24" in c2_addr, f"client2 DHCP renewal failed during WAN outage: {c2_addr}")
        lab.controller_mtls()

        # 2. Restore WAN and verify forwarding + port-forward resume.
        run("qm", "set", lab.ids["gateway"], "--net0", net0_base)
        wait_carrier(lab, wan_if, 1)
        # Allow brief neighbor/route re-convergence after link up.
        for attempt in range(10):
            try:
                lab.ipv4()
                break
            except LabError:
                if attempt == 9:
                    raise
                time.sleep(1)
        lab.port_forward()

        # 3. Link flap (2 rapid down/up cycles) and verify recovery.
        flap_cycles = 2
        for _ in range(flap_cycles):
            run("qm", "set", lab.ids["gateway"], "--net0", f"{net0_base},link_down=1")
            wait_carrier(lab, wan_if, 0)
            time.sleep(1)
            run("qm", "set", lab.ids["gateway"], "--net0", net0_base)
            wait_carrier(lab, wan_if, 1)
            time.sleep(1)

        for attempt in range(10):
            try:
                assert_packet_path(lab)
                break
            except LabError:
                if attempt == 9:
                    raise
                time.sleep(1)

        return {
            "wan_interface": wan_if,
            "wan_curl_exit_during_outage": wan_rc,
            "lan_dns_during_outage": dns_answer,
            "lan_http_during_outage": lan_http,
            "dhcp_renew_during_outage": "192.0.2.101/24",
            "controller_mtls_during_outage": "pass",
            "flap_cycles": flap_cycles,
            "post_recovery_packet_path": "pass",
        }
    finally:
        run("qm", "set", lab.ids["gateway"], "--net0", net0_base)


def assert_unchanged_confirmed_state(lab, gen_before, etag_before):
    """Assert that API status, desired-state ETag, and on-disk state are unchanged."""
    status = lab.controller_api("GET", "/api/v1/gateway/status")
    require(status["status"] == 200, f"GET status failed ({status['status']})")
    status_body = json.loads(status["body"])
    require(status_body.get("pending_change_id") is None,
            f"Unexpected pending_change_id: {status_body.get('pending_change_id')}")
    require(status_body["applied"]["generation"] == gen_before,
            f"applied.generation changed from {gen_before} to {status_body['applied']['generation']}")
    require(status_body["desired"]["generation"] == gen_before,
            f"desired.generation changed from {gen_before} to {status_body['desired']['generation']}")

    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']})")
    etag_after = cur["headers"].get("etag")
    require(etag_after == etag_before, f"ETag changed from {etag_before} to {etag_after}")

    on_disk = disk_state(lab)
    require(on_disk["active"].endswith(f"/gen/{gen_before}"),
            f"active symlink changed: {on_disk['active']}")
    require(on_disk["state"].get("confirmed") == gen_before and "pending" not in on_disk["state"],
            f"state.json changed: {on_disk['state']}")
    return on_disk


def scenario_invalid_policy(lab):
    """Submit invalid desired states; assert dry-run rejects, submit refused, dataplane unchanged."""
    prepare_persistent_api(lab)
    assert_packet_path(lab)

    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']})")
    etag_before = cur["headers"].get("etag")
    require(etag_before, "GET desired-state returned no ETag")
    gen_before = int(cur["headers"]["x-panoptikon-generation"])
    base_state = json.loads(cur["body"])

    cases = []

    # Case 1: DHCP range outside LAN prefix (192.0.2.0/24).
    bad_dhcp = copy.deepcopy(base_state)
    bad_dhcp["dhcp"]["range_start"] = "198.51.100.100"
    bad_dhcp["dhcp"]["range_end"] = "198.51.100.119"
    cases.append(("dhcp_range_outside_lan", bad_dhcp, "outside LAN"))

    # Case 2: Overlapping DHCP reservation (duplicate IP across two MACs).
    bad_res = copy.deepcopy(base_state)
    bad_res["dhcp"]["reservations"].extend([
        {
            "mac": "02:00:00:00:00:55",
            "ip": "192.0.2.55",
            "hostname": "dup-a",
            "description": "Matrix invalid reservation A",
            "default_lease_secs": None,
            "max_lease_secs": None,
        },
        {
            "mac": "02:00:00:00:00:56",
            "ip": "192.0.2.55",
            "hostname": "dup-b",
            "description": "Matrix invalid reservation B",
            "default_lease_secs": None,
            "max_lease_secs": None,
        },
    ])
    cases.append((
        "overlapping_reservation",
        bad_res,
        "dhcp reservation 02:00:00:00:00:56 (192.0.2.55): IP already reserved for 02:00:00:00:00:55",
    ))

    # Case 3: Malformed port forward (external_port 0 and target outside LAN).
    bad_pf = copy.deepcopy(base_state)
    bad_pf["nat"]["port_forwards"].append({
        "protocol": "tcp",
        "external_port": 0,
        "target": "198.51.100.10",
        "target_port": 0,
        "description": "Matrix malformed port forward",
        "filter": "associated_rule",
    })
    cases.append(("malformed_port_forward", bad_pf, "port 0"))

    probe_results = {}
    for case_name, candidate, expected_substr in cases:
        dry = lab.controller_api(
            "POST",
            "/api/v1/gateway/dry-run",
            candidate,
            headers={"If-Match": etag_before},
        )
        require(dry["status"] == 200, f"{case_name}: POST dry-run returned {dry['status']}: {dry['body'][:300]}")
        dry_body = json.loads(dry["body"])
        require(dry_body.get("valid") is False, f"{case_name}: dry-run unexpectedly reported valid=true")
        errors = dry_body.get("errors") or []
        require(errors, f"{case_name}: dry-run reported valid=false with empty errors")
        require(
            any(expected_substr in err for err in errors),
            f"{case_name}: expected {expected_substr!r} in dry-run errors, got {errors}",
        )

        # Attempt submit with the dry-run plan_digest: must be refused (no valid dry-run ticket).
        submit = lab.controller_api(
            "POST",
            "/api/v1/gateway/changes",
            {
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": dry_body.get("plan_digest"),
                "confirm_timeout_seconds": 30,
            },
            headers={
                "If-Match": etag_before,
                "Idempotency-Key": f"matrix-invalid-{case_name}-{uuid.uuid4().hex[:10]}",
            },
        )
        require(
            submit["status"] in (409, 422),
            f"{case_name}: expected 409/422 on invalid submit, got {submit['status']}: {submit['body'][:300]}",
        )
        submit_body = json.loads(submit["body"])
        probe_results[case_name] = {
            "dry_run_http_status": dry["status"],
            "dry_run_valid": dry_body["valid"],
            "dry_run_errors": errors,
            "submit_http_status": submit["status"],
            "submit_error_code": submit_body.get("code"),
        }

    on_disk = assert_unchanged_confirmed_state(lab, gen_before, etag_before)
    assert_packet_path(lab)
    return {
        "gen_before": gen_before,
        "etag_before": etag_before,
        "cases": probe_results,
        "active_symlink": on_disk["active"],
        "packet_path": "pass",
    }


def scenario_management_lockout_attempt(lab):
    """Attempt desired-state changes that would drop management API or LAN/mgmt interface access."""
    prepare_persistent_api(lab)
    assert_packet_path(lab)
    lab.controller_mtls()

    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']})")
    etag_before = cur["headers"].get("etag")
    require(etag_before, "GET desired-state returned no ETag")
    gen_before = int(cur["headers"]["x-panoptikon-generation"])
    base_state = json.loads(cur["body"])

    attempts = []

    # 1. Drop Controller access / move API port via management.api.
    drop_mgmt = copy.deepcopy(base_state)
    drop_mgmt["management"] = {
        "api": {
            "listen": "192.0.2.1",
            "port": 9443,
            "controller_ips": ["192.0.2.99"],
            "allowed_client_cns": ["lockout-only"],
        }
    }
    attempts.append(("change_management_api", drop_mgmt, "management"))

    # 2. Move the Gateway LAN address (keeping DHCP coherent so protected_fields is the blocker).
    move_lan = copy.deepcopy(base_state)
    move_lan["lan"]["address"] = "192.0.2.254"
    move_lan["dhcp"]["gateway"] = "192.0.2.254"
    move_lan["dhcp"]["dns_servers"] = ["192.0.2.254"]
    attempts.append(("change_lan_address", move_lan, "lan"))

    # 3. Reassign the host LAN NIC to a non-existent interface.
    drop_nic = copy.deepcopy(base_state)
    drop_nic["host"] = {
        "interfaces": {
            "wan_nic": "ens18",
            "lan_nic": "ens99",
        }
    }
    attempts.append(("change_host_lan_nic", drop_nic, "host"))

    probe_results = {}
    for attempt_name, candidate, expected_protected in attempts:
        dry = lab.controller_api(
            "POST",
            "/api/v1/gateway/dry-run",
            candidate,
            headers={"If-Match": etag_before},
        )
        require(dry["status"] == 200, f"{attempt_name}: POST dry-run returned {dry['status']}: {dry['body'][:300]}")
        dry_body = json.loads(dry["body"])
        require(dry_body.get("valid") is False, f"{attempt_name}: dry-run unexpectedly reported valid=true")
        protected = dry_body.get("protected_fields") or []
        require(
            expected_protected in protected,
            f"{attempt_name}: expected {expected_protected!r} in protected_fields, got {protected}",
        )

        submit = lab.controller_api(
            "POST",
            "/api/v1/gateway/changes",
            {
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": dry_body.get("plan_digest"),
                "confirm_timeout_seconds": 30,
            },
            headers={
                "If-Match": etag_before,
                "Idempotency-Key": f"matrix-lockout-{attempt_name}-{uuid.uuid4().hex[:10]}",
            },
        )
        require(
            submit["status"] in (409, 422),
            f"{attempt_name}: expected 409/422 on protected lockout submit, got {submit['status']}: {submit['body'][:300]}",
        )
        submit_body = json.loads(submit["body"])

        # Prove management access survived immediately after each attempt.
        lab.controller_mtls()
        probe_results[attempt_name] = {
            "dry_run_http_status": dry["status"],
            "dry_run_valid": dry_body["valid"],
            "protected_fields": protected,
            "submit_http_status": submit["status"],
            "submit_error_code": submit_body.get("code"),
            "controller_mtls_after": "pass",
        }

    on_disk = assert_unchanged_confirmed_state(lab, gen_before, etag_before)
    lab.management_api()
    assert_packet_path(lab)
    return {
        "gen_before": gen_before,
        "etag_before": etag_before,
        "attempts": probe_results,
        "active_symlink": on_disk["active"],
        "management_api_after": "pass",
        "packet_path": "pass",
    }


def guest_nic_by_slot(lab, role, slot):
    """Return (ifname, mac) inside a VM for a Proxmox net slot (e.g. 'net0', 'net1')."""
    cfg = lab.cfg(role, "--current")
    mac = cfg[slot].split(",", 1)[0].split("=", 1)[1].lower()
    links = json.loads(lab.guest(role, "ip -j link show"))
    for link in links:
        if link.get("address", "").lower() == mac:
            return link["ifname"], mac
    raise LabError(f"Could not find {role} interface for {slot} MAC {mac}")


def scenario_ipv6_disabled_policy(lab):
    """Prove Gateway v0's shipped IPv6-disabled policy on rendered artifacts and live dataplane."""
    prepare_persistent_api(lab)
    assert_packet_path(lab)

    # 1. Verify rendered Gateway v0 artifacts explicitly disable IPv6.
    rendered = json.loads(lab.guest(
        "gateway",
        f"""python3 - {shlex.quote(PERSISTENT_ROOT)} <<'PY'
import json, os, sys
root = sys.argv[1]
base = os.path.realpath(root + "/etc/panoptikon-gw/active")
out = {{}}
for rel in (
    "etc/sysctl.d/90-panoptikon-gw.conf",
    "etc/nftables.conf",
    "etc/ppp/peers/wan",
):
    with open(os.path.join(base, rel), encoding="utf-8") as fh:
        out[rel] = fh.read()
print(json.dumps(out))
PY""",
    ))
    sysctl_conf = rendered["etc/sysctl.d/90-panoptikon-gw.conf"]
    for needle in (
        "net.ipv6.conf.all.disable_ipv6 = 1",
        "net.ipv6.conf.all.forwarding = 0",
        "net.ipv6.conf.all.accept_ra = 0",
        "net.ipv6.conf.default.disable_ipv6 = 1",
    ):
        require(needle in sysctl_conf, f"Rendered sysctl missing {needle!r}")
    require(
        "meta nfproto ipv6 drop" in rendered["etc/nftables.conf"],
        "Rendered nftables.conf missing IPv6 forward drop rule",
    )
    require(
        "noipv6" in rendered["etc/ppp/peers/wan"].splitlines(),
        "Rendered ppp peer config missing noipv6",
    )

    # 2. Verify live Gateway kernel forwarding=0 and no RA/DHCPv6 addresses on LAN clients.
    gw_v6_fwd = lab.guest("gateway", "sysctl -n net.ipv6.conf.all.forwarding")
    require(gw_v6_fwd == "0", f"Expected gateway net.ipv6.conf.all.forwarding=0, got {gw_v6_fwd!r}")

    c1_v6 = lab.guest("client", "ip -6 -o addr show dev eth0 scope global || true")
    c2_v6 = lab.guest("client2", "ip -6 -o addr show dev eth0 scope global || true")
    c1_v6_def = lab.guest("client", "ip -6 route show default || true")
    require(not c1_v6 and not c2_v6, f"Unexpected global IPv6 address on LAN clients: c1={c1_v6!r} c2={c2_v6!r}")
    require(not c1_v6_def, f"Unexpected IPv6 default route on client: {c1_v6_def!r}")

    # 3. Live wire probe: send RFC 3849 IPv6 packets from fault CT toward WAN via Gateway LAN MAC.
    gw_wan_if, _ = guest_nic_by_slot(lab, "gateway", "net0")
    gw_lan_if, gw_lan_mac = guest_nic_by_slot(lab, "gateway", "net1")
    isp_wan_if, _ = guest_nic_by_slot(lab, "isp", "net1")
    probe_table = "panoptikon_lab_ipv6_probe"
    probe_added = False

    try:
        lab.guest("gateway", f"ip -6 addr replace 2001:db8:1::1/64 dev {shlex.quote(gw_lan_if)} nodad")
        lab.guest("gateway", f"ip -6 addr replace 2001:db8:2::2/64 dev {shlex.quote(gw_wan_if)} nodad")
        lab.guest("isp", f"ip -6 addr replace 2001:db8:2::1/64 dev {shlex.quote(isp_wan_if)} nodad")
        lab.guest(
            "fault",
            "ip -6 addr replace 2001:db8:1::20/64 dev eth0 nodad && "
            f"ip -6 neigh replace 2001:db8:1::1 lladdr {shlex.quote(gw_lan_mac)} dev eth0 nud permanent && "
            "ip -6 route replace 2001:db8:2::/64 via 2001:db8:1::1 dev eth0",
        )

        probe_match = "ip6 saddr 2001:db8:1::20 ip6 daddr 2001:db8:2::1 icmpv6 type echo-request"
        lab.guest("gateway", f"""nft -f - <<'NFT'
add table netdev {probe_table}
add counter netdev {probe_table} received
add counter netdev {probe_table} forwarded
add chain netdev {probe_table} lan_in {{ type filter hook ingress device {json.dumps(gw_lan_if)} priority 0; policy accept; }}
add chain netdev {probe_table} wan_out {{ type filter hook egress device {json.dumps(gw_wan_if)} priority 0; policy accept; }}
add rule netdev {probe_table} lan_in {probe_match} counter name received
add rule netdev {probe_table} wan_out {probe_match} counter name forwarded
NFT""")
        probe_added = True
        ping_rc = int(lab.guest(
            "fault",
            "rc=0; ping -6 -I 2001:db8:1::20 -c 3 -W 1 2001:db8:2::1 >/dev/null 2>&1 || rc=$?; echo $rc",
        ))
        output = json.loads(lab.guest("gateway", f"nft -j list table netdev {probe_table}"))
        counts = {
            counter["name"]: counter["packets"]
            for item in output["nftables"]
            if (counter := item.get("counter")) is not None
        }

        require(ping_rc == 1, f"Expected IPv6 ping to receive no replies, got exit {ping_rc}")
        require(counts.get("received") == 3, f"Expected 3 probe requests on Gateway LAN ingress: {counts}")
        require(counts.get("forwarded") == 0, f"Expected 0 probe requests on Gateway WAN egress: {counts}")
    finally:
        if probe_added:
            lab.guest("gateway", f"nft delete table netdev {probe_table}")
        lab.guest(
            "fault",
            "ip -6 route del 2001:db8:2::/64 dev eth0 2>/dev/null || true; "
            "ip -6 neigh del 2001:db8:1::1 dev eth0 2>/dev/null || true; "
            "ip -6 addr del 2001:db8:1::20/64 dev eth0 2>/dev/null || true",
        )
        lab.guest("isp", f"ip -6 addr del 2001:db8:2::1/64 dev {shlex.quote(isp_wan_if)} 2>/dev/null || true")
        lab.guest(
            "gateway",
            f"ip -6 addr del 2001:db8:1::1/64 dev {shlex.quote(gw_lan_if)} 2>/dev/null || true; "
            f"ip -6 addr del 2001:db8:2::2/64 dev {shlex.quote(gw_wan_if)} 2>/dev/null || true",
        )

    assert_packet_path(lab)
    return {
        "rendered_sysctl_disable_ipv6": True,
        "rendered_nftables_ipv6_drop": True,
        "rendered_ppp_noipv6": True,
        "gateway_ipv6_forwarding_sysctl": int(gw_v6_fwd),
        "lan_clients_global_ipv6": False,
        "lan_client_ipv6_default_route": False,
        "ipv6_forward_probe_ping_rc": ping_rc,
        "gateway_ipv6_probe_lan_ingress": counts["received"],
        "gateway_ipv6_probe_wan_egress": counts["forwarded"],
        "packet_path": "pass",
    }


def ensure_ct_iperf3(lab, roles=("client", "server")):
    """Install iperf3 from Debian packages inside isolated lab CTs only (no host install)."""
    missing = []
    for role in roles:
        has_it = lab.guest(role, "command -v iperf3 >/dev/null 2>&1 && echo yes || echo no")
        if has_it != "yes":
            missing.append(role)
    if not missing:
        return []

    installed = []
    with tempfile.TemporaryDirectory(prefix="panoptikon-lab-iperf3-") as tmpdir:
        subprocess.run(
            ["apt-get", "download", "iperf3", "libiperf0", "libsctp1"],
            cwd=tmpdir,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        debs = sorted(glob.glob(os.path.join(tmpdir, "*.deb")))
        require(debs, "apt-get download produced no .deb packages for iperf3")
        for role in missing:
            vmid = lab.ids[role]
            ct_dir = lab.guest(role, "mktemp -d")
            try:
                for deb in debs:
                    run("pct", "push", vmid, deb, f"{ct_dir}/{os.path.basename(deb)}")
                lab.guest(role, f"DEBIAN_FRONTEND=noninteractive dpkg -i {shlex.quote(ct_dir)}/*.deb >/dev/null")
                installed.append(role)
            finally:
                lab.guest(role, f"rm -rf {shlex.quote(ct_dir)}")
    for role in roles:
        require(
            lab.guest(role, "command -v iperf3 >/dev/null 2>&1 && echo yes || echo no") == "yes",
            f"iperf3 missing in {role} after package installation",
        )
    return installed


def parse_ping_summary(output):
    """Extract loss percent, received count, and rtt min/avg/max/mdev (ms) from ping output."""
    pkt_match = re.search(
        r"(\d+)\s+packets transmitted,\s+(\d+)\s+received.*?(\d+(?:\.\d+)?)%\s+packet loss",
        output,
    )
    rtt_match = re.search(
        r"rtt min/avg/max/mdev = ([0-9.]+)/([0-9.]+)/([0-9.]+)/([0-9.]+)\s+ms",
        output,
    )
    require(pkt_match and rtt_match, f"Could not parse ping output:\n{output}")
    return {
        "transmitted": int(pkt_match.group(1)),
        "received": int(pkt_match.group(2)),
        "loss_percent": float(pkt_match.group(3)),
        "rtt_min_ms": float(rtt_match.group(1)),
        "rtt_avg_ms": float(rtt_match.group(2)),
        "rtt_max_ms": float(rtt_match.group(3)),
        "rtt_mdev_ms": float(rtt_match.group(4)),
    }


PERFORMANCE_COUNTERS = ("off_lab", "wan_drop", "api_drop", "perf_fwd")
PERFORMANCE_RULE_COMMENT = "panoptikon-perf-baseline"


def read_gateway_perf_counters(lab, wan_if, lan_if):
    """Read Gateway CPU ticks, NIC drop counters, and nftables counters."""
    counters = shlex.join(PERFORMANCE_COUNTERS)
    script = f"""python3 - {shlex.quote(wan_if)} {shlex.quote(lan_if)} {counters} <<'PY'
import json, subprocess, sys
wan_if, lan_if, *counters = sys.argv[1:]
with open("/proc/stat", encoding="utf-8") as fh:
    cpu_fields = [int(x) for x in fh.readline().split()[1:]]
cpu_total = sum(cpu_fields)
cpu_idle = cpu_fields[3] + (cpu_fields[4] if len(cpu_fields) > 4 else 0)
nic = {{}}
for label, ifname in (("wan", wan_if), ("lan", lan_if)):
    for metric in ("rx_dropped", "tx_dropped"):
        with open(f"/sys/class/net/{{ifname}}/statistics/{{metric}}", encoding="utf-8") as fh:
            nic[f"{{label}}_{{metric}}"] = int(fh.read().strip())
nft = {{}}
for name in counters:
    proc = subprocess.run(
        ["nft", "-j", "list", "counter", "inet", "panoptikon_lab", name],
        capture_output=True, text=True,
    )
    if proc.returncode == 0:
        for item in json.loads(proc.stdout).get("nftables", []):
            if "counter" in item:
                nft[name] = {{
                    "packets": int(item["counter"]["packets"]),
                    "bytes": int(item["counter"]["bytes"]),
                }}
print(json.dumps({{"cpu_total": cpu_total, "cpu_idle": cpu_idle, "nic": nic, "nft": nft}}))
PY"""
    snapshot = json.loads(lab.guest("gateway", script))
    missing = [name for name in PERFORMANCE_COUNTERS if name not in snapshot["nft"]]
    require(not missing, f"Gateway nftables counters missing or unreadable: {', '.join(missing)}")
    return snapshot


def cleanup_performance_baseline(lab, gw_lan_if, send_redirects):
    """Remove every rule/counter/sysctl change performance_baseline makes."""
    script = f"""python3 - {shlex.quote(PERFORMANCE_RULE_COMMENT)} <<'PY'
import json, subprocess, sys
comment = sys.argv[1]

def delete_tagged_rules(family, table, chain):
    proc = subprocess.run(["nft", "-j", "list", "chain", family, table, chain],
                          capture_output=True, text=True)
    if proc.returncode != 0:
        return
    for item in json.loads(proc.stdout).get("nftables", []):
        rule = item.get("rule")
        if rule and "handle" in rule and rule.get("comment") == comment:
            subprocess.run(["nft", "delete", "rule", family, table, chain,
                            "handle", str(rule["handle"])],
                           capture_output=True, text=True)

delete_tagged_rules("inet", "panoptikon_lab", "forward")
delete_tagged_rules("ip", "panoptikon_lab_nat", "prerouting")
delete_tagged_rules("ip", "panoptikon_lab_nat", "postrouting")
subprocess.run(["nft", "delete", "counter", "inet", "panoptikon_lab", "perf_fwd"],
               capture_output=True, text=True)
PY"""
    lab.guest("gateway", script)
    lab.guest(
        "gateway",
        f"sysctl -qw net.ipv4.conf.{shlex.quote(gw_lan_if)}.send_redirects={shlex.quote(send_redirects)}",
    )
    isp_script = f"""python3 - {shlex.quote(PERFORMANCE_RULE_COMMENT)} <<'PY'
import json, subprocess, sys
proc = subprocess.run(["nft", "-j", "list", "chain", "inet", "panoptikon_lab_isp", "input"],
                      capture_output=True, text=True)
if proc.returncode == 0:
    for item in json.loads(proc.stdout).get("nftables", []):
        rule = item.get("rule")
        if rule and "handle" in rule and rule.get("comment") == sys.argv[1]:
            subprocess.run(["nft", "delete", "rule", "inet", "panoptikon_lab_isp",
                            "input", "handle", str(rule["handle"])],
                           capture_output=True, text=True)
PY"""
    lab.guest("isp", isp_script)


def scenario_performance_baseline(lab):
    """Measure client->server throughput across Gateway, latency/jitter under load, CPU and drops."""
    installed_in = ensure_ct_iperf3(lab, ("client", "server"))
    gw_wan_if, _ = guest_nic_by_slot(lab, "gateway", "net0")
    gw_lan_if, _ = guest_nic_by_slot(lab, "gateway", "net1")
    isp_wan_if, _ = guest_nic_by_slot(lab, "isp", "net1")
    # run_cli restores and boots the baseline before entering any scenario,
    # including after an interrupted run that could not execute cleanup.
    send_redirects_before = lab.guest(
        "gateway", f"sysctl -n net.ipv4.conf.{shlex.quote(gw_lan_if)}.send_redirects"
    )

    rule_comment = "comment " + shlex.quote(json.dumps(PERFORMANCE_RULE_COMMENT))
    try:
        # Route client (192.0.2.100) -> Gateway WAN IP (198.51.100.2:5201) -> DNAT+SNAT -> server (192.0.2.10:5201)
        # so 100% of iperf3 traffic traverses Gateway L3 forwarding, conntrack, and nftables.
        # Also allow ICMP echo client -> Gateway -> ISP (198.51.100.1) for cross-Gateway latency/jitter.
        lab.guest(
            "gateway",
            f"sysctl -qw net.ipv4.conf.{shlex.quote(gw_lan_if)}.send_redirects=0 && "
            "nft add counter inet panoptikon_lab perf_fwd && "
            f"nft insert rule inet panoptikon_lab forward iifname {shlex.quote(gw_lan_if)} oifname {shlex.quote(gw_lan_if)} "
            f"ip saddr 192.0.2.100 ip daddr 192.0.2.10 meta l4proto {{ tcp, udp }} th dport 5201 counter name perf_fwd accept {rule_comment} && "
            f"nft insert rule inet panoptikon_lab forward iifname {shlex.quote(gw_lan_if)} oifname {shlex.quote(gw_wan_if)} "
            f"ip daddr 198.51.100.1 icmp type echo-request accept {rule_comment} && "
            f"nft add rule ip panoptikon_lab_nat prerouting iifname {shlex.quote(gw_lan_if)} "
            f"ip saddr 192.0.2.100 ip daddr 198.51.100.2 tcp dport 5201 dnat to 192.0.2.10:5201 {rule_comment} && "
            f"nft add rule ip panoptikon_lab_nat prerouting iifname {shlex.quote(gw_lan_if)} "
            f"ip saddr 192.0.2.100 ip daddr 198.51.100.2 udp dport 5201 dnat to 192.0.2.10:5201 {rule_comment} && "
            f"nft add rule ip panoptikon_lab_nat postrouting oifname {shlex.quote(gw_lan_if)} "
            f"ip saddr 192.0.2.100 ip daddr 192.0.2.10 tcp dport 5201 snat to 192.0.2.1 {rule_comment} && "
            f"nft add rule ip panoptikon_lab_nat postrouting oifname {shlex.quote(gw_lan_if)} "
            f"ip saddr 192.0.2.100 ip daddr 192.0.2.10 udp dport 5201 snat to 192.0.2.1 {rule_comment}",
        )
        lab.guest(
            "isp",
            f"nft add rule inet panoptikon_lab_isp input iifname {shlex.quote(isp_wan_if)} "
            f"ip saddr 198.51.100.2 ip daddr 198.51.100.1 icmp type echo-request accept {rule_comment}",
        )

        # 1. Idle cross-Gateway latency/jitter baseline (client -> Gateway -> ISP).
        idle_ping_raw = lab.guest("client", "ping -n -c 20 -i 0.1 -W 1 198.51.100.1")
        idle_ping = parse_ping_summary(idle_ping_raw)
        require(idle_ping["received"] > 0, f"Idle cross-Gateway ping received 0 packets: {idle_ping}")

        # 2. Start iperf3 server on server CT.
        lab.guest("server", "pkill -x iperf3 2>/dev/null || true; iperf3 -s -B 192.0.2.10 -p 5201 -D -I /run/iperf3-lab.pid")
        time.sleep(0.5)

        # 3. TCP throughput across Gateway + concurrent ICMP latency under load + Gateway CPU/drops.
        before = read_gateway_perf_counters(lab, gw_wan_if, gw_lan_if)
        tcp_and_ping = lab.guest(
            "client",
            """python3 - <<'PY'
import json, subprocess
ping_p = subprocess.Popen(
    ["ping", "-n", "-c", "30", "-i", "0.2", "-W", "1", "198.51.100.1"],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
iperf_p = subprocess.run(
    ["iperf3", "-c", "198.51.100.2", "-p", "5201", "-t", "8", "-J"],
    capture_output=True, text=True, check=True,
)
ping_out, _ = ping_p.communicate(timeout=20)
print(json.dumps({"iperf_tcp": json.loads(iperf_p.stdout), "ping_out": ping_out}))
PY""",
            timeout=60,
        )
        after = read_gateway_perf_counters(lab, gw_wan_if, gw_lan_if)

        parsed_tcp_run = json.loads(tcp_and_ping)
        tcp_end = parsed_tcp_run["iperf_tcp"]["end"]
        tcp_sent_mbps = round(tcp_end["sum_sent"]["bits_per_second"] / 1_000_000, 2)
        tcp_recv_mbps = round(tcp_end["sum_received"]["bits_per_second"] / 1_000_000, 2)
        tcp_retransmits = int(tcp_end["sum_sent"].get("retransmits", 0))
        loaded_ping = parse_ping_summary(parsed_tcp_run["ping_out"])

        # 4. UDP jitter/loss across Gateway (50 Mbps target, 5 s).
        udp_raw = lab.guest("client", "iperf3 -c 198.51.100.2 -p 5201 -u -b 50M -t 5 -J", timeout=45)
        udp_sum = json.loads(udp_raw)["end"]["sum"]
        udp_mbps = round(udp_sum["bits_per_second"] / 1_000_000, 2)
        udp_jitter_ms = round(float(udp_sum["jitter_ms"]), 4)
        udp_packets = int(udp_sum["packets"])
        udp_lost = int(udp_sum["lost_packets"])
        udp_lost_pct = round(float(udp_sum["lost_percent"]), 4)

        after_udp = read_gateway_perf_counters(lab, gw_wan_if, gw_lan_if)

        # Compute Gateway CPU % during the TCP load window and counter deltas.
        cpu_total_delta = after["cpu_total"] - before["cpu_total"]
        cpu_idle_delta = after["cpu_idle"] - before["cpu_idle"]
        require(cpu_total_delta > 0, "Gateway /proc/stat CPU ticks did not advance")
        gw_cpu_pct = round((1.0 - (cpu_idle_delta / cpu_total_delta)) * 100.0, 2)

        perf_fwd_pkts = after["nft"]["perf_fwd"]["packets"] - before["nft"]["perf_fwd"]["packets"]
        perf_fwd_bytes = after["nft"]["perf_fwd"]["bytes"] - before["nft"]["perf_fwd"]["bytes"]
        nic_drops_delta = {k: after_udp["nic"][k] - before["nic"][k] for k in before["nic"]}
        nft_drops_delta = {
            k: after_udp["nft"][k]["packets"] - before["nft"][k]["packets"]
            for k in ("off_lab", "wan_drop", "api_drop")
        }

        require(tcp_sent_mbps > 0 and tcp_recv_mbps > 0, f"Invalid TCP throughput: sent={tcp_sent_mbps}, recv={tcp_recv_mbps}")
        require(perf_fwd_pkts > 0 and perf_fwd_bytes > 0, f"Gateway forward counter did not increment: pkts={perf_fwd_pkts}")
        require(loaded_ping["received"] > 0, f"Loaded cross-Gateway ping received 0 packets: {loaded_ping}")
        require(udp_packets > 0, f"UDP iperf3 sent 0 packets: {udp_sum}")

        return {
            "baseline_only": True,
            "iperf3_installed_in_cts": installed_in,
            "path": "client(192.0.2.100) -> gateway(198.51.100.2:5201 DNAT+SNAT) -> server(192.0.2.10:5201)",
            "tcp": {
                "duration_seconds": 8,
                "sent_mbps": tcp_sent_mbps,
                "received_mbps": tcp_recv_mbps,
                "retransmits": tcp_retransmits,
                "gateway_forwarded_packets": perf_fwd_pkts,
                "gateway_forwarded_bytes": perf_fwd_bytes,
            },
            "udp": {
                "duration_seconds": 5,
                "target_mbps": 50,
                "achieved_mbps": udp_mbps,
                "jitter_ms": udp_jitter_ms,
                "packets": udp_packets,
                "lost_packets": udp_lost,
                "lost_percent": udp_lost_pct,
            },
            "icmp_latency_idle": idle_ping,
            "icmp_latency_under_tcp_load": loaded_ping,
            "gateway_cpu_percent_during_tcp": gw_cpu_pct,
            "gateway_nic_drops_delta": nic_drops_delta,
            "gateway_nft_drops_delta": nft_drops_delta,
        }
    finally:
        lab.guest("server", "pkill -x iperf3 2>/dev/null || true; rm -f /run/iperf3-lab.pid")
        cleanup_performance_baseline(
            lab, gw_lan_if, send_redirects=send_redirects_before
        )


SCENARIOS = {
    "commit_confirm_timeout": scenario_commit_confirm_timeout,
    "commit_confirm_persist": scenario_commit_confirm_persist,
    "poweroff_while_pending": scenario_poweroff_while_pending,
    "api_crash_while_pending": scenario_api_crash_while_pending,
    "wan_loss_and_flap": scenario_wan_loss_and_flap,
    "invalid_policy": scenario_invalid_policy,
    "management_lockout_attempt": scenario_management_lockout_attempt,
    "ipv6_disabled_policy": scenario_ipv6_disabled_policy,
    "performance_baseline": scenario_performance_baseline,
}


def run_cli(lab, target):
    if target == "all":
        selected = list(SCENARIOS)
    elif target in SCENARIOS:
        selected = [target]
    else:
        known = ", ".join(SCENARIOS)
        raise LabError(f"Unknown scenario {target!r} (expected one of: {known}, all)")

    results = {}
    all_passed = True
    print("scenarios: resetting baseline before run...", file=sys.stderr, flush=True)
    lab.restore("lab_baseline", quiet=True)
    for name in selected:
        started = time.monotonic()
        try:
            print(f"scenario {name}: running...", file=sys.stderr, flush=True)
            details = SCENARIOS[name](lab)
            results[name] = {
                "status": "pass",
                "duration_seconds": round(time.monotonic() - started, 2),
                "details": details,
            }
        except (LabError, ValueError, LookupError, TypeError, OSError, StopIteration, subprocess.SubprocessError) as err:
            print(f"scenario {name}: FAIL: {err}", file=sys.stderr, flush=True)
            results[name] = {
                "status": "fail",
                "duration_seconds": round(time.monotonic() - started, 2),
                "error": str(err),
            }
            all_passed = False
        finally:
            print(f"scenario {name}: restoring baseline...", file=sys.stderr, flush=True)
            lab.restore("lab_baseline", quiet=True)

    print(json.dumps({"schema_version": 1, "scenarios": results}, indent=2), flush=True)
    require(all_passed, "One or more Gateway lab scenarios failed")
