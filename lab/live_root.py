"""Live-root profile of the isolated Proxmox Gateway lab.

The scratch fixture (`lab/lab create`) keeps the packet path in fixture
units and runs the management API against a scratch root. This profile hands
the same Gateway VM to Gateway v0 itself: `panoptikon-gw apply-state` installs
a TEST-NET desired state at `/`, the rendered nftables, unbound, dnsmasq and
PPPoE units carry the packet path, and the management API runs from the
rendered `panoptikon-gw-api.service` with its `panoptikon-gw-priv.socket`
helper. The lab Controller reaches it over mTLS on the Gateway LAN address.

`live-root off` (and every restore or scenario) leaves the profile and rolls
the VMs back to the verified scratch baseline.
"""

import copy
import json
import re
import shlex
import shutil
import subprocess
import sys
import time
import uuid

import scenarios
from host import (CONTROLLER_DIR, GUEST_DIR, LAN, LIVE_MARKER, WORK, LabError,
                  atomic_write, require, run)

GW_BIN = "/usr/local/sbin/panoptikon-gw"
API_TLS_DIR = "/etc/panoptikon-gw/api"
API_URL = "https://192.0.2.1:8443"
CONTROLLER_LAN_IP = "192.0.2.30"
CONTROLLER_CN = "panoptikon-lab-controller"
LIVE_TLS = f"{CONTROLLER_DIR}/live-tls"
PRE_LIVE = f"{CONTROLLER_DIR}/pre-live"
STATE_PATH = f"{GUEST_DIR}/live-state.json"
OVERLAY_PATH = f"{GUEST_DIR}/live-overlay.json"
CHECKPOINT = "lab_live_root_pre"
# Lab-only PPPoE identity between the emulator and the Gateway. Not a secret.
PPP_USER = "panoptikon-lab"
PPP_PASSWORD = "lab-only-not-a-secret"
FIXTURE_UNITS = ("panoptikon-lab-api-proxy.socket", "panoptikon-lab-api-proxy.service",
                 "panoptikon-lab-api.service", "panoptikon-lab-dnsmasq.service")
LIVE_UNITS = ("nftables.service", "unbound.service", "dnsmasq.service", "ppp@wan.service",
              "panoptikon-gw-priv.socket", "panoptikon-gw-api.service")
SECRETS_LINE = f'"{PPP_USER}"\t*\t"{PPP_PASSWORD}"\t*\n'


# ------------------------------------------------------------------ helpers

def macs(lab, role):
    cfg = lab.cfg(role, "--current")
    found = [cfg[nic].split(",", 1)[0].split("=", 1)[1] for nic in lab.nic_layout(role)]
    require(all(re.fullmatch(r"(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}", mac) for mac in found),
            f"{role} NIC without a MAC address")
    return found


def nic_name(lab, role, mac):
    name = lab.guest(role, f"{GUEST_DIR}/guest.sh nic {shlex.quote(mac)}")
    require(re.fullmatch(r"[a-z][a-z0-9]{1,14}", name), f"Unexpected NIC name on {role}: {name!r}")
    return name


def disable_units(lab, role, units):
    lab.guest(role, f"""for unit in {shlex.join(units)}; do
        if [[ $(systemctl show -p LoadState --value "$unit") == loaded ]]; then
            systemctl disable --now "$unit" 2>/dev/null || systemctl stop "$unit"
        fi
    done""")


def wait_until(check, message, *, attempts=30, delay=1.0):
    last = None
    for _ in range(attempts):
        try:
            if check():
                return
        except (LabError, ValueError, KeyError, subprocess.SubprocessError) as error:
            last = error
        time.sleep(delay)
    raise LabError(f"{message}{f' ({last})' if last else ''}")


def live_state():
    """The scratch fixture's TEST-NET seed with a PPPoE WAN to the emulator.

    The emulator side of the lab WAN is TEST-NET-2, which the bogon filter
    drops as a forwarded source, so WAN-to-LAN port forwards could never be
    probed. The lab turns that filter off; the private-source filter stays on.
    """
    state = scenarios.seed_state()
    state["wan"]["block_bogons"] = False
    return state


def live_overlay(wan, lan):
    return {
        "schema_version": 1,
        "host": {"interfaces": {"wan_nic": wan, "lan_nic": lan}},
        "management": {"api": {
            "port": 8443,
            "controller_ips": [CONTROLLER_LAN_IP],
            "allowed_client_cns": [CONTROLLER_CN],
        }},
    }


# ------------------------------------------------------------------ PKI

def issue_pki():
    """Lab-only CA and identities, made on the Proxmox host in the bundle
    directory (removed when the command exits). The CA key never reaches a
    guest."""
    pki = WORK / "live-pki"
    if pki.exists():
        shutil.rmtree(pki)
    pki.mkdir(mode=0o700)

    def ossl(*args):
        run("openssl", *args, umask=0o077)

    ossl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-noenc", "-days", "30",
         "-subj", "/CN=panoptikon-lab-live", "-addext", "basicConstraints=critical,CA:TRUE",
         "-addext", "keyUsage=critical,keyCertSign,cRLSign",
         "-keyout", str(pki / "ca.key"), "-out", str(pki / "ca.crt"))
    identities = {
        "server": ("panoptikon-lab-gateway", "extendedKeyUsage=serverAuth\nsubjectAltName=IP:192.0.2.1\n"),
        "controller": (CONTROLLER_CN, "extendedKeyUsage=clientAuth\n"),
        "denied": ("panoptikon-lab-denied", "extendedKeyUsage=clientAuth\n"),
    }
    for name, (cn, ext) in identities.items():
        (pki / f"{name}.ext").write_text(ext + "keyUsage=critical,digitalSignature\n"
                                         "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n")
        ossl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-noenc",
             "-subj", f"/CN={cn}", "-keyout", str(pki / f"{name}.key"), "-out", str(pki / f"{name}.csr"))
        ossl("x509", "-req", "-in", str(pki / f"{name}.csr"), "-CA", str(pki / "ca.crt"),
             "-CAkey", str(pki / "ca.key"), "-CAcreateserial", "-days", "30",
             "-extfile", str(pki / f"{name}.ext"), "-out", str(pki / f"{name}.crt"))
    (pki / "ca.key").unlink()
    return pki


# ------------------------------------------------------------------ on

def isp_on(lab):
    lab.write("isp", f"{GUEST_DIR}/guest.sh", (WORK / "guest.sh").read_bytes(), "0755")
    wan = nic_name(lab, "isp", macs(lab, "isp")[0])
    # Reload the emulator ruleset with the PPPoE accept rules.
    lab.guest("isp", "systemctl restart panoptikon-lab-network.service")
    lab.write("isp", f"{GUEST_DIR}/pppoe-options", b"""# Lab PPPoE access concentrator sessions (TEST-NET only).
auth
require-chap
name panoptikon-lab-isp
mtu 1492
mru 1492
lcp-echo-interval 10
lcp-echo-failure 3
nodefaultroute
noipv6
noccp
nobsdcomp
nodeflate
""")
    lab.guest("isp", f"""touch /etc/ppp/chap-secrets; chmod 0600 /etc/ppp/chap-secrets
        grep -qxF {shlex.quote(SECRETS_LINE.rstrip())} /etc/ppp/chap-secrets || \
            printf %s {shlex.quote(SECRETS_LINE)} >> /etc/ppp/chap-secrets""")
    # Only one access concentrator may answer on the lab WAN.
    lab.guest("isp", """for unit in $(systemctl list-units --all --no-legend --plain '*pppoe*.service' | awk '{print $1}'); do
        [[ $unit == panoptikon-lab-pppoe.service ]] || systemctl disable --now "$unit" 2>/dev/null || systemctl stop "$unit"
    done""")
    lab.unit("isp", "pppoe.service", f"""[Unit]
Description=Panoptikon lab PPPoE access concentrator (live-root profile)
Requires=panoptikon-lab-network.service
After=panoptikon-lab-network.service
[Service]
ExecStart=/usr/sbin/pppoe-server -F -I {wan} -C panoptikon-lab -S panoptikon-lab -L 198.51.100.1 -R 198.51.100.2 -N 1 -O {GUEST_DIR}/pppoe-options
Restart=on-failure
RestartSec=2
[Install]
WantedBy=multi-user.target
""")
    lab.guest("isp", "command -v pppoe-server >/dev/null; systemctl daemon-reload; "
                     "systemctl enable panoptikon-lab-pppoe.service; systemctl restart panoptikon-lab-pppoe.service")


def gateway_on(lab, pki):
    wan_mac, lan_mac, mgmt_mac = macs(lab, "gateway")
    lab.write("gateway", f"{GUEST_DIR}/guest.sh", (WORK / "guest.sh").read_bytes(), "0755")
    wan, lan = nic_name(lab, "gateway", wan_mac), nic_name(lab, "gateway", lan_mac)
    if (WORK / "panoptikon-gw").exists():
        lab.install_binary()
    lab.guest("gateway", f"command -v unbound dnsmasq pppd nft >/dev/null; "
                         f"install -m 0755 {GUEST_DIR}/panoptikon-gw {GW_BIN}; {GW_BIN} serve --help >/dev/null")

    # The scratch API and fixture DHCP/DNS give way to the rendered units.
    disable_units(lab, "gateway", FIXTURE_UNITS)
    lab.unit("gateway", "network.service", f"""[Unit]
Description=Panoptikon lab gateway network (live-root profile)
After=network.target
Before=ppp@wan.service unbound.service dnsmasq.service panoptikon-gw-api.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={GUEST_DIR}/guest.sh gateway-live {wan_mac} {lan_mac} {mgmt_mac}
[Install]
WantedBy=multi-user.target
""")
    lab.guest("gateway", "systemctl daemon-reload; systemctl enable panoptikon-lab-network.service; "
                         "systemctl restart panoptikon-lab-network.service")

    # A generation store written before generation manifests existed cannot
    # be a rollback target ("fresh deploy only"). Move such a store and its
    # links aside; the snapshot rollback of `live-root off` restores them.
    print(lab.guest("gateway", f"""active=$(readlink -f /etc/panoptikon-gw/active || true)
        if [[ -n $active && -d $active && ! -e $active/.manifest.json ]]; then
            dest={GUEST_DIR}/pre-live/legacy-store
            install -d -m 0700 "$dest"
            find /etc -lname '*panoptikon-gw/active*' > "$dest/links.txt"
            xargs -r -d '\\n' rm -f < "$dest/links.txt"
            mv /etc/panoptikon-gw "$dest/etc-panoptikon-gw"
            mv /var/lib/panoptikon-gw "$dest/var-lib-panoptikon-gw"
            systemctl daemon-reload
            echo "legacy generation store moved aside: $(wc -l < "$dest/links.txt") links"
        fi"""), file=sys.stderr)

    # Lab PPPoE credentials. `apply` never installs secret templates.
    lab.guest("gateway", "install -d -m 0755 /etc/ppp/panoptikon; "
                         "rm -f /etc/ppp/panoptikon/wan-user /etc/ppp/chap-secrets /etc/ppp/pap-secrets")
    lab.write("gateway", "/etc/ppp/panoptikon/wan-user", f'user "{PPP_USER}"\n'.encode(), "0600")
    for name in ("chap-secrets", "pap-secrets"):
        lab.write("gateway", f"/etc/ppp/{name}", SECRETS_LINE.encode(), "0600")

    # Server identity first: the API unit starts after the bootstrap apply.
    lab.guest("gateway", f"install -d -m 0755 {API_TLS_DIR}")
    for name, mode in (("ca.crt", "0644"), ("server.crt", "0644"), ("server.key", "0600")):
        lab.write("gateway", f"{API_TLS_DIR}/{name}", (pki / name).read_bytes(), mode)

    lab.write("gateway", STATE_PATH, json.dumps(live_state(), indent=2).encode())
    lab.write("gateway", OVERLAY_PATH, json.dumps(live_overlay(wan, lan), indent=2).encode())
    # The VM was provisioned before the generation store owned these files;
    # apply refuses unmanaged paths (fresh deploy only). The snapshot rollback
    # of `live-root off` brings them back.
    lab.guest("gateway", f"""install -d -m 0700 {GUEST_DIR}/pre-live
        for f in /etc/hostname /etc/hosts; do
            if [[ -f $f && ! -L $f ]]; then mv -f "$f" "{GUEST_DIR}/pre-live/${{f##*/}}"; fi
        done""")
    applied = lab.guest("gateway", f"""out=$({GW_BIN} apply-state --state {STATE_PATH} --overlay {OVERLAY_PATH} \\
        --confirm-timeout 180 2>&1) || {{ printf '%s\\n' "$out" >&2; exit 1; }}
        printf '%s\\n' "$out" """, timeout=170)
    print(applied, file=sys.stderr)
    # Confirm only a bootstrap that brought the packet path up.
    wait_until(lambda: "198.51.100.2" in lab.guest("gateway", "ip -4 -o addr show dev ppp0 2>/dev/null || true"),
               "PPPoE WAN did not come up after the bootstrap apply", attempts=45)
    lab.guest("gateway", f"{GW_BIN} confirm 2>&1")

    lab.guest("gateway", f"""getent group panoptikon-gw-api >/dev/null
        chgrp panoptikon-gw-api {API_TLS_DIR} {API_TLS_DIR}/server.key
        chmod 0750 {API_TLS_DIR}; chmod 0640 {API_TLS_DIR}/server.key
        systemctl daemon-reload
        # `apply` starts units but enablement is a deploy step (as gw-deploy
        # does): enable what the active generation lists, or the Gateway boots
        # without DNS, DHCP, firewall or WAN.
        python3 -c 'import json; print("\\n".join(json.load(open("/etc/panoptikon-gw/active/.units_to_enable.json"))))' \
            | xargs -r systemctl enable --quiet
        systemctl restart panoptikon-gw-priv.socket panoptikon-gw-api.service""")
    return {"wan_nic": wan, "lan_nic": lan, "bootstrap": applied}


def controller_on(lab, pki):
    vmid = lab.ids["controller"]
    lab.guest("controller", f"""if [[ ! -d {PRE_LIVE} ]]; then
        install -d -m 0700 {PRE_LIVE}.new
        systemctl stop panoptikon-lab-controller.service
        cp -a {CONTROLLER_DIR}/panoptikon.db {PRE_LIVE}.new/
        cp -a {GUEST_DIR}/panoptikon-server {PRE_LIVE}.new/
        mv {PRE_LIVE}.new {PRE_LIVE}
        systemctl start panoptikon-lab-controller.service
    fi""")
    lab.install_controller_binary()
    lab.guest("controller", "systemctl restart panoptikon-lab-controller.service")
    if "net1" not in lab.cfg("controller"):
        run("pct", "set", vmid, "--net1", f"name=eth1,bridge={LAN},ip={CONTROLLER_LAN_IP}/24,type=veth")
    lab.guest("controller", f"install -d -m 0700 {LIVE_TLS}")
    for name, mode in (("ca.crt", "0644"), ("controller.crt", "0644"), ("controller.key", "0600")):
        lab.write("controller", f"{LIVE_TLS}/{name}", (pki / name).read_bytes(), mode)
    # Trusted-CA identity with a CN the Gateway does not allow (negative check).
    for name in ("denied.crt", "denied.key"):
        lab.write("controller", f"{LIVE_TLS}/probe-{name}", (pki / name).read_bytes(), "0600")
    lab.wait_controller()
    reply = lab.controller_api("PATCH", "/api/v1/settings", {
        "gateway_api_url": API_URL,
        "gateway_api_ca_cert_path": f"{LIVE_TLS}/ca.crt",
        "gateway_api_client_cert_path": f"{LIVE_TLS}/controller.crt",
        "gateway_api_client_key_path": f"{LIVE_TLS}/controller.key",
        "gateway_api_server_pins": "",
    })
    require(reply["status"] == 200, f"Controller settings update failed ({reply['status']}): {reply['body'][:200]}")


def on(lab):
    # Start from the verified scratch baseline (a restore also leaves an
    # earlier or half-finished live profile); keep a named checkpoint of it.
    lab.restore("lab_baseline", quiet=True)
    lab.checkpoint(CHECKPOINT, lab.gateway_digest())
    atomic_write(LIVE_MARKER, json.dumps({"since": time.time()}).encode())
    lab.live = True
    pki = issue_pki()
    # The marker stays on failure on purpose: `live-root off` (or any reset)
    # then undoes whatever part of the profile was already installed.
    try:
        try:
            isp_on(lab)
            gateway = gateway_on(lab, pki)
            controller_on(lab, pki)
        finally:
            shutil.rmtree(pki, ignore_errors=True)
        lab.renew_clients()
        results = verify(lab, quiet=True)
    except Exception as error:  # any failure leaves a partial profile
        raise LabError(f"{error}. The live-root profile is partly installed: "
                       "run `lab/lab live-root off` to return to the scratch baseline") from error
    print(json.dumps({"schema_version": 1, "profile": "live-root", "gateway": {
        k: v for k, v in gateway.items() if k != "bootstrap"}, "checks": results}, indent=2), flush=True)


# ------------------------------------------------------------------ off

def leave(lab):
    """Undo what the VM rollback does not cover (the Controller CT)."""
    vmid = lab.ids["controller"]
    if "net1" in lab.cfg("controller"):
        run("pct", "set", vmid, "--delete", "net1")
    lab.guest("controller", f"""if [[ -d {PRE_LIVE} ]]; then
        systemctl stop panoptikon-lab-controller.service
        rm -f {CONTROLLER_DIR}/panoptikon.db-wal {CONTROLLER_DIR}/panoptikon.db-shm
        cp -a {PRE_LIVE}/panoptikon.db {CONTROLLER_DIR}/panoptikon.db
        cp -a {PRE_LIVE}/panoptikon-server {GUEST_DIR}/panoptikon-server
        rm -f {PRE_LIVE}/panoptikon.db {PRE_LIVE}/panoptikon-server
        rmdir {PRE_LIVE}
        systemctl start panoptikon-lab-controller.service
    fi
    rm -f {LIVE_TLS}/ca.crt {LIVE_TLS}/controller.crt {LIVE_TLS}/controller.key \
        {LIVE_TLS}/probe-denied.crt {LIVE_TLS}/probe-denied.key
    rmdir {LIVE_TLS} 2>/dev/null || true""")
    LIVE_MARKER.unlink(missing_ok=True)
    lab.live = False


# ------------------------------------------------------------------ verify

def gw(lab, script, **kwargs):
    return lab.guest("gateway", script, **kwargs)


def check_units(lab):
    states = gw(lab, f"for u in {shlex.join(LIVE_UNITS)}; do systemctl is-active \"$u\" || true; done").split()
    require(states == ["active"] * len(LIVE_UNITS), f"Live units not active: {dict(zip(LIVE_UNITS, states))}")
    fixture = gw(lab, f"for u in {shlex.join(FIXTURE_UNITS)}; do systemctl is-active \"$u\" || true; done").split()
    require("active" not in fixture, "A scratch fixture unit is still active")
    disabled = gw(lab, "python3 -c 'import json; print(\" \".join(json.load(open(\"/etc/panoptikon-gw/active/.units_to_enable.json\"))))' "
                       "| xargs -n1 | while read -r u; do [[ $(systemctl is-enabled \"$u\") == enabled ]] || echo \"$u\"; done")
    require(not disabled, f"Units of the active generation are not enabled (lost on reboot): {disabled.split()}")
    exec_start = gw(lab, "systemctl show -p ExecStart --value panoptikon-gw-api.service")
    require("--root" not in exec_start and "--priv-socket /run/panoptikon-gw/priv.sock" in exec_start,
            "The API does not run against the live root with the privileged helper")
    user = gw(lab, "ps -o user= -p $(systemctl show -p MainPID --value panoptikon-gw-api.service)")
    require(user == "panoptikon-gw-api", f"API runs as {user!r}")
    listeners = gw(lab, "ss -Htln 'sport = :8443' | awk '{print $4}'").split()
    require(listeners == ["192.0.2.1:8443"], f"API listeners: {listeners}")
    active = gw(lab, "readlink /etc/panoptikon-gw/active")
    state = json.loads(gw(lab, "cat /var/lib/panoptikon-gw/state.json"))
    require("pending" not in state and active.endswith(f"/gen/{state['confirmed']}"),
            f"Gateway generation is not confirmed: {state}")


def check_wan(lab):
    addr = gw(lab, "ip -4 -o addr show dev ppp0")
    require("198.51.100.2 peer 198.51.100.1" in addr, f"PPPoE WAN address: {addr}")
    require(gw(lab, "ip -4 route show default").startswith("default dev ppp0"), "Default route is not the PPPoE link")


def check_dhcp_dns(lab):
    for role in ("client", "client2"):
        addr = lab.guest(role, "ip -4 -o addr show dev eth0 scope global")
        require(re.search(r"\b192\.0\.2\.\d+/24\b", addr), f"{role} lacks a LAN address")
        lab.guest(role, r"ip -4 route show default | grep -q '^default via 192\.0\.2\.1 dev eth0'; "
                        r"grep -Eq '^nameserver[[:space:]]+192\.0\.2\.1$' /etc/resolv.conf")
    require(resolve(lab, "server.lab.test") == "192.0.2.10", "Client resolver did not return the seed host override")


def check_forwarding(lab):
    require(lab.curl("client", "http://198.51.100.1:18080") == "isp 198.51.100.2",
            "LAN-to-WAN forwarding or source NAT over PPPoE failed")
    require(lab.curl("isp", "http://198.51.100.2:18080") == "server 198.51.100.1",
            "WAN port did not reach the LAN server through the rendered DNAT")
    lab.curl("isp", "http://198.51.100.2:18081", denied=True)


def check_api_filter(lab):
    # Only the Controller's LAN address may open the API port.
    lab.guest("fault", "rc=0; timeout 3 bash -c 'exec 3<>/dev/tcp/192.0.2.1/8443' 2>/dev/null || rc=$?; [[ $rc == 124 ]]")
    lab.curl("isp", "https://198.51.100.2:8443/api/v1/capabilities", denied=True)
    # From the allowed address: trusted CA with the wrong CN gets HTTP 403,
    # no client certificate fails the TLS handshake.
    probe = f"""python3 - <<'PY'
import http.client, ssl
def get(cert):
    ctx = ssl.create_default_context(cafile="{LIVE_TLS}/ca.crt")
    if cert:
        ctx.load_cert_chain("{LIVE_TLS}/probe-denied.crt", "{LIVE_TLS}/probe-denied.key")
    conn = http.client.HTTPSConnection("192.0.2.1", 8443, context=ctx, timeout=8)
    try:
        conn.request("GET", "/api/v1/capabilities")
        return str(conn.getresponse().status)
    except (ssl.SSLError, OSError) as error:
        return "tls-refused:" + type(error).__name__
print(get(True), get(False))
PY"""
    wrong_cn, no_cert = lab.guest("controller", probe).split()
    require(wrong_cn == "403", f"Wrong-CN client got {wrong_cn}")
    require(no_cert.startswith("tls-refused"), f"Client without a certificate got {no_cert}")


def verify(lab, *, quiet=False):
    require(lab.live, "The live-root profile is not active; run `lab/lab live-root on`")
    tests = {
        "live_units_and_generation": lambda: check_units(lab),
        "pppoe_wan": lambda: check_wan(lab),
        "dhcp_lease_and_dns": lambda: check_dhcp_dns(lab),
        "forwarding_snat_dnat_drop": lambda: check_forwarding(lab),
        "api_source_and_cn_filter": lambda: check_api_filter(lab),
        "controller_gateway_mtls": lab.controller_mtls,
    }
    results = {}
    for name, execute in tests.items():
        try:
            execute()
            results[name] = "pass"
        except (LabError, ValueError, LookupError, TypeError, OSError, subprocess.SubprocessError) as error:
            print(f"{name}: {error}", file=sys.stderr)
            results[name] = "fail"
    if not quiet:
        print(json.dumps({"schema_version": 1, "profile": "live-root", "checks": results}, indent=2), flush=True)
    require(all(r == "pass" for r in results.values()), "Live-root checks failed")
    return results


# ------------------------------------------------------------------ exercise

def resolve(lab, name, role="client"):
    out = lab.guest(role, f"getent ahostsv4 {shlex.quote(name)} | awk '{{print $1}}' | sort -u || true")
    return out.strip()


def nft_ruleset(lab):
    return gw(lab, "nft list ruleset")


def plan(lab, mutate):
    """GET desired-state → mutate → dry-run through the Controller, as the UI's Check does."""
    cur = lab.controller_api("GET", "/api/v1/gateway/desired-state")
    require(cur["status"] == 200, f"GET desired-state failed ({cur['status']})")
    etag = cur["headers"]["etag"]
    gen_before = int(cur["headers"]["x-panoptikon-generation"])
    candidate = copy.deepcopy(json.loads(cur["body"]))
    mutate(candidate)
    dry = lab.controller_api("POST", "/api/v1/gateway/dry-run", candidate, headers={"If-Match": etag})
    require(dry["status"] == 200, f"dry-run failed ({dry['status']}): {dry['body'][:300]}")
    dry_body = json.loads(dry["body"])
    require(dry_body.get("valid") is True, f"dry-run invalid: {dry_body.get('errors')}")
    return etag, gen_before, candidate, dry_body


def submit_change(lab, etag, candidate, dry_body, timeout, key):
    return lab.controller_api("POST", "/api/v1/gateway/changes", {
        "operation": "apply_desired_state", "state": candidate,
        "plan_digest": dry_body["plan_digest"], "confirm_timeout_seconds": timeout,
    }, headers={"If-Match": etag, "Idempotency-Key": key})


def change(lab, tag, mutate, *, timeout=120, confirm=True):
    """GET desired-state → dry-run → POST /changes through the Controller, as the UI does."""
    etag, gen_before, candidate, dry_body = plan(lab, mutate)
    submit = submit_change(lab, etag, candidate, dry_body, timeout, f"live-{tag}-{uuid.uuid4().hex[:12]}")
    require(submit["status"] == 202, f"POST changes failed ({submit['status']}): {submit['body'][:300]}")
    body = json.loads(submit["body"])
    change_id, gen = body["id"], int(body["generation"])

    def pending():
        reply = lab.controller_api("GET", f"/api/v1/gateway/changes/{change_id}")
        return json.loads(reply["body"]).get("status") == "pending"
    wait_until(pending, f"change {change_id} did not reach pending", attempts=40, delay=0.5)
    result = {"change_id": change_id, "gen_before": gen_before, "generation": gen,
              "files_changed": dry_body.get("files_changed")}
    if confirm:
        reply = lab.controller_api("POST", f"/api/v1/gateway/changes/{change_id}/confirm",
                                   headers={"Idempotency-Key": f"live-confirm-{uuid.uuid4().hex[:12]}"})
        require(reply["status"] == 200 and json.loads(reply["body"]).get("status") == "confirmed",
                f"confirm failed ({reply['status']}): {reply['body'][:200]}")
        result["status"] = "confirmed"
    return result


def renew(lab, role):
    lab.guest(role, """pkill -x dhclient || true
        ip -4 addr flush dev eth0 scope global
        timeout 30 dhclient -1 -pf /run/dhclient.panoptikon-lab.pid -lf /var/lib/dhcp/panoptikon-lab.leases eth0""")
    return lab.guest(role, "ip -4 -o addr show dev eth0 scope global | awk '{print $4}'")


def exercise(lab):
    """Data-plane proof of Controller changes on the real daemons."""
    require(lab.live, "The live-root profile is not active; run `lab/lab live-root on`")
    evidence = {}
    tag = uuid.uuid4().hex[:6]
    mac = lab.guest("client2", "cat /sys/class/net/eth0/address")
    ip, name = "192.0.2.60", f"live-{tag}"

    def add_reservation(s):
        s["dhcp"]["reservations"].append({"mac": mac, "ip": ip, "hostname": name,
                                          "description": "live-root exercise"})
    evidence["reservation"] = change(lab, "dhcp", add_reservation)
    evidence["reservation"]["dnsmasq_hosts"] = gw(lab, "{ cat /etc/dnsmasq.d/*.conf /etc/panoptikon-gw/dhcp-hosts 2>/dev/null || true; } "
                                                           f"| grep -i {shlex.quote(mac)}")
    evidence["reservation"]["client2_after_renew"] = renew(lab, "client2")
    require(evidence["reservation"]["client2_after_renew"] == f"{ip}/24", "Client did not receive the reservation")

    host = f"c2-{tag}"

    def add_host(s):
        s["dns"]["host_overrides"].append({"host": host, "domain": "lab.test", "ips": [ip],
                                           "description": "live-root exercise", "aliases": []})
    evidence["dns_host"] = change(lab, "dns", add_host)
    evidence["dns_host"]["client_resolves"] = resolve(lab, f"{host}.lab.test")
    require(evidence["dns_host"]["client_resolves"] == ip, "Client did not resolve the new host override")

    port = 18090

    def add_forward(s):
        s["nat"]["port_forwards"].append({"protocol": "tcp", "external_port": port, "target": "192.0.2.10",
                                          "target_port": 8080, "description": f"live-root exercise {tag}",
                                          "filter": "associated_rule"})
    evidence["port_forward_add"] = change(lab, "nat-add", add_forward)
    rule = f"tcp dport {port} dnat to 192.0.2.10:8080"
    require(rule in nft_ruleset(lab), "DNAT rule missing from the live nft ruleset")
    evidence["port_forward_add"]["nft"] = [line.strip() for line in nft_ruleset(lab).splitlines() if f"dport {port}" in line]
    evidence["port_forward_add"]["wan_probe"] = lab.curl("isp", f"http://198.51.100.2:{port}")
    require(evidence["port_forward_add"]["wan_probe"] == "server 198.51.100.1", "New forward did not reach the server")

    def del_forward(s):
        s["nat"]["port_forwards"] = [f for f in s["nat"]["port_forwards"] if f["external_port"] != port]
    evidence["port_forward_delete"] = change(lab, "nat-del", del_forward)
    require(f"dport {port}" not in nft_ruleset(lab), "DNAT rule still in the live nft ruleset after delete")
    lab.curl("isp", f"http://198.51.100.2:{port}", denied=True)
    evidence["port_forward_delete"]["nft_has_rule"] = False

    rb_host, rb_ip, window = f"rb-{tag}", "192.0.2.61", 30

    def add_unconfirmed(s):
        s["dns"]["host_overrides"].append({"host": rb_host, "domain": "lab.test", "ips": [rb_ip],
                                           "description": "unconfirmed", "aliases": []})
    pending = change(lab, "rollback", add_unconfirmed, timeout=window, confirm=False)
    pending["resolves_while_pending"] = resolve(lab, f"{rb_host}.lab.test")
    require(pending["resolves_while_pending"] == rb_ip, "Pending change did not reach unbound")
    time.sleep(window)

    def change_status():
        reply = lab.controller_api("GET", f"/api/v1/gateway/changes/{pending['change_id']}")
        pending["status_after_deadline"] = json.loads(reply["body"]).get("status")
        return pending["status_after_deadline"] not in ("pending", "applying")
    wait_until(change_status, "Unconfirmed change was not decided after its deadline", attempts=30)
    require(pending["status_after_deadline"] == "rolled_back", f"Change is {pending['status_after_deadline']}")
    wait_until(lambda: resolve(lab, f"{rb_host}.lab.test") == "", "Rolled-back name still resolves", attempts=10)
    pending["resolves_after_deadline"] = ""
    state = json.loads(gw(lab, "cat /var/lib/panoptikon-gw/state.json"))
    require(state.get("confirmed") == pending["gen_before"] and "pending" not in state,
            f"Gateway state after rollback: {state}")
    pending["state_after"] = state
    evidence["unconfirmed_rollback"] = pending
    check_forwarding(lab)
    print(json.dumps({"schema_version": 1, "profile": "live-root", "exercise": evidence}, indent=2), flush=True)


# ------------------------------------------------------------------ kill-helper

# Children of the root helper (`panoptikon-gw _priv`, one systemd instance per
# request) that mark a phase of a submitted apply. The helper is killed with
# SIGKILL as soon as one of them is seen; systemd then kills the rest of the
# instance's cgroup (the child included).
KILL_PHASES = {
    # The pending generation is recorded; the rollback guards (deadline timer,
    # watcher) are being started; nothing is switched yet.
    "arm": r"^systemd-run --unit=panoptikon-gw-apply-",
    # The candidate generation is switched in and the daemons reload.
    "activate": r"(unbound-control|dhcp-names (rebuild|settle)|systemctl (reload|restart|try-restart|reload-or-restart) )",
}
KILLER = f"{GUEST_DIR}/helper-kill.py"
KILLER_OUT = "/run/panoptikon-lab-helper-kill.json"
KILLER_SOURCE = r'''import json, os, re, signal, sys, time
pattern, out, helper = re.compile(sys.argv[1]), sys.argv[2], sys.argv[3]
def cmdline(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return f.read().rstrip(b"\0").replace(b"\0", b" ").decode(errors="replace")
    except OSError:
        return ""
def children(pid):
    found = []
    try:
        for task in os.listdir(f"/proc/{pid}/task"):
            with open(f"/proc/{pid}/task/{task}/children") as f:
                found += f.read().split()
    except OSError:
        pass
    return found
end, result = time.monotonic() + 90, {"killed": False}
while time.monotonic() < end and not result["killed"]:
    for pid in filter(str.isdigit, os.listdir("/proc")):
        if cmdline(pid) != helper:
            continue
        for child in children(pid):
            args = cmdline(child)
            if pattern.search(args):
                try:
                    cgroup = open(f"/proc/{pid}/cgroup").read().strip().rsplit("/", 1)[-1]
                except OSError:
                    cgroup = ""
                os.kill(int(pid), signal.SIGKILL)
                result = {"killed": True, "helper_pid": int(pid), "unit": cgroup,
                          "child": args[:200], "at": time.time()}
                break
        if result["killed"]:
            break
    time.sleep(0.002)
with open(out + ".tmp", "w") as f:
    json.dump(result, f)
os.replace(out + ".tmp", out)
'''


def engine_state(lab):
    return json.loads(gw(lab, "cat /var/lib/panoptikon-gw/state.json"))


class KillMissed(LabError):
    """The arm-phase kill landed after the guards existed (a race with PID 1)."""


def uptime(lab):
    return float(gw(lab, "cut -d' ' -f1 /proc/uptime"))


def guard_units(lab, generation):
    out = gw(lab, "systemctl list-units --all --plain --no-legend 'panoptikon-gw-apply-*' | awk '{print $1}'")
    return [u for u in out.split() if f"-{generation}-" in u]


def json_or_empty(text):
    try:
        return json.loads(text)
    except ValueError:
        return {}


def kill_helper_phase(lab, phase, window=30):
    """Submit a change through the Controller and SIGKILL the root helper in PHASE.

    Nobody confirms: the client never got its answer.

    activate: the generation is switched in and the guards exist. They must
    roll it back by themselves at the deadline, with no later write, and the
    change record must end `rolled_back`.

    arm: the helper dies while it starts the guards. When it dies before any
    guard exists (the case this phase is for), the engine's generation is
    pending, `active` still names the previous generation, and there is no
    guard unit and no store record. A write inside the grace must be refused
    as `transaction_pending`; the record must still be pending after the
    grace (nothing decides it by itself); the first write after the grace
    must succeed (it rolls the stale record back first).
    """
    tag = uuid.uuid4().hex[:6]
    name, ip = f"kh-{phase}-{tag}", "192.0.2.62"
    before = engine_state(lab)
    require("pending" not in before, f"Gateway is not idle before the {phase} kill: {before}")

    def add_host(s):
        s["dns"]["host_overrides"].append({"host": name, "domain": "lab.test", "ips": [ip],
                                           "description": f"helper kill during {phase}", "aliases": []})
    etag, gen_before, candidate, dry_body = plan(lab, add_host)
    gw(lab, f"rm -f {KILLER_OUT}; systemd-run --unit=panoptikon-lab-helper-kill --collect --quiet "
            f"python3 {KILLER} {shlex.quote(KILL_PHASES[phase])} {KILLER_OUT} '{GW_BIN} _priv'")
    key = f"live-kill-{phase}-{tag}"
    started = time.monotonic()
    first = submit_change(lab, etag, candidate, dry_body, window, key)
    wait_until(lambda: gw(lab, f"test -s {KILLER_OUT} && echo y || true") == "y",
               "helper killer did not finish", attempts=100, delay=1.0)
    killed = json.loads(gw(lab, f"cat {KILLER_OUT}"))
    require(killed.get("killed"), f"The helper was never seen in phase {phase}: {killed}")
    engine = engine_state(lab)
    pending = engine.get("pending")
    guards = guard_units(lab, pending) if pending else []
    store_record = gw(lab, "test -e /var/lib/panoptikon-gw/store/pending.json && echo y || true") == "y"
    active = gw(lab, "readlink /etc/panoptikon-gw/active")
    result = {"phase": phase, "killed": killed, "gen_before": gen_before,
              "submit": {"status": first["status"], "body": first["body"][:300]},
              "after_kill": {"engine": engine, "guards": guards, "store_record": store_record, "active": active}}
    # The Controller retries with the same idempotency key, as the UI does
    # after a lost answer: it must report the same outcome, never apply twice.
    replay = submit_change(lab, etag, candidate, dry_body, window, key)
    result["replay"] = {"status": replay["status"], "body": replay["body"][:300]}
    first_body, replay_body = json_or_empty(first["body"]), json_or_empty(replay["body"])
    if first["status"] == 202:
        require(replay["status"] == 202 and replay_body.get("id") == first_body.get("id"),
                f"Replay is not the same change: {first['status']} {first_body.get('id')} / "
                f"{replay['status']} {replay_body.get('id')}")
    change_id = replay_body.get("id") or first_body.get("id")
    unguarded = bool(pending) and not guards and not store_record and active.endswith(f"/gen/{gen_before}")
    if first["status"] != 202:
        if unguarded:
            # Nothing recorded the transaction: the retry reports the failure.
            require(replay["status"] == 502 and "apply_failed" in replay["body"],
                    f"Replay of an unrecorded change: {replay['status']} {replay['body'][:200]}")
        else:
            # The transaction was recorded before the kill: the retry returns
            # that same change instead of applying again, or the failure.
            require((replay["status"] == 202 and change_id and pending) or replay["status"] == 502,
                    f"Replay after a lost answer: {first['status']} then {replay['status']} {replay['body'][:200]}")
    result["unguarded_orphan"] = unguarded
    if phase == "arm" and not unguarded:
        # Clean up this attempt by itself (guards exist), then let the caller retry.
        wait_until(lambda: "pending" not in engine_state(lab), "Guarded arm-phase change was not decided",
                   attempts=window + 120, delay=1.0)
        raise KillMissed(f"kill landed after the guards existed: {guards or 'store record'}")
    if phase == "activate":
        require(pending and (guards or store_record), f"Activate-phase kill without guards: {result['after_kill']}")
        # Autonomous: no write until it is decided.
        wait_until(lambda: "pending" not in engine_state(lab),
                   "Guards did not decide the change by themselves", attempts=window + 90, delay=1.0)
        state = engine_state(lab)
        require(state.get("confirmed") == gen_before, f"Gateway did not return to generation {gen_before}: {state}")
        result["decided_by_guards_after_s"] = round(time.monotonic() - started, 1)
        if change_id:
            reply = lab.controller_api("GET", f"/api/v1/gateway/changes/{change_id}")
            result["change_record"] = json_or_empty(reply["body"]).get("status")
            require(result["change_record"] == "rolled_back", f"Change record: {reply['status']} {reply['body'][:200]}")
    else:
        # Inside the grace the stale record still blocks writes.
        def blocked_probe(s):
            s["dns"]["host_overrides"].append({"host": f"kh-probe-{tag}", "domain": "lab.test", "ips": [ip],
                                               "description": "write inside the grace", "aliases": []})
        p_etag, _, p_candidate, p_dry = plan(lab, blocked_probe)
        probe = submit_change(lab, p_etag, p_candidate, p_dry, window, f"live-kill-probe-{tag}")
        require(uptime(lab) < engine["deadline"] + 60, "The grace ended before the probe write")
        require(probe["status"] == 409 and "transaction_pending" in probe["body"],
                f"Write inside the grace: {probe['status']} {probe['body'][:200]}")
        result["write_inside_grace"] = {"status": probe["status"], "code": "transaction_pending"}
        wait_until(lambda: uptime(lab) >= engine["deadline"] + 61, "grace did not pass",
                   attempts=window + 120, delay=1.0)
        still = engine_state(lab)
        require(still.get("pending") == pending, f"Something else decided the orphan: {still}")
        require(gw(lab, "readlink /etc/panoptikon-gw/active").endswith(f"/gen/{gen_before}"),
                "The orphan reached the active link")
        result["pending_after_grace"] = still
    require(resolve(lab, f"{name}.lab.test") == "", "The killed change is live in unbound")
    failed = gw(lab, "systemctl list-units --failed --plain --no-legend 'panoptikon-gw*' | awk '{print $1}'")
    require(not failed, f"Failed units left behind: {failed.split()}")
    status = lab.controller_api("GET", "/api/v1/gateway/status")
    require(status["status"] == 200, f"Controller cannot read the Gateway after the kill ({status['status']})")
    # The next change applies and confirms (for arm: the first write after the grace).
    follow = f"kh-next-{phase}-{tag}"

    def add_follow(s):
        s["dns"]["host_overrides"].append({"host": follow, "domain": "lab.test", "ips": [ip],
                                           "description": "after helper kill", "aliases": []})
    result["next_change"] = change(lab, f"kill-next-{phase}", add_follow)
    require(resolve(lab, f"{follow}.lab.test") == ip, "The change after the kill did not reach unbound")
    after = engine_state(lab)
    require("pending" not in after and after.get("confirmed") == result["next_change"]["generation"],
            f"Gateway state after the next change: {after}")
    require(resolve(lab, f"{name}.lab.test") == "", "The killed change came back")
    result["guards_log"] = gw(lab, "journalctl -q -o cat --since '-6min' -u 'panoptikon-gw-apply-*' "
                                   "| grep -Ei 'roll|deadline|pending|never switched' | tail -n 8 || true").splitlines()
    result["elapsed_s"] = round(time.monotonic() - started, 1)
    return result


def kill_helper_arm(lab, attempts=3):
    misses = []
    for _ in range(attempts):
        try:
            result = kill_helper_phase(lab, "arm")
            result["missed_attempts"] = misses
            return result
        except KillMissed as miss:
            misses.append(str(miss))
    raise LabError(f"The arm-phase kill never landed before the guards existed: {misses}")


def kill_helper(lab):
    """SIGKILL the separate privileged helper during live-root applies."""
    require(lab.live, "The live-root profile is not active; run `lab/lab live-root on`")
    gw(lab, f"install -d -m 0755 {GUEST_DIR}")
    lab.write("gateway", KILLER, KILLER_SOURCE.encode(), "0700")
    evidence = {"arm": kill_helper_arm(lab), "activate": kill_helper_phase(lab, "activate")}
    evidence["verify_after"] = verify(lab, quiet=True)
    print(json.dumps({"schema_version": 1, "profile": "live-root", "kill_helper": evidence}, indent=2), flush=True)


def run_cli(lab, action):
    if action == "on":
        on(lab)
    elif action == "verify":
        verify(lab)
    elif action == "exercise":
        exercise(lab)
    elif action == "kill-helper":
        kill_helper(lab)
    elif action == "off":
        require(lab.live, "The live-root profile is not active")
        lab.restore("lab_baseline")
    else:
        raise LabError("Unknown live-root action")

