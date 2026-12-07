//! Which destinations are closed to every sandbox: every IPv4 address that
//! is not a public one, and every IPv6 address (the sandboxes have no IPv6
//! path yet). The relay decides with this list (and closes the host's own
//! addresses and the networks it is on or has a route to besides); the
//! guest tools mirror the IPv4 list into the guest's nftables, so that a
//! closed destination gives "connection refused" at once rather than a
//! connection accepted and then reset (the relay still decides: the guest
//! is not trusted).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

/// A network: an address and how many of its leading bits count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Network {
    address: IpAddr,
    prefix: u8,
}

impl Network {
    /// `None` if `prefix` is longer than the address.
    pub fn new(address: IpAddr, prefix: u8) -> Option<Self> {
        let bits = if address.is_ipv4() { 32 } else { 128 };
        (prefix <= bits).then_some(Self { address, prefix })
    }

    const fn v4(a: u8, b: u8, c: u8, d: u8, prefix: u8) -> Self {
        Self { address: IpAddr::V4(Ipv4Addr::new(a, b, c, d)), prefix }
    }

    pub fn address(&self) -> IpAddr {
        self.address
    }

    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether `ip` lies in this network; an address of the other family
    /// never does.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.address, ip) {
            (IpAddr::V4(network), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix)).unwrap_or(0);
                u32::from(network) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(ip)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.prefix)).unwrap_or(0);
                u128::from(network) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix)
    }
}

/// The closed IPv4 networks (IANA's special-purpose registry, everything
/// not globally reachable, and some that are but lead nowhere an agent
/// needs). Mirrored into the guest's nftables.
pub const CLOSED_V4: [Network; 15] = [
    // "This network".
    Network::v4(0, 0, 0, 0, 8),
    // Private.
    Network::v4(10, 0, 0, 0, 8),
    // Shared address space (carrier-grade NAT).
    Network::v4(100, 64, 0, 0, 10),
    // Loopback.
    Network::v4(127, 0, 0, 0, 8),
    // Link-local, where clouds keep their metadata service.
    Network::v4(169, 254, 0, 0, 16),
    // Private.
    Network::v4(172, 16, 0, 0, 12),
    // IETF protocol assignments.
    Network::v4(192, 0, 0, 0, 24),
    // Documentation (TEST-NET-1).
    Network::v4(192, 0, 2, 0, 24),
    // The 6to4 relays' anycast (deprecated).
    Network::v4(192, 88, 99, 0, 24),
    // Private.
    Network::v4(192, 168, 0, 0, 16),
    // Benchmarking; the guest's own dummy address lies here.
    Network::v4(198, 18, 0, 0, 15),
    // Documentation (TEST-NET-2, TEST-NET-3).
    Network::v4(198, 51, 100, 0, 24),
    Network::v4(203, 0, 113, 0, 24),
    // Multicast.
    Network::v4(224, 0, 0, 0, 4),
    // Reserved, and the broadcast address.
    Network::v4(240, 0, 0, 0, 4),
];

/// The address a connection to `ip` reaches: an IPv4-mapped IPv6 address
/// (`::ffff:a.b.c.d`) is the IPv4 address, and is judged as that.
pub fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// Whether `ip` is closed to every sandbox: an IPv4 address in
/// [`CLOSED_V4`], or any IPv6 address but an IPv4-mapped one, which is
/// judged as its IPv4 address.
///
/// The first version has no IPv6 path: the guest tools read only IPv4
/// destinations and DNS answers AAAA empty. Nor could the relay tell a
/// host's IPv6 LAN from the internet: an address handed out by DHCPv6 is a
/// `/128` while its whole `/64` is on the link, and the LAN beside it is
/// often another `/64` of the same delegated prefix.
pub fn closed(ip: IpAddr) -> bool {
    match canonical(ip) {
        ip @ IpAddr::V4(_) => CLOSED_V4.iter().any(|network| network.contains(ip)),
        IpAddr::V6(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn every_closed_range_is_closed_at_its_edges_and_inside() {
        for network in CLOSED_V4 {
            let IpAddr::V4(first) = network.address() else { unreachable!() };
            let size = 1u64 << (32 - network.prefix());
            let last = Ipv4Addr::from((u64::from(u32::from(first)) + size - 1) as u32);
            let middle = Ipv4Addr::from((u64::from(u32::from(first)) + size / 2) as u32);
            for inside in [first, middle, last] {
                assert!(closed(IpAddr::V4(inside)), "{inside} in {network}");
                // The same address mapped into IPv6 too.
                assert!(closed(IpAddr::V6(inside.to_ipv6_mapped())), "{inside} mapped");
            }
        }
    }

    #[test]
    fn what_the_prototype_refused_is_refused() {
        for text in [
            "0.0.0.0",
            "10.0.2.2",
            "10.0.2.15",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.17.0.1",
            "172.31.255.255",
            "192.0.0.9",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.7",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "::8.8.8.8",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "100::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "3fff::1",
            "5f00::1",
            "4000::1",
            "1fff:ffff::1",
        ] {
            assert!(closed(ip(text)), "{text} is open");
        }
    }

    #[test]
    fn public_addresses_are_open() {
        for text in [
            "1.1.1.1",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "104.16.3.35",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "192.0.3.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "::ffff:8.8.8.8",
        ] {
            assert!(!closed(ip(text)), "{text} is closed");
        }
    }

    /// No IPv6 path: a global unicast address is as closed as any other,
    /// also one beside the host's own prefix, which the relay cannot tell
    /// from the internet.
    #[test]
    fn every_ipv6_address_is_closed_but_mapped_ones() {
        for text in [
            "2606:4700:4700::1111",
            "2a00:1450:4001::200e",
            "2001:200::1",
            "2003::1",
            "3ffe::1",
            "2a02:8070:a1:b201::23",
            "2a02:8070:a1:b200::10",
        ] {
            assert!(closed(ip(text)), "{text} is open");
        }
        assert!(!closed(ip("::ffff:1.1.1.1")));
        assert!(closed(ip("::ffff:192.168.1.1")));
    }

    #[test]
    fn mapped_addresses_are_their_ipv4_address() {
        assert_eq!(canonical(ip("::ffff:1.2.3.4")), ip("1.2.3.4"));
        assert_eq!(canonical(ip("::1.2.3.4")), ip("::1.2.3.4"));
        assert_eq!(canonical(ip("2001:4860::1")), ip("2001:4860::1"));
    }

    #[test]
    fn networks_contain_what_their_prefix_says() {
        let lan = Network::new(ip("192.168.1.10"), 24).unwrap();
        assert!(lan.contains(ip("192.168.1.200")));
        assert!(!lan.contains(ip("192.168.2.1")));
        assert!(!lan.contains(ip("::ffff:192.168.1.1")), "another family");
        let everything = Network::new(ip("0.0.0.0"), 0).unwrap();
        assert!(everything.contains(ip("8.8.8.8")));
        let one = Network::new(ip("8.8.8.8"), 32).unwrap();
        assert!(one.contains(ip("8.8.8.8")) && !one.contains(ip("8.8.8.9")));
        let six = Network::new(ip("2001:db8:1::5"), 64).unwrap();
        assert!(six.contains(ip("2001:db8:1::ffff")) && !six.contains(ip("2001:db8:2::1")));
        assert!(Network::new(ip("::"), 0).unwrap().contains(ip("ff02::1")));
        assert!(Network::new(ip("::1"), 128).unwrap().contains(ip("::1")));
        assert_eq!(Network::new(ip("1.2.3.4"), 33), None);
        assert_eq!(Network::new(ip("::1"), 129), None);
        assert_eq!(lan.to_string(), "192.168.1.10/24");
        assert_eq!(lan.address(), ip("192.168.1.10"));
    }
}
