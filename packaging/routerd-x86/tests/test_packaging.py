"""Checks for the planned x86-64 routerd packaging (#884 section 5.2, #836 section 5.1).

Standard library only, no root, no systemd:

    python3 -m unittest discover -s packaging/routerd-x86/tests -v
"""

import json
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNIT_DIR = ROOT / "systemd"
RULES = ROOT / "polkit-1/rules.d/50-panoptikon-routerd.rules"
VERIFY = ROOT / "scripts/verify-routerd-caps.sh"

USER = "panoptikon-routerd"
CAP = "CAP_NET_ADMIN"
GATED = ["nftables.service", "unbound.service", "dnsmasq.service", "chrony.service", "ppp@wan.service"]
VERBS = ["start", "stop", "restart", "reload"]

# Unit -> its exact capability set.
SERVICES = {
    "panoptikon-settle.service": "",
    "panoptikon-net.service": CAP,
    "panoptikon-guard.service": CAP,
    "panoptikon-guard-check.service": CAP,
    "panoptikon-routerd.service": CAP,
}
TIMER = "panoptikon-guard-check.timer"

DEPENDENCIES = (
    "After Before Wants Requires Requisite BindsTo PartOf Upholds Conflicts OnFailure "
    "OnSuccess PropagatesStopTo StopPropagatedFrom JoinsNamespaceOf"
).split()

# Directive -> the single value every service must have.
HARDENING = {
    "User": USER,
    "Group": USER,
    "NoNewPrivileges": "yes",
    "ProtectSystem": "strict",
    "ReadWritePaths": "/var/lib/panoptikon-routerd /run/panoptikon-routerd",
    "ProtectHome": "yes",
    "PrivateTmp": "yes",
    "PrivateDevices": "yes",
    "ProtectKernelModules": "yes",
    "ProtectKernelLogs": "yes",
    "ProtectControlGroups": "yes",
    "RestrictNamespaces": "yes",
    "RestrictSUIDSGID": "yes",
    "LockPersonality": "yes",
    "MemoryDenyWriteExecute": "yes",
    "SystemCallFilter": "@system-service",
    "UMask": "0077",
}

# Directives that would undo the sandbox, change forwarding on stop, or delete
# the runtime directory together with the unit.
FORBIDDEN = (
    "ExecStop ExecStopPost RuntimeDirectory StateDirectory PermissionsStartOnly "
    "SupplementaryGroups DynamicUser RootDirectory Sockets"
).split()


def parse_unit(text):
    """Return {(section, key): [value, ...]}; repeated keys keep every value."""
    out, section = {}, None
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line[0] in "#;":
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1]
        elif section is None or "=" not in line or line.endswith("\\"):
            raise ValueError(f"line {number}: unsupported syntax: {raw!r}")
        else:
            key, value = line.split("=", 1)
            out.setdefault((section, key.strip()), []).append(value.strip())
    return out


def words(unit, section, key):
    return [w for value in unit.get((section, key), []) for w in value.split()]


def check_unit(name, text):
    """Return the list of violated invariants for one unit file."""
    unit, errors = parse_unit(text), []

    def expect(section, key, value):
        got = unit.get((section, key), [])
        if got != [value]:
            errors.append(f"{name}: {key} is {got}, expected [{value!r}]")

    def ordered(key, *names):
        for other in names:
            if other not in words(unit, "Unit", key):
                errors.append(f"{name}: {key} lacks {other}")

    if "PLANNED" not in text.splitlines()[0]:
        errors.append(f"{name}: first line does not say PLANNED")
    for key in DEPENDENCIES:
        for other in words(unit, "Unit", key):
            if other.startswith("network-online"):
                errors.append(f"{name}: {key} names {other}")
            if other.startswith(("panoptikon-core", "panoptikon-server", "panoptikon.service")):
                errors.append(f"{name}: {key} depends on Core ({other})")

    if name == TIMER:
        expect("Timer", "OnBootSec", "30s")
        expect("Timer", "OnUnitActiveSec", "30s")
        for _, key in unit:
            if key in ("OnCalendar", "Persistent", "OnClockChange", "OnTimezoneChange"):
                errors.append(f"{name}: {key} uses the wall clock")
        return errors

    for key, value in HARDENING.items():
        expect("Service", key, value)
    expect("Service", "CapabilityBoundingSet", SERVICES[name])
    expect("Service", "AmbientCapabilities", SERVICES[name])
    for key in FORBIDDEN:
        if ("Service", key) in unit:
            errors.append(f"{name}: {key} is not allowed")
    for (section, key), values in unit.items():
        # "+" and "!" run a command with full privileges, "-" hides a failure.
        if section == "Service" and key.startswith("Exec"):
            errors += [f"{name}: {key} has a prefix: {v}" for v in values if not v.startswith("/")]
    # A managed daemon must never be stopped or blocked by these units.
    for key in ("Requires", "BindsTo", "PartOf", "Conflicts", "PropagatesStopTo"):
        for other in words(unit, "Unit", key):
            if other in GATED:
                errors.append(f"{name}: {key} ties {other} to this unit")

    settle, net, guard = (f"panoptikon-{n}.service" for n in ("settle", "net", "guard"))
    if name == settle:
        expect("Service", "Type", "oneshot")
        expect("Service", "RemainAfterExit", "yes")
        expect("Unit", "DefaultDependencies", "no")
        ordered("After", "local-fs.target", "systemd-tmpfiles-setup.service")
        ordered("Before", "network-pre.target", *GATED)
    elif name == net:
        expect("Service", "Type", "oneshot")
        expect("Service", "RemainAfterExit", "yes")
        ordered("Requires", settle)
        # nftables.service precedes network-pre.target in the distribution.
        ordered("After", settle, "network-pre.target")
        ordered("Before", "network.target", *GATED[1:])
        if "nftables.service" in words(unit, "Unit", "Before"):
            errors.append(f"{name}: Before=nftables.service is an ordering cycle")
    elif name == guard:
        expect("Service", "Restart", "always")
        expect("Unit", "StartLimitIntervalSec", "0")
        ordered("After", settle, net)
        if ("Unit", "Requires") in unit:
            errors.append(f"{name}: the guard must not require another unit")
    elif name == "panoptikon-guard-check.service":
        expect("Service", "Type", "oneshot")
        ordered("After", settle)
    else:
        expect("Service", "Restart", "always")
        ordered("After", settle, net, guard)
    return errors


def read_unit(name):
    return (UNIT_DIR / name).read_text()


class UnitFiles(unittest.TestCase):
    def test_exact_inventory(self):
        # Also proves there is no .socket: routerd must be the listener itself.
        self.assertEqual({p.name for p in UNIT_DIR.iterdir()}, set(SERVICES) | {TIMER})

    def test_units_satisfy_invariants(self):
        for name in [*SERVICES, TIMER]:
            with self.subTest(name):
                self.assertEqual(check_unit(name, read_unit(name)), [])

    def test_mutations_are_rejected(self):
        routerd, guard = "panoptikon-routerd.service", "panoptikon-guard.service"
        settle, net = "panoptikon-settle.service", "panoptikon-net.service"
        cases = [
            (routerd, "[Unit]", "[Unit]\nAfter=network-online.target", "network-online"),
            (routerd, "[Unit]", "[Unit]\nWants=panoptikon-core.service", "depends on Core"),
            (routerd, "[Unit]", "[Unit]\nPartOf=unbound.service", "ties unbound"),
            (routerd, "NoNewPrivileges=yes", "NoNewPrivileges=no", "NoNewPrivileges"),
            (routerd, "NoNewPrivileges=yes", "", "NoNewPrivileges"),
            (routerd, "ProtectSystem=strict", "ProtectSystem=full", "ProtectSystem"),
            (routerd, f"BoundingSet={CAP}", f"BoundingSet={CAP} CAP_NET_RAW", "CapabilityBoundingSet"),
            (routerd, f"AmbientCapabilities={CAP}", "AmbientCapabilities=", "AmbientCapabilities"),
            (routerd, "LockPersonality=yes", f"LockPersonality=yes\nAmbientCapabilities={CAP}", "AmbientCapabilities"),
            (routerd, "ExecStart=/", "ExecStart=+/", "prefix"),
            (routerd, "Restart=always", "Restart=always\nRuntimeDirectory=x", "RuntimeDirectory"),
            (routerd, f"User={USER}", "User=root", "User"),
            (guard, "Restart=always", "Restart=on-failure", "Restart"),
            (guard, "StartLimitIntervalSec=0", "", "StartLimitIntervalSec"),
            (settle, "DefaultDependencies=no", "", "DefaultDependencies"),
            (settle, "Before=network-pre.target", "Before=", "network-pre.target"),
            (settle, "BoundingSet=", f"BoundingSet={CAP}", "CapabilityBoundingSet"),
            (net, "Before=network.target", "Before=network.target nftables.service", "cycle"),
            (net, "Requires=panoptikon-settle.service", "", "Requires"),
            (TIMER, "OnBootSec=30s", "OnCalendar=minutely", "wall clock"),
        ]
        for name, old, new, expected in cases:
            with self.subTest(f"{name}: {old} -> {new}"):
                text = read_unit(name)
                self.assertIn(old, text)
                self.assertIn(expected, "\n".join(check_unit(name, text.replace(old, new))))

    def test_ordering_has_no_cycle(self):
        # Distribution edges that the new units have to coexist with.
        edges = {
            ("nftables.service", "network-pre.target"),
            ("local-fs.target", "systemd-tmpfiles-setup.service"),
            ("systemd-tmpfiles-setup.service", "sysinit.target"),
            ("nftables.service", "sysinit.target"),
            ("network-pre.target", "network.target"),
            ("network.target", "unbound.service"),
            ("network.target", "chrony.service"),
        }
        for name in [*SERVICES, TIMER]:
            unit = parse_unit(read_unit(name))
            edges |= {(other, name) for other in words(unit, "Unit", "After")}
            edges |= {(name, other) for other in words(unit, "Unit", "Before")}
            if unit.get(("Unit", "DefaultDependencies")) != ["no"]:
                edges.add(("sysinit.target", name))
            if "sysinit.target" in words(unit, "Install", "WantedBy"):
                edges.add((name, "sysinit.target"))
        while edges:
            targets = {b for _, b in edges}
            rest = {(a, b) for a, b in edges if a in targets}
            self.assertLess(len(rest), len(edges), f"ordering cycle within: {sorted(rest)}")
            edges = rest


def config_lines(relative):
    lines = (ROOT / relative).read_text().splitlines()
    return [line.split() for line in lines if line and not line.startswith("#")]


class UsersAndDirectories(unittest.TestCase):
    def test_sysusers(self):
        lines = config_lines("sysusers.d/panoptikon-routerd.conf")
        self.assertEqual(
            [line[:3] for line in lines],
            [
                ["g", "panoptikon-routerd-ctl", "-"],
                ["u", USER, "-"],
                ["u", "panoptikon-core", "-"],
                # Core is the only member; routerd relies on the setgid directory.
                ["m", "panoptikon-core", "panoptikon-routerd-ctl"],
            ],
        )
        for line in lines[1:3]:
            self.assertEqual(line[-2:], ["/nonexistent", "/usr/sbin/nologin"])

    def test_directories(self):
        self.assertEqual(
            config_lines("tmpfiles.d/panoptikon-routerd.conf"),
            [
                ["d", "/run/panoptikon-routerd", "2750", USER, "panoptikon-routerd-ctl", "-"],
                ["d", "/var/lib/panoptikon-routerd", "0700", USER, USER, "-"],
                ["d", "/etc/panoptikon-routerd", "0750", "root", USER, "-"],
            ],
        )

    def test_links_lead_into_active_generation(self):
        lines = config_lines("tmpfiles.d/panoptikon-routerd-links.conf")
        self.assertEqual(len(lines), len(GATED))
        for kind, path, *defaults, target in lines:
            with self.subTest(path):
                self.assertEqual(kind, "L")  # L+ would delete an existing file
                self.assertEqual(defaults, ["-"] * 4)
                self.assertTrue(path.startswith("/etc/"))
                self.assertEqual(target, "/run/panoptikon-routerd/active" + path)


def check_rule(text):
    """Static check: exact allow-lists and exactly one, fully guarded, grant."""
    code = " ".join(re.sub(r"//[^\n]*", "", text).split())
    errors = []
    for name, expected in (("UNITS", GATED), ("VERBS", VERBS)):
        found = re.findall(rf"var {name} = (\[[^\]]*\]);", code)
        if len(found) != 1 or json.loads(found[0]) != expected:
            errors.append(f"{name} is {found}")
        if len(re.findall(rf"\b{name}\b", code)) != 2:
            errors.append(f"{name} is used outside its declaration and check")
    flow = (
        'if (subject.user !== "panoptikon-routerd") { return polkit.Result.NOT_HANDLED; } '
        'if (action.id === "org.freedesktop.systemd1.manage-units" && '
        'UNITS.indexOf(action.lookup("unit")) !== -1 && '
        'VERBS.indexOf(action.lookup("verb")) !== -1) { return polkit.Result.YES; } '
        "return polkit.Result.NO; });"
    )
    if not code.endswith(flow):
        errors.append("decision flow changed")
    if code.count("polkit.addRule(") != 1 or code.count("polkit.Result.YES") != 1:
        errors.append("more than one rule or grant")
    return errors


JS_HARNESS = """
const input = JSON.parse(require("fs").readFileSync(0, "utf8"));
const rules = [];
const polkit = {
    Result: { YES: "yes", NO: "no", NOT_HANDLED: "not_handled" },
    addRule: (rule) => rules.push(rule),
};
new Function("polkit", input.rules)(polkit);
console.log(JSON.stringify(input.cases.map(([user, id, details]) =>
    rules[0]({ id, lookup: (key) => details[key] }, { user }))));
"""


class PolkitRule(unittest.TestCase):
    def test_static_allow_list(self):
        self.assertEqual(check_rule(RULES.read_text()), [])

    def test_mutations_are_rejected(self):
        text = RULES.read_text()
        for old, new in [
            ('"nftables.service",', '"nftables.service", "ssh.service",'),
            ('"reload"]', '"reload", "kill"]'),
            ('!== "panoptikon-routerd"', '!== "panoptikon-core"'),
            ("return polkit.Result.NO;", "return polkit.Result.YES;"),
            (" !== -1 &&", " !== -1 ||"),
        ]:
            with self.subTest(new):
                self.assertIn(old, text)
                self.assertTrue(check_rule(text.replace(old, new)))

    @unittest.skipUnless(shutil.which("node"), "node is not installed")
    def test_behaviour(self):
        manage = "org.freedesktop.systemd1.manage-units"
        cases = [((USER, manage, {"unit": u, "verb": v}), "yes") for u in GATED for v in VERBS]
        denied_units = [
            "ssh.service", "panoptikon-guard.service", "panoptikon-routerd.service", "ppp@lan.service",
            "nftables.service.evil", "nftables", "reboot.target", "", None,
        ]
        cases += [((USER, manage, {"unit": u, "verb": "restart"}), "no") for u in denied_units]
        denied_verbs = ["kill", "set-property", "reset-failed", "freeze", "", None]
        cases += [((USER, manage, {"unit": GATED[0], "verb": v}), "no") for v in denied_verbs]
        cases.append(((USER, manage, {}), "no"))
        for action in (
            "org.freedesktop.systemd1.manage-unit-files",
            "org.freedesktop.systemd1.reload-daemon",
            "org.freedesktop.login1.reboot",
            "org.freedesktop.policykit.exec",
        ):
            cases.append(((USER, action, {"unit": GATED[0], "verb": "start"}), "no"))
        for user in ("panoptikon-core", "root", "nobody", "panoptikon-routerd2", ""):
            cases.append(((user, manage, {"unit": GATED[0], "verb": "restart"}), "not_handled"))
        result = subprocess.run(
            ["node", "-e", JS_HARNESS],
            input=json.dumps({"rules": RULES.read_text(), "cases": [case for case, _ in cases]}),
            capture_output=True, text=True, check=True,
        )
        for (case, expected), got in zip(cases, json.loads(result.stdout), strict=True):
            with self.subTest(case):
                self.assertEqual(got, expected)


NET_ADMIN_MASK = "0000000000001000"


def proc_status(**changes):
    """A /proc/<pid>/status excerpt; a value of None drops the line."""
    fields = {"Name": "panoptikon-rout", "Uid": "990\t990\t990\t990", "Gid": "990\t990\t990\t990"}
    fields |= {key: NET_ADMIN_MASK for key in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb")}
    fields |= {"NoNewPrivs": "1", "Seccomp": "2"} | changes
    return "".join(f"{key}:\t{value}\n" for key, value in fields.items() if value is not None)


class CapabilityVerifier(unittest.TestCase):
    def run_script(self, *args):
        return subprocess.run(["bash", str(VERIFY), *args], capture_output=True, text=True)

    def verify(self, status):
        with tempfile.NamedTemporaryFile("w", suffix=".status") as file:
            file.write(status)
            file.flush()
            return self.run_script("--status-file", file.name)

    def test_exact_set_passes(self):
        result = self.verify(proc_status())
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_wrong_privileges_fail(self):
        for label, changes in {
            "extra effective (NET_RAW)": {"CapEff": "0000000000003000"},
            "extra bounding (SYS_ADMIN)": {"CapBnd": "0000000000201000"},
            "full bounding set": {"CapBnd": "000001ffffffffff"},
            "top bit": {"CapBnd": "8000000000001000"},
            "wrong single capability": {"CapEff": "0000000000002000"},
            "no effective set": {"CapEff": "0000000000000000"},
            "extra permitted": {"CapPrm": "0000000000001001"},
            "extra inheritable": {"CapInh": "0000000000001400"},
            "ambient missing": {"CapAmb": "0000000000000000"},
            "no_new_privs off": {"NoNewPrivs": "0"},
            "root": {"Uid": "0\t0\t0\t0"},
            "saved UID 0": {"Uid": "990\t990\t0\t990"},
        }.items():
            with self.subTest(label):
                result = self.verify(proc_status(**changes))
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(next(iter(changes)), result.stdout)

    def test_unreadable_input_is_not_a_pass(self):
        for label, status in {
            "empty": "",
            "missing CapEff": proc_status(CapEff=None),
            "missing NoNewPrivs": proc_status(NoNewPrivs=None),
            "not hex": proc_status(CapBnd="000000000000100z"),
            "short mask": proc_status(CapBnd="1000"),
            "malformed Uid": proc_status(Uid="990"),
            "duplicate CapEff": proc_status() + f"CapEff:\t{NET_ADMIN_MASK}\n",
        }.items():
            with self.subTest(label):
                self.assertEqual(self.verify(status).returncode, 2)

    def test_bad_arguments(self):
        for args in (["--pid"], ["--pid", "0"], ["--pid", "1/../1"], ["--bogus"], ["--status-file", "/nonexistent"]):
            with self.subTest(args):
                self.assertEqual(self.run_script(*args).returncode, 2)

    def test_reads_live_proc(self):
        # The test process is not routerd, so the live path must report a mismatch.
        process = subprocess.Popen(["sleep", "60"])
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        result = self.run_script("--pid", str(process.pid))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"tid {process.pid}", result.stdout)


if __name__ == "__main__":
    unittest.main()
