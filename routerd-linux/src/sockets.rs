//! The TCP connections and the addresses of this host, for the path evidence of a co-located
//! Core.
//!
//! [`HostSockets`] reads `/proc/net/tcp` and `/proc/net/tcp6` at every question, and for the
//! addresses `/proc/net/fib_trie` and `/proc/net/if_inet6`. It opens no socket, starts no
//! program and needs no privilege. It sees the network namespace of this process, so Core has
//! to be in the same one.
//!
//! # What it cannot tell
//!
//! The kernel shows no time at which a connection was accepted. That time is the word of
//! Core, and the engine compares it with the apply. The evidence is against accidents: a
//! hostile Core is stopped by the signed approval.
//!
//! The addresses are those of this network namespace. A proxy in a container has an address of
//! its own, and to the kernel that is another machine. Such a network must not be a peer of a
//! management path. A whole IPv6 prefix that is routed to this host (`ip -6 route add local`) is
//! not in the list either. For IPv4 it is.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use routerd_engine::confirm::SocketTable;
use routerd_protocol::common::Prefix;
use routerd_protocol::transaction::PathEvidence;
use routerd_protocol::{ErrorCode, ProtocolError};

/// The IPv4 routes of the kernel, with those to the device itself.
const ROUTES_V4: &str = "/proc/net/fib_trie";
/// Exists exactly if the kernel has IPv6.
const ADDRESSES_V6: &str = "/proc/net/if_inet6";
/// The files with connections.
const TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
/// More than 100 000 connections.
const MAX_TABLE: u64 = 32 * 1024 * 1024;
/// `TCP_ESTABLISHED` of the kernel.
const ESTABLISHED: &str = "01";

/// One established connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Connection {
    local: (IpAddr, u16),
    peer: IpAddr,
}

fn is_hex(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An address as the kernel writes it: words of 32 bits, whose bytes are in the order of the
/// network and which are printed as numbers of this host. An IPv4 address in the IPv6 table
/// is the same as in the other one.
fn parse_address(text: &str) -> Option<IpAddr> {
    if !is_hex(text) {
        return None;
    }
    let word = |i: usize| {
        let digits = text.get(8 * i..8 * i + 8)?;
        Some(u32::from_str_radix(digits, 16).ok()?.to_ne_bytes())
    };
    match text.len() {
        8 => Some(IpAddr::from(word(0)?)),
        32 => {
            let words = [word(0)?, word(1)?, word(2)?, word(3)?].concat();
            let bytes: [u8; 16] = words.try_into().ok()?;
            Some(IpAddr::V6(Ipv6Addr::from(bytes)).to_canonical())
        }
        _ => None,
    }
}

/// A port as the kernel writes it: four digits, and no sign, which Rust would take.
fn parse_port(text: &str) -> Option<u16> {
    let is_port = text.len() == 4 && is_hex(text);
    is_port.then(|| u16::from_str_radix(text, 16).ok())?
}

fn parse_end(text: &str) -> Option<(IpAddr, u16)> {
    let (address, port) = text.split_once(':')?;
    Some((parse_address(address)?, parse_port(port)?))
}

/// The established connections of a table. A line that says anything else is skipped, so a
/// table in another format has no connections.
fn parse(table: &str) -> impl Iterator<Item = Connection> + '_ {
    table.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        // The number of the line.
        fields.next()?.strip_suffix(':')?;
        let (local, (peer, _)) = (parse_end(fields.next()?)?, parse_end(fields.next()?)?);
        (fields.next()? == ESTABLISHED).then_some(Connection { local, peer })
    })
}

fn has(table: &str, path: &PathEvidence) -> bool {
    let address = |text: &str| text.parse::<IpAddr>().ok().map(|ip| ip.to_canonical());
    let ends = address(path.local_address.as_str()).zip(address(path.peer_address.as_str()));
    ends.is_some_and(|(local, peer)| {
        let wanted = Connection {
            local: (local, path.local_port.get()),
            peer,
        };
        parse(table).any(|found| found == wanted)
    })
}

/// Every IPv4 prefix whose addresses are on this host. The kernel has such a route for each
/// address of an interface that is up, whoever added it.
///
/// Other tables than `main` and `local` count only with single addresses. A VRF has its own
/// there. A transparent proxy has a route for all of IPv4 there, and that is no address.
///
/// Each prefix once: a kernel without policy routing shows the same routes in both tables.
/// `None` if there is not one, because then the format is not the known one.
fn own_v4(table: &str) -> Option<BTreeSet<(IpAddr, u8)>> {
    let mut own = BTreeSet::new();
    let (mut is_main, mut leaf) = (false, None);
    for line in table.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_suffix(':') {
            (is_main, leaf) = (matches!(name, "Main" | "Local"), None);
        } else if line.starts_with("+--") {
            // An inner node, which has no routes.
            leaf = None;
        } else if let Some(address) = line.strip_prefix("|-- ") {
            leaf = Some(address.parse::<Ipv4Addr>().ok()?);
        } else if let Some(route) = line.strip_prefix('/') {
            let mut fields = route.split_ascii_whitespace();
            let length: u8 = fields.next()?.parse().ok()?;
            let is_local = fields.nth(1)? == "LOCAL";
            if is_local && (length == 32 || is_main) {
                own.insert((leaf?.into(), length));
            }
        }
    }
    (!own.is_empty()).then_some(own)
}

/// Every IPv6 address of this host, one in a line. `None` for a line in another form.
fn own_v6(table: &str) -> Option<Vec<(IpAddr, u8)>> {
    let address = |line: &str| {
        let text = line.split_ascii_whitespace().next()?;
        let digits = (text.len() == 32 && is_hex(text)).then_some(text)?;
        let bits = u128::from_str_radix(digits, 16).ok()?;
        Some((IpAddr::from(bits.to_be_bytes()), 128))
    };
    table.lines().map(address).collect()
}

fn read(path: &str) -> io::Result<String> {
    let mut text = String::new();
    let read = File::open(path)?
        .take(MAX_TABLE + 1)
        .read_to_string(&mut text)? as u64;
    if read > MAX_TABLE {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(text)
}

/// The connections of the host this process runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostSockets;

impl SocketTable for HostSockets {
    /// The time in the evidence is not checked here, see the [module documentation](self). A
    /// table that cannot be read has no connections.
    fn is_established(&self, path: &PathEvidence) -> bool {
        TABLES
            .iter()
            .any(|table| read(table).is_ok_and(|table| has(&table, path)))
    }

    fn own_addresses(&self) -> Result<Vec<Prefix>, ProtocolError> {
        let unknown = |file| {
            let message = format!("the addresses in {file} cannot be read");
            ProtocolError::new(ErrorCode::AdapterCheckFailed, message)
        };
        let v4 = read(ROUTES_V4).ok().and_then(|table| own_v4(&table));
        let v4 = v4.ok_or_else(|| unknown(ROUTES_V4))?;
        let mut own: Vec<_> = v4.into_iter().collect();
        match read(ADDRESSES_V6) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            table => {
                let v6 = table.ok().and_then(|table| own_v6(&table));
                own.extend(v6.ok_or_else(|| unknown(ADDRESSES_V6))?);
            }
        }
        own.into_iter()
            .map(|(ip, length)| Prefix::new(format!("{ip}/{length}")))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};

    use routerd_protocol::common::{Ip, Port};

    use super::*;

    fn evidence(peer: &str, local: &str, port: u16) -> PathEvidence {
        PathEvidence {
            local_address: Ip::new(local).unwrap(),
            local_port: Port::new(port).unwrap(),
            peer_address: Ip::new(peer).unwrap(),
            accepted_boot_ms: 1,
        }
    }

    /// Recorded on x86-64. The addresses were replaced by those for documentation.
    #[cfg(target_endian = "little")]
    #[test]
    fn a_recorded_table_has_its_established_connections_and_no_others() {
        let v4 = include_str!("../tests/fixtures/proc-net-tcp.txt");
        let v6 = include_str!("../tests/fixtures/proc-net-tcp6.txt");
        for (table, peer, local, port) in [
            (v4, "192.0.2.50", "192.0.2.1", 443),
            (v4, "::ffff:192.0.2.50", "::ffff:192.0.2.1", 443),
            (v4, "127.0.0.1", "127.0.0.1", 46655),
            (v6, "2001:db8::50", "2001:db8::1", 443),
            // On a socket for both families.
            (v6, "192.0.2.51", "192.0.2.1", 8443),
            (v6, "::1", "::1", 48331),
        ] {
            assert!(has(table, &evidence(peer, local, port)), "{peer} {local}");
        }
        for (table, peer, local, port) in [
            // It listens, it has just ended, and it has not begun yet.
            (v4, "0.0.0.0", "0.0.0.0", 443),
            (v4, "192.0.2.52", "192.0.2.1", 443),
            (v4, "192.0.2.53", "192.0.2.1", 443),
            // The port, one of the addresses, and both in the wrong order.
            (v4, "192.0.2.50", "192.0.2.1", 22),
            (v4, "192.0.2.51", "192.0.2.1", 443),
            (v4, "192.0.2.50", "192.0.2.2", 443),
            (v4, "192.0.2.1", "192.0.2.50", 443),
            (v4, "50.2.0.192", "1.2.0.192", 443),
            (v6, "2001:db8::51", "2001:db8::1", 443),
            (v6, "192.0.2.51", "192.0.2.1", 443),
        ] {
            assert!(!has(table, &evidence(peer, local, port)), "{peer} {local}");
        }
        assert_eq!(parse(v4).count(), 3);
        assert_eq!(parse(v6).count(), 4);
    }

    #[test]
    fn a_line_in_another_form_is_no_connection() {
        let good = "0: 0100007F:01BB 0100007F:D8CE 01 rest";
        assert_eq!(parse(good).count(), 1);
        for bad in [
            "",
            "0:",
            "0: 0100007F:01BB",
            "0: 0100007F:01BB 0100007F:D8CE",
            "0 0100007F:01BB 0100007F:D8CE 01",
            "0: 0100007F 0100007F:D8CE 01",
            "0: 0100007:01BB 0100007F:D8CE 01",
            "0: +100007F:01BB 0100007F:D8CE 01",
            "0: 0100007F:101BB 0100007F:D8CE 01",
            "0: 0100007F:001BB 0100007F:D8CE 01",
            "0: 0100007F:1BB 0100007F:D8CE 01",
            "0: 0100007F:+1BB 0100007F:D8CE 01",
            "0: 0100007F: 0100007F:D8CE 01",
            "0: 0100007F:01BB 0100007F:8CE 01",
            "0: 0100007F:01BB 0100007F:+8CE 01",
            "0: 0100007F:01BB 0100007F:D8CE 1",
            "0: 0100007\u{e9}:01BB 0100007F:D8CE 01",
            "0: 0100007F0100007F:01BB 0100007F:D8CE 01",
        ] {
            assert_eq!(parse(bad).count(), 0, "{bad}");
        }
    }

    const FIB: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     |-- 192.0.2.0
        /24 link UNICAST
Local:
  +-- 0.0.0.0/0 3 0 5
     |-- 127.0.0.0
        /8 host LOCAL
     |-- 192.0.2.1
        /32 host LOCAL
        /32 link UNICAST
     |-- 192.0.2.255
        /32 link BROADCAST
     |-- 203.0.113.7
        /32 host LOCAL
Id 100:
     |-- 0.0.0.0
        /0 host LOCAL
     |-- 198.51.100.9
        /32 host LOCAL
";

    #[test]
    fn the_own_addresses_are_the_local_routes() {
        let own: Vec<String> = own_v4(FIB)
            .unwrap()
            .into_iter()
            .map(|(ip, length)| format!("{ip}/{length}"))
            .collect();
        let expected = [
            "127.0.0.0/8",
            "192.0.2.1/32",
            "198.51.100.9/32",
            "203.0.113.7/32",
        ];
        assert_eq!(own, expected);
        // Nothing at all, no local route, and lines that are cut or hold something else.
        for bad in [
            "",
            "Main:\n|-- 192.0.2.0\n/24 link UNICAST",
            "Local:\n/32 host LOCAL",
            "Local:\n|-- 192.0.2\n/32 host LOCAL",
            "Local:\n|-- 192.0.2.1\n/x host LOCAL",
            "Local:\n|-- 192.0.2.1\n/32 host",
            "Local:\n|-- 192.0.2.1\n+-- 192.0.2.0/24 2 0 2\n/32 host LOCAL",
        ] {
            assert_eq!(own_v4(bad), None, "{bad}");
        }

        let line = "20010db8000000000000000000000009 04 80 00 80     wg0\n";
        let expected = ("2001:db8::9".parse().unwrap(), 128);
        assert_eq!(own_v6(line), Some(vec![expected]));
        assert_eq!(own_v6(""), Some(Vec::new()));
        for bad in [
            "\n",
            "2001:db8::9 04 80",
            "+0010db8000000000000000000000009 04",
        ] {
            assert_eq!(own_v6(bad), None, "{bad}");
        }
    }

    /// The real files. The kernel picks the address that this host has towards another
    /// network, whoever has configured it. No packet is sent.
    #[test]
    fn every_address_that_the_kernel_uses_is_an_own_one() {
        let own: Vec<String> = HostSockets
            .own_addresses()
            .unwrap()
            .iter()
            .map(|prefix| prefix.as_str().to_owned())
            .collect();
        assert!(own.contains(&"127.0.0.1/32".to_owned()), "{own:?}");
        for (any, other, length) in [
            ("0.0.0.0:0", "192.0.2.1:9", 32),
            ("[::]:0", "[2001:db8::1]:9", 128),
        ] {
            let Ok(socket) = UdpSocket::bind(any) else {
                continue;
            };
            // Without a route there is no such address.
            if socket.connect(other).is_ok() {
                let ip = socket.local_addr().unwrap().ip();
                assert!(own.contains(&format!("{ip}/{length}")), "{ip} {own:?}");
            }
        }
    }

    /// The real files, with a connection of this process on each kind of socket.
    #[test]
    fn a_connection_of_this_host_is_found_while_it_lasts() {
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let Ok(listener) = TcpListener::bind(address.parse::<SocketAddr>().unwrap()) else {
                // A host without IPv6.
                assert_ne!(address, "127.0.0.1:0");
                continue;
            };
            let own = listener.local_addr().unwrap();
            let ip = own.ip().to_string();
            let path = evidence(&ip, &ip, own.port());
            assert!(!HostSockets.is_established(&path), "it only listens");
            let client = TcpStream::connect(own).unwrap();
            let (server, _) = listener.accept().unwrap();
            assert!(HostSockets.is_established(&path));
            // Not only closed: a program that another test starts at this moment has a copy of
            // the socket until its `execve`, and the connection would last as long as that.
            server.shutdown(Shutdown::Both).unwrap();
            drop(server);
            drop(client);
            assert!(!HostSockets.is_established(&path));
        }
    }
}
