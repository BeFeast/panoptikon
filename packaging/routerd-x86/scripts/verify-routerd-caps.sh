#!/usr/bin/env bash
# Compare the live privileges of routerd (or the guard) with #884 section 5.2.
#
# Reads /proc/<pid>/status of every thread and expects exactly CAP_NET_ADMIN in
# all five capability sets, NoNewPrivs=1 and no UID 0. Read-only.
#
# Usage:
#   verify-routerd-caps.sh [--unit UNIT]        default: panoptikon-routerd.service
#   verify-routerd-caps.sh --pid PID
#   verify-routerd-caps.sh --status-file FILE   a saved /proc/<pid>/status
#
# Exit: 0 = exact match, 1 = mismatch, 2 = nothing could be checked.
set -euo pipefail

# CAP_NET_ADMIN is capability 12: 1 << 12.
readonly EXPECTED=0000000000001000

usage() { sed -n '2,13s/^# \{0,1\}//p' "$0"; }
cannot_check() { echo "ERROR: $*" >&2; exit 2; }

# Print the capability numbers set in a 16-digit hex mask.
cap_numbers() {
    local bit out=""
    for ((bit = 0; bit < 64; bit++)); do
        if (((16#$1 >> bit) & 1)); then out+=" $bit"; fi
    done
    echo "${out:- none}"
}

# Print the value of field $2 in status text $1. Exactly one line must match.
field() {
    awk -v key="$2:" '$1 == key { n++; $1 = ""; sub(/^ +/, ""); v = $0 }
                      END { if (n != 1) exit 1; print v }' <<<"$1"
}

# check_status LABEL TEXT: 0 = match, 1 = mismatch. Exits 2 on malformed input.
check_status() {
    local label=$1 text=$2 rc=0 set value uid
    for set in CapInh CapPrm CapEff CapBnd CapAmb; do
        value=$(field "$text" "$set") || cannot_check "$label: no single $set line"
        [[ $value =~ ^[0-9a-fA-F]{16}$ ]] || cannot_check "$label: malformed $set: '$value'"
        if [[ ${value,,} != "$EXPECTED" ]]; then
            echo "FAIL $label: $set=$value (capabilities:$(cap_numbers "$value")), expected $EXPECTED (12)"
            rc=1
        fi
    done
    value=$(field "$text" NoNewPrivs) || cannot_check "$label: no single NoNewPrivs line"
    if [[ $value != 1 ]]; then
        echo "FAIL $label: NoNewPrivs=$value, expected 1"
        rc=1
    fi
    value=$(field "$text" Uid) || cannot_check "$label: no single Uid line"
    [[ $value =~ ^[0-9]+([[:space:]]+[0-9]+){3}$ ]] || cannot_check "$label: malformed Uid: '$value'"
    for uid in $value; do
        if [[ $uid == 0 ]]; then
            echo "FAIL $label: runs with UID 0 (Uid: $value)"
            rc=1
            break
        fi
    done
    if ((rc == 0)); then echo "OK   $label: CAP_NET_ADMIN only, NoNewPrivs, not root"; fi
    return "$rc"
}

mode=unit target=panoptikon-routerd.service
case ${1-} in
    "") ;;
    -h | --help) usage; exit 0 ;;
    --unit | --pid | --status-file)
        [[ $# -eq 2 && -n $2 ]] || cannot_check "$1 needs exactly one value"
        mode=${1#--} target=$2
        ;;
    *) usage >&2; exit 2 ;;
esac

if [[ $mode == status-file ]]; then
    text=$(cat -- "$target") || cannot_check "cannot read $target"
    if check_status "$target" "$text"; then exit 0; else exit 1; fi
fi

if [[ $mode == unit ]]; then
    pid=$(systemctl show --property=MainPID --value -- "$target") || cannot_check "systemctl failed for $target"
else
    pid=$target
fi
[[ $pid =~ ^[1-9][0-9]*$ ]] || cannot_check "$target: no running process"

# Capabilities are per thread, so one thread must not hide behind the leader.
failed=0 checked=0
for status in "/proc/$pid/task/"*/status; do
    # A thread may exit between the glob and the read.
    text=$(cat -- "$status" 2>/dev/null) || continue
    tid=${status%/status}
    checked=$((checked + 1))
    check_status "pid $pid tid ${tid##*/}" "$text" || failed=1
done
((checked > 0)) || cannot_check "pid $pid: no readable /proc status"
exit "$failed"
