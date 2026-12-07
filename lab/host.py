"""Proxmox-side lifecycle and packet checks for the isolated Gateway lab."""

import datetime
import fcntl
import gzip
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import uuid

WORK = Path(__file__).resolve().parent
INTERFACES = Path("/etc/network/interfaces")
WAN, LAN, MGMT = "vmbr20", "vmbr21", "vmbr22"
BRIDGES = (WAN, LAN, MGMT)
HOST_HOOK = Path("/etc/network/if-up.d/panoptikon-lab-host-plane")
STATE_DIR = Path("/var/lib/panoptikon-lab")
SAVED_SYSCTLS = STATE_DIR / "host-sysctls.json"
BASELINE = STATE_DIR / "baseline.json"
# Present while the live-root profile owns the Gateway VM (lab/live_root.py).
LIVE_MARKER = STATE_DIR / "live-root.json"
HOST_TABLE = "panoptikon_lab_host_plane"
TAG = "panoptikon-lab"
MANAGED_CT = "Created by Panoptikon Gateway lab"
SNAP_DESC = "Panoptikon Gateway lab checkpoint"
STANZA = b"""
# BEGIN panoptikon-lab
auto vmbr22
iface vmbr22 inet manual
    bridge-ports none
    bridge-stp off
    bridge-fd 0
# END panoptikon-lab
"""
GUEST_DIR = "/usr/local/lib/panoptikon-lab"
CONTROLLER_DIR = "/var/lib/panoptikon-lab/controller"
MANAGED_CTS = ("server", "fault", "controller")
SERVICES = {
    "isp": ("nftables.service",),
    "gateway": (
        "ppp@wan.service", "networking.service",
        "panoptikon-gw-boot.service", "panoptikon-gw-api.service",
        "panoptikon-gw-priv.socket", "panoptikon-gw-ddns.timer",
        "panoptikon-gw-ddns-force.timer", "panoptikon-gw-wan-monitor.timer",
        "nftables.service", "dnsmasq.service", "unbound.service", "chrony.service",
    ),
}


class LabError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise LabError(message)


def run(*args, data=None, timeout=180, diagnostics=False, umask=-1):
    result = subprocess.run(
        args, input=data, capture_output=True, timeout=timeout, umask=umask,
        stdin=subprocess.DEVNULL if data is None else None,
    )
    if result.returncode and diagnostics:
        print(result.stdout.decode(errors="replace"), result.stderr.decode(errors="replace"), file=sys.stderr)
    require(result.returncode == 0, f"{args[0]} {args[1]} failed (exit {result.returncode})")
    return result.stdout.decode()


def config(kind, vmid, *options):
    output = run(kind, "config", vmid, *options)
    return dict(line.split(": ", 1) for line in output.splitlines() if ": " in line)


def bridge_for(value):
    return next((part[7:] for part in value.split(",") if part.startswith("bridge=")), None)


def check_nics(cfg, expected, role):
    actual = {k: bridge_for(v) for k, v in cfg.items() if re.fullmatch(r"net\d+", k)}
    require(actual == expected, f"Unexpected NIC assignment for {role}")
    bypass = r"(args|hookscript|hostpci\d+|usb\d+|dev\d+|mp\d+|lxc\..*)"
    require(not any(re.fullmatch(bypass, key) for key in cfg), f"Unsafe device or hook on {role}")


def reject_pending_network():
    pending = INTERFACES.with_suffix(".new")
    require(not pending.exists() and not pending.is_symlink(),
            "Proxmox has pending network changes (/etc/network/interfaces.new)")


def atomic_write(path, data, *, mode=0o600):
    previous = path.stat() if path.exists() else None
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as file:
            if previous:
                os.fchown(file.fileno(), previous.st_uid, previous.st_gid)
                mode = stat.S_IMODE(previous.st_mode)
            os.fchmod(file.fileno(), mode)
            file.write(data)
            file.flush()
            os.fsync(file.fileno())
        os.replace(temporary, path)
        dirfd = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(dirfd)
        finally:
            os.close(dirfd)
    finally:
        Path(temporary).unlink(missing_ok=True)


def bridge_sysctls(bridge):
    return (f"net.ipv6.conf.{bridge}.disable_ipv6", f"net.ipv4.conf.{bridge}.forwarding")


def sysctl_values(bridge):
    return run("sysctl", "-n", *bridge_sysctls(bridge)).splitlines()


def isolated_bridge(bridge, *, hardened=True):
    result = run("ifquery", bridge)
    settings = dict(line.split(maxsplit=1) for line in result.splitlines() if line[:1].isspace())
    require(settings == {"bridge-ports": "none", "bridge-stp": "off", "bridge-fd": "0"}
            and f"iface {bridge} inet manual" in result.splitlines(), f"{bridge} must be unnumbered and portless")
    link, = json.loads(run("ip", "-j", "-d", "address", "show", "dev", bridge))
    require(link["linkinfo"]["info_kind"] == "bridge" and "master" not in link,
            f"Unexpected live bridge type or attachment on {bridge}")
    addresses = link["addr_info"]
    if hardened:
        require(not addresses and sysctl_values(bridge) == ["1", "0"],
                f"{bridge} host IPv6 or IPv4 forwarding is enabled, or the bridge has an address")
    else:
        require(all(addr["family"] == "inet6" and addr["scope"] == "link" for addr in addresses),
                f"Unexpected addresses on {bridge}")


def owns_host_hook():
    if not HOST_HOOK.exists():
        require(not HOST_HOOK.is_symlink(), "Unexpected symlink in the lab host hook path")
        return False
    require(not HOST_HOOK.is_symlink() and HOST_HOOK.read_bytes().startswith(
        b"#!/bin/sh\n# Panoptikon lab-owned ifupdown2 hook."),
        "The lab host hook path belongs to another configuration")
    return True


def harden_host():
    prior_hook = owns_host_hook()
    if not SAVED_SYSCTLS.exists():
        require(not prior_hook, "Original lab bridge sysctl values are missing")
        tables = json.loads(run("nft", "-j", "list", "tables"))["nftables"]
        require(not any(entry.get("table", {}).get("name") == HOST_TABLE
                        and entry["table"]["family"] == "bridge" for entry in tables),
                "The lab host-plane firewall name belongs to an existing table")
        STATE_DIR.mkdir(mode=0o700, exist_ok=True)
        saved = {bridge: sysctl_values(bridge) for bridge in (WAN, LAN)}
        atomic_write(SAVED_SYSCTLS, json.dumps(saved).encode())
    atomic_write(HOST_HOOK, (WORK / "host-plane.sh").read_bytes(), mode=0o755)
    for bridge in BRIDGES:
        if Path(f"/sys/class/net/{bridge}").exists():
            run(str(HOST_HOOK), bridge)


def remove_host_hardening():
    has_hook = owns_host_hook()
    if not SAVED_SYSCTLS.exists():
        require(not has_hook, "Original lab bridge sysctl values are missing")
        return
    saved = json.loads(SAVED_SYSCTLS.read_bytes())
    for bridge in (WAN, LAN):
        require(len(saved[bridge]) == 2 and all(value in ("0", "1") for value in saved[bridge]),
                f"Invalid saved host sysctls for {bridge}")
    if has_hook:
        HOST_HOOK.unlink()
    for bridge in (WAN, LAN):
        run("sysctl", "-qw", *(f"{key}={value}" for key, value in zip(bridge_sysctls(bridge), saved[bridge])))
    run("nft", "destroy", "table", "bridge", HOST_TABLE)
    SAVED_SYSCTLS.unlink()


def check_host_firewall():
    require(owns_host_hook(), "Persistent lab host-plane hook is missing")
    chain = run("nft", "list", "chain", "bridge", HOST_TABLE, "input")
    expected = 'meta ibrname { "vmbr20", "vmbr21", "vmbr22" } ether type'
    chain = chain.replace('counter name "host_ipv4"', "counter name host_ipv4")
    require("type filter hook input" in chain and f"{expected} ip counter name host_ipv4 drop" in chain
            and f"{expected} {{ arp, ip6 }} drop" in chain,
            "The host-plane firewall is missing the scoped IP drops")


def other_bridges():
    output = {}
    for link in json.loads(run("ip", "-j", "-d", "address", "show", "type", "bridge")):
        name = link["ifname"]
        if name == MGMT:
            continue
        addresses = sorted(
            (addr["family"], addr["local"], addr["prefixlen"])
            for addr in link["addr_info"]
        )
        members = sorted(path.name for path in Path(f"/sys/class/net/{name}/brif").iterdir())
        output[name] = (link["address"], link["mtu"], sorted(link["flags"]), addresses, members)
    return output


def edit_bridge(create):
    reject_pending_network()
    old = INTERFACES.read_bytes()
    if create and STANZA in old:
        isolated_bridge(MGMT)
        return
    if not create and STANZA not in old:
        return
    if create:
        names = run("ifquery", "--list").split()
        require(MGMT not in names and not Path(f"/sys/class/net/{MGMT}").exists(),
                f"{MGMT} already exists outside the lab")
    else:
        require(not list(Path(f"/sys/class/net/{MGMT}/brif").iterdir()), f"{MGMT} still has peers")

    run("ifquery", "--check", "-a")
    before = other_bridges()
    timestamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    backup = Path(f"/root/interfaces.bak.{timestamp}")
    with backup.open("xb") as file:
        file.write(old)
        file.flush()
        os.fsync(file.fileno())
    print(f"Network configuration backup: {backup}", file=sys.stderr, flush=True)
    data = old + STANZA if create else old.replace(STANZA, b"", 1)
    reloaded = False
    try:
        atomic_write(INTERFACES, data)
        # The newly defined bridge cannot pass a live-state check until it exists.
        run("ifquery", "--check", "-a", "-X", MGMT)
        if create:
            run("ifup", "--no-act", MGMT)
        reloaded = True
        run("ifreload", "-a")
        run("ifquery", "--check", "-a")
        if create:
            isolated_bridge(MGMT)
        else:
            require(not Path(f"/sys/class/net/{MGMT}").exists(), f"{MGMT} remains up")
        require(other_bridges() == before, "A bridge outside the change differed after reload")
    except (LabError, OSError, subprocess.SubprocessError):
        atomic_write(INTERFACES, backup.read_bytes())
        if reloaded:
            run("ifreload", "-a")
            require(other_bridges() == before, "Bridge state still differs after restoring backup")
        raise


class Lab:
    def __init__(self, ids, template, storage):
        self.ids = dict(zip(("isp", "gateway", "client", "client2", "server", "fault", "controller"), ids))
        require(len(set(ids)) == 7 and all(re.fullmatch(r"91\d\d", val) for val in ids),
                "Use seven unique VMIDs in 9100–9199")
        self.template, self.storage = template, storage
        self.live = LIVE_MARKER.is_file()

    @staticmethod
    def kind(role):
        return "qm" if role in ("isp", "gateway") else "pct"

    def exists(self, role):
        return Path(f"/etc/pve/lxc/{self.ids[role]}.conf").is_file()

    def cfg(self, role, *options):
        return config(self.kind(role), self.ids[role], *options)

    def nic_layout(self, role, mgmt=True):
        if role == "isp":
            return {"net1": WAN}
        if role == "gateway":
            layout = {"net0": WAN, "net1": LAN}
            if mgmt:
                layout["net2"] = MGMT
            return layout
        if role == "controller":
            # The live-root API listens on the Gateway LAN address only, so the
            # Controller gets a LAN leg while that profile is active.
            return {"net0": MGMT, "net1": LAN} if self.live else {"net0": MGMT}
        return {"net0": LAN}

    def ct_owned(self, role, cfg):
        require(TAG in cfg.get("tags", "").split(";") and cfg.get("description", "").removesuffix("%0A") == MANAGED_CT,
                f"Refusing to adopt {role}: container does not carry the lab ownership markers")
        check_nics(cfg, self.nic_layout(role), role)

    def fabric(self, *, adopting=False, complete=True, hardened=True):
        for bridge in (WAN, LAN):
            isolated_bridge(bridge, hardened=hardened)
        if complete:
            isolated_bridge(MGMT)
        else:
            if MGMT in run("ifquery", "--list").split():
                require(STANZA in INTERFACES.read_bytes(), f"{MGMT} belongs to another configuration")
                isolated_bridge(MGMT, hardened=hardened)
        allowed_members = {WAN: set(), LAN: set(), MGMT: set()}
        expected_taps = {}
        for role, vmid in self.ids.items():
            if role in MANAGED_CTS and not self.exists(role) and not complete:
                require(not Path(f"/etc/pve/qemu-server/{vmid}.conf").exists(), f"VMID for {role} is occupied")
                continue
            options = ("--current",) if self.kind(role) == "qm" else ()
            cfg = self.cfg(role, *options)
            expected = self.nic_layout(role, complete or "net2" in cfg)
            if role == "isp" and adopting and bridge_for(cfg.get("net0", "")) == "vmbr0":
                expected["net0"] = "vmbr0"
            check_nics(cfg, expected, role)
            check_nics(self.cfg(role), expected, role)
            if role in MANAGED_CTS:
                self.ct_owned(role, cfg)
            prefix = "tap" if self.kind(role) == "qm" else "veth"
            for nic, bridge in expected.items():
                tap = f"{prefix}{vmid}i{nic[3:]}"
                expected_taps[tap] = bridge
                if bridge in allowed_members:
                    allowed_members[bridge].add(tap)
        scope = "|".join(self.ids.values())
        for link in json.loads(run("ip", "-j", "link", "show")):
            name = link["ifname"]
            if re.fullmatch(rf"(tap|veth)(?:{scope})i\d+", name):
                require(name in expected_taps and link.get("master") == expected_taps[name],
                        "A lab guest has an unexpected live uplink")
        for bridge, peers in allowed_members.items():
            members_dir = Path(f"/sys/class/net/{bridge}/brif")
            if not members_dir.exists() and not complete:
                continue
            actual = {link.name for link in members_dir.iterdir()}
            require(actual <= peers and (not complete or actual == peers),
                    f"Unexpected live bridge membership on {bridge}")

    def guest(self, role, script, *, timeout=45):
        vmid = self.ids[role]
        if self.kind(role) == "qm":
            result = json.loads(run("qm", "guest", "exec", vmid, "--timeout", str(timeout),
                                    "--", "bash", "-ec", script, timeout=timeout + 15))
            require(result.get("exited") == 1 and not result.get("out-truncated"),
                    f"{role} guest agent did not finish")
            code, output = result.get("exitcode", 255), result.get("out-data", "")
            if code and result.get("err-data"):
                print(result["err-data"].rstrip(), file=sys.stderr)
        else:
            output = run("pct", "exec", vmid, "--", "bash", "-ec", script,
                         timeout=timeout)
            code = 0
        require(code == 0, f"{role} guest command failed (exit {code}): {script.splitlines()[0][:100]}")
        return output.strip()

    def write(self, role, target, content, mode="0644", *, append=False):
        redirect = ">>" if append else ">"
        path = shlex.quote(target)
        command = f"umask 077; cat {redirect} {path}; chmod {mode} {path}"
        kind, vmid = self.kind(role), self.ids[role]
        if kind == "pct":
            run("pct", "exec", vmid, "--", "bash", "-ec", command, data=content)
            return
        output = json.loads(run("qm", "guest", "exec", vmid, "--pass-stdin", "1", "--",
                                "bash", "-ec", command, data=content))
        require(output.get("exitcode") == 0, f"Could not write fixture file on {role}")

    def unit(self, role, name, body):
        self.write(role, f"/etc/systemd/system/panoptikon-lab-{name}", body.encode())

    def start(self, role):
        kind, vmid = self.kind(role), self.ids[role]
        if run(kind, "status", vmid).strip() != "status: running":
            run(kind, "start", vmid)
        if kind == "qm":
            for attempt in range(30):
                try:
                    self.guest(role, "true", timeout=2)
                    break
                except LabError:
                    if attempt == 29:
                        raise
                    time.sleep(2)

    def make_container(self, role):
        if self.exists(role):
            self.ct_owned(role, self.cfg(role))
            return
        if role == "controller":
            bridge, ip, memory = MGMT, "203.0.113.10/24", "512"
            dns_args = ()
        else:
            bridge = LAN
            ip = "192.0.2.10/24,gw=192.0.2.1" if role == "server" else "192.0.2.20/24"
            memory = "128"
            dns_args = ("--nameserver", "192.0.2.1", "--searchdomain", "lab.test")
        run("pct", "create", self.ids[role], self.template, "--storage", self.storage,
            "--rootfs", f"{self.storage}:2", "--hostname", f"panoptikon-lab-{role}",
            "--unprivileged", "1", "--cores", "1", "--memory", memory, "--swap", "0",
            "--net0", f"name=eth0,bridge={bridge},ip={ip},type=veth",
            *dns_args,
            "--tags", TAG, "--description", MANAGED_CT, timeout=300, diagnostics=True, umask=0o022)

    def http_service(self, role, listen):
        self.unit(role, "http.socket", f"""[Unit]
Description=Panoptikon lab HTTP probe listener
DefaultDependencies=no
Conflicts=shutdown.target
Before=shutdown.target
{"Requires=panoptikon-lab-network.service" if role == "isp" else ""}
After=network-online.target {"panoptikon-lab-network.service" if role == "isp" else ""}
Wants=network-online.target
[Socket]
ListenStream={listen}
Accept=yes
[Install]
WantedBy=multi-user.target
""")
        self.unit(role, "http@.service", f"""[Service]
ExecStart={GUEST_DIR}/guest.sh http {role}
StandardInput=socket
StandardOutput=socket
DynamicUser=yes
NoNewPrivileges=yes
""")
        self.guest(role, "systemctl daemon-reload; systemctl enable panoptikon-lab-http.socket; "
                         "systemctl restart panoptikon-lab-http.socket")

    def network_service(self, role):
        cfg = self.cfg(role, "--current")
        macs = [cfg[key].split(",", 1)[0].split("=", 1)[1] for key in self.nic_layout(role)]
        require(all(re.fullmatch(r"(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}", mac) for mac in macs),
                "VM NIC without a MAC address")
        services = " ".join(SERVICES[role])
        if role == "isp":
            # Select the optional PPPoE emulator service from the original lab.
            services += """ $(systemctl list-unit-files '*pppoe*.service' --no-legend | awk '{print $1}')"""
        self.guest(role, f"""systemctl mask --now systemd-networkd.service systemd-networkd.socket
        for unit in {services}; do
            if [[ $(systemctl show -p LoadState --value "$unit") == loaded ]]; then
                systemctl disable --now "$unit"
            fi
        done""")
        self.unit(role, "network.service", f"""[Unit]
Description=Panoptikon lab {role} network
After=network.target
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={GUEST_DIR}/guest.sh {role} {" ".join(macs)}
[Install]
WantedBy=multi-user.target
""")
        self.guest(role, "systemctl daemon-reload; systemctl enable panoptikon-lab-network.service; "
                         "systemctl restart panoptikon-lab-network.service")

    def gateway_services(self):
        leases = []
        for role, address in (("client", "192.0.2.100"), ("client2", "192.0.2.101")):
            nic = self.cfg(role)["net0"]
            match = re.search(r"(?:^|,)hwaddr=((?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2})(?:,|$)", nic)
            require(match, f"Missing DHCP client MAC for {role}")
            leases.append(f"dhcp-host={match[1]},{address}")
        config_text = """no-resolv
no-hosts
bind-interfaces
listen-address=192.0.2.1
dhcp-authoritative
dhcp-range=192.0.2.100,192.0.2.119,255.255.255.0,1h
dhcp-option=option:router,192.0.2.1
dhcp-option=option:dns-server,192.0.2.1
dhcp-leasefile=/var/lib/misc/panoptikon-lab.leases
local=/lab.test/
host-record=server.lab.test,192.0.2.10
""" + "\n".join(leases) + "\n"
        self.write("gateway", f"{GUEST_DIR}/dnsmasq.conf", config_text.encode())
        self.unit("gateway", "dnsmasq.service", f"""[Unit]
Requires=panoptikon-lab-network.service
After=panoptikon-lab-network.service
[Service]
ExecStart=/usr/sbin/dnsmasq --keep-in-foreground --conf-file={GUEST_DIR}/dnsmasq.conf
[Install]
WantedBy=multi-user.target
""")
        self.guest("gateway", f"install -d -m 0700 {GUEST_DIR}/tls; {GUEST_DIR}/guest.sh pki")
        if (WORK / "panoptikon-gw").exists():
            self.install_binary()
        self.guest("gateway", f"{GUEST_DIR}/panoptikon-gw serve --help >/dev/null")
        # Scratch mode listens only on loopback. The proxy serves the real TLS
        # connection on the dedicated management NIC without terminating TLS.
        self.unit("gateway", "api.service", f"""[Unit]
Requires=panoptikon-lab-network.service
After=panoptikon-lab-network.service
[Service]
ExecStart={GUEST_DIR}/panoptikon-gw serve --root /run/panoptikon-lab-api --listen 127.0.0.1:18443 --tls-dir %d --allow-cn panoptikon-lab-client --allow-cn panoptikon-lab-controller
DynamicUser=yes
RuntimeDirectory=panoptikon-lab-api
LoadCredential=ca.crt:{GUEST_DIR}/tls/ca.crt
LoadCredential=server.crt:{GUEST_DIR}/tls/server.crt
LoadCredential=server.key:{GUEST_DIR}/tls/server.key
NoNewPrivileges=yes
[Install]
WantedBy=multi-user.target
""")
        self.unit("gateway", "api-proxy.socket", """[Unit]
DefaultDependencies=no
Conflicts=shutdown.target
Before=shutdown.target
Requires=panoptikon-lab-network.service
After=panoptikon-lab-network.service
[Socket]
ListenStream=203.0.113.1:8443
[Install]
WantedBy=multi-user.target
""")
        self.unit("gateway", "api-proxy.service", """[Unit]
Requires=panoptikon-lab-api.service
After=panoptikon-lab-api.service
[Service]
ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:18443
DynamicUser=yes
NoNewPrivileges=yes
""")
        self.guest("gateway", "systemctl daemon-reload; systemctl enable panoptikon-lab-dnsmasq.service "
                   "panoptikon-lab-api.service panoptikon-lab-api-proxy.socket; systemctl restart "
                   "panoptikon-lab-dnsmasq.service panoptikon-lab-api.service panoptikon-lab-api-proxy.socket")

    def install_binary(self):
        binary = WORK / "panoptikon-gw"
        with binary.open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        if self.guest("gateway", f"sha256sum {GUEST_DIR}/panoptikon-gw 2>/dev/null || true").startswith(digest):
            return
        archive = WORK / "gateway.gz"
        with binary.open("rb") as source, gzip.open(archive, "wb", compresslevel=1) as compressed:
            shutil.copyfileobj(source, compressed)

        # Guest-agent stdin is bounded. Transfer chunks and check the finished
        # binary before replacing the currently installed one.
        incoming = f"{GUEST_DIR}/gateway.gz"
        new = f"{GUEST_DIR}/panoptikon-gw.new"
        self.guest("gateway", f"umask 077; : > {incoming}")
        with archive.open("rb") as file:
            while chunk := file.read(512 * 1024):
                self.write("gateway", incoming, chunk, "0600", append=True)
        self.guest("gateway", f"gzip -dc {incoming} > {new}; "
                   f"echo '{digest}  {new}' | sha256sum --check --status; chmod 0755 {new}; "
                   f"{new} serve --help >/dev/null; mv {new} {GUEST_DIR}/panoptikon-gw; "
                   f"rm {incoming}")

    def install_controller_binary(self):
        binary = WORK / "panoptikon-server"
        if not binary.exists():
            return
        with binary.open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        if self.guest("controller", f"sha256sum {GUEST_DIR}/panoptikon-server 2>/dev/null || true").startswith(digest):
            return
        new = f"{GUEST_DIR}/panoptikon-server.new"
        run("pct", "push", self.ids["controller"], str(binary), new, "--perms", "0755", timeout=120)
        self.guest("controller", f"echo '{digest}  {new}' | sha256sum --check --status; "
                   f"timeout 15 {new} --version >/dev/null; mv -f {new} {GUEST_DIR}/panoptikon-server")

    def sync_controller_tls(self):
        self.guest("controller", f"install -d -m 0700 {CONTROLLER_DIR} {CONTROLLER_DIR}/tls")
        for name, mode in (("ca.crt", "0644"), ("controller.crt", "0644"), ("controller.key", "0600")):
            content = (self.guest("gateway", f"cat {GUEST_DIR}/tls/{name}") + "\n").encode()
            self.write("controller", f"{CONTROLLER_DIR}/tls/{name}", content, mode)

    def controller_api(self, method, path, payload=None, *, headers=None):
        extra = headers or {}
        script = f"""python3 - {shlex.quote(method)} {shlex.quote(path)} {shlex.quote("" if payload is None else json.dumps(payload))} {shlex.quote(json.dumps(extra))} <<'PY'
import http.cookiejar, json, sys, urllib.error, urllib.request
method, path, raw, raw_headers = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
base = "http://127.0.0.1:8080"
password = open("{CONTROLLER_DIR}/admin.pass", encoding="utf-8").read().strip()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
def req(m, p, body=None, extra_headers=None):
    data = None if body is None else json.dumps(body).encode()
    hdrs = {{}}
    if data is not None or m in ("POST", "PUT", "PATCH", "DELETE"):
        hdrs["Content-Type"] = "application/json"
    if extra_headers:
        hdrs.update(extra_headers)
    if data is None and m in ("POST", "PUT", "PATCH"):
        data = b""
    r = urllib.request.Request(base + p, data=data, headers=hdrs, method=m)
    try:
        with opener.open(r, timeout=20) as resp:
            return resp.status, {{k.lower(): v for k, v in resp.headers.items()}}, resp.read().decode()
    except urllib.error.HTTPError as err:
        return err.code, {{k.lower(): v for k, v in err.headers.items()}}, err.read().decode(errors="replace")
code, _, text = req("GET", "/api/v1/auth/status")
if code != 200:
    sys.exit(f"auth status failed: {{code}} {{text}}")
auth_path = "/api/v1/setup" if json.loads(text).get("needs_setup") else "/api/v1/auth/login"
code, _, text = req("POST", auth_path, {{"password": password}})
if code not in (200, 201, 204):
    sys.exit(f"auth failed on {{auth_path}}: {{code}} {{text}}")
code, resp_headers, text = req(method, path, json.loads(raw) if raw else None, json.loads(raw_headers))
print(json.dumps({{"status": code, "headers": resp_headers, "body": text}}))
PY"""
        return json.loads(self.guest("controller", script, timeout=45))

    def wait_controller(self):
        for attempt in range(20):
            try:
                self.guest("controller", """python3 -c 'import urllib.request; urllib.request.urlopen("http://127.0.0.1:8080/api/v1/auth/status", timeout=2)'""", timeout=5)
                return
            except LabError:
                if attempt == 19:
                    raise
                time.sleep(1)

    def configure_controller(self):
        self.wait_controller()
        reply = self.controller_api("PATCH", "/api/v1/settings", {
            "gateway_api_url": "https://203.0.113.1:8443",
            "gateway_api_ca_cert_path": f"{CONTROLLER_DIR}/tls/ca.crt",
            "gateway_api_client_cert_path": f"{CONTROLLER_DIR}/tls/controller.crt",
            "gateway_api_client_key_path": f"{CONTROLLER_DIR}/tls/controller.key",
            "gateway_api_server_pins": "",
        })
        require(reply["status"] == 200, f"Controller settings update failed ({reply['status']}): {reply['body'][:200]}")

    def controller_services(self):
        self.guest("controller", f"install -d -m 0755 {GUEST_DIR}; install -d -m 0700 {CONTROLLER_DIR} {CONTROLLER_DIR}/tls")
        self.install_controller_binary()
        self.guest("controller", f"timeout 15 {GUEST_DIR}/panoptikon-server --version >/dev/null")
        self.sync_controller_tls()
        self.guest("controller", f"""umask 077
            if [[ ! -s {CONTROLLER_DIR}/admin.pass ]]; then
                openssl rand -hex 16 > {CONTROLLER_DIR}/admin.pass
            fi""")
        config_toml = f"""listen = "127.0.0.1:8080"
db_path = "{CONTROLLER_DIR}/panoptikon.db"

[scanner]
mdns_enabled = false
netflow_enabled = false
"""
        self.write("controller", f"{CONTROLLER_DIR}/config.toml", config_toml.encode(), "0600")
        self.unit("controller", "controller.service", f"""[Unit]
Description=Panoptikon lab Controller
After=network-online.target
Wants=network-online.target
[Service]
ExecStart={GUEST_DIR}/panoptikon-server --listen 127.0.0.1:8080 --db {CONTROLLER_DIR}/panoptikon.db --config {CONTROLLER_DIR}/config.toml
Environment=RUST_LOG=panoptikon_server=info
Restart=on-failure
RestartSec=2
NoNewPrivileges=yes
[Install]
WantedBy=multi-user.target
""")
        self.guest("controller", "systemctl daemon-reload; systemctl enable panoptikon-lab-controller.service; "
                   "systemctl restart panoptikon-lab-controller.service")
        self.configure_controller()

    def snapshot_exists(self, role, name):
        return bool(re.search(rf"(^|\s){re.escape(name)}\s",
                              run("qm", "listsnapshot", self.ids[role]), re.MULTILINE))

    def gateway_digest(self):
        output = self.guest("gateway", f"sha256sum {GUEST_DIR}/panoptikon-gw")
        digest = output.partition(" ")[0]
        require(re.fullmatch(r"[0-9a-f]{64}", digest), "Invalid Gateway binary digest")
        return digest

    def checkpoint(self, name, digest=None):
        description = f"{SNAP_DESC} before adoption" if digest is None else f"{SNAP_DESC} sha256={digest}"
        for role in ("isp", "gateway"):
            if self.snapshot_exists(role, name):
                cfg = self.cfg(role, "--snapshot", name)
                require(cfg.get("description", "").removesuffix("%0A") == description, f"Checkpoint name collision on {role}")
                if digest is not None:
                    check_nics(cfg, self.nic_layout(role), role)
        for role in ("isp", "gateway"):
            if not self.snapshot_exists(role, name):
                run("qm", "snapshot", self.ids[role], name, "--description", description, "--vmstate", "0", timeout=300)

    def save_baseline(self):
        digest = self.gateway_digest()
        revision = hashlib.sha256(digest.encode())
        for filename in ("host.py", "guest.sh", "host-plane.sh"):
            revision.update((WORK / filename).read_bytes())
        revision.update(self.guest("gateway", f"sha256sum {GUEST_DIR}/tls/ca.crt {GUEST_DIR}/dnsmasq.conf").encode())
        name = f"lab_base_{revision.hexdigest()[:16]}"
        self.checkpoint(name, digest)
        atomic_write(BASELINE, json.dumps({"name": name, "digest": digest}).encode())

    def create(self):
        require(not self.live, "The live-root profile is active; run `lab/lab live-root off` first")
        self.fabric(adopting=True, complete=False, hardened=False)
        if any(not self.exists(role) for role in MANAGED_CTS):
            require(re.fullmatch(r"[\w.-]+:vztmpl/debian-[\w.-]+\.tar\.(zst|gz|xz)", self.template)
                    and re.fullmatch(r"[\w.-]+", self.storage),
                    "Set LAB_CT_TEMPLATE to a cached Debian CT template and LAB_CT_STORAGE to snapshot-capable storage")
        cfg = self.cfg("gateway", "--current")
        self.checkpoint("lab_pre_adoption")
        isp = self.cfg("isp", "--current")
        if "net0" in isp:
            run("qm", "set", self.ids["isp"], "--delete", "net0")
        harden_host()
        self.fabric(complete=False)
        edit_bridge(True)
        if "net2" not in cfg:
            run("qm", "set", self.ids["gateway"], "--net2", f"virtio,bridge={MGMT}")
        for role in MANAGED_CTS:
            self.make_container(role)
        self.fabric(complete=False)
        for role in self.ids:
            self.start(role)
        self.fabric()
        for role in ("isp", "gateway", "server"):
            self.guest(role, f"install -d -m 0755 {GUEST_DIR}")
            self.write(role, f"{GUEST_DIR}/guest.sh", (WORK / "guest.sh").read_bytes(), "0755")
        self.network_service("isp")
        self.network_service("gateway")
        self.http_service("isp", "0.0.0.0:18080")
        self.http_service("server", "192.0.2.10:8080")
        self.gateway_services()
        self.controller_services()
        self.renew_clients()
        self.verify()
        self.save_baseline()

    def renew_clients(self):
        for role in ("client", "client2"):
            self.guest(role, """command -v dhclient >/dev/null
                pkill -x dhclient || true
                ip -4 addr flush dev eth0 scope global
                ip -4 route flush dev eth0
                rm -f /run/dhclient.panoptikon-lab.pid /var/lib/dhcp/panoptikon-lab.leases
                timeout 30 dhclient -1 -pf /run/dhclient.panoptikon-lab.pid \
                    -lf /var/lib/dhcp/panoptikon-lab.leases eth0""")

    def restore(self, name, *, quiet=False):
        if self.live:
            import live_root
            live_root.leave(self)
        self.fabric(complete=False)
        isolated_bridge(MGMT)
        check_host_firewall()
        require(BASELINE.is_file(), "Create and verify the managed baseline before restoring")
        baseline = json.loads(BASELINE.read_bytes())
        require(re.fullmatch(r"lab_base_[0-9a-f]{16}", baseline["name"])
                and re.fullmatch(r"[0-9a-f]{64}", baseline["digest"]), "Invalid baseline record")
        if name == "lab_baseline":
            name = baseline["name"]
        digest = baseline["digest"]
        for role in ("isp", "gateway"):
            cfg = self.cfg(role, "--snapshot", name)
            require(cfg.get("description", "").removesuffix("%0A") == f"{SNAP_DESC} sha256={digest}",
                    f"{role} checkpoint does not match the current baseline binary digest")
            check_nics(cfg, self.nic_layout(role), role)
            require("vmstate" not in cfg, f"{role} snapshot includes running VM state")
        for role in ("isp", "gateway"):
            run("qm", "rollback", self.ids[role], name, "--start", "0", timeout=300)
        self.fabric(complete=False)
        for role in self.ids:
            self.start(role)
        self.fabric()
        require(self.gateway_digest() == digest, "Restored Gateway binary digest does not match the baseline")
        self.sync_controller_tls()
        self.configure_controller()
        self.renew_clients()
        return self.verify(quiet=quiet)

    def teardown(self):
        require(not self.live, "The live-root profile is active; run `lab/lab live-root off` first")
        self.fabric(complete=False, hardened=False)
        owns_host_hook()
        for role in MANAGED_CTS:
            if self.exists(role):
                snapshots = run("pct", "listsnapshot", self.ids[role])
                require(all(re.search(r"\bcurrent\b", line) for line in snapshots.splitlines() if line.strip()),
                        f"{role} has a snapshot; preserving the container")
        # Disconnect all guests before restoring the pre-adoption host settings.
        for role, vmid in self.ids.items():
            kind = self.kind(role)
            if role in MANAGED_CTS and not self.exists(role):
                continue
            if run(kind, "status", vmid).strip() == "status: running":
                run(kind, "shutdown", vmid, "--timeout", "45")
                require(run(kind, "status", vmid).strip() == "status: stopped",
                        f"{role} is still running; preserving host-plane protection")
            if role in MANAGED_CTS:
                run("pct", "destroy", vmid)
        if STANZA in INTERFACES.read_bytes():
            if "net2" in self.cfg("gateway", "--current"):
                run("qm", "set", self.ids["gateway"], "--delete", "net2")
            edit_bridge(False)
        remove_host_hardening()

    def addresses(self):
        for role, addresses in (("isp", ("198.51.100.1/24",)),
                                ("gateway", ("198.51.100.2/24", "192.0.2.1/24", "203.0.113.1/24"))):
            cfg = self.cfg(role, "--current")
            for nic, address in zip(self.nic_layout(role), addresses):
                mac = cfg[nic].split(",", 1)[0].split("=", 1)[1].lower()
                links = json.loads(self.guest(role, "ip -j -4 -d address show"))
                ips = [f"{addr['local']}/{addr['prefixlen']}"
                       for link in links if link.get("address") == mac for addr in link["addr_info"]]
                require(ips == [address], f"{role} has an unexpected subnet on {nic}")
        ctrl_links = json.loads(self.guest("controller", "ip -j -4 -d address show dev eth0"))
        ctrl_ips = [f"{addr['local']}/{addr['prefixlen']}" for link in ctrl_links for addr in link["addr_info"]]
        require(ctrl_ips == ["203.0.113.10/24"], "controller has an unexpected subnet on eth0")
        require(not self.guest("controller", "ip -4 route show default; ip -6 route show default"),
                "controller has an unexpected default route")

    def curl(self, role, url, *, denied=False):
        cmd = f"curl --noproxy '*' -fsS --connect-timeout 2 --max-time 3 {shlex.quote(url)}"
        if denied:
            cmd = f"rc=0; {cmd} >/dev/null 2>&1 || rc=$?; [[ $rc == 28 ]]"
        return self.guest(role, cmd)

    @staticmethod
    def read_counter(output):
        return next(entry["counter"]["packets"] for entry in json.loads(output)["nftables"] if "counter" in entry)

    def counter(self, name):
        return self.read_counter(self.guest("gateway", f"nft -j list counter inet panoptikon_lab {name}"))

    def isolation(self):
        require(self.guest("isp", "sysctl -n net.ipv4.ip_forward net.ipv6.conf.all.forwarding") == "0\n0",
                "Emulator has IP forwarding enabled")
        require(not self.guest("isp", "ip -4 route show default; ip -6 route show default"),
                "Emulator has an external route")
        require(self.curl("isp", "http://203.0.113.250:18080") == "isp 203.0.113.250",
                "Synthetic isolation target did not answer locally")
        count = self.counter("off_lab")
        self.curl("client", "http://203.0.113.250:18080", denied=True)
        require(self.counter("off_lab") > count, "Isolation drop counter did not increase")

    def host_plane(self):
        link, = json.loads(run("ip", "-j", "link", "show", "dev", LAN))
        mac = link["address"]
        require(re.fullmatch(r"(?:[a-f0-9]{2}:){5}[a-f0-9]{2}", mac), "Invalid LAN bridge MAC")

        # Target the bridge's Ethernet address directly. A missing synthetic
        # IPv4 address or an ARP timeout cannot stand in for a host-plane drop.
        target = "192.0.2.254"
        command = ("nft", "-j", "list", "counter", "bridge", HOST_TABLE, "host_ipv4")
        before = self.read_counter(run(*command))
        self.guest("fault", f"""
            ip -4 neigh replace {target} lladdr {mac} nud permanent dev eth0
            trap 'ip -4 neigh del {target} dev eth0' EXIT
            rc=0
            ping -4 -n -c 1 -W 2 {target} >/dev/null 2>&1 || rc=$?
            [[ $rc == 1 ]]
        """)
        require(self.read_counter(run(*command)) > before, "Host IPv4 drop counter did not increase")

        # The standard Ethernet link-local address would expose host services
        # if IPv6 were enabled. Require evidence of unresolved solicitation.
        eui = bytearray.fromhex(mac.replace(":", ""))
        eui[0] ^= 2
        host_v6 = ipaddress.IPv6Address(int(ipaddress.IPv6Address("fe80::"))
                                        | int.from_bytes(eui[:3] + b"\xff\xfe" + eui[3:]))
        output = self.guest("fault", f"""
            rc=0
            ping -6 -n -c 1 -W 2 -I eth0 {host_v6} >/dev/null 2>&1 || rc=$?
            [[ $rc == 1 ]]
            ip -j -6 neigh show to {host_v6} dev eth0
        """)
        neighbor = json.loads(output)
        require(any(set(entry["state"]) & {"INCOMPLETE", "FAILED"} for entry in neighbor),
                "The bridge IPv6 neighbor solicitation was not observed unresolved")

    def dhcp_dns(self):
        addr = self.guest("client", "ip -4 -o addr show dev eth0 scope global")
        require(re.search(r"\b192\.0\.2\.(?:10\d|11\d)/24\b", addr), "Client lacks a pool address")
        mac = self.guest("client", "cat /sys/class/net/eth0/address")
        ip = addr.split()[3].split("/")[0]
        lease = self.guest("gateway", f"awk '$2 == \"{mac}\" && $3 == \"{ip}\"' /var/lib/misc/panoptikon-lab.leases")
        require(lease, "Client address is absent from DHCP lease records")
        self.guest("client", r"ip -4 route show default | grep -q '^default via 192\.0\.2\.1 dev eth0'; "
                   r"grep -Eq '^nameserver[[:space:]]+192\.0\.2\.1$' /etc/resolv.conf")
        answer = self.guest("client", "getent ahostsv4 server.lab.test | awk '{print $1}' | sort -u")
        require(answer == "192.0.2.10", "Client resolver did not return the fixture DNS address")

    def ipv4(self):
        require(self.curl("client", "http://198.51.100.1:18080") == "isp 198.51.100.2",
                "IPv4 forwarding or source NAT failed")

    def port_forward(self):
        result = self.curl("isp", "http://198.51.100.2:18080")
        require(result == "server 198.51.100.1", "WAN port did not reach the LAN server through DNAT")

    def firewall(self):
        count = self.counter("wan_drop")
        self.curl("isp", "http://198.51.100.2:18081", denied=True)
        require(self.counter("wan_drop") > count, "WAN drop counter did not increase")

    def management_api(self):
        path = "/api/v1/capabilities"
        api = f"https://203.0.113.1:8443{path}"
        suffix = uuid.uuid4().hex[:8]
        ns, host_if, peer = (f"pl{prefix}{suffix}" for prefix in ("ns", "h", "p"))
        for name in ("ca.crt", "client.crt", "client.key", "denied.crt", "denied.key"):
            (WORK / name).write_text(self.guest("gateway", f"cat {GUEST_DIR}/tls/{name}") + "\n")
        run("ip", "netns", "add", ns)
        try:
            run("ip", "link", "add", host_if, "type", "veth", "peer", "name", peer, "netns", ns)
            try:
                run("ip", "link", "set", host_if, "master", MGMT, "up")
                run("ip", "-n", ns, "link", "set", peer, "up")
                run("ip", "-n", ns, "addr", "add", "203.0.113.2/24", "dev", peer)
                curl = ("ip", "netns", "exec", ns, "curl", "--noproxy", "*", "-sS", "--tlsv1.3",
                        "--connect-timeout", "3", "--max-time", "8", "--cacert", str(WORK / "ca.crt"))
                output = run(*curl, "--fail", "--cert", str(WORK / "client.crt"),
                             "--key", str(WORK / "client.key"), api)
                reply = json.loads(output)
                require("contract_version" in reply and any(m["id"] == "gateway" for m in reply["modules"]),
                        "Management endpoint did not return Gateway capabilities")
                no_cert = subprocess.run((*curl, "--output", "/dev/null", api), capture_output=True, timeout=12,
                                         env={**os.environ, "LC_ALL": "C"})
                require(no_cert.returncode != 0 and b"alert certificate required" in no_cert.stderr.lower(),
                        "Management endpoint did not reject the missing client certificate at TLS")
                wrong_cn = run(*curl, "--cert", str(WORK / "denied.crt"), "--key", str(WORK / "denied.key"),
                               "--write-out", "\n%{http_code}", api)
                error, status = wrong_cn.rsplit("\n", 1)
                require(status == "403" and json.loads(error)["code"] == "client_not_allowed",
                        "Management endpoint did not reject the trusted certificate with the wrong CN")
            finally:
                run("ip", "link", "delete", host_if)
        finally:
            run("ip", "netns", "delete", ns)
        # The fault CT is LAN-only and has no default route.
        count = self.counter("api_drop")
        self.guest("fault", "rc=0; timeout 2 bash -c 'exec 3<>/dev/tcp/192.0.2.1/8443' "
                   "2>/dev/null || rc=$?; [[ $rc == 124 ]]")
        require(self.counter("api_drop") > count, "Management drop counter did not increase from fault")
        for role, endpoint in (("client", api), ("isp", api), ("isp", f"https://198.51.100.2:8443{path}")):
            count = self.counter("api_drop")
            self.curl(role, endpoint, denied=True)
            require(self.counter("api_drop") > count, f"Management drop counter did not increase from {role}")

    def controller_mtls(self):
        require(self.guest("controller", "systemctl is-active panoptikon-lab-controller.service") == "active",
                "Controller service is not active")
        caps = self.controller_api("GET", "/api/v1/gateway/capabilities")
        require(caps["status"] == 200, f"Controller gateway capabilities failed ({caps['status']})")
        caps_body = json.loads(caps["body"])
        require("contract_version" in caps_body and any(m["id"] == "gateway" for m in caps_body["modules"]),
                "Controller did not return live Gateway capabilities")
        status = self.controller_api("GET", "/api/v1/gateway/status")
        require(status["status"] == 200, f"Controller gateway status failed ({status['status']})")
        status_body = json.loads(status["body"])
        require(status_body.get("stale_since") is None and "version" in status_body and "server_time" in status_body,
                "Controller did not return live Gateway status")

    def topology(self):
        self.fabric()
        check_host_firewall()
        self.addresses()

    def verify(self, *, quiet=False):
        require(not self.live, "The live-root profile is active; use `lab/lab live-root verify`, "
                               "or `lab/lab reset baseline` to return to the scratch fixture")
        tests = {
            "wan_lan_mgmt_distinct": self.topology,
            "gateway_off_lab_destination_drop": self.isolation,
            "proxmox_host_plane_isolation": self.host_plane,
            "ipv4_forwarding_and_snat": self.ipv4,
            "dhcp_lease_and_dns": self.dhcp_dns,
            "wan_to_server_port_forward": self.port_forward,
            "non_forwarded_port_firewall_drop": self.firewall,
            "gateway_api_management_only": self.management_api,
            "controller_gateway_mtls": self.controller_mtls,
        }
        results = {}
        for name, execute in tests.items():
            try:
                require(not results or results["wan_lan_mgmt_distinct"] == "pass",
                        "Packet probes suppressed because the topology gate failed")
                execute()
                results[name] = "pass"
            except (LabError, ValueError, LookupError, TypeError, OSError, StopIteration, subprocess.SubprocessError) as error:
                print(f"{name}: {error}", file=sys.stderr)
                results[name] = "fail"
        if not quiet:
            print(json.dumps({"schema_version": 2, "checks": results}, indent=2), flush=True)
        require(all(result == "pass" for result in results.values()), "Packet-path smoke failed")
        return results


def main():
    isp, gateway, client, client2, server, fault, controller, template, storage, action, *args = sys.argv[1:]
    require(os.geteuid() == 0, "Run through a root SSH connection to the Proxmox lab node")
    lab = Lab((isp, gateway, client, client2, server, fault, controller), template, storage)
    with open("/run/lock/panoptikon-lab.lock", "a", encoding="utf-8") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        reject_pending_network()
        if action in ("snapshot", "restore", "reset"):
            require(len(args) == 1 and re.fullmatch(r"[a-z][a-z0-9_]{0,21}", args[0])
                    and args[0] != "pre_adoption" and not args[0].startswith("base_")
                    and (action != "snapshot" or args[0] != "baseline"), "Invalid or reserved checkpoint name")
            name = f"lab_{args[0]}"
            if action == "snapshot":
                lab.fabric()
                lab.checkpoint(name, lab.gateway_digest())
            else:
                lab.restore(name)
        elif action == "scenario" and len(args) == 1:
            sys.modules.setdefault("host", sys.modules[__name__])
            import scenarios
            scenarios.run_cli(lab, args[0])
        elif action == "live-root" and len(args) == 1:
            sys.modules.setdefault("host", sys.modules[__name__])
            import live_root
            live_root.run_cli(lab, args[0])
        elif action in ("create", "verify", "teardown") and not args:
            getattr(lab, action)()
        else:
            raise LabError("Unknown action")


if __name__ == "__main__":
    try:
        main()
    except (LabError, ValueError, OSError, subprocess.SubprocessError) as error:
        print(f"lab: {error}", file=sys.stderr)
        sys.exit(1)
