//! Minimal DNS client: one UDP query, parsed answer section. Enough for
//! the API's DNS diagnostics and the DDNS record check; no dependency on
//! `dig` being installed on the gateway.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

pub const TYPES: &[(&str, u16)] = &[
    ("A", 1),
    ("NS", 2),
    ("CNAME", 5),
    ("SOA", 6),
    ("PTR", 12),
    ("MX", 15),
    ("TXT", 16),
    ("AAAA", 28),
];

pub fn type_code(name: &str) -> Option<u16> {
    TYPES
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, c)| *c)
}

fn type_name(code: u16) -> String {
    TYPES
        .iter()
        .find(|(_, c)| *c == code)
        .map(|(n, _)| n.to_string())
        .unwrap_or_else(|| format!("TYPE{code}"))
}

fn rcode_name(c: u8) -> String {
    match c {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => return format!("RCODE{c}"),
    }
    .into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    #[serde(rename = "type")]
    pub rtype: String,
    pub ttl: u32,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub server: String,
    pub name: String,
    #[serde(rename = "type")]
    pub qtype: String,
    pub rcode: String,
    pub authoritative: bool,
    pub truncated: bool,
    pub answers: Vec<Record>,
    pub elapsed_ms: u64,
}

/// `name` for a PTR lookup of an IPv4 address.
pub fn reverse_name(ip: Ipv4Addr) -> String {
    let o = ip.octets();
    format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
}

/// A query name: letters, digits, `-`, `_`, `.`; labels 1..63; max 253.
pub fn valid_name(name: &str) -> bool {
    let n = name.trim_end_matches('.');
    !n.is_empty()
        && n.len() <= 253
        && n.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

pub fn encode_query(id: u16, name: &str, qtype: u16) -> Result<Vec<u8>> {
    if !valid_name(name) {
        bail!("{name:?} is not a valid DNS name");
    }
    let mut m = Vec::with_capacity(64);
    m.extend_from_slice(&id.to_be_bytes());
    m.extend_from_slice(&[0x01, 0x00]); // RD
    m.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QD=1
    for l in name.trim_end_matches('.').split('.') {
        m.push(l.len() as u8);
        m.extend_from_slice(l.as_bytes());
    }
    m.push(0);
    m.extend_from_slice(&qtype.to_be_bytes());
    m.extend_from_slice(&[0, 1]); // IN
    Ok(m)
}

fn u16_at(m: &[u8], i: usize) -> Result<u16> {
    m.get(i..i + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| anyhow!("truncated message"))
}

fn u32_at(m: &[u8], i: usize) -> Result<u32> {
    m.get(i..i + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| anyhow!("truncated message"))
}

/// Read a (possibly compressed) name at `i`; returns it and the offset after it.
fn read_name(m: &[u8], mut i: usize) -> Result<(String, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *m.get(i).ok_or_else(|| anyhow!("truncated name"))? as usize;
        if len == 0 {
            i += 1;
            break;
        }
        if len & 0xc0 == 0xc0 {
            let ptr = (u16_at(m, i)? & 0x3fff) as usize;
            if end.is_none() {
                end = Some(i + 2);
            }
            jumps += 1;
            if jumps > 32 {
                bail!("name compression loop");
            }
            i = ptr;
            continue;
        }
        let l = m
            .get(i + 1..i + 1 + len)
            .ok_or_else(|| anyhow!("truncated label"))?;
        labels.push(String::from_utf8_lossy(l).to_string());
        i += 1 + len;
    }
    let name = if labels.is_empty() {
        ".".to_string()
    } else {
        labels.join(".")
    };
    Ok((name, end.unwrap_or(i)))
}

fn rdata(m: &[u8], rtype: u16, start: usize, len: usize) -> Result<String> {
    let d = m
        .get(start..start + len)
        .ok_or_else(|| anyhow!("truncated rdata"))?;
    Ok(match rtype {
        1 if len == 4 => Ipv4Addr::new(d[0], d[1], d[2], d[3]).to_string(),
        28 if len == 16 => {
            let mut b = [0u8; 16];
            b.copy_from_slice(d);
            Ipv6Addr::from(b).to_string()
        }
        2 | 5 | 12 => read_name(m, start)?.0,
        15 => format!("{} {}", u16_at(m, start)?, read_name(m, start + 2)?.0),
        16 => {
            let mut parts = Vec::new();
            let mut i = 0;
            while i < d.len() {
                let l = d[i] as usize;
                let s = d.get(i + 1..i + 1 + l).unwrap_or_default();
                parts.push(format!("\"{}\"", String::from_utf8_lossy(s)));
                i += 1 + l;
            }
            parts.join(" ")
        }
        6 => {
            let (mname, i) = read_name(m, start)?;
            let (rname, i) = read_name(m, i)?;
            format!(
                "{mname} {rname} {} {} {} {} {}",
                u32_at(m, i)?,
                u32_at(m, i + 4)?,
                u32_at(m, i + 8)?,
                u32_at(m, i + 12)?,
                u32_at(m, i + 16)?
            )
        }
        _ => d.iter().map(|b| format!("{b:02x}")).collect(),
    })
}

/// Parse a response; checks the id.
pub fn parse_response(m: &[u8], id: u16) -> Result<(String, bool, bool, Vec<Record>)> {
    if u16_at(m, 0)? != id {
        bail!("response id does not match");
    }
    let flags = u16_at(m, 2)?;
    let qd = u16_at(m, 4)?;
    let an = u16_at(m, 6)?;
    let mut i = 12;
    for _ in 0..qd {
        let (_, n) = read_name(m, i)?;
        i = n + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        let (name, n) = read_name(m, i)?;
        let rtype = u16_at(m, n)?;
        let ttl = u32_at(m, n + 4)?;
        let len = u16_at(m, n + 8)? as usize;
        let start = n + 10;
        out.push(Record {
            name,
            rtype: type_name(rtype),
            ttl,
            data: rdata(m, rtype, start, len)?,
        });
        i = start + len;
    }
    Ok((
        rcode_name((flags & 0x000f) as u8),
        flags & 0x0400 != 0,
        flags & 0x0200 != 0,
        out,
    ))
}

/// One query over UDP.
pub fn query(server: Ipv4Addr, name: &str, qtype: &str, timeout: Duration) -> Result<Answer> {
    let code = type_code(qtype).ok_or_else(|| anyhow!("unsupported type {qtype}"))?;
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        & 0xffff) as u16;
    let msg = encode_query(id, name, code)?;
    let sock = UdpSocket::bind(("0.0.0.0", 0))?;
    sock.set_read_timeout(Some(timeout))?;
    let start = Instant::now();
    sock.send_to(&msg, SocketAddr::from((server, 53)))?;
    let mut buf = [0u8; 4096];
    loop {
        let (n, from) = sock.recv_from(&mut buf)?;
        if from.ip() != std::net::IpAddr::V4(server) {
            continue;
        }
        let Ok((rcode, aa, tc, answers)) = parse_response(&buf[..n], id) else {
            if start.elapsed() > timeout {
                bail!("no valid answer");
            }
            continue;
        };
        return Ok(Answer {
            server: server.to_string(),
            name: name.trim_end_matches('.').to_string(),
            qtype: type_name(code),
            rcode,
            authoritative: aa,
            truncated: tc,
            answers,
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_parse_roundtrip() {
        let q = encode_query(0x1234, "www.example.test", 1).unwrap();
        // Response: header + question copied + one A answer (compressed name)
        // + one CNAME-free MX answer.
        let mut r = q.clone();
        r[2] = 0x81;
        r[3] = 0x80; // QR RD RA, NOERROR
        r[7] = 2; // AN=2
        r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 10]);
        r.extend_from_slice(&[0xc0, 12, 0, 15, 0, 1, 0, 0, 1, 0, 0, 4, 0, 10, 0xc0, 12]);
        let (rcode, aa, tc, a) = parse_response(&r, 0x1234).unwrap();
        assert_eq!(rcode, "NOERROR");
        assert!(!aa && !tc);
        assert_eq!(a[0].data, "192.0.2.10");
        assert_eq!(a[0].name, "www.example.test");
        assert_eq!(a[0].ttl, 60);
        assert_eq!(a[1].data, "10 www.example.test");
        assert!(parse_response(&r, 1).is_err());
    }

    #[test]
    fn names_are_checked() {
        assert!(valid_name("example.test."));
        assert!(valid_name("_dmarc.example.test"));
        assert!(!valid_name("-x;rm"));
        assert!(!valid_name("a b"));
        assert!(!valid_name(""));
        assert_eq!(
            reverse_name("192.0.2.1".parse().unwrap()),
            "1.2.0.192.in-addr.arpa"
        );
    }

    #[test]
    fn compression_loops_fail() {
        let m = [0xc0u8, 0x00];
        assert!(read_name(&m, 0).is_err());
    }
}
