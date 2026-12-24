//! Prefix arithmetic on the checked address strings of the contract.

use std::net::IpAddr;

use routerd_protocol::common::{Ip, Prefix};

/// An address with its prefix length. IPv4 and IPv6 never match each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Net {
    v4: bool,
    address: u128,
    pub len: u8,
}

fn bits(ip: IpAddr) -> (bool, u128) {
    match ip {
        IpAddr::V4(ip) => (true, u32::from(ip).into()),
        IpAddr::V6(ip) => (false, ip.into()),
    }
}

impl Net {
    /// `None` only for text that [`Prefix`] would not have accepted.
    pub fn parse(prefix: &Prefix) -> Option<Self> {
        let (ip, len) = prefix.as_str().split_once('/')?;
        let (v4, address) = bits(ip.parse().ok()?);
        Some(Self {
            v4,
            address,
            len: len.parse().ok()?,
        })
    }

    pub fn host(ip: &Ip) -> Option<Self> {
        let (v4, address) = bits(ip.as_str().parse().ok()?);
        Some(Self {
            v4,
            address,
            len: if v4 { 32 } else { 128 },
        })
    }

    /// The address alone, without its network.
    pub fn to_host(self) -> Self {
        Self {
            len: if self.v4 { 32 } else { 128 },
            ..self
        }
    }

    pub fn is_v4(&self) -> bool {
        self.v4
    }

    /// Address bits, comparable within one family.
    pub fn address(&self) -> u128 {
        self.address
    }

    fn network(&self, len: u8) -> u128 {
        let width: u32 = if self.v4 { 32 } else { 128 };
        self.address
            .checked_shr(width - u32::from(len))
            .unwrap_or(0)
    }

    /// Whether every address of `other` is in this prefix.
    pub fn contains(&self, other: &Self) -> bool {
        self.v4 == other.v4
            && self.len <= other.len
            && self.network(self.len) == other.network(self.len)
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.contains(other) || other.contains(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(text: &str) -> Net {
        Net::parse(&Prefix::new(text).unwrap()).unwrap()
    }

    #[test]
    fn containment_ignores_host_bits_and_separates_families() {
        assert!(net("192.0.2.1/24").contains(&net("192.0.2.200/32")));
        assert!(!net("192.0.2.1/24").contains(&net("192.0.3.0/32")));
        assert!(!net("192.0.2.0/25").contains(&net("192.0.2.0/24")));
        assert!(net("192.0.2.0/25").overlaps(&net("192.0.2.0/24")));
        assert!(net("0.0.0.0/0").contains(&net("203.0.113.9/32")));
        assert!(net("::/0").contains(&net("2001:db8::1/128")));
        assert!(!net("::/0").overlaps(&net("0.0.0.0/0")));
        assert!(net("2001:db8::1/128").contains(&net("2001:db8::1/128")));
    }
}
