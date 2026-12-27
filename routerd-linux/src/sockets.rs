//! The TCP connections of this host, for the path evidence of a co-located Core.
//!
//! [`HostSockets`] reads `/proc/net/tcp` and `/proc/net/tcp6` at every question. It opens no
//! socket and needs no privilege. It sees the network namespace of this process, so Core has
//! to be in the same one.
//!
//! # What it cannot tell
//!
//! The kernel shows no time at which a connection was accepted. That time is the word of
//! Core, and the engine compares it with the apply. The evidence is against accidents: a
//! hostile Core is stopped by the signed approval.

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, Ipv6Addr};

use routerd_engine::confirm::SocketTable;
use routerd_protocol::transaction::PathEvidence;

/// The only files this reads.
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
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener, TcpStream};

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
            // The end that closes first is in TIME-WAIT, and the other one is gone.
            drop(server);
            drop(client);
            assert!(!HostSockets.is_established(&path));
        }
    }
}
