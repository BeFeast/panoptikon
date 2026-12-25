#!/usr/bin/env bash
# P-35 of docs/ADR-gateway-commit-confirm.md with a routerd in D state.
#
# PLANNED lab check. It has to run as root in a VM that can be thrown away, never on a
# hypervisor, a router, a shared builder or a machine that anybody uses.
#
# The store is on an ext4 file system on a device-mapper device over a loop device. With the
# device suspended an fsync does not return, so routerd stays in D state with the engine
# lock, and SIGKILL has to wait. The guard is the real binary. routerd is the engine in the
# test program, because the daemon has no failpoints. The device is the simulated one.
#
#   cargo test --no-run -p routerd --test guard_process    # prints the path for --tests
#   cargo build -p routerd --bin panoptikon-guard
#   p35_stalled_store.sh --disposable-vm --tests PATH --guard PATH
#
# Exit code 0: every assertion holds. 1: one does not. 2: refused, nothing was touched.
set -euo pipefail

refuse() {
	echo "refused: $*" >&2
	exit 2
}

disposable=no tests='' guard=''
while (($#)); do
	case $1 in
	--disposable-vm) disposable=yes ;;
	--tests) tests=${2:-} && shift ;;
	--guard) guard=${2:-} && shift ;;
	*) refuse "unknown argument $1" ;;
	esac
	shift || refuse "an argument has no value"
done
[[ $disposable == yes ]] ||
	refuse "this suspends a block device and can leave processes that nobody can kill;" \
		"say --disposable-vm if this machine can be thrown away"
[[ -x $tests && -x $guard ]] || refuse "--tests and --guard need the two programs"
((EUID == 0)) || refuse "this needs root"
for tool in dmsetup losetup blockdev mkfs.ext4 mount umount mkfifo cmp systemd-detect-virt; do
	command -v "$tool" >/dev/null || refuse "$tool is missing"
done
systemd-detect-virt --quiet --vm || refuse "this is not a virtual machine"
! systemd-detect-virt --quiet --container || refuse "a container shares its kernel"
[[ ! -e /etc/pve ]] || refuse "this is a Proxmox host"
for path in /var/lib/panoptikon-routerd /run/panoptikon-routerd /var/lib/panoptikon-gw; do
	[[ ! -e $path ]] || refuse "$path exists, so this machine has a job"
done

tests=$(realpath "$tests") guard=$(realpath "$guard")
name="p35-$$"
work=$(mktemp -d)
run=$work/run store=$work/state
loop='' worker='' guard_pid=''

resume() {
	if dmsetup info "$name" >/dev/null 2>&1; then
		dmsetup resume "$name" || true
	fi
}

cleanup() {
	local status=$?
	trap - EXIT INT TERM
	set +e
	# First, because nothing that waits for the device can end before.
	resume
	[[ -z $worker ]] || kill -KILL "$worker" 2>/dev/null
	[[ -z $guard_pid ]] || kill -KILL "$guard_pid" 2>/dev/null
	wait 2>/dev/null
	exec 3>&-
	mountpoint -q "$store" && umount "$store"
	mountpoint -q "$run" && umount "$run"
	dmsetup info "$name" >/dev/null 2>&1 && dmsetup remove --retry "$name"
	[[ -z $loop ]] || losetup --detach "$loop"
	if mountpoint -q "$store" || mountpoint -q "$run" || dmsetup info "$name" >/dev/null 2>&1; then
		echo "NOT CLEAN: throw this machine away ($work, $name)" >&2
		status=1
	else
		rm -r -- "$work"
	fi
	exit "$status"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

fail() {
	echo "FAIL: $*" >&2
	tail -n 30 "$work/guard.log" "$work/answers" >&2 || true
	exit 1
}

pass() { echo "ok: $*"; }

# Milliseconds of CLOCK_BOOTTIME, the clock of the deadline.
now() {
	local uptime
	read -r uptime _ </proc/uptime
	echo $((10#${uptime/./} * 10))
}

sleep_until() {
	local left=$(($1 - $(now)))
	((left <= 0)) || sleep "$((left / 1000)).$(printf %03d $((left % 1000)))"
}

# wait_for SECONDS WHAT COMMAND...
wait_for() {
	local until=$(($(now) + $1 * 1000)) what=$2
	shift 2
	until "$@"; do
		(($(now) < until)) || fail "no $what"
		sleep 0.02
	done
}

gone() { [[ ! -e $1 ]]; }
ended() { ! kill -0 "$1" 2>/dev/null || grep -q '^State:.*Z' "/proc/$1/status" 2>/dev/null; }
in_d_state() { grep -qs '^State:.*D' "/proc/$1"/task/*/status; }
runs() { cmp -s "$run/simulated-device" "$1"; }
verified() { grep -qs '"verify":false' "$run/boot-ok"; }

answers=0
answered() { (($(grep -c '^@ ' "$work/answers" || true) > answers)); }
# Wait for the next answer of routerd and print nothing. It is in $answer.
next_answer() {
	wait_for 30 "answer to $1" answered
	answers=$((answers + 1))
	answer=$(grep '^@ ' "$work/answers" | sed -n "${answers}s/^@ //p")
}
ask() {
	echo "$1" >&3
	next_answer "$1"
}

start_routerd() {
	: >"$work/answers"
	answers=0
	GUARD_TEST_PLACE=$work "$tests" --exact worker::routerd --ignored --nocapture \
		<"$work/commands" >>"$work/answers" 2>&1 3>&- &
	worker=$!
	next_answer start
	[[ $answer == ready ]] || fail "routerd says $answer"
}

expect_change() {
	ask "$1"
	[[ $answer == pending ]] || fail "$1: $answer"
}

# One pass on a new device. $1 is `lost`, with the stall in the fsync of K8, or `landed`,
# with the stall in the first fsync after it.
scenario() {
	local kind=$1 deadline limit restored pending
	echo "== $kind"
	truncate -s 128M "$work/disk"
	loop=$(losetup --find --show "$work/disk")
	dmsetup create "$name" --table "0 $(blockdev --getsz "$loop") linear $loop 0"
	mkfs.ext4 -q "/dev/mapper/$name"
	mkdir "$run" "$store"
	mount -t tmpfs -o mode=0700,size=16M none "$run"
	mount "/dev/mapper/$name" "$store"
	chmod 0700 "$store"
	mkfifo "$work/commands"
	exec 3<>"$work/commands"

	local dirs=(--state-dir "$store" --runtime-dir "$run")
	"$guard" settle "${dirs[@]}" 2>"$work/guard.log"
	"$guard" net "${dirs[@]}" 2>>"$work/guard.log"
	"$guard" run "${dirs[@]}" 2>>"$work/guard.log" 3>&- &
	guard_pid=$!
	wait_for 30 "verified boot" verified

	start_routerd
	expect_change "change 1 300"
	ask confirm
	[[ $answer == confirmed ]] || fail "confirm: $answer"
	cp "$run/simulated-device" "$work/lkg"
	expect_change "change 2 20"
	cp "$run/simulated-device" "$work/candidate"
	deadline=$(grep -o '"deadline_ms":[0-9]*' "$store/store/tx.json")
	deadline=${deadline#*:}

	# The guard needs a look at the open change, and routerd has to start before the end.
	sleep_until $((deadline - 3000))
	# A confirm syncs what it reads before it takes the lock, so without a stop the stall
	# would be there and the guard would not have to fence anybody.
	if [[ $kind == landed ]]; then
		ask "at K8 wait"
	else
		ask wait-before-k8
	fi
	echo confirm >&3
	wait_for 10 "commit point" test -e "$work/reached"
	! flock --nonblock "$run/engine.lock" true || fail "routerd confirms without the lock"
	# Without a freeze, so that the wait is in the block layer and not at the door of ext4.
	dmsetup suspend --noflush --nolockfs "$name"
	touch "$work/go"
	wait_for 2 "routerd in D state" in_d_state "$worker"
	pass "routerd is in D state before the deadline"

	limit=$((deadline + 4000))
	sleep_until $((limit - 500))
	runs "$work/candidate" || fail "the device was changed before the end of the grace period"
	wait_for 10 "live restore" runs "$work/lkg"
	restored=$(now)
	((restored >= limit - 20)) || fail "restored $((limit - restored)) ms too early"
	((restored <= limit + 1000)) || fail "restored $((restored - limit)) ms after the grace period"
	pass "the LKG is live $((restored - deadline)) ms after the deadline"
	in_d_state "$worker" || fail "routerd is not in D state any more, so this proves nothing"
	# Signal 9 is bit 8. The guard sends SIGSTOP first, which alone proves nothing.
	pending=$(sed -n 's/^ShdPnd:[[:space:]]*//p' "/proc/$worker/status")
	((16#${pending:-0} & 0x100)) || fail "SIGKILL is not pending for routerd: $pending"
	pass "SIGKILL is pending for routerd"
	[[ -e $run/taint ]] || fail "no taint marker"
	! flock --nonblock "$run/engine.lock" true || fail "the lock is free"
	pass "the marker is there and routerd still has the lock"
	sleep 5
	runs "$work/lkg" || fail "the live state did not stay"
	kill -0 "$guard_pid" || fail "the guard has ended"

	resume
	wait_for 30 "end of routerd" ended "$worker"
	wait "$worker" 2>/dev/null || true
	wait_for 90 "closed change" gone "$store/store/tx.json"
	runs "$work/lkg" || fail "the live state changed after the recovery"
	start_routerd
	ask status
	if [[ $kind == lost ]]; then
		wait_for 5 "clean marker" gone "$run/taint"
		[[ $answer == *'"confirmed_generation":1'* ]] || fail "$answer"
		[[ $answer == *'"state":"none"'* ]] || fail "drift: $answer"
		grep -q '"state":"reverted"' "$store/store/journal" || fail "not reverted"
		expect_change "change 3 300"
		pass "the change is reverted, and the next one is accepted"
	else
		[[ -e $run/taint ]] || fail "the marker is gone"
		[[ $answer == *'"confirmed_generation":2'* ]] || fail "$answer"
		[[ $answer == *'"state":"detected"'* ]] || fail "no drift: $answer"
		[[ $answer == *'"write_block":"store_unavailable"'* ]] || fail "not blocked: $answer"
		ask "change 3 300"
		[[ $answer == "refused store_unavailable" ]] || fail "$answer"
		pass "the change is confirmed, the drift is reported and changes are blocked"
	fi

	kill -KILL "$worker" "$guard_pid"
	wait "$worker" "$guard_pid" 2>/dev/null || true
	worker='' guard_pid=''
	exec 3>&-
	umount "$store" "$run"
	dmsetup remove --retry "$name"
	losetup --detach "$loop"
	loop=''
	rm -r -- "$work"
	mkdir -m 0700 "$work"
}

command -v flock >/dev/null || refuse "flock is missing"
echo "kernel $(uname -r)"
scenario lost
scenario landed
echo "P-35: every assertion holds"
