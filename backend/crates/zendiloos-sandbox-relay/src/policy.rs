//! Where a sandbox may connect to: a public IPv4 address, never one of the
//! host's own or in a network the host is on or has a route or routing rule
//! to, never port 0, never IPv6 (an IPv4-mapped address is its IPv4
//! address); and besides, what is opened to the sandbox ([`Opening`]): an
//! address or network in the LAN, the host itself only on a port an
//! opening names and never on a port of the host's own services, never the
//! loopback, link-local, multicast or reserved addresses. Until the host's
//! addresses, routes and rules were read once, nothing at all. Decided
//! here for every connection; what the guest's nftables refuse early is
//! only a courtesy.

use std::net::SocketAddr;
use std::sync::{PoisonError, RwLock};

use zendiloos_sandbox_proto::address::{self, Network, Opening};
use zendiloos_sandbox_proto::connect::Reason;

use crate::netlink::HostNetworks;

#[derive(Debug, Default)]
pub struct Policy {
    /// The host's own addresses and the networks it is on or has routes
    /// or routing rules to, refreshed while the relay runs: the NAS itself
    /// and its LAN, also where they are public. `None` until they were
    /// first read.
    host: RwLock<Option<HostNetworks>>,
    /// The ports of the host's own services, as zendiloosd last named
    /// them: closed at the host's addresses whatever is opened.
    services: RwLock<Vec<u16>>,
    /// Open despite the rules: for tests, which have no public server to
    /// connect to. The relay's program never sets any.
    open: Vec<Network>,
}

impl Policy {
    pub fn new(open: Vec<Network>) -> Self {
        Self { open, ..Self::default() }
    }

    pub fn set_host_networks(&self, host: HostNetworks) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Some(host);
    }

    /// The host's networks, `None` before they were first read.
    pub fn host_networks(&self) -> Option<HostNetworks> {
        self.host.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn set_host_services(&self, ports: Vec<u16>) {
        *self.services.write().unwrap_or_else(PoisonError::into_inner) = ports;
    }

    /// The address to connect to (an IPv4-mapped one as IPv4) for a
    /// sandbox with these openings, or why not.
    pub fn check(&self, destination: SocketAddr, opened: &[Opening]) -> Result<SocketAddr, Reason> {
        let ip = address::canonical(destination.ip());
        let port = destination.port();
        if port == 0 {
            return Err(Reason::BadPort);
        }
        let host = self.host.read().unwrap_or_else(PoisonError::into_inner);
        let Some(host) = host.as_ref() else {
            return Err(Reason::NotReady);
        };
        let target = SocketAddr::new(ip, port);
        if self.open.iter().any(|network| network.contains(ip)) {
            return Ok(target);
        }
        if !address::openable(ip) {
            return Err(Reason::ClosedAddress);
        }
        if host.own.iter().any(|network| network.contains(ip)) {
            if self.services.read().unwrap_or_else(PoisonError::into_inner).contains(&port) {
                return Err(Reason::HostService);
            }
            // The host itself: only on a port an opening names.
            let named = opened.iter().any(|opening| opening.port().is_some() && opening.opens(ip, port));
            return if named { Ok(target) } else { Err(Reason::HostAddress) };
        }
        let opened = opened.iter().any(|opening| opening.opens(ip, port));
        if address::closed(ip) {
            return if opened { Ok(target) } else { Err(Reason::ClosedAddress) };
        }
        if host.networks.iter().any(|network| network.contains(ip)) {
            return if opened { Ok(target) } else { Err(Reason::HostAddress) };
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn network(text: &str, prefix: u8) -> Network {
        Network::new(text.parse().unwrap(), prefix).unwrap()
    }

    fn opening(text: &str) -> Opening {
        Opening::parse(text).unwrap()
    }

    fn networks(networks: Vec<Network>) -> HostNetworks {
        HostNetworks { own: Vec::new(), networks }
    }

    /// A policy that knows the host has no networks to close.
    fn ready() -> Policy {
        let policy = Policy::default();
        policy.set_host_networks(HostNetworks::default());
        policy
    }

    /// A NAS at 192.168.1.10 in its LAN, with Docker's bridge, a VPN's
    /// network and the loopback, its web interface on 80 and 443 and SSH
    /// on 22.
    fn nas() -> Policy {
        let policy = Policy::default();
        policy.set_host_networks(HostNetworks {
            own: vec![
                network("192.168.1.10", 32),
                network("172.17.0.1", 32),
                network("127.0.0.0", 8),
                network("10.9.0.0", 24),
            ],
            networks: vec![
                network("192.168.1.10", 24),
                network("172.17.0.1", 16),
                network("127.0.0.0", 8),
                network("10.9.0.0", 24),
                network("100.64.0.0", 10),
            ],
        });
        policy.set_host_services(vec![22, 80, 443]);
        policy
    }

    #[test]
    fn public_addresses_pass_and_mapped_ones_become_ipv4() {
        let policy = ready();
        assert_eq!(policy.check(at("1.1.1.1:443"), &[]), Ok(at("1.1.1.1:443")));
        assert_eq!(policy.check(at("[::ffff:8.8.8.8]:53"), &[]), Ok(at("8.8.8.8:53")));
    }

    /// No IPv6 path: also not to an address beside the host's own prefix
    /// (a DHCPv6 address is a /128, its /64 and the next one the LAN).
    #[test]
    fn every_ipv6_destination_is_refused() {
        let policy = ready();
        policy.set_host_networks(networks(vec![network("2a02:8070:a1:b200::10", 128)]));
        for text in ["[2606:4700::1111]:443", "[2a02:8070:a1:b201::23]:80", "[2a02:8070:a1:b200::11]:22"] {
            assert_eq!(policy.check(at(text), &[]), Err(Reason::ClosedAddress), "{text}");
        }
    }

    /// Until the host's addresses and routes were read, nothing passes.
    #[test]
    fn nothing_passes_before_the_host_is_known() {
        let policy = Policy::new(vec![network("127.0.0.1", 32)]);
        assert_eq!(policy.host_networks(), None);
        let lan = [opening("192.168.1.0/24")];
        assert_eq!(policy.check(at("1.1.1.1:443"), &[]), Err(Reason::NotReady));
        assert_eq!(policy.check(at("127.0.0.1:8080"), &[]), Err(Reason::NotReady));
        assert_eq!(policy.check(at("192.168.1.20:80"), &lan), Err(Reason::NotReady));
        assert_eq!(policy.check(at("1.1.1.1:0"), &[]), Err(Reason::BadPort));
        policy.set_host_networks(HostNetworks::default());
        assert_eq!(policy.check(at("1.1.1.1:443"), &[]), Ok(at("1.1.1.1:443")));
    }

    #[test]
    fn closed_addresses_and_port_0_are_refused() {
        let policy = ready();
        assert_eq!(policy.check(at("10.0.0.1:80"), &[]), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[::ffff:127.0.0.1]:22"), &[]), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[fd00::1]:22"), &[]), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("8.8.8.8:0"), &[]), Err(Reason::BadPort));
        assert_eq!(policy.check(at("192.168.1.20:0"), &[opening("192.168.1.20")]), Err(Reason::BadPort));
    }

    #[test]
    fn the_host_and_its_networks_are_refused_also_when_public() {
        let policy = Policy::default();
        // Its own network, and a LAN of public addresses behind a router it
        // has a static route to.
        policy.set_host_networks(HostNetworks {
            own: vec![network("203.0.114.10", 32)],
            networks: vec![network("203.0.114.10", 29), network("198.51.0.0", 22)],
        });
        assert_eq!(policy.check(at("203.0.114.10:443"), &[]), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.14:22"), &[]), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("[::ffff:203.0.114.9]:80"), &[]), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.16:22"), &[]), Ok(at("203.0.114.16:22")));
        assert_eq!(policy.check(at("198.51.3.7:445"), &[]), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("198.51.4.7:445"), &[]), Ok(at("198.51.4.7:445")));
        assert_eq!(policy.host_networks().map(|host| host.networks.len()), Some(2));
        // Opened: the LAN of public addresses, and the host on one port.
        let opened = [opening("198.51.0.0/22"), opening("203.0.114.10:8080")];
        assert_eq!(policy.check(at("198.51.3.7:445"), &opened), Ok(at("198.51.3.7:445")));
        assert_eq!(policy.check(at("203.0.114.10:8080"), &opened), Ok(at("203.0.114.10:8080")));
        assert_eq!(policy.check(at("203.0.114.10:8081"), &opened), Err(Reason::HostAddress));
        policy.set_host_networks(HostNetworks::default());
        assert_eq!(policy.check(at("203.0.114.10:443"), &[]), Ok(at("203.0.114.10:443")));
    }

    #[test]
    fn what_tests_open_is_open() {
        let policy = Policy::new(vec![network("127.0.0.1", 32)]);
        policy.set_host_networks(HostNetworks::default());
        assert_eq!(policy.check(at("127.0.0.1:8080"), &[]), Ok(at("127.0.0.1:8080")));
        assert_eq!(policy.check(at("127.0.0.2:8080"), &[]), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("127.0.0.1:0"), &[]), Err(Reason::BadPort));
    }

    /// Hosts and networks in the LAN, a VPN's and Docker's open as they
    /// are opened: an address, a network, with a port or without.
    #[test]
    fn openings_open_the_lan() {
        let policy = nas();
        let opened = [opening("192.168.1.20"), opening("192.168.1.30:5432"), opening("100.64.0.0/10")];
        assert_eq!(policy.check(at("192.168.1.20:445"), &opened), Ok(at("192.168.1.20:445")));
        assert_eq!(policy.check(at("[::ffff:192.168.1.20]:22"), &opened), Ok(at("192.168.1.20:22")));
        assert_eq!(policy.check(at("192.168.1.30:5432"), &opened), Ok(at("192.168.1.30:5432")));
        assert_eq!(policy.check(at("192.168.1.30:22"), &opened), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("192.168.1.21:445"), &opened), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("100.101.102.103:22"), &opened), Ok(at("100.101.102.103:22")));
        // Not the host's network, but private: closed until opened.
        assert_eq!(policy.check(at("10.1.2.3:80"), &opened), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("10.1.2.3:80"), &[opening("10.0.0.0/8")]), Ok(at("10.1.2.3:80")));
        // A container on Docker's bridge, by its address.
        assert_eq!(policy.check(at("172.17.0.2:5432"), &[opening("172.17.0.2")]), Ok(at("172.17.0.2:5432")));
        // Another sandbox's openings are not this one's.
        assert_eq!(policy.check(at("192.168.1.20:445"), &[]), Err(Reason::ClosedAddress));
    }

    /// The NAS itself opens only on a port an opening names, never on its
    /// own services' ports, and never by a network that holds it.
    #[test]
    fn the_host_opens_only_on_a_port_named() {
        let policy = nas();
        let lan = [opening("192.168.1.0/24")];
        assert_eq!(policy.check(at("192.168.1.20:80"), &lan), Ok(at("192.168.1.20:80")));
        assert_eq!(policy.check(at("192.168.1.10:5432"), &lan), Err(Reason::HostAddress));
        assert_eq!(
            policy.check(at("192.168.1.10:5432"), &[opening("192.168.1.10")]),
            Err(Reason::HostAddress)
        );
        let port = [opening("192.168.1.10:5432")];
        assert_eq!(policy.check(at("192.168.1.10:5432"), &port), Ok(at("192.168.1.10:5432")));
        assert_eq!(policy.check(at("192.168.1.10:5433"), &port), Err(Reason::HostAddress));
        // A network with a port names the port: the NAS's too.
        let lan_port = [opening("192.168.1.0/24:5432")];
        assert_eq!(policy.check(at("192.168.1.10:5432"), &lan_port), Ok(at("192.168.1.10:5432")));
        // Its own services' ports never, also opened by name, also at its
        // other addresses (Docker's bridge, a local route's network).
        for (text, opened) in [
            ("192.168.1.10:22", "192.168.1.10:22"),
            ("192.168.1.10:443", "192.168.1.10:443"),
            ("192.168.1.10:80", "192.168.1.0/24:80"),
            ("172.17.0.1:443", "172.17.0.1:443"),
            ("10.9.0.7:22", "10.9.0.0/24:22"),
        ] {
            assert_eq!(policy.check(at(text), &[opening(opened)]), Err(Reason::HostService), "{text}");
            assert_eq!(policy.check(at(text), &[]), Err(Reason::HostService), "{text}");
        }
        assert_eq!(policy.check(at("10.9.0.7:8080"), &[opening("10.9.0.7:8080")]), Ok(at("10.9.0.7:8080")));
        // The services change with what zendiloosd says.
        policy.set_host_services(vec![5432]);
        assert_eq!(policy.check(at("192.168.1.10:5432"), &port), Err(Reason::HostService));
        assert_eq!(
            policy.check(at("192.168.1.10:443"), &[opening("192.168.1.10:443")]),
            Ok(at("192.168.1.10:443"))
        );
    }

    /// The loopback, link-local, multicast and reserved addresses stay
    /// closed whatever is opened (an opening cannot name them, and one that
    /// came anyway opens nothing there).
    #[test]
    fn what_is_never_opened_stays_closed() {
        let policy = nas();
        for text in
            ["127.0.0.1:5432", "169.254.169.254:80", "224.0.0.251:5353", "255.255.255.255:9", "0.0.0.1:80"]
        {
            assert_eq!(
                policy.check(at(text), &[opening("192.168.1.0/24")]),
                Err(Reason::ClosedAddress),
                "{text}"
            );
        }
    }
}
