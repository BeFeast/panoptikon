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
    /// Without a length it is the single address. `None` if the length is too large.
    pub fn new(ip: IpAddr, len: Option<u8>) -> Option<Self> {
        let (v4, address) = bits(ip);
        let max = if v4 { 32 } else { 128 };
        let len = len.unwrap_or(max);
        (len <= max).then_some(Self { v4, address, len })
    }

    /// `None` only for text that [`Prefix`] would not have accepted.
    pub fn parse(prefix: &Prefix) -> Option<Self> {
        let (ip, len) = prefix.as_str().split_once('/')?;
        Self::new(ip.parse().ok()?, Some(len.parse().ok()?))
    }

    pub fn host(ip: &Ip) -> Option<Self> {
        Self::new(ip.as_str().parse().ok()?, None)
    }

    /// First and last address of the network.
    pub fn bounds(&self) -> (u128, u128) {
        let width: u32 = if self.v4 { 32 } else { 128 };
        let hosts = u128::MAX
            .checked_shr(128 - width + u32::from(self.len))
            .unwrap_or(0);
        (self.address & !hosts, self.address | hosts)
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

    #[test]
    fn bounds_are_the_first_and_the_last_address() {
        for (prefix, first, last) in [
            ("192.0.2.9/24", "192.0.2.0/32", "192.0.2.255/32"),
            ("192.0.2.9/32", "192.0.2.9/32", "192.0.2.9/32"),
            ("0.0.0.0/0", "0.0.0.0/32", "255.255.255.255/32"),
            ("2001:db8::9/126", "2001:db8::8/128", "2001:db8::b/128"),
            ("2001:db8::9/128", "2001:db8::9/128", "2001:db8::9/128"),
        ] {
            let expected = (net(first).address(), net(last).address());
            assert_eq!(net(prefix).bounds(), expected, "{prefix}");
        }
        assert_eq!(net("::/0").bounds(), (0, u128::MAX));
        assert_eq!(Net::new("192.0.2.1".parse().unwrap(), Some(33)), None);
    }
}
