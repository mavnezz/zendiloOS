//! Where a sandbox may connect to: a public IPv4 address, never one of the
//! host's own or in a network the host is on or has a route or routing rule
//! to, never port 0, never IPv6 (an IPv4-mapped address is its IPv4
//! address). Until the host's addresses, routes and rules were read once,
//! nothing at all. Decided
//! here for every connection; what the guest's nftables refuse early is
//! only a courtesy.

use std::net::SocketAddr;
use std::sync::{PoisonError, RwLock};

use zendiloos_sandbox_proto::address::{self, Network};
use zendiloos_sandbox_proto::connect::Reason;

#[derive(Debug, Default)]
pub struct Policy {
    /// The host's addresses with their networks and the networks it has
    /// routes or routing rules to, refreshed while the relay runs: the NAS itself and its
    /// LAN, also where they are public. `None` until they were first read.
    host: RwLock<Option<Vec<Network>>>,
    /// Open despite the rules: for tests, which have no public server to
    /// connect to. The relay's program never sets any.
    open: Vec<Network>,
}

impl Policy {
    pub fn new(open: Vec<Network>) -> Self {
        Self { host: RwLock::default(), open }
    }

    pub fn set_host_networks(&self, networks: Vec<Network>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Some(networks);
    }

    /// The host's networks, `None` before they were first read.
    pub fn host_networks(&self) -> Option<Vec<Network>> {
        self.host.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The address to connect to (an IPv4-mapped one as IPv4), or why not.
    pub fn check(&self, destination: SocketAddr) -> Result<SocketAddr, Reason> {
        let ip = address::canonical(destination.ip());
        if destination.port() == 0 {
            return Err(Reason::BadPort);
        }
        let host = self.host.read().unwrap_or_else(PoisonError::into_inner);
        let Some(host) = host.as_deref() else {
            return Err(Reason::NotReady);
        };
        if self.open.iter().any(|network| network.contains(ip)) {
            return Ok(SocketAddr::new(ip, destination.port()));
        }
        if address::closed(ip) {
            return Err(Reason::ClosedAddress);
        }
        if host.iter().any(|network| network.contains(ip)) {
            return Err(Reason::HostAddress);
        }
        Ok(SocketAddr::new(ip, destination.port()))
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

    /// A policy that knows the host has no networks to close.
    fn ready() -> Policy {
        let policy = Policy::default();
        policy.set_host_networks(Vec::new());
        policy
    }

    #[test]
    fn public_addresses_pass_and_mapped_ones_become_ipv4() {
        let policy = ready();
        assert_eq!(policy.check(at("1.1.1.1:443")), Ok(at("1.1.1.1:443")));
        assert_eq!(policy.check(at("[::ffff:8.8.8.8]:53")), Ok(at("8.8.8.8:53")));
    }

    /// No IPv6 path: also not to an address beside the host's own prefix
    /// (a DHCPv6 address is a /128, its /64 and the next one the LAN).
    #[test]
    fn every_ipv6_destination_is_refused() {
        let policy = ready();
        policy.set_host_networks(vec![network("2a02:8070:a1:b200::10", 128)]);
        for text in ["[2606:4700::1111]:443", "[2a02:8070:a1:b201::23]:80", "[2a02:8070:a1:b200::11]:22"] {
            assert_eq!(policy.check(at(text)), Err(Reason::ClosedAddress), "{text}");
        }
    }

    /// Until the host's addresses and routes were read, nothing passes.
    #[test]
    fn nothing_passes_before_the_host_is_known() {
        let policy = Policy::new(vec![network("127.0.0.1", 32)]);
        assert_eq!(policy.host_networks(), None);
        assert_eq!(policy.check(at("1.1.1.1:443")), Err(Reason::NotReady));
        assert_eq!(policy.check(at("127.0.0.1:8080")), Err(Reason::NotReady));
        assert_eq!(policy.check(at("1.1.1.1:0")), Err(Reason::BadPort));
        policy.set_host_networks(Vec::new());
        assert_eq!(policy.check(at("1.1.1.1:443")), Ok(at("1.1.1.1:443")));
    }

    #[test]
    fn closed_addresses_and_port_0_are_refused() {
        let policy = ready();
        assert_eq!(policy.check(at("10.0.0.1:80")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[::ffff:127.0.0.1]:22")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[fd00::1]:22")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("8.8.8.8:0")), Err(Reason::BadPort));
    }

    #[test]
    fn the_host_and_its_networks_are_refused_also_when_public() {
        let policy = Policy::default();
        // Its own network, and a LAN of public addresses behind a router it
        // has a static route to.
        policy.set_host_networks(vec![network("203.0.114.10", 29), network("198.51.0.0", 22)]);
        assert_eq!(policy.check(at("203.0.114.10:443")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.14:22")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("[::ffff:203.0.114.9]:80")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.16:22")), Ok(at("203.0.114.16:22")));
        assert_eq!(policy.check(at("198.51.3.7:445")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("198.51.4.7:445")), Ok(at("198.51.4.7:445")));
        assert_eq!(policy.host_networks().map(|networks| networks.len()), Some(2));
        policy.set_host_networks(Vec::new());
        assert_eq!(policy.check(at("203.0.114.10:443")), Ok(at("203.0.114.10:443")));
    }

    #[test]
    fn what_tests_open_is_open() {
        let policy = Policy::new(vec![network("127.0.0.1", 32)]);
        policy.set_host_networks(Vec::new());
        assert_eq!(policy.check(at("127.0.0.1:8080")), Ok(at("127.0.0.1:8080")));
        assert_eq!(policy.check(at("127.0.0.2:8080")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("127.0.0.1:0")), Err(Reason::BadPort));
    }
}
