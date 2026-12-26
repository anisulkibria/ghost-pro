//! Addresses on a network, and ranges of them.
use std::net::IpAddr;

/// One address or a range of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range(IpAddr, u8);

impl Range {
    pub fn parse(text: &str) -> Option<Self> {
        let (ip, bits) = match text.trim().split_once('/') {
            Some((ip, bits)) => (ip, Some(bits.trim().parse::<u8>().ok()?)),
            None => (text.trim(), None),
        };
        let ip = plain(ip.trim().parse().ok()?);
        let most = if ip.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(most);
        (bits <= most).then_some(Range(ip, bits))
    }

    pub fn has(&self, ip: IpAddr) -> bool {
        let same = |a: &[u8], b: &[u8]| {
            let (whole, rest) = (self.1 as usize / 8, self.1 % 8);
            a[..whole] == b[..whole] && (rest == 0 || (a[whole] ^ b[whole]) >> (8 - rest) == 0)
        };
        match (self.0, plain(ip)) {
            (IpAddr::V4(a), IpAddr::V4(b)) => same(&a.octets(), &b.octets()),
            (IpAddr::V6(a), IpAddr::V6(b)) => same(&a.octets(), &b.octets()),
            _ => false,
        }
    }
}

/// An IPv4 address that arrived over IPv6, as IPv4.
pub fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Whether an address is one of a private network or of this machine: what
/// stands in front of a server there is part of the installation, not a
/// visitor.
pub fn is_inside(ip: IpAddr) -> bool {
    match plain(ip) {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || v.segments()[0] & 0xfe00 == 0xfc00 || v.segments()[0] & 0xffc0 == 0xfe80,
    }
}
