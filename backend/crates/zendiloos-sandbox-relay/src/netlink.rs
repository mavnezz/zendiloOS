//! The host's own addresses, the networks they are in and the networks it
//! has routes to, asked of the kernel over rtnetlink (`RTM_GETADDR` and
//! `RTM_GETROUTE`, as `ip address` and `ip route show table all` do),
//! without running anything; and the kernel's word when they change
//! ([`Watcher`]), so the relay reads them again at once.
//!
//! IPv4 only: the relay refuses every IPv6 destination anyway.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::net::netlink::SocketAddrNetlink;
use rustix::net::sockopt::Timeout;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType};
use zendiloos_sandbox_proto::address::Network;

const NLMSG_HEADER: usize = 16;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const IFADDRMSG: usize = 8;
const RTMSG: usize = 12;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_DST: u16 = 1;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;
/// The multicast groups of IPv4 addresses and routes coming and going.
const RTMGRP_IPV4_IFADDR: u32 = 0x10;
const RTMGRP_IPV4_ROUTE: u32 = 0x40;

/// How often the host's addresses and routes are read again besides, in
/// case a change was not reported.
pub const BACKSTOP: Duration = Duration::from_secs(30);
/// How soon a reading that failed is tried again.
const RETRY: Duration = Duration::from_secs(1);
/// How long after a change the kernel's further words about it are
/// awaited (an address comes with its routes), and at most altogether.
const SETTLE: Duration = Duration::from_millis(50);
const SETTLE_AT_MOST: Duration = Duration::from_secs(1);

/// What to ask the kernel for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dump {
    /// The host's IPv4 addresses, each with its prefix.
    Addresses,
    /// The IPv4 routes of every routing table.
    Routes,
}

/// What one datagram of the dump held.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub networks: Vec<Network>,
    /// The dump ended.
    pub done: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NetlinkError {
    #[error("the kernel refused: error {0}")]
    Refused(i32),
    #[error("a malformed message")]
    Malformed,
}

impl From<NetlinkError> for io::Error {
    fn from(error: NetlinkError) -> Self {
        io::Error::new(io::ErrorKind::InvalidData, error)
    }
}

/// The request to dump every IPv4 address, or every IPv4 route of every
/// table (a dump with no table named lists them all).
pub fn request(dump: Dump, seq: u32) -> Vec<u8> {
    let (kind, body) = match dump {
        Dump::Addresses => (RTM_GETADDR, IFADDRMSG),
        Dump::Routes => (RTM_GETROUTE, RTMSG),
    };
    let length = (NLMSG_HEADER + body) as u32;
    let mut out = Vec::with_capacity(NLMSG_HEADER + body);
    out.extend_from_slice(&length.to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.push(AF_INET);
    out.resize(NLMSG_HEADER + body, 0);
    out
}

/// The networks in one datagram of the answer to [`request`]`(_, seq)`:
/// each address with its prefix, which is the network it is in, and each
/// route's destination but a default route's.
pub fn parse(datagram: &[u8], seq: u32) -> Result<Batch, NetlinkError> {
    let mut batch = Batch::default();
    let mut at = 0;
    while at + NLMSG_HEADER <= datagram.len() {
        let length = read_u32(datagram, at)? as usize;
        let kind = read_u16(datagram, at + 4)?;
        let message_seq = read_u32(datagram, at + 8)?;
        if length < NLMSG_HEADER || at + length > datagram.len() {
            return Err(NetlinkError::Malformed);
        }
        let payload = &datagram[at + NLMSG_HEADER..at + length];
        if message_seq == seq {
            match kind {
                NLMSG_DONE => batch.done = true,
                NLMSG_ERROR => {
                    let code = i32::from_ne_bytes(
                        payload
                            .get(..4)
                            .ok_or(NetlinkError::Malformed)?
                            .try_into()
                            .map_err(|_| NetlinkError::Malformed)?,
                    );
                    if code != 0 {
                        return Err(NetlinkError::Refused(-code));
                    }
                    batch.done = true;
                }
                RTM_NEWADDR => batch.networks.extend(addresses(payload)?),
                RTM_NEWROUTE => batch.networks.extend(route(payload)?),
                _ => {}
            }
        }
        at += align(length);
    }
    Ok(batch)
}

/// An `ifaddrmsg` and its attributes: the local address and, on
/// point-to-point links, the peer's.
fn addresses(payload: &[u8]) -> Result<Vec<Network>, NetlinkError> {
    let header = payload.get(..IFADDRMSG).ok_or(NetlinkError::Malformed)?;
    let (family, prefix) = (header[0], header[1]);
    let mut found = Vec::new();
    for (kind, data) in attributes(payload, IFADDRMSG)? {
        if (kind == IFA_ADDRESS || kind == IFA_LOCAL)
            && let Some(network) = ip(family, data).and_then(|ip| Network::new(ip, prefix))
            && !found.contains(&network)
        {
            found.push(network);
        }
    }
    Ok(found)
}

/// An `rtmsg` and its destination: a network the host has a route to,
/// whatever kind of route (a LAN behind a router, a VPN's, a local or a
/// blackhole one); `None` for a default route (no destination bits),
/// which is the way to the internet.
fn route(payload: &[u8]) -> Result<Option<Network>, NetlinkError> {
    let header = payload.get(..RTMSG).ok_or(NetlinkError::Malformed)?;
    let (family, prefix) = (header[0], header[1]);
    let mut found = None;
    for (kind, data) in attributes(payload, RTMSG)? {
        if kind == RTA_DST {
            found = ip(family, data);
        }
    }
    if prefix == 0 {
        return Ok(None);
    }
    Ok(found.and_then(|ip| Network::new(ip, prefix)))
}

/// The attributes after a message's fixed part, each its kind and data.
fn attributes(payload: &[u8], fixed: usize) -> Result<Vec<(u16, &[u8])>, NetlinkError> {
    let mut found = Vec::new();
    let mut at = fixed;
    while at + 4 <= payload.len() {
        let length = usize::from(read_u16(payload, at)?);
        let kind = read_u16(payload, at + 2)?;
        if length < 4 || at + length > payload.len() {
            return Err(NetlinkError::Malformed);
        }
        found.push((kind, &payload[at + 4..at + length]));
        at += align(length);
    }
    Ok(found)
}

fn ip(family: u8, data: &[u8]) -> Option<IpAddr> {
    match (family, data.len()) {
        (AF_INET, 4) => Some(IpAddr::V4(Ipv4Addr::new(data[0], data[1], data[2], data[3]))),
        (AF_INET6, 16) => {
            let octets: [u8; 16] = data.try_into().ok()?;
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

fn align(length: usize) -> usize {
    (length + 3) & !3
}

fn read_u16(bytes: &[u8], at: usize) -> Result<u16, NetlinkError> {
    let field = bytes.get(at..at + 2).ok_or(NetlinkError::Malformed)?;
    Ok(u16::from_ne_bytes([field[0], field[1]]))
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, NetlinkError> {
    let field = bytes.get(at..at + 4).ok_or(NetlinkError::Malformed)?;
    Ok(u32::from_ne_bytes([field[0], field[1], field[2], field[3]]))
}

fn socket() -> io::Result<OwnedFd> {
    Ok(rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC, None)?)
}

/// The host's IPv4 addresses with their networks, and the networks of its
/// IPv4 routes but the default ones, asked of the kernel now. Blocking,
/// two seconds at most per answer.
pub fn host_networks() -> io::Result<Vec<Network>> {
    let socket = socket()?;
    rustix::net::sockopt::set_socket_timeout(&socket, Timeout::Recv, Some(Duration::from_secs(2)))?;
    let mut networks = Vec::new();
    for (seq, dump) in [(1, Dump::Addresses), (2, Dump::Routes)] {
        for network in dump_of(&socket, dump, seq)? {
            if !networks.contains(&network) {
                networks.push(network);
            }
        }
    }
    Ok(networks)
}

fn dump_of(socket: &OwnedFd, dump: Dump, seq: u32) -> io::Result<Vec<Network>> {
    rustix::net::sendto(socket, &request(dump, seq), SendFlags::empty(), &SocketAddrNetlink::new(0, 0))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut networks = Vec::new();
    // A dump of a few thousand addresses or routes comes in a few dozen
    // datagrams.
    for _ in 0..10_000 {
        let (length, _) = rustix::net::recv(socket, &mut buffer[..], RecvFlags::empty())?;
        if length == 0 {
            break;
        }
        let batch = parse(&buffer[..length], seq)?;
        networks.extend(batch.networks);
        if batch.done {
            return Ok(networks);
        }
    }
    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the kernel's list did not end"))
}

/// Where word of a change comes from: the kernel ([`Watcher`]), or a
/// test's script.
pub trait Changes {
    /// Waits until a change is reported or `timeout` passed; `false` once
    /// no more can come.
    fn wait(&mut self, timeout: Duration) -> bool;
}

/// The kernel's word when an IPv4 address or route comes or goes
/// (`RTMGRP_IPV4_IFADDR`, `RTMGRP_IPV4_ROUTE`); any account may listen.
#[derive(Debug)]
pub struct Watcher {
    socket: OwnedFd,
}

impl Watcher {
    /// Listens from now on: subscribe before the first reading, so no
    /// change after it goes unnoticed.
    pub fn subscribe() -> io::Result<Self> {
        let socket = socket()?;
        rustix::net::bind(&socket, &SocketAddrNetlink::new(0, RTMGRP_IPV4_IFADDR | RTMGRP_IPV4_ROUTE))?;
        Ok(Self { socket })
    }

    /// One word from the kernel within `timeout`: `Ok(true)` if one came
    /// (or so many that some were lost), `Ok(false)` if none.
    fn receive(&self, timeout: Duration) -> io::Result<bool> {
        rustix::net::sockopt::set_socket_timeout(&self.socket, Timeout::Recv, Some(timeout))?;
        // What changed is not read: everything is read again.
        let mut buffer = [0u8; 4096];
        match rustix::net::recv(&self.socket, &mut buffer[..], RecvFlags::empty()) {
            Ok(_) | Err(Errno::NOBUFS) => Ok(true),
            Err(Errno::AGAIN | Errno::INTR) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

impl Changes for Watcher {
    fn wait(&mut self, timeout: Duration) -> bool {
        match self.receive(timeout.max(Duration::from_millis(1))) {
            Ok(true) => {
                // A change comes in several words (an address, then its
                // routes): read once they stopped.
                let settling = Instant::now();
                while settling.elapsed() < SETTLE_AT_MOST && matches!(self.receive(SETTLE), Ok(true)) {}
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "cannot hear of the host's changes; its networks are read again in {timeout:?}");
                std::thread::sleep(timeout);
            }
        }
        true
    }
}

/// Keeps the host's networks current: reads them (`read`) at once, again
/// at every change `changes` reports and every [`BACKSTOP`] besides, and
/// hands each reading to `set`. A reading that fails leaves the last one in
/// place (none at the start: the relay then lets nothing through) and is
/// tried again a second later. Runs until `changes` ends; on a thread of
/// its own, as both block.
pub fn follow<C: Changes>(
    changes: &mut C,
    mut read: impl FnMut() -> io::Result<Vec<Network>>,
    mut set: impl FnMut(Vec<Network>),
) {
    loop {
        let wait = match read() {
            Ok(networks) => {
                set(networks);
                BACKSTOP
            }
            Err(error) => {
                tracing::warn!(%error, "cannot read the host's addresses and routes; the last ones known stay");
                RETRY
            }
        };
        if !changes.wait(wait) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((NLMSG_HEADER + payload.len()) as u32).to_ne_bytes());
        out.extend_from_slice(&kind.to_ne_bytes());
        out.extend_from_slice(&2u16.to_ne_bytes());
        out.extend_from_slice(&seq.to_ne_bytes());
        out.extend_from_slice(&0u32.to_ne_bytes());
        out.extend_from_slice(payload);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    fn address(family: u8, prefix: u8, attributes: &[(u16, &[u8])]) -> Vec<u8> {
        let mut out = vec![family, prefix, 0, 0, 1, 0, 0, 0];
        for (kind, data) in attributes {
            out.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
            out.extend_from_slice(&kind.to_ne_bytes());
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn network(text: &str, prefix: u8) -> Network {
        Network::new(text.parse().unwrap(), prefix).unwrap()
    }

    #[test]
    fn the_requests_ask_for_a_dump_of_ipv4() {
        let addresses = request(Dump::Addresses, 7);
        assert_eq!(addresses.len(), 24);
        assert_eq!(u32::from_ne_bytes(addresses[..4].try_into().unwrap()), 24);
        assert_eq!(u16::from_ne_bytes([addresses[4], addresses[5]]), RTM_GETADDR);
        assert_eq!(u16::from_ne_bytes([addresses[6], addresses[7]]), 0x301);
        assert_eq!(u32::from_ne_bytes(addresses[8..12].try_into().unwrap()), 7);
        assert_eq!(addresses[16], AF_INET);
        let routes = request(Dump::Routes, 8);
        assert_eq!(routes.len(), 28);
        assert_eq!(u32::from_ne_bytes(routes[..4].try_into().unwrap()), 28);
        assert_eq!(u16::from_ne_bytes([routes[4], routes[5]]), RTM_GETROUTE);
        // No table named: every table's routes.
        assert_eq!(&routes[16..], &[AF_INET, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    /// An `rtmsg` (table main, static, universe, unicast) with attributes.
    fn rtmsg(family: u8, prefix: u8, attributes: &[(u16, &[u8])]) -> Vec<u8> {
        let mut out = vec![family, prefix, 0, 0, 254, 4, 0, 1, 0, 0, 0, 0];
        for (kind, data) in attributes {
            out.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
            out.extend_from_slice(&kind.to_ne_bytes());
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn routes_but_default_ones_are_networks_of_the_host() {
        const RTA_GATEWAY: u16 = 5;
        const RTA_OIF: u16 = 4;
        let gateway: (u16, &[u8]) = (RTA_GATEWAY, &[192, 168, 1, 1]);
        // A LAN of public addresses behind a router, a connected network,
        // a host route, and default routes (main and another table's).
        let mut datagram = message(
            RTM_NEWROUTE,
            2,
            &rtmsg(AF_INET, 22, &[(RTA_DST, &[198, 51, 0, 0]), gateway, (RTA_OIF, &[2, 0, 0, 0])]),
        );
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 24, &[(RTA_DST, &[192, 168, 1, 0])])));
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 32, &[(RTA_DST, &[203, 0, 114, 7])])));
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 0, &[gateway])));
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 0, &[(RTA_DST, &[0, 0, 0, 0]), gateway])));
        // A destination that cannot be one is left out; so is a route
        // without a destination but with bits, which the kernel never sends.
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 8, &[(RTA_DST, &[10, 0])])));
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 8, &[gateway])));
        datagram.extend(message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 40, &[(RTA_DST, &[10, 0, 0, 0])])));
        let batch = parse(&datagram, 2).unwrap();
        assert_eq!(
            batch.networks,
            vec![network("198.51.0.0", 22), network("192.168.1.0", 24), network("203.0.114.7", 32)]
        );
        assert_eq!(parse(&message(RTM_NEWROUTE, 2, &[2, 24, 0]), 2), Err(NetlinkError::Malformed));
        let mut broken = rtmsg(AF_INET, 24, &[(RTA_DST, &[1, 2, 3, 0])]);
        broken[12] = 40;
        assert_eq!(parse(&message(RTM_NEWROUTE, 2, &broken), 2), Err(NetlinkError::Malformed));
    }

    /// A script of the kernel's words: each `wait` takes the next, until
    /// none are left; the timeouts asked for are kept.
    struct Script {
        timeouts: Vec<Duration>,
        left: usize,
    }

    impl Changes for Script {
        fn wait(&mut self, timeout: Duration) -> bool {
            self.timeouts.push(timeout);
            self.left = self.left.saturating_sub(1);
            self.left > 0
        }
    }

    #[test]
    fn the_networks_are_read_at_once_after_each_change_and_failures_soon_again() {
        let mut script = Script { timeouts: Vec::new(), left: 4 };
        let mut readings = vec![
            Err(io::Error::other("busy")),
            Ok(vec![network("192.168.1.10", 24)]),
            Err(io::Error::other("busy")),
            Ok(vec![network("10.0.0.1", 8)]),
        ]
        .into_iter();
        let mut set = Vec::new();
        follow(&mut script, || readings.next().unwrap(), |networks| set.push(networks));
        assert_eq!(set, vec![vec![network("192.168.1.10", 24)], vec![network("10.0.0.1", 8)]]);
        assert_eq!(script.timeouts, vec![RETRY, BACKSTOP, RETRY, BACKSTOP]);
    }

    /// Any account may listen; with nothing changing, the wait ends with
    /// its timeout.
    #[test]
    fn the_kernels_changes_can_be_heard() {
        let mut watcher = Watcher::subscribe().unwrap();
        let started = Instant::now();
        assert!(watcher.wait(Duration::from_millis(20)));
        assert!(watcher.wait(Duration::ZERO));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn addresses_come_with_their_networks() {
        let v6: [u8; 16] = "2a01:4f8::5".parse::<Ipv6Addr>().unwrap().octets();
        let mut datagram = message(
            RTM_NEWADDR,
            1,
            &address(
                AF_INET,
                24,
                &[(IFA_ADDRESS, &[192, 168, 1, 10]), (IFA_LOCAL, &[192, 168, 1, 10]), (3, b"eth0\0")],
            ),
        );
        datagram.extend(message(RTM_NEWADDR, 1, &address(AF_INET6, 64, &[(IFA_ADDRESS, &v6)])));
        // A point-to-point link: the peer's address too.
        datagram.extend(message(
            RTM_NEWADDR,
            1,
            &address(AF_INET, 32, &[(IFA_LOCAL, &[10, 8, 0, 1]), (IFA_ADDRESS, &[10, 8, 0, 2])]),
        ));
        // Another dump's, and an odd family, are left out.
        datagram.extend(message(RTM_NEWADDR, 9, &address(AF_INET, 8, &[(IFA_LOCAL, &[1, 2, 3, 4])])));
        datagram.extend(message(RTM_NEWADDR, 1, &address(17, 8, &[(IFA_LOCAL, &[1, 2, 3, 4, 5, 6])])));
        datagram.extend(message(16, 1, &[0; 16]));
        let batch = parse(&datagram, 1).unwrap();
        assert_eq!(
            batch.networks,
            vec![
                network("192.168.1.10", 24),
                network("2a01:4f8::5", 64),
                network("10.8.0.1", 32),
                network("10.8.0.2", 32)
            ]
        );
        assert!(!batch.done);
        assert_eq!(
            parse(&message(NLMSG_DONE, 1, &[0; 4]), 1).unwrap(),
            Batch { networks: vec![], done: true }
        );
    }

    #[test]
    fn errors_and_broken_messages() {
        let refused = message(NLMSG_ERROR, 1, &(-1i32).to_ne_bytes());
        assert_eq!(parse(&refused, 1), Err(NetlinkError::Refused(1)));
        let acknowledged = message(NLMSG_ERROR, 1, &0i32.to_ne_bytes());
        assert!(parse(&acknowledged, 1).unwrap().done);
        assert_eq!(parse(&message(NLMSG_ERROR, 1, &[1]), 1), Err(NetlinkError::Malformed));
        let mut long = message(RTM_NEWADDR, 1, &address(AF_INET, 24, &[(IFA_LOCAL, &[1, 2, 3, 4])]));
        long[0] = 200;
        assert_eq!(parse(&long, 1), Err(NetlinkError::Malformed));
        let mut short = long.clone();
        short[..4].copy_from_slice(&4u32.to_ne_bytes());
        assert_eq!(parse(&short, 1), Err(NetlinkError::Malformed));
        let mut attribute = address(AF_INET, 24, &[(IFA_LOCAL, &[1, 2, 3, 4])]);
        attribute[8] = 40;
        assert_eq!(parse(&message(RTM_NEWADDR, 1, &attribute), 1), Err(NetlinkError::Malformed));
        assert_eq!(parse(&message(RTM_NEWADDR, 1, &[2, 24]), 1), Err(NetlinkError::Malformed));
        assert_eq!(parse(&[1, 2, 3], 1), Ok(Batch::default()));
        let error: io::Error = NetlinkError::Malformed.into();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn no_datagram_makes_the_parser_panic() {
        let mut valid = message(RTM_NEWADDR, 1, &address(AF_INET, 24, &[(IFA_LOCAL, &[192, 168, 1, 10])]));
        valid.extend(message(RTM_NEWROUTE, 1, &rtmsg(AF_INET, 24, &[(RTA_DST, &[192, 168, 1, 0])])));
        let mut state = 0x1234_5678_u64;
        for round in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut input = valid.clone();
            input[(state as usize) % valid.len()] = (state >> 32) as u8;
            input.truncate(valid.len() - (round % 5));
            let _ = parse(&input, 1);
        }
    }

    /// The machine the tests run on has at least its loopback address,
    /// and its local routes; never a default route, never IPv6.
    #[test]
    fn the_kernel_lists_the_loopback() {
        let networks = host_networks().unwrap();
        assert!(networks.contains(&network("127.0.0.1", 8)), "{networks:?}");
        assert!(networks.contains(&network("127.0.0.0", 8)), "{networks:?}");
        assert!(networks.iter().all(|network| network.prefix() > 0 && network.address().is_ipv4()));
    }
}
