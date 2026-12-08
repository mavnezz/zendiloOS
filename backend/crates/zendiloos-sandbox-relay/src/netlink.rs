//! The host's own addresses, the networks they are in and the networks it
//! has routes or routing rules to ([`HostNetworks`]), asked of the kernel over rtnetlink
//! (`RTM_GETADDR`, `RTM_GETROUTE` and `RTM_GETRULE`, as `ip address`, `ip
//! route show table all` and `ip rule` do), without running anything; and
//! the kernel's word when they change ([`Watcher`]), so the relay reads
//! them again at once.
//!
//! IPv4 only: the relay refuses every IPv6 destination anyway.

use std::collections::HashSet;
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
const RTM_NEWRULE: u16 = 32;
const RTM_GETRULE: u16 = 34;
const NLM_F_REQUEST: u16 = 0x1;
/// The kernel's list changed while it was dumped: it may lack something.
const NLM_F_DUMP_INTR: u16 = 0x10;
const NLM_F_DUMP: u16 = 0x300;
const IFADDRMSG: usize = 8;
const RTMSG: usize = 12;
const FIB_RULE_HDR: usize = 12;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_DST: u16 = 1;
const RTA_GATEWAY: u16 = 5;
/// The `rtm_flags` of an entry that is no route but a cached exception of
/// one (`ip route show cache`): a path MTU or a redirect the host learnt
/// for one destination it talked to, also one on the internet. A dump
/// without strict checking lists them beside the routes.
const RTM_F_CLONED: u32 = 0x200;
/// The `rtm_protocol` of a route DHCP set: those the server sends (its
/// classless static routes), and systemd-networkd's host routes through the
/// gateway to the DNS and NTP servers it named (`RoutesToDNS=`,
/// `RoutesToNTP=`, both on by default).
const RTPROT_DHCP: u8 = 16;
/// The `rtm_type` of a local route: its destination is the host itself
/// (its own addresses, the loopback's 127/8, `ip route add local …`).
const RTN_LOCAL: u8 = 2;
const FRA_DST: u16 = 1;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;
/// The multicast groups of IPv4 addresses, routes and routing rules coming
/// and going.
const RTMGRP_IPV4_IFADDR: u32 = 0x10;
const RTMGRP_IPV4_ROUTE: u32 = 0x40;
const RTMGRP_IPV4_RULE: u32 = 0x80;

/// The shortest prefix of a route or rule whose destination is closed. A
/// wider one is a way to the internet, as a default route is: a VPN that
/// takes everything sends it through two halves, `0/1` and `128/1`
/// (OpenVPN's `redirect-gateway def1`), rather than a default route. What
/// such a route covers that is not public is closed by the list anyway
/// ([`zendiloos_sandbox_proto::address::CLOSED_V4`]).
pub const SHORTEST_ROUTE: u8 = 8;
/// How often a dump the kernel says changed under way is read again.
const DUMP_TRIES: u32 = 4;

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
    /// The IPv4 routing rules (policy routing).
    Rules,
}

/// What the relay knows of the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostNetworks {
    /// Where a connection reaches the host itself: each of its addresses
    /// (a `/32`), and the destinations of its local routes (the loopback's
    /// 127/8, `ip route add local 10.9.0.0/24 dev lo`).
    pub own: Vec<Network>,
    /// The networks of its addresses, routes and routing rules, closed to
    /// every sandbox but where one is opened to it; its own among them.
    pub networks: Vec<Network>,
}

/// What one datagram of the dump held.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub networks: Vec<Network>,
    /// Of them, or besides, where the host itself is reached.
    pub own: Vec<Network>,
    /// The dump ended.
    pub done: bool,
    /// The kernel's list changed while it was dumped (`NLM_F_DUMP_INTR`):
    /// the dump may lack something, and is read again.
    pub interrupted: bool,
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

/// The request to dump every IPv4 address, every IPv4 route of every
/// table (a dump with no table named lists them all), or every IPv4
/// routing rule.
pub fn request(dump: Dump, seq: u32) -> Vec<u8> {
    let (kind, body) = match dump {
        Dump::Addresses => (RTM_GETADDR, IFADDRMSG),
        Dump::Routes => (RTM_GETROUTE, RTMSG),
        Dump::Rules => (RTM_GETRULE, FIB_RULE_HDR),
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
/// route's and rule's destination but those of default routes, rules for
/// every destination, ones wider than [`SHORTEST_ROUTE`], and cached
/// exceptions ([`RTM_F_CLONED`]). An error the
/// kernel reports, also at the end of a dump that failed under way, is an
/// error here.
pub fn parse(datagram: &[u8], seq: u32) -> Result<Batch, NetlinkError> {
    let mut batch = Batch::default();
    let mut at = 0;
    while at + NLMSG_HEADER <= datagram.len() {
        let length = read_u32(datagram, at)? as usize;
        let kind = read_u16(datagram, at + 4)?;
        let flags = read_u16(datagram, at + 6)?;
        let message_seq = read_u32(datagram, at + 8)?;
        if length < NLMSG_HEADER || at + length > datagram.len() {
            return Err(NetlinkError::Malformed);
        }
        let payload = &datagram[at + NLMSG_HEADER..at + length];
        if message_seq == seq {
            if flags & NLM_F_DUMP_INTR != 0 {
                batch.interrupted = true;
            }
            match kind {
                NLMSG_DONE => {
                    // The dump's own error, if it failed under way; an old
                    // kernel sends none.
                    if payload.len() >= 4 {
                        let code = read_i32(payload, 0)?;
                        if code != 0 {
                            return Err(NetlinkError::Refused(-code));
                        }
                    }
                    batch.done = true;
                }
                NLMSG_ERROR => {
                    let code = read_i32(payload, 0)?;
                    if code != 0 {
                        return Err(NetlinkError::Refused(-code));
                    }
                    batch.done = true;
                }
                RTM_NEWADDR => {
                    let (networks, own) = addresses(payload)?;
                    batch.networks.extend(networks);
                    batch.own.extend(own);
                }
                RTM_NEWROUTE => {
                    if let Some((network, local)) = route(payload)? {
                        batch.networks.push(network);
                        if local {
                            batch.own.push(network);
                        }
                    }
                }
                RTM_NEWRULE => batch.networks.extend(rule(payload)?),
                _ => {}
            }
        }
        at += align(length);
    }
    Ok(batch)
}

/// An `ifaddrmsg` and its attributes: the networks of the local address
/// and, on point-to-point links, the peer's; and the host's own address,
/// the local one (the only one where there is no peer).
fn addresses(payload: &[u8]) -> Result<(Vec<Network>, Option<Network>), NetlinkError> {
    let header = payload.get(..IFADDRMSG).ok_or(NetlinkError::Malformed)?;
    let (family, prefix) = (header[0], header[1]);
    let mut found = Vec::new();
    let (mut local, mut address) = (None, None);
    for (kind, data) in attributes(payload, IFADDRMSG)? {
        if kind != IFA_ADDRESS && kind != IFA_LOCAL {
            continue;
        }
        let Some(ip) = ip(family, data) else { continue };
        if kind == IFA_LOCAL {
            local = Some(ip)
        } else {
            address = Some(ip)
        }
        if let Some(network) = Network::new(ip, prefix)
            && !found.contains(&network)
        {
            found.push(network);
        }
    }
    let own = local.or(address).and_then(|ip| Network::new(ip, if ip.is_ipv4() { 32 } else { 128 }));
    Ok((found, own))
}

/// An `rtmsg` and its destination: a network the host has a route to,
/// whatever kind of route (a LAN behind a router, a VPN's, a local or a
/// blackhole one), and whether it is a local route, which reaches the host
/// itself; `None` for a default route (no destination bits) or one
/// wider than [`SHORTEST_ROUTE`], which are the way to the internet, for
/// a cached exception ([`RTM_F_CLONED`]), which is no route, and for a
/// host route DHCP set through a gateway to a public address: the way to a
/// DNS or NTP server on the internet (1.1.1.1 named by the router), which
/// stays as open as the rest of the internet.
fn route(payload: &[u8]) -> Result<Option<(Network, bool)>, NetlinkError> {
    let header = payload.get(..RTMSG).ok_or(NetlinkError::Malformed)?;
    let (family, prefix, protocol, kind) = (header[0], header[1], header[5], header[7]);
    if read_u32(header, 8)? & RTM_F_CLONED != 0 {
        return Ok(None);
    }
    let (mut found, mut gateway) = (None, false);
    for (attribute, data) in attributes(payload, RTMSG)? {
        match attribute {
            RTA_DST => found = ip(family, data),
            RTA_GATEWAY => gateway = true,
            _ => {}
        }
    }
    let to_a_server = protocol == RTPROT_DHCP
        && prefix == 32
        && gateway
        && found.is_some_and(|ip| ip.is_ipv4() && !zendiloos_sandbox_proto::address::closed(ip));
    if to_a_server {
        return Ok(None);
    }
    Ok(destination(found, prefix).map(|network| (network, kind == RTN_LOCAL)))
}

/// A `fib_rule_hdr` and its destination: a network the host routes by a
/// rule of its own (`ip rule add to 198.51.0.0/22 lookup 100`), whatever
/// the rule does with it; `None` for a rule of every destination (`from
/// all`, a source, a mark), or one wider than [`SHORTEST_ROUTE`].
fn rule(payload: &[u8]) -> Result<Option<Network>, NetlinkError> {
    let header = payload.get(..FIB_RULE_HDR).ok_or(NetlinkError::Malformed)?;
    let (family, prefix) = (header[0], header[1]);
    let mut found = None;
    for (kind, data) in attributes(payload, FIB_RULE_HDR)? {
        if kind == FRA_DST {
            found = ip(family, data);
        }
    }
    Ok(destination(found, prefix))
}

/// The network a route or rule leads to, if it is closed.
fn destination(ip: Option<IpAddr>, prefix: u8) -> Option<Network> {
    if prefix < SHORTEST_ROUTE {
        return None;
    }
    ip.and_then(|ip| Network::new(ip, prefix))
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

fn read_i32(bytes: &[u8], at: usize) -> Result<i32, NetlinkError> {
    read_u32(bytes, at).map(|word| word as i32)
}

fn socket() -> io::Result<OwnedFd> {
    Ok(rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC, None)?)
}

/// The host's IPv4 addresses with their networks, and the networks of its
/// IPv4 routes and routing rules but those to every destination, asked of
/// the kernel now, each once. Blocking, two seconds at most per answer.
pub fn host_networks() -> io::Result<HostNetworks> {
    let socket = socket()?;
    rustix::net::sockopt::set_socket_timeout(&socket, Timeout::Recv, Some(Duration::from_secs(2)))?;
    let mut dumps = Vec::new();
    for (number, dump) in [Dump::Addresses, Dump::Routes, Dump::Rules].into_iter().enumerate() {
        let first_seq = number as u32 * DUMP_TRIES + 1;
        dumps.push(whole(|seq| dump_of(&socket, dump, seq), first_seq)?);
    }
    Ok(merged(dumps))
}

/// What one dump held, and whether the kernel's list changed under way.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Dumped {
    pub found: HostNetworks,
    pub interrupted: bool,
}

/// A dump read by `dump(seq)` from `first_seq` on, read again while the
/// kernel says its list changed under way, [`DUMP_TRIES`] times at most; an
/// error if it never came whole, so the last reading stays.
pub fn whole(mut dump: impl FnMut(u32) -> io::Result<Dumped>, first_seq: u32) -> io::Result<HostNetworks> {
    for attempt in 0..DUMP_TRIES {
        let dumped = dump(first_seq + attempt)?;
        if !dumped.interrupted {
            return Ok(dumped.found);
        }
    }
    Err(io::Error::other("the kernel's list kept changing while it was read"))
}

/// What several dumps found, each network once, in the order first seen.
pub fn merged(dumps: impl IntoIterator<Item = HostNetworks>) -> HostNetworks {
    let (mut networks, mut own) = (Vec::new(), Vec::new());
    for dump in dumps {
        networks.push(dump.networks);
        own.push(dump.own);
    }
    let once = |lists: Vec<Vec<Network>>| {
        let mut seen = HashSet::new();
        lists.into_iter().flatten().filter(|network| seen.insert(*network)).collect()
    };
    HostNetworks { own: once(own), networks: once(networks) }
}

fn dump_of(socket: &OwnedFd, dump: Dump, seq: u32) -> io::Result<Dumped> {
    rustix::net::sendto(socket, &request(dump, seq), SendFlags::empty(), &SocketAddrNetlink::new(0, 0))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut dumped = Dumped::default();
    // A dump of a few thousand addresses or routes comes in a few dozen
    // datagrams.
    for _ in 0..10_000 {
        let (length, _) = rustix::net::recv(socket, &mut buffer[..], RecvFlags::empty())?;
        if length == 0 {
            break;
        }
        let batch = parse(&buffer[..length], seq)?;
        dumped.found.networks.extend(batch.networks);
        dumped.found.own.extend(batch.own);
        dumped.interrupted |= batch.interrupted;
        if batch.done {
            return Ok(dumped);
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

/// The kernel's word when an IPv4 address, route or routing rule comes or
/// goes (`RTMGRP_IPV4_IFADDR`, `RTMGRP_IPV4_ROUTE`, `RTMGRP_IPV4_RULE`);
/// any account may listen.
#[derive(Debug)]
pub struct Watcher {
    socket: OwnedFd,
}

impl Watcher {
    /// Listens from now on: subscribe before the first reading, so no
    /// change after it goes unnoticed. Where the rules' group cannot be
    /// heard, the rules are read with the rest, at every other change and
    /// every [`BACKSTOP`].
    pub fn subscribe() -> io::Result<Self> {
        let listen = |groups| -> io::Result<OwnedFd> {
            let socket = socket()?;
            rustix::net::bind(&socket, &SocketAddrNetlink::new(0, groups))?;
            Ok(socket)
        };
        let socket = match listen(RTMGRP_IPV4_IFADDR | RTMGRP_IPV4_ROUTE | RTMGRP_IPV4_RULE) {
            Ok(socket) => socket,
            Err(error) => {
                tracing::warn!(%error, "cannot hear of the host's routing rules changing; they are read with the rest");
                listen(RTMGRP_IPV4_IFADDR | RTMGRP_IPV4_ROUTE)?
            }
        };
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
    mut read: impl FnMut() -> io::Result<HostNetworks>,
    mut set: impl FnMut(HostNetworks),
) {
    loop {
        let wait = match read() {
            Ok(host) => {
                set(host);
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
        // NLM_F_MULTI, as a dump's messages are.
        flagged(kind, 2, seq, payload)
    }

    fn flagged(kind: u16, flags: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((NLMSG_HEADER + payload.len()) as u32).to_ne_bytes());
        out.extend_from_slice(&kind.to_ne_bytes());
        out.extend_from_slice(&flags.to_ne_bytes());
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
        let rules = request(Dump::Rules, 9);
        assert_eq!(rules.len(), 28);
        assert_eq!(u16::from_ne_bytes([rules[4], rules[5]]), RTM_GETRULE);
        assert_eq!(u16::from_ne_bytes([rules[6], rules[7]]), 0x301);
        assert_eq!(&rules[16..], &[AF_INET, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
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
        // A local route (table local): the host itself.
        let mut local = rtmsg(AF_INET, 24, &[(RTA_DST, &[10, 9, 0, 0])]);
        local[4] = 255;
        local[7] = RTN_LOCAL;
        datagram.extend(message(RTM_NEWROUTE, 2, &local));
        let batch = parse(&datagram, 2).unwrap();
        assert_eq!(
            batch.networks,
            vec![
                network("198.51.0.0", 22),
                network("192.168.1.0", 24),
                network("203.0.114.7", 32),
                network("10.9.0.0", 24)
            ]
        );
        assert_eq!(batch.own, vec![network("10.9.0.0", 24)]);
        assert_eq!(parse(&message(RTM_NEWROUTE, 2, &[2, 24, 0]), 2), Err(NetlinkError::Malformed));
        let mut broken = rtmsg(AF_INET, 24, &[(RTA_DST, &[1, 2, 3, 0])]);
        broken[12] = 40;
        assert_eq!(parse(&message(RTM_NEWROUTE, 2, &broken), 2), Err(NetlinkError::Malformed));
    }

    /// A dump without strict checking also lists the routes' cached
    /// exceptions: after the relay connected to an address on the internet
    /// for a sandbox and a router on the way said the packets were too big,
    /// `160.79.104.10/32 via 192.168.1.1 cache expires 597sec mtu 1492`.
    /// That address is no network of the host's, and stays open.
    #[test]
    fn cached_exceptions_are_no_routes() {
        let gateway: (u16, &[u8]) = (RTA_GATEWAY, &[192, 168, 1, 1]);
        let mut cached = rtmsg(AF_INET, 32, &[(RTA_DST, &[160, 79, 104, 10]), gateway]);
        cached[8..12].copy_from_slice(&RTM_F_CLONED.to_ne_bytes());
        let host = rtmsg(AF_INET, 32, &[(RTA_DST, &[203, 0, 114, 7]), gateway]);
        let datagram = [message(RTM_NEWROUTE, 2, &cached), message(RTM_NEWROUTE, 2, &host)].concat();
        let batch = parse(&datagram, 2).unwrap();
        assert_eq!(batch.networks, vec![network("203.0.114.7", 32)]);
        let policy = crate::policy::Policy::default();
        policy.set_host_networks(HostNetworks { own: batch.own, networks: batch.networks });
        let at = |text: &str| text.parse::<std::net::SocketAddr>().unwrap();
        assert_eq!(policy.check(at("160.79.104.10:443"), &[]), Ok(at("160.79.104.10:443")));
        assert!(policy.check(at("203.0.114.7:443"), &[]).is_err());
    }

    /// systemd-networkd routes the DNS and NTP servers DHCP named through
    /// the gateway, each by a host route (`1.1.1.1 via 192.168.1.1 proto
    /// dhcp`): those to public addresses are the internet's, and stay
    /// open; what DHCP routes elsewhere, a host route by hand and a
    /// network DHCP sent are the host's.
    #[test]
    fn dhcps_routes_to_public_servers_are_no_networks() {
        let gateway: (u16, &[u8]) = (RTA_GATEWAY, &[192, 168, 1, 1]);
        let by_dhcp = |prefix, destination: &[u8], via: bool| {
            let mut route = if via {
                rtmsg(AF_INET, prefix, &[(RTA_DST, destination), gateway])
            } else {
                rtmsg(AF_INET, prefix, &[(RTA_DST, destination)])
            };
            route[5] = RTPROT_DHCP;
            message(RTM_NEWROUTE, 2, &route)
        };
        let datagram = [
            by_dhcp(32, &[1, 1, 1, 1], true),
            by_dhcp(32, &[1, 0, 0, 1], true),
            // A resolver in the LAN, a server on the link without a
            // gateway, a network DHCP's classless routes send elsewhere.
            by_dhcp(32, &[192, 168, 1, 53], true),
            by_dhcp(32, &[203, 0, 114, 9], false),
            by_dhcp(24, &[198, 51, 0, 0], true),
            // A host route set by hand through the gateway.
            message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 32, &[(RTA_DST, &[203, 0, 114, 7]), gateway])),
        ]
        .concat();
        let batch = parse(&datagram, 2).unwrap();
        assert_eq!(
            batch.networks,
            vec![
                network("192.168.1.53", 32),
                network("203.0.114.9", 32),
                network("198.51.0.0", 24),
                network("203.0.114.7", 32)
            ]
        );
        let policy = crate::policy::Policy::default();
        policy.set_host_networks(HostNetworks { own: batch.own, networks: batch.networks });
        let at = |text: &str| text.parse::<std::net::SocketAddr>().unwrap();
        assert_eq!(policy.check(at("1.1.1.1:443"), &[]), Ok(at("1.1.1.1:443")));
        assert!(policy.check(at("203.0.114.7:443"), &[]).is_err());
    }

    /// A VPN that takes everything by two half routes (OpenVPN's
    /// `redirect-gateway def1`), beside the default route or without one:
    /// the internet stays open, the LAN closed.
    #[test]
    fn routes_wider_than_a_slash_8_are_ways_to_the_internet() {
        let tunnel: (u16, &[u8]) = (RTA_GATEWAY, &[10, 8, 0, 1]);
        let halves = [
            message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 1, &[(RTA_DST, &[0, 0, 0, 0]), tunnel])),
            message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 1, &[(RTA_DST, &[128, 0, 0, 0]), tunnel])),
        ]
        .concat();
        let default = message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 0, &[(RTA_GATEWAY, &[192, 168, 1, 1])]));
        let lan = message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 24, &[(RTA_DST, &[192, 168, 1, 0])]));
        // The widest that still counts, and one just wider.
        let wide = message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 8, &[(RTA_DST, &[44, 0, 0, 0])]));
        let wider = message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 7, &[(RTA_DST, &[46, 0, 0, 0])]));
        let with_default = [halves.clone(), default, lan.clone(), wide, wider].concat();
        let batch = parse(&with_default, 2).unwrap();
        assert_eq!(batch.networks, vec![network("192.168.1.0", 24), network("44.0.0.0", 8)]);
        let only_halves = [halves, lan].concat();
        for networks in [batch.networks, parse(&only_halves, 2).unwrap().networks] {
            let policy = crate::policy::Policy::default();
            policy.set_host_networks(HostNetworks { own: Vec::new(), networks });
            let at = |text: &str| text.parse::<std::net::SocketAddr>().unwrap();
            for open in ["1.1.1.1:443", "140.82.121.4:443", "200.1.1.1:80", "46.1.1.1:80"] {
                assert_eq!(policy.check(at(open), &[]), Ok(at(open)), "{open}");
            }
            assert!(policy.check(at("192.168.1.20:445"), &[]).is_err());
            assert!(policy.check(at("10.8.0.1:22"), &[]).is_err());
        }
    }

    /// A `fib_rule_hdr` (to `dst_len` bits, from `src_len` bits, looking up
    /// table 100) with attributes.
    fn rule_message(dst_len: u8, src_len: u8, attributes: &[(u16, &[u8])]) -> Vec<u8> {
        let mut out = vec![AF_INET, dst_len, src_len, 0, 100, 0, 0, 1, 0, 0, 0, 0];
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

    /// `ip rule add to 198.51.0.0/22 lookup 100` sends that network
    /// elsewhere than the main table: closed. Rules of every destination
    /// (the three the kernel starts with, one by source or by mark) and
    /// ones wider than a /8 are not.
    #[test]
    fn routing_rules_to_a_destination_are_networks_of_the_host() {
        const FRA_SRC: u16 = 2;
        const FRA_TABLE: u16 = 15;
        const FRA_PRIORITY: u16 = 6;
        const FRA_FWMARK: u16 = 10;
        let table: (u16, &[u8]) = (FRA_TABLE, &100u32.to_ne_bytes());
        let mut datagram = message(
            RTM_NEWRULE,
            3,
            &rule_message(22, 0, &[(FRA_DST, &[198, 51, 0, 0]), table, (FRA_PRIORITY, &[0, 1, 0, 0])]),
        );
        datagram.extend(message(
            RTM_NEWRULE,
            3,
            &rule_message(32, 24, &[(FRA_DST, &[203, 0, 114, 9]), table]),
        ));
        datagram.extend(message(RTM_NEWRULE, 3, &rule_message(0, 0, &[(FRA_TABLE, &255u32.to_ne_bytes())])));
        datagram.extend(message(
            RTM_NEWRULE,
            3,
            &rule_message(0, 24, &[(FRA_SRC, &[192, 168, 5, 0]), table]),
        ));
        datagram.extend(message(RTM_NEWRULE, 3, &rule_message(0, 0, &[(FRA_FWMARK, &[1, 0, 0, 0]), table])));
        datagram.extend(message(RTM_NEWRULE, 3, &rule_message(1, 0, &[(FRA_DST, &[128, 0, 0, 0]), table])));
        datagram.extend(flagged(NLMSG_DONE, 2, 3, &0i32.to_ne_bytes()));
        let batch = parse(&datagram, 3).unwrap();
        assert_eq!(batch.networks, vec![network("198.51.0.0", 22), network("203.0.114.9", 32)]);
        assert!(batch.done && !batch.interrupted);
        assert_eq!(parse(&message(RTM_NEWRULE, 3, &[2, 24, 0, 0]), 3), Err(NetlinkError::Malformed));
        let mut broken = rule_message(24, 0, &[(FRA_DST, &[1, 2, 3, 0])]);
        broken[12] = 40;
        assert_eq!(parse(&message(RTM_NEWRULE, 3, &broken), 3), Err(NetlinkError::Malformed));
    }

    /// A dump that failed under way says so at its end; one the kernel's
    /// changes cut into is read again, and given up on if it never comes
    /// whole, so the last reading stays.
    #[test]
    fn a_dump_that_failed_or_changed_under_way_is_no_reading() {
        const EINTR: i32 = 4;
        const EBUSY: i32 = 16;
        let route = message(RTM_NEWROUTE, 2, &rtmsg(AF_INET, 24, &[(RTA_DST, &[192, 168, 1, 0])]));
        let failed = [route.clone(), message(NLMSG_DONE, 2, &(-EINTR).to_ne_bytes())].concat();
        assert_eq!(parse(&failed, 2), Err(NetlinkError::Refused(EINTR)));
        // An old kernel's end without a code is an end.
        assert!(parse(&message(NLMSG_DONE, 2, &[]), 2).unwrap().done);
        let cut = [
            flagged(RTM_NEWROUTE, 2 | NLM_F_DUMP_INTR, 2, &rtmsg(AF_INET, 24, &[(RTA_DST, &[10, 1, 0, 0])])),
            message(NLMSG_DONE, 2, &0i32.to_ne_bytes()),
        ]
        .concat();
        let batch = parse(&cut, 2).unwrap();
        assert!(batch.done && batch.interrupted);
        // Another dump's mark is not this one's.
        assert!(!parse(&cut, 3).unwrap().interrupted);
        assert!(parse(&flagged(NLMSG_DONE, NLM_F_DUMP_INTR, 2, &[0; 4]), 2).unwrap().interrupted);

        let dumped = |networks: Vec<Network>, interrupted| {
            Ok(Dumped { found: HostNetworks { own: Vec::new(), networks }, interrupted })
        };
        // Cut into twice, then whole: read three times, each anew.
        let mut seqs = Vec::new();
        let read = whole(
            |seq| {
                seqs.push(seq);
                dumped(vec![network("10.0.0.0", 8)], seqs.len() < 3)
            },
            5,
        );
        assert_eq!(read.unwrap().networks, vec![network("10.0.0.0", 8)]);
        assert_eq!(seqs, vec![5, 6, 7]);
        // Never whole: no reading.
        let mut tries = 0;
        assert!(
            whole(
                |_| {
                    tries += 1;
                    dumped(Vec::new(), true)
                },
                1
            )
            .is_err()
        );
        assert_eq!(tries, DUMP_TRIES);
        // An error ends it at once.
        let mut tries = 0;
        let error = whole(
            |_| {
                tries += 1;
                Err(NetlinkError::Refused(EBUSY).into())
            },
            1,
        )
        .unwrap_err();
        assert_eq!((tries, error.kind()), (1, io::ErrorKind::InvalidData));

        // Following: the first reading never came whole, so none is set
        // (the relay stays not ready); a later one that does not come whole
        // leaves the last in place.
        let mut script = Script { timeouts: Vec::new(), left: 3 };
        let mut readings =
            [Err(io::Error::other("cut")), Ok(lan(network("192.168.1.0", 24))), Err(io::Error::other("cut"))]
                .into_iter();
        let mut set = Vec::new();
        follow(&mut script, || readings.next().unwrap(), |host| set.push(host));
        assert_eq!(set, vec![lan(network("192.168.1.0", 24))]);
    }

    /// A host with tens of thousands of routes (a full table learnt by BGP)
    /// is read in time: each network once, without comparing every pair.
    #[test]
    fn many_routes_are_merged_in_time() {
        let routes: Vec<Network> = (0..50_000u32)
            .map(|n| Network::new(std::net::Ipv4Addr::from((44 << 24) | (n << 8)).into(), 24).unwrap())
            .collect();
        let addresses = HostNetworks {
            own: vec![network("192.168.1.10", 32)],
            networks: vec![network("192.168.1.10", 24), network("44.0.0.0", 24)],
        };
        let routes = HostNetworks { own: vec![network("192.168.1.10", 32)], networks: routes };
        let started = Instant::now();
        let merged = merged([addresses, routes.clone(), routes.clone(), routes]);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(merged.networks.len(), 50_001);
        assert_eq!(
            merged.networks[..3],
            [network("192.168.1.10", 24), network("44.0.0.0", 24), network("44.0.1.0", 24)]
        );
        assert_eq!(merged.own, vec![network("192.168.1.10", 32)]);
    }

    fn lan(network: Network) -> HostNetworks {
        HostNetworks { own: Vec::new(), networks: vec![network] }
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
            Ok(lan(network("192.168.1.10", 24))),
            Err(io::Error::other("busy")),
            Ok(lan(network("10.0.0.1", 8))),
        ]
        .into_iter();
        let mut set = Vec::new();
        follow(&mut script, || readings.next().unwrap(), |host| set.push(host));
        assert_eq!(set, vec![lan(network("192.168.1.10", 24)), lan(network("10.0.0.1", 8))]);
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
        // Its own: the local address, never the peer's.
        assert_eq!(
            batch.own,
            vec![network("192.168.1.10", 32), network("2a01:4f8::5", 128), network("10.8.0.1", 32)]
        );
        assert!(!batch.done);
        assert_eq!(
            parse(&message(NLMSG_DONE, 1, &[0; 4]), 1).unwrap(),
            Batch { networks: vec![], own: vec![], done: true, interrupted: false }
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
    /// and its local routes; never a default route, never IPv6. Its routing
    /// rules are read too (the kernel's three are of every destination).
    #[test]
    fn the_kernel_lists_the_loopback() {
        let host = host_networks().unwrap();
        let networks = &host.networks;
        assert!(networks.contains(&network("127.0.0.1", 8)), "{networks:?}");
        assert!(networks.contains(&network("127.0.0.0", 8)), "{networks:?}");
        assert!(networks.iter().all(|network| network.prefix() > 0 && network.address().is_ipv4()));
        // Its own: the loopback's address, and its local route's network.
        assert!(host.own.contains(&network("127.0.0.1", 32)), "{:?}", host.own);
        assert!(host.own.contains(&network("127.0.0.0", 8)), "{:?}", host.own);
    }
}
