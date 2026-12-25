# routerd packaging for the x86-64 Gateway

**Status: planned.** Nothing in this directory is installed, built or shipped.
The `routerd` crate builds `panoptikon-routerd` and `panoptikon-guard`, but both work on
a simulated device only. The units name no directories, and `panoptikon-guard` does not
start without them, so the units do not run as they are. Do not install these files on a Controller-mode host
(LXC 115 included) or on a production router. The current gateway packaging is
Gateway v0 in [`gateway/`](../../gateway/README.md).

These are templates for item B2 of
[`ADR-core-routerd-protocol.md`](../../docs/ADR-core-routerd-protocol.md) (#884) and
the units of section 5.1 of
[`ADR-gateway-commit-confirm.md`](../../docs/ADR-gateway-commit-confirm.md) (#836).

## Contents

| Path | Installs to | Purpose |
|---|---|---|
| `sysusers.d/panoptikon-routerd.conf` | `/usr/lib/sysusers.d/` | Users `panoptikon-routerd` and `panoptikon-core`, socket group `panoptikon-routerd-ctl` |
| `tmpfiles.d/panoptikon-routerd.conf` | `/usr/lib/tmpfiles.d/` | Socket, state and policy directories |
| `tmpfiles.d/panoptikon-routerd-links.conf` | `/usr/lib/tmpfiles.d/` | Links from daemon configuration paths into the active generation |
| `systemd/` | `/usr/lib/systemd/system/` | Settle, net, guard, guard check and routerd units |
| `polkit-1/rules.d/50-panoptikon-routerd.rules` | `/usr/share/polkit-1/rules.d/` | Start, stop, restart and reload of five units for one user |
| `scripts/verify-routerd-caps.sh` | not installed | Compares a running process with the capability set of #884 |
| `tests/test_packaging.py` | not installed | Checks for all of the above |

## Units

| Unit | Capabilities | Order |
|---|---|---|
| `panoptikon-settle.service` | none | After local file systems and tmpfiles, before `network-pre.target` and every gated unit |
| `panoptikon-net.service` | `CAP_NET_ADMIN` | After settle and `network-pre.target`, before `network.target` and the gated daemons |
| `panoptikon-guard.service` | `CAP_NET_ADMIN` | After settle and net, requires neither |
| `panoptikon-guard-check.timer` | n/a | Every 30 s, monotonic |
| `panoptikon-routerd.service` | `CAP_NET_ADMIN` | After settle, net and guard |

All services run as `panoptikon-routerd`. None depends on Core or on
`network-online.target`.

## Decisions

- **No `panoptikon-routerd.socket`.** `SO_PEERCRED` shows Core the credentials of
  the process that called `listen()`. With socket activation that is PID 1. routerd
  creates `routerd.sock` itself and sets mode `0660`.
- **Socket directory mode `2750`.** This is `0750` plus the setgid bit from #884
  section 6.2. The bit gives the socket its group, so routerd needs neither
  `CAP_CHOWN` nor membership in that group.
- **Group `panoptikon-routerd-ctl`.** #884 section 6.2 names the group
  `panoptikon-core`. A separate group keeps the right to open the socket apart from
  Core's own files. Core is its only member. `SO_PEERCRED` still reports Core's
  primary group, `panoptikon-core`, and that is the GID local policy must expect.
- **`nftables.service` before `panoptikon-net.service`.** The distribution orders it
  before `network-pre.target`. The reverse order would be a cycle.
- **`ProtectKernelTunables=no`** where `CAP_NET_ADMIN` is held, because routerd
  writes `net.*` sysctls.

## Verification

```bash
python3 -m unittest discover -s packaging/routerd-x86/tests -v
```

The tests need only Python and Bash. The behavioural polkit test also needs `node`
and is skipped without it; the static check of the same rule always runs.

Once routerd exists, in the isolated Gateway VM:

```bash
packaging/routerd-x86/scripts/verify-routerd-caps.sh
packaging/routerd-x86/scripts/verify-routerd-caps.sh --unit panoptikon-guard.service
```

Exit code 0 is an exact match, 1 a mismatch, 2 means that nothing could be checked.

## Blocked

B2 is not accepted by these files. Its machine-checkable result still needs:

- The capability set read from `/proc` of a running routerd. The tests cover only
  the checker, with synthetic fixtures.
- F-03 of the [test plan](../../docs/test-plan.md): kill and restart routerd in the
  lab and show that forwarding does not change.
- The binaries. The `ExecStart=` paths and subcommands are placeholders until then.

`panoptikon-guard` has the four steps that the units name (`settle`, `net`, `run` and
`check`). `net` is for a boot: on a running device with an open change, with a newer
last-known-good configuration, or with a store that cannot be read, it changes nothing and
ends with exit code 4. What is still missing there:

- P-35 of #836 with storage that really hangs.
  [`p35_stalled_store.sh`](../../routerd/tests/lab/p35_stalled_store.sh) is written for a
  disposable VM and **has not been run**.
- A reset. A guard that cannot restore the live state without the store writes
  `/run/panoptikon-routerd/reset-request`, and nothing follows it. **Planned:** a root unit
  that does, because the guard keeps its sandbox, and a hardware watchdog that PID 1 feeds
  (`RuntimeWatchdogSec=`) for a user space that has stopped. When the guard asks and why it
  cannot loop is in section 5.3.1 of #836.
- A restore of anything but the simulated device.

Questions for the lab:

- Do the distribution's AppArmor profiles for unbound and chrony allow reads through
  `/run/panoptikon-routerd/active` into `/var/lib/panoptikon-routerd`? Only root can
  traverse these directories, so a daemon that rereads its configuration after it
  drops privileges would fail as well.
- Which polkit details does systemd send for transient units? If it sends the unit
  name, a listed unit that is not installed could be created by routerd. Until this
  is known, all five units must be installed.
- The rule refuses `org.freedesktop.login1.reboot`. The optional reboot of #836
  (section 7.2) needs its own mechanism. For the reset of section 5.3.1 the lab has to show
  that the planned unit starts and resets the machine while the storage hangs.

The recovery profile and the `boot-ok` condition on the gated daemons belong to CC-4
of #836 and are not included.
