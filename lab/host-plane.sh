#!/bin/sh
# Panoptikon lab-owned ifupdown2 hook. Other interfaces are outside its scope.
set -eu

bridge=${1:-${IFACE:-}}
case "$bridge" in
    vmbr20|vmbr21|vmbr22) ;;
    *) exit 0 ;;
esac

# The bridge input hook sees only copies destined for the host stack.
# Guest-to-guest frames continue through the bridge forwarding path.
nft -f - <<'RULES'
destroy table bridge panoptikon_lab_host_plane
table bridge panoptikon_lab_host_plane {
    counter host_ipv4 {}
    chain input {
        type filter hook input priority -300; policy accept;
        meta ibrname { "vmbr20", "vmbr21", "vmbr22" } ether type ip counter name host_ipv4 drop
        meta ibrname { "vmbr20", "vmbr21", "vmbr22" } ether type { arp, ip6 } drop
    }
}
RULES

sysctl -qw "net.ipv6.conf.$bridge.disable_ipv6=1" "net.ipv4.conf.$bridge.forwarding=0"
