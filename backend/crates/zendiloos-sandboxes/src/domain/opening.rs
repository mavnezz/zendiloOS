//! What is opened to a sandbox although the relay's rules close it
//! (docs/architecture.md, 4.18): hosts and networks in the LAN, a VPN's or
//! Docker's, with all their ports or one; the NAS itself only on a port
//! named, never on one of its own services' (the relay decides that). The
//! relay reads the same words (`zendiloos_sandbox_proto::address::Opening`).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

use super::Invalid;

/// The most openings one sandbox has.
pub const MAX_OPENINGS: usize = 64;
/// The widest network an opening names.
pub const WIDEST_OPENING: u8 = 8;

/// IPv4 networks no opening opens: "this network", the loopback (where the
/// NAS's own services listen for it alone), link-local (where clouds keep
/// their metadata service), multicast, and the reserved range with the
/// broadcast address. As address, prefix.
const NEVER_OPEN: [([u8; 4], u8); 5] = [
    ([0, 0, 0, 0], 8),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

/// Whether `ip` lies in `network/prefix`.
fn within(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    u32::from(ip) & mask(prefix) == u32::from(network) & mask(prefix)
}

/// Whether an opening can open `ip`: outside the never-open networks.
fn openable(ip: Ipv4Addr) -> bool {
    !NEVER_OPEN.iter().any(|(network, prefix)| within(ip, Ipv4Addr::from(*network), *prefix))
}

/// A destination opened to one sandbox: an IPv4 address or network, `/8`
/// at the widest, with all its ports or one. Written `192.168.1.20`,
/// `192.168.1.0/24`, `192.168.1.20:5432` or `192.168.1.0/24:5432`; kept as
/// [`Opening::parse`] writes it, the network's first address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Opening {
    address: Ipv4Addr,
    prefix: u8,
    port: Option<u16>,
}

impl Opening {
    /// An opening as people write it, spaces around it dropped.
    pub fn parse(text: &str) -> Result<Self, Invalid> {
        let text = text.trim();
        let wrong = |why: &str| Invalid(format!("{text:?}: {why}"));
        let digits = |text: &str, most: usize| {
            !text.is_empty() && text.len() <= most && text.bytes().all(|b| b.is_ascii_digit())
        };
        let (rest, port) = match text.rsplit_once(':') {
            Some((rest, port)) => {
                let port = digits(port, 5)
                    .then(|| port.parse::<u16>().ok())
                    .flatten()
                    .filter(|port| *port > 0)
                    .ok_or_else(|| wrong("a port is 1 to 65535"))?;
                (rest, Some(port))
            }
            None => (text, None),
        };
        let (address, prefix) = match rest.split_once('/') {
            Some((address, prefix)) => {
                let prefix = digits(prefix, 2)
                    .then(|| prefix.parse::<u8>().ok())
                    .flatten()
                    .filter(|prefix| (WIDEST_OPENING..=32).contains(prefix))
                    .ok_or_else(|| wrong("a network is /8 to /32"))?;
                (address, prefix)
            }
            None => (rest, 32),
        };
        let address = address.parse::<Ipv4Addr>().map_err(|_| {
            wrong("not an IPv4 address or network, with a port or without: 192.168.1.20, 192.168.1.0/24, 192.168.1.20:5432")
        })?;
        let address = Ipv4Addr::from(u32::from(address) & mask(prefix));
        let touches = NEVER_OPEN.iter().any(|(network, never)| {
            let network = Ipv4Addr::from(*network);
            within(address, network, *never) || within(network, address, prefix)
        });
        if touches {
            return Err(wrong("the loopback, link-local, multicast and reserved addresses are never opened"));
        }
        Ok(Self { address, prefix, port })
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Whether it opens `port` of `ip`.
    pub fn opens(&self, ip: Ipv4Addr, port: u16) -> bool {
        within(ip, self.address, self.prefix) && self.port.is_none_or(|own| own == port)
    }
}

impl fmt::Display for Opening {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.prefix {
            32 => write!(f, "{}", self.address)?,
            prefix => write!(f, "{}/{prefix}", self.address)?,
        }
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// A sandbox's openings as typed: each read ([`Opening::parse`]), the same
/// one once, in the order given; [`MAX_OPENINGS`] at most.
pub fn check_openings(texts: &[String]) -> Result<Vec<Opening>, Invalid> {
    let mut openings: Vec<Opening> = Vec::new();
    for text in texts {
        let opening = Opening::parse(text)?;
        if !openings.contains(&opening) {
            openings.push(opening);
        }
    }
    if openings.len() > MAX_OPENINGS {
        return Err(Invalid(format!("a sandbox has {MAX_OPENINGS} openings at most")));
    }
    Ok(openings)
}

/// The opening that would let a refused connection to `destination`
/// (`address:port`, as the connection log names it) through: its address
/// and port. None where no opening can: a name, IPv6, the never-open
/// networks.
pub fn opening_for(destination: &str) -> Option<Opening> {
    let (address, port) = destination.rsplit_once(':')?;
    let IpAddr::V4(address) = address.parse::<IpAddr>().ok()? else { return None };
    let port = port.parse::<u16>().ok().filter(|port| *port > 0)?;
    openable(address).then_some(Opening { address, prefix: 32, port: Some(port) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opening(text: &str) -> Opening {
        Opening::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    /// The same cases as the relay's reader
    /// (`zendiloos_sandbox_proto::address`): what one takes, the other does.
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
            ("126.255.255.255", "126.255.255.255"),
            ("128.0.0.0/8", "128.0.0.0/8"),
            ("169.253.0.0/16", "169.253.0.0/16"),
        ] {
            let read = opening(text);
            assert_eq!(read.to_string(), written, "{text}");
            assert_eq!(opening(&read.to_string()), read, "{text} again");
        }
        assert_eq!(opening("192.168.1.0/24:445").port(), Some(445));
    }

    #[test]
    fn malformed_and_never_open_openings_are_refused() {
        for text in [
            "",
            "nas.local",
            "192.168.1",
            "192.168.1.256",
            "fd00::1",
            "[fd00::1]:22",
            "::ffff:192.168.1.1",
            "192.168.1.1:",
            "192.168.1.1:0",
            "192.168.1.1:65536",
            "192.168.1.1:+22",
            "192.168.1.1: 22",
            "192.168.1.1/",
            "192.168.1.1/33",
            "10.0.0.0/7",
            "0.0.0.0/0",
            "192.168.1.1/024",
            "127.0.0.1",
            "127.0.0.1:5432",
            "0.0.0.0",
            "169.254.169.254",
            "169.0.0.0/8",
            "224.0.0.251:5353",
            "255.255.255.255",
            "239.0.0.0/8",
        ] {
            let error = Opening::parse(text).unwrap_err();
            assert!(error.0.contains(&format!("{:?}", text.trim())), "{text}: {error}");
        }
    }

    #[test]
    fn an_opening_opens_its_network_and_its_port() {
        let ip = |text: &str| text.parse::<Ipv4Addr>().unwrap();
        assert!(opening("192.168.1.20").opens(ip("192.168.1.20"), 22));
        assert!(!opening("192.168.1.20").opens(ip("192.168.1.21"), 22));
        assert!(opening("192.168.1.20:5432").opens(ip("192.168.1.20"), 5432));
        assert!(!opening("192.168.1.20:5432").opens(ip("192.168.1.20"), 5433));
        assert!(opening("192.168.1.0/24").opens(ip("192.168.1.255"), 1));
        assert!(!opening("192.168.1.0/24").opens(ip("192.168.2.1"), 1));
    }

    #[test]
    fn a_sandboxs_openings_are_checked_together() {
        let texts = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
        let openings = check_openings(&texts(&["192.168.1.20", " 192.168.1.20 ", "192.168.1.5/24"])).unwrap();
        assert_eq!(openings, vec![opening("192.168.1.20"), opening("192.168.1.0/24")]);
        assert_eq!(check_openings(&[]).unwrap(), vec![]);
        let error = check_openings(&texts(&["192.168.1.20", "localhost"])).unwrap_err();
        assert!(error.0.contains("\"localhost\""), "{error}");
        let many: Vec<String> = (0..=MAX_OPENINGS).map(|i| format!("10.0.{i}.1")).collect();
        assert!(check_openings(&many).unwrap_err().0.contains("64 openings at most"));
        assert_eq!(check_openings(&many[..MAX_OPENINGS]).unwrap().len(), MAX_OPENINGS);
    }

    #[test]
    fn a_refused_destination_suggests_its_opening() {
        assert_eq!(opening_for("192.168.1.20:445"), Some(opening("192.168.1.20:445")));
        assert_eq!(opening_for("10.20.30.79:5432"), Some(opening("10.20.30.79:5432")));
        for destination in [
            "127.0.0.1:5432",
            "169.254.169.254:80",
            "[fd00::1]:22",
            "fd00::1",
            "github.com:443",
            "10.0.0.1:0",
            "10.0.0.1",
        ] {
            assert_eq!(opening_for(destination), None, "{destination}");
        }
    }
}
