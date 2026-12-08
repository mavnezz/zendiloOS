//! Which destinations are closed to a sandbox: every IPv4 address that is
//! not a public one, and every IPv6 address (the sandboxes have no IPv6
//! path yet). The relay decides with this list (and closes the host's own
//! addresses and the networks it is on or has a route to besides), and
//! with what is opened to the sandbox ([`Opening`]) but never where
//! [`NEVER_OPEN_V4`] says; the guest tools mirror that last list into the
//! guest's nftables, so that such a destination gives "connection refused"
//! at once rather than a connection accepted and then reset (the relay
//! still decides: the guest is not trusted).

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
/// needs), unless opened to a sandbox.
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

/// IPv4 networks no opening opens: "this network", the loopback (where
/// the host's own services listen for it alone), link-local (where clouds
/// keep their metadata service), multicast, and the reserved range with
/// the broadcast address. Mirrored into the guest's nftables.
pub const NEVER_OPEN_V4: [Network; 5] = [
    Network::v4(0, 0, 0, 0, 8),
    Network::v4(127, 0, 0, 0, 8),
    Network::v4(169, 254, 0, 0, 16),
    Network::v4(224, 0, 0, 0, 4),
    Network::v4(240, 0, 0, 0, 4),
];

/// The widest network an opening names.
pub const WIDEST_OPENING: u8 = 8;
/// The most openings one sandbox has.
pub const MAX_OPENINGS: usize = 64;

/// Whether an opening can open `ip`: an IPv4 address (an IPv4-mapped one
/// as such) outside [`NEVER_OPEN_V4`].
pub fn openable(ip: IpAddr) -> bool {
    match canonical(ip) {
        ip @ IpAddr::V4(_) => !NEVER_OPEN_V4.iter().any(|network| network.contains(ip)),
        IpAddr::V6(_) => false,
    }
}

/// A destination opened to one sandbox although the rules close it (a
/// host or network in the LAN, a VPN's, Docker's): an IPv4 address or
/// network, `/8` at the widest, never touching [`NEVER_OPEN_V4`], with all
/// its ports or one. Written `192.168.1.20`, `192.168.1.0/24`,
/// `192.168.1.20:5432` or `192.168.1.0/24:5432`; the address is the
/// network's first, its host bits cleared.
///
/// An address of the host itself opens only by an opening with a port,
/// and never on a port of the host's own services: the relay decides that
/// with what it knows of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Opening {
    network: Network,
    port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpeningError {
    #[error(
        "an opening is an IPv4 address or network, with a port or without: 192.168.1.20, 192.168.1.0/24, 192.168.1.20:5432"
    )]
    Malformed,
    #[error("an opening names a network of /{WIDEST_OPENING} to /32")]
    Prefix,
    #[error("an opening's port is 1 to 65535")]
    Port,
    #[error("the loopback, link-local, multicast and reserved addresses are never opened")]
    NeverOpen,
}

impl Opening {
    pub fn new(address: Ipv4Addr, prefix: u8, port: Option<u16>) -> Result<Self, OpeningError> {
        if !(WIDEST_OPENING..=32).contains(&prefix) {
            return Err(OpeningError::Prefix);
        }
        if port == Some(0) {
            return Err(OpeningError::Port);
        }
        let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
        let first = Ipv4Addr::from(u32::from(address) & mask);
        let network = Network { address: IpAddr::V4(first), prefix };
        let touches = |never: &Network| never.contains(network.address) || network.contains(never.address);
        if NEVER_OPEN_V4.iter().any(touches) {
            return Err(OpeningError::NeverOpen);
        }
        Ok(Self { network, port })
    }

    /// An opening as people write it, spaces around it dropped.
    pub fn parse(text: &str) -> Result<Self, OpeningError> {
        let text = text.trim();
        let (rest, port) = match text.rsplit_once(':') {
            Some((rest, port)) => {
                let digits = !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit());
                let port = digits.then(|| port.parse::<u16>().ok()).flatten().ok_or(OpeningError::Port)?;
                (rest, Some(port))
            }
            None => (text, None),
        };
        let (address, prefix) = match rest.split_once('/') {
            Some((address, prefix)) => {
                let digits =
                    !prefix.is_empty() && prefix.len() <= 2 && prefix.bytes().all(|b| b.is_ascii_digit());
                let prefix =
                    digits.then(|| prefix.parse::<u8>().ok()).flatten().ok_or(OpeningError::Prefix)?;
                (address, prefix)
            }
            None => (rest, 32),
        };
        let address = address.parse::<Ipv4Addr>().map_err(|_| OpeningError::Malformed)?;
        Self::new(address, prefix, port)
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Whether it opens `port` of `ip` (an IPv4-mapped address as its IPv4
    /// address).
    pub fn opens(&self, ip: IpAddr, port: u16) -> bool {
        self.network.contains(canonical(ip)) && self.port.is_none_or(|own| own == port)
    }
}

impl fmt::Display for Opening {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.network.prefix {
            32 => write!(f, "{}", self.network.address)?,
            prefix => write!(f, "{}/{prefix}", self.network.address)?,
        }
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

impl std::str::FromStr for Opening {
    type Err = OpeningError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl serde::Serialize for Opening {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Opening {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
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

    fn opening(text: &str) -> Opening {
        Opening::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    #[test]
    fn openings_are_read_as_people_write_them_and_written_alike() {
        for (text, written) in [
            ("192.168.1.20", "192.168.1.20"),
            (" 192.168.1.20:5432 ", "192.168.1.20:5432"),
            ("192.168.1.0/24", "192.168.1.0/24"),
            ("192.168.1.77/24", "192.168.1.0/24"),
            ("10.0.0.0/8:22", "10.0.0.0/8:22"),
            ("100.64.0.0/10", "100.64.0.0/10"),
            ("172.17.0.2:5432", "172.17.0.2:5432"),
            ("203.0.114.7/32", "203.0.114.7"),
            ("8.8.8.8:65535", "8.8.8.8:65535"),
        ] {
            let read = opening(text);
            assert_eq!(read.to_string(), written, "{text}");
            assert_eq!(opening(&read.to_string()), read, "{text} again");
        }
        let lan = opening("192.168.1.77/24:445");
        assert_eq!(lan.network(), Network::new(ip("192.168.1.0"), 24).unwrap());
        assert_eq!(lan.port(), Some(445));
        assert_eq!(opening("192.168.1.1").port(), None);
    }

    #[test]
    fn malformed_and_never_open_openings_are_refused() {
        for (text, error) in [
            ("", OpeningError::Malformed),
            ("nas.local", OpeningError::Malformed),
            ("192.168.1", OpeningError::Malformed),
            ("192.168.1.256", OpeningError::Malformed),
            ("fd00::1", OpeningError::Malformed),
            ("[fd00::1]:22", OpeningError::Malformed),
            ("::ffff:192.168.1.1", OpeningError::Port),
            ("192.168.1.1:", OpeningError::Port),
            ("192.168.1.1:0", OpeningError::Port),
            ("192.168.1.1:65536", OpeningError::Port),
            ("192.168.1.1:+22", OpeningError::Port),
            ("192.168.1.1: 22", OpeningError::Port),
            ("192.168.1.1/", OpeningError::Prefix),
            ("192.168.1.1/33", OpeningError::Prefix),
            ("10.0.0.0/7", OpeningError::Prefix),
            ("0.0.0.0/0", OpeningError::Prefix),
            ("192.168.1.1/024", OpeningError::Prefix),
            ("127.0.0.1", OpeningError::NeverOpen),
            ("127.0.0.1:5432", OpeningError::NeverOpen),
            ("0.0.0.0", OpeningError::NeverOpen),
            ("169.254.169.254", OpeningError::NeverOpen),
            ("169.0.0.0/8", OpeningError::NeverOpen),
            ("224.0.0.251:5353", OpeningError::NeverOpen),
            ("255.255.255.255", OpeningError::NeverOpen),
            ("239.0.0.0/8", OpeningError::NeverOpen),
        ] {
            assert_eq!(Opening::parse(text), Err(error), "{text}");
        }
        // Beside the never-open ranges, not in them.
        for text in ["126.255.255.255", "128.0.0.0/8", "169.253.0.0/16", "223.255.255.255"] {
            assert!(Opening::parse(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn an_opening_opens_its_network_and_its_port() {
        let host = opening("192.168.1.20");
        assert!(host.opens(ip("192.168.1.20"), 22));
        assert!(host.opens(ip("::ffff:192.168.1.20"), 443));
        assert!(!host.opens(ip("192.168.1.21"), 22));
        let port = opening("192.168.1.20:5432");
        assert!(port.opens(ip("192.168.1.20"), 5432));
        assert!(!port.opens(ip("192.168.1.20"), 5433));
        let lan = opening("192.168.1.0/24");
        assert!(lan.opens(ip("192.168.1.1"), 80) && lan.opens(ip("192.168.1.255"), 1));
        assert!(!lan.opens(ip("192.168.2.1"), 80));
        assert!(!lan.opens(ip("fd00::1"), 80));
    }

    #[test]
    fn what_an_opening_can_open() {
        for text in
            ["192.168.1.1", "10.0.0.1", "100.64.0.1", "172.17.0.2", "203.0.114.7", "::ffff:192.168.1.1"]
        {
            assert!(openable(ip(text)), "{text}");
        }
        for text in
            ["127.0.0.1", "0.0.0.0", "169.254.169.254", "224.0.0.251", "255.255.255.255", "fd00::1", "::1"]
        {
            assert!(!openable(ip(text)), "{text}");
        }
    }

    #[test]
    fn openings_go_as_strings() {
        let openings = vec![opening("192.168.1.20:5432"), opening("10.0.0.0/8")];
        let json = serde_json::to_string(&openings).unwrap();
        assert_eq!(json, r#"["192.168.1.20:5432","10.0.0.0/8"]"#);
        assert_eq!(serde_json::from_str::<Vec<Opening>>(&json).unwrap(), openings);
        assert!(serde_json::from_str::<Opening>(r#""127.0.0.1""#).is_err());
        assert!(serde_json::from_str::<Opening>("42").is_err());
    }
}
