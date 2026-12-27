#!/usr/bin/env bash
# Check and read back a routerd golden ruleset in a disposable kernel network namespace.
set -euo pipefail
export PATH="$PATH:/usr/sbin:/sbin"

if [[ $# != 1 || ! -f $1 ]]; then
    echo "usage: check-routerd-nft.sh RULESET.json" >&2
    exit 2
fi
if ! command -v nft >/dev/null; then
    echo 'nft is required to check the ruleset' >&2
    exit 77
fi

if unshare -Urn -- true 2>/dev/null; then
    # The inner shell reads its own positional argument in the new namespace.
    # shellcheck disable=SC2016
    exec unshare -Urn -- sh -euc '
        nft -j -c -f "$1"
        nft -j -f "$1"
        nft -j list ruleset
    ' sh "$1"
fi

# The Forgejo job container may forbid user namespaces. Run a separate guest kernel
# there, using software emulation and no network devices or elevated container rights.
for tool in busybox cpio depmod modprobe qemu-system-x86_64 zstd; do
    if ! command -v "$tool" >/dev/null; then
        echo "$tool is required when unshare is unavailable" >&2
        exit 77
    fi
done
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
guest="$scratch/guest"
mkdir -p "$guest"/{dev,proc,sys,lib/modules}

kernel=$(printf '%s\n' /boot/vmlinuz-* | sort -V | tail -n 1)
release=${kernel##*/vmlinuz-}
if [[ ! -r $kernel || ! -d /lib/modules/$release ]]; then
    echo 'an installed guest kernel and its modules are required when unshare is unavailable' >&2
    exit 77
fi
module_root="$guest/lib/modules/$release"
mkdir -p "$module_root"
cp -- "/lib/modules/$release"/modules.{builtin,builtin.modinfo,order} "$module_root"
# Include the expression modules the compiler uses and their dependencies. Keeping
# only this closure bounds the memory needed to unpack the initramfs at boot.
modules=$(modprobe --show-depends -a -S "$release" \
    nf_tables nft_chain_nat nft_ct nft_fib_inet nft_log nft_masq nft_nat \
    nft_reject_inet nf_log_syslog)
while read -r instruction module _; do
    [[ $instruction == insmod ]] || continue
    target="$module_root/${module#*/"$release"/}"
    case "$module" in
        *.zst)
            mkdir -p -- "$(dirname "$target")"
            zstd --quiet --decompress --stdout -- "$module" >"${target%.zst}"
            ;;
        *) install -D -- "$module" "$target" ;;
    esac
done <<<"$modules"
depmod -b "$guest" "$release"
install -D "$(command -v busybox)" "$guest/bin/busybox"
ln -s busybox "$guest/bin/sh"

copy_program() {
    local program=$1 target=$2 binary deps dependency
    binary=$(command -v "$program")
    install -D "$binary" "$guest/$target"
    if ! deps=$(ldd "$binary" 2>&1); then
        printf '%s\n' "$deps" >&2
        return 1
    fi
    while IFS= read -r dependency; do
        if [[ ! -f $dependency ]]; then
            printf 'Missing library for %s: %s\n' "$program" "$dependency" >&2
            return 1
        fi
        install -D "$dependency" "$guest$dependency"
    done < <(awk '{
        if ($2 == "=>" && $3 ~ /^\// && $3 !~ /:$/) print $3
        else if ($1 ~ /^\// && $1 !~ /:$/) print $1
    }' <<<"$deps")
}
copy_program nft bin/nft
copy_program modprobe sbin/modprobe
install -- "$1" "$guest/rules.json"

cat >"$guest/init" <<'GUEST_INIT'
#!/bin/sh
set -eu
export PATH=/bin:/sbin
trap 'if [ "$?" != 0 ]; then busybox dmesg | busybox tail -n 25; fi; busybox poweroff -f' EXIT
busybox mount -t proc proc /proc
busybox mount -t sysfs sysfs /sys
modprobe nf_tables
nft -j -c -f /rules.json
nft -j -f /rules.json
nft -j list ruleset > /listing.json
printf '\nPANOPTIKON_NFT_LIST_BEGIN\n'
busybox cat /listing.json
printf '\nPANOPTIKON_NFT_LIST_END\n'
GUEST_INIT
chmod 0755 "$guest/init"
(cd "$guest" && find . -print0 | cpio --quiet --null -o -H newc | gzip -1) >"$scratch/initramfs"

if ! timeout -k 5s 75s qemu-system-x86_64 \
    -machine microvm,accel=tcg -m 512M -nodefaults -nic none \
    -display none -monitor none -serial stdio -no-reboot \
    -kernel "$kernel" -initrd "$scratch/initramfs" \
    -append 'console=ttyS0 panic=-1 rdinit=/init' >"$scratch/serial" 2>&1; then
    cat "$scratch/serial" >&2
    exit 1
fi

if ! tr -d '\r' <"$scratch/serial" | awk '
    /^PANOPTIKON_NFT_LIST_BEGIN$/ { started = 1; next }
    /^PANOPTIKON_NFT_LIST_END$/ && started { complete = 1; next }
    started && !complete && NF { print }
    END { if (!complete) exit 1 }
' >"$scratch/listing"; then
    cat "$scratch/serial" >&2
    exit 1
fi
cat "$scratch/listing"
