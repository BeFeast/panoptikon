#!/bin/bash
# Runs only inside an isolated lab guest.
set -euo pipefail
dir=/usr/local/lib/panoptikon-lab

nic() {
    local file addr
    for file in /sys/class/net/*/address; do
        read -r addr <"$file"
        if [[ $addr == "${1,,}" ]]; then
            basename "$(dirname "$file")"
            return
        fi
    done
    echo "Lab NIC is missing" >&2
    return 1
}

address() {
    ip link set "$1" up
    ip -4 address flush dev "$1" scope global
    ip address add "$2" dev "$1"
}

case $1 in
    isp)
        wan=$(nic "$2")
        sysctl -qw net.ipv4.ip_forward=0 net.ipv6.conf.all.forwarding=0
        ip -4 route flush default
        address "$wan" 198.51.100.1/24
        ip address replace 203.0.113.250/32 dev lo
        ip route replace 203.0.113.1/32 via 198.51.100.2 dev "$wan"
        nft -f - <<RULES
flush ruleset
table inet panoptikon_lab_isp {
    chain input {
        type filter hook input priority filter; policy drop;
        iifname "lo" accept
        ct state established,related accept
        iifname "$wan" ip saddr 198.51.100.2 ip daddr 198.51.100.1 tcp dport 18080 accept
        # Live-root profile: the Gateway reaches the emulator over PPPoE.
        iifname "ppp*" ip saddr 198.51.100.2 ip daddr 198.51.100.1 tcp dport 18080 accept
        iifname "ppp*" ip saddr 198.51.100.2 icmp type echo-request accept
    }
    chain forward {
        type filter hook forward priority filter; policy drop;
    }
}
RULES
        ;;
    gateway)
        wan=$(nic "$2")
        lan=$(nic "$3")
        mgmt=$(nic "$4")
        ip -4 route flush default
        address "$wan" 198.51.100.2/24
        address "$lan" 192.0.2.1/24
        address "$mgmt" 203.0.113.1/24
        ip route replace default via 198.51.100.1 dev "$wan"
        # Keep the synthetic off-lab sentinel routed toward the emulator.
        ip route replace 203.0.113.250/32 via 198.51.100.1 dev "$wan"
        nft -f - <<RULES
flush ruleset
table inet panoptikon_lab {
    counter off_lab {}
    counter wan_drop {}
    counter api_drop {}
    chain input {
        type filter hook input priority filter; policy drop;
        iifname "lo" accept
        iifname "$mgmt" ip saddr { 203.0.113.2, 203.0.113.10 } ip daddr 203.0.113.1 tcp dport 8443 accept
        tcp dport 8443 counter name api_drop drop
        ct state established,related accept
        iifname "$lan" udp dport { 53, 67 } accept
        iifname "$lan" tcp dport 53 accept
        iifname "$wan" tcp dport 18081 counter name wan_drop drop
    }
    chain forward {
        type filter hook forward priority filter; policy drop;
        ct state established,related accept
        iifname "$lan" oifname "$wan" ip daddr 198.51.100.1 tcp dport 18080 accept
        iifname "$lan" counter name off_lab drop
        iifname "$wan" oifname "$lan" ct status dnat ip daddr 192.0.2.10 tcp dport 8080 accept
    }
}
table ip panoptikon_lab_nat {
    chain prerouting {
        type nat hook prerouting priority dstnat;
        iifname "$wan" ip daddr 198.51.100.2 tcp dport 18080 dnat to 192.0.2.10:8080
    }
    chain postrouting {
        type nat hook postrouting priority srcnat;
        oifname "$wan" ip saddr 192.0.2.0/24 masquerade
    }
}
RULES
        sysctl -qw net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=0
        ;;
    gateway-live)
        # Live-root profile: panoptikon-gw owns the firewall, sysctls, DHCP,
        # DNS and the PPPoE WAN. This only brings the NICs up with their lab
        # addresses and removes what the scratch fixture installed.
        wan=$(nic "$2")
        lan=$(nic "$3")
        mgmt=$(nic "$4")
        ip route del default via 198.51.100.1 dev "$wan" 2>/dev/null || true
        ip route del 203.0.113.250/32 via 198.51.100.1 dev "$wan" 2>/dev/null || true
        ip link set "$wan" up
        ip -4 address flush dev "$wan" scope global
        address "$lan" 192.0.2.1/24
        address "$mgmt" 203.0.113.1/24
        nft delete table inet panoptikon_lab 2>/dev/null || true
        nft delete table ip panoptikon_lab_nat 2>/dev/null || true
        ;;
    nic)
        nic "$2"
        ;;
    http)
        # systemd provides one accepted socket on stdin/stdout.
        IFS= read -r -t 2 _ || exit 0
        while IFS= read -r -t 2 header; do
            [[ $header == $'\r' || -z $header ]] && break
        done
        body="$2 ${REMOTE_ADDR:-unknown}"
        printf 'HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s' "${#body}" "$body"
        ;;
    pki)
        umask 077
        cd "$dir/tls"
        # Renew lab-only identities when fewer than 30 days remain.
        if [[ -s ca.crt && -s server.key && -s client.key && -s controller.key && -s denied.key ]] &&
            openssl x509 -checkend 2592000 -noout -in ca.crt &&
            openssl x509 -checkend 2592000 -noout -in server.crt &&
            openssl x509 -checkend 2592000 -noout -in client.crt &&
            openssl x509 -checkend 2592000 -noout -in controller.crt &&
            openssl x509 -checkend 2592000 -noout -in denied.crt; then
            exit 0
        fi
        tmp=$(mktemp -d "$PWD/.pki.XXXXXX")
        trap 'rm -rf -- "$tmp"' EXIT
        cd "$tmp"
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 365 \
            -subj /CN=panoptikon-lab -addext 'basicConstraints=critical,CA:TRUE' \
            -keyout ca.key -out ca.crt
        for identity in server client controller denied; do
            openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
                -subj "/CN=panoptikon-lab-$identity" -keyout "$identity.key" -out "$identity.csr"
            if [[ $identity == server ]]; then
                printf 'extendedKeyUsage=serverAuth\nsubjectAltName=IP:203.0.113.1\n' >ext
            else
                printf 'extendedKeyUsage=clientAuth\n' >ext
            fi
            openssl x509 -req -in "$identity.csr" -CA ca.crt -CAkey ca.key -CAcreateserial \
                -days 365 -extfile ext -out "$identity.crt"
        done
        mv ca.crt {server,client,controller,denied}.{crt,key} "$dir/tls/"
        ;;
    *) exit 2 ;;
esac
