//! Where a sandbox may connect to: a public address, never one of the
//! host's own or in a network the host is on, never port 0. Decided here
//! for every connection; what the guest's nftables refuse early is only a
//! courtesy.

use std::net::SocketAddr;
use std::sync::{PoisonError, RwLock};

use zendiloos_sandbox_proto::address::{self, Network};
use zendiloos_sandbox_proto::connect::Reason;

#[derive(Debug, Default)]
pub struct Policy {
    /// The host's addresses with their networks, refreshed while the relay
    /// runs: the NAS itself and its LAN, also where they are public.
    host: RwLock<Vec<Network>>,
    /// Open despite the rules: for tests, which have no public server to
    /// connect to. The relay's program never sets any.
    open: Vec<Network>,
}

impl Policy {
    pub fn new(open: Vec<Network>) -> Self {
        Self { host: RwLock::default(), open }
    }

    pub fn set_host_networks(&self, networks: Vec<Network>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = networks;
    }

    pub fn host_networks(&self) -> Vec<Network> {
        self.host.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The address to connect to (an IPv4-mapped one as IPv4), or why not.
    pub fn check(&self, destination: SocketAddr) -> Result<SocketAddr, Reason> {
        let ip = address::canonical(destination.ip());
        if destination.port() == 0 {
            return Err(Reason::BadPort);
        }
        if self.open.iter().any(|network| network.contains(ip)) {
            return Ok(SocketAddr::new(ip, destination.port()));
        }
        if address::closed(ip) {
            return Err(Reason::ClosedAddress);
        }
        if self.host.read().unwrap_or_else(PoisonError::into_inner).iter().any(|network| network.contains(ip))
        {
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

    #[test]
    fn public_addresses_pass_and_mapped_ones_become_ipv4() {
        let policy = Policy::default();
        assert_eq!(policy.check(at("1.1.1.1:443")), Ok(at("1.1.1.1:443")));
        assert_eq!(policy.check(at("[::ffff:8.8.8.8]:53")), Ok(at("8.8.8.8:53")));
        assert_eq!(policy.check(at("[2606:4700::1111]:443")), Ok(at("[2606:4700::1111]:443")));
    }

    #[test]
    fn closed_addresses_and_port_0_are_refused() {
        let policy = Policy::default();
        assert_eq!(policy.check(at("10.0.0.1:80")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[::ffff:127.0.0.1]:22")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("[fd00::1]:22")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("8.8.8.8:0")), Err(Reason::BadPort));
    }

    #[test]
    fn the_host_and_its_networks_are_refused_also_when_public() {
        let policy = Policy::default();
        policy.set_host_networks(vec![network("203.0.114.10", 29), network("2a01:4f8:1:2::5", 64)]);
        assert_eq!(policy.check(at("203.0.114.10:443")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.14:22")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("[::ffff:203.0.114.9]:80")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("203.0.114.16:22")), Ok(at("203.0.114.16:22")));
        assert_eq!(policy.check(at("[2a01:4f8:1:2::9]:22")), Err(Reason::HostAddress));
        assert_eq!(policy.check(at("[2a01:4f8:1:3::9]:22")), Ok(at("[2a01:4f8:1:3::9]:22")));
        assert_eq!(policy.host_networks().len(), 2);
        policy.set_host_networks(Vec::new());
        assert_eq!(policy.check(at("203.0.114.10:443")), Ok(at("203.0.114.10:443")));
    }

    #[test]
    fn what_tests_open_is_open() {
        let policy = Policy::new(vec![network("127.0.0.1", 32)]);
        assert_eq!(policy.check(at("127.0.0.1:8080")), Ok(at("127.0.0.1:8080")));
        assert_eq!(policy.check(at("127.0.0.2:8080")), Err(Reason::ClosedAddress));
        assert_eq!(policy.check(at("127.0.0.1:0")), Err(Reason::BadPort));
    }
}
