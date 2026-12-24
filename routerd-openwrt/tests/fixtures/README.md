# Recorded OpenWrt output

`uci show`, `ubus call` and `openwrt_release` come from the programs of the official
OpenWrt 25.12.7 x86-64 root file system. They ran in an unprivileged network namespace,
with documentation addresses and made-up configurations:

- `er605-v1`: the default firewall and DHCP configuration, WAN over DHCP.
- `arm64`: PPPoE, a guest network on a VLAN, port forwards, reservations and DNS names.

**No file is from the hardware it is named after.** These parts were edited, after the
OpenWrt sources:

- board, target, memory, flash, mounts and kernel modules. The sizes are plausible for
  16 MiB NOR with 128 MiB of RAM (TP-Link ER605 V1) and for 1 GiB of RAM with NAND
  (OpenWrt One). They are not measurements.
- the WAN interfaces, which show a lease and a session that a namespace cannot have.
- `dnsmasq` as running. MAC addresses are replaced, and long device and service entries
  are shortened.

Values that contain `MARKER` stand for secrets. A test checks that none gets out.
