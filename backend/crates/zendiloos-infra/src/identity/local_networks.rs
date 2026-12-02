//! The IPv6 networks this machine is on: those it has addresses in, from
//! the kernel's list of them in `/proc/net/if_inet6`, and those it reaches
//! directly over an Ethernet-like device, from its routes in
//! `/proc/net/ipv6_route`.

use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zendiloos_identity::application::ports::LocalNetworks;
use zendiloos_identity::domain::AddressRange;
use zendiloos_kernel::PortError;

const WHAT: &str = "IPv6 addresses";

/// A route through a gateway (`RTF_GATEWAY`).
const RTF_GATEWAY: u32 = 0x0002;
/// A route that refuses (`RTF_REJECT`): unreachable, prohibited.
const RTF_REJECT: u32 = 0x0200;
/// A route to one of the machine's own addresses (`RTF_LOCAL`).
const RTF_LOCAL: u32 = 0x8000_0000;
/// The shortest prefix a route may have to count: a LAN is a /64. A VPN
/// sends the whole internet through itself by shorter direct routes
/// (OpenVPN's `::/3` and `2000::/4`, WireGuard's `::/1` and `8000::/1`).
const MIN_ROUTE_PREFIX: u8 = 64;
/// The hardware type of an Ethernet-like device in `/sys/class/net/*/type`
/// (`ARPHRD_ETHER`): an Ethernet port, a bridge, a bond, a VLAN.
const ARPHRD_ETHER: &str = "1";

/// For the login throttle: which IPv6 clients are on a network of the NAS.
#[derive(Debug, Clone)]
pub struct ProcLocalNetworks {
    addresses: PathBuf,
    routes: PathBuf,
    devices: PathBuf,
}

impl Default for ProcLocalNetworks {
    fn default() -> Self {
        Self::at("/proc/net", "/sys/class/net")
    }
}

impl ProcLocalNetworks {
    /// Reads `if_inet6` and `ipv6_route` in `proc`, and the devices' types
    /// in `devices`, instead. For tests.
    pub fn at(proc: impl AsRef<Path>, devices: impl AsRef<Path>) -> Self {
        let proc = proc.as_ref();
        Self {
            addresses: proc.join("if_inet6"),
            routes: proc.join("ipv6_route"),
            devices: devices.as_ref().to_path_buf(),
        }
    }

    /// Whether `device` is Ethernet-like, which a tunnel (WireGuard, a
    /// `tun` device, PPP, `sit`) is not: what such a device reaches
    /// directly lies behind the tunnel's other end, not beside the NAS. A
    /// device gone meanwhile is not.
    async fn is_ethernet(&self, device: &str) -> bool {
        if device.is_empty() || device.contains('/') || device.starts_with('.') {
            return false;
        }
        let kind = tokio::fs::read_to_string(self.devices.join(device).join("type")).await;
        kind.is_ok_and(|kind| kind.trim() == ARPHRD_ETHER)
    }
}

/// The table at `path`; without IPv6 in the kernel there is no such file,
/// and nothing in it.
async fn read(path: &Path) -> Result<String, PortError> {
    match tokio::fs::read_to_string(path).await {
        Ok(table) => Ok(table),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(PortError::new(WHAT, error)),
    }
}

#[async_trait]
impl LocalNetworks for ProcLocalNetworks {
    async fn ipv6_on_link(&self) -> Result<Vec<AddressRange>, PortError> {
        let mut networks = parse_addresses(&read(&self.addresses).await?);
        // With an address from DHCPv6 (a /128) the LAN's /64 is only a
        // route, learnt from the router's advertisements.
        for (network, device) in parse_routes(&read(&self.routes).await?) {
            if !networks.contains(&network) && self.is_ethernet(device).await {
                networks.push(network);
            }
        }
        Ok(networks)
    }
}

fn address(hex: &str) -> Option<Ipv6Addr> {
    u128::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 32).map(Ipv6Addr::from)
}

/// The networks of the lines `<32 hex digits> <index> <prefix length> <scope>
/// <flags> <interface>`, each once; the loopback address is no network.
fn parse_addresses(table: &str) -> Vec<AddressRange> {
    let mut networks = Vec::new();
    for line in table.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [address_hex, _, prefix, ..] = fields[..] else { continue };
        let Some(address) = address(address_hex) else { continue };
        let Ok(prefix) = u8::from_str_radix(prefix, 16) else { continue };
        if address.is_loopback() {
            continue;
        }
        if let Some(network) = AddressRange::network_of(IpAddr::V6(address), prefix)
            && !networks.contains(&network)
        {
            networks.push(network);
        }
    }
    networks
}

/// The networks of at least /64 reached without a gateway, with the device
/// of each route there, from the lines `<destination> <prefix
/// length> <source> <prefix length> <next hop> <metric> <references> <use>
/// <flags> <device>` (of every routing table: a VPN's own tables too): not
/// a shorter prefix, multicast, routes that refuse or go to the machine
/// itself, nor anything on the loopback device.
fn parse_routes(table: &str) -> Vec<(AddressRange, &str)> {
    let mut networks: Vec<(AddressRange, &str)> = Vec::new();
    for line in table.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [destination, prefix, _, _, next_hop, _, _, _, flags, device] = fields[..] else { continue };
        let (Some(destination), Some(next_hop)) = (address(destination), address(next_hop)) else { continue };
        let (Ok(prefix), Ok(flags)) = (u8::from_str_radix(prefix, 16), u32::from_str_radix(flags, 16)) else {
            continue;
        };
        let direct = next_hop.is_unspecified() && flags & (RTF_GATEWAY | RTF_REJECT | RTF_LOCAL) == 0;
        if !direct || prefix < MIN_ROUTE_PREFIX || destination.is_multicast() || device == "lo" {
            continue;
        }
        if let Some(network) = AddressRange::network_of(IpAddr::V6(destination), prefix)
            && !networks.contains(&(network, device))
        {
            networks.push((network, device));
        }
    }
    networks
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESSES: &str = "\
00000000000000000000000000000001 01 80 10 80       lo
20010db8000100000a0027fffe8d9a11 02 40 00 00     eth0
fe800000000000000a0027fffe8d9a11 02 40 20 80     eth0
20010db80001000041c8a3b5e7d10a22 02 40 00 01     eth0
fd000000000000010000000000000001 03 30 00 80      br0
garbage
";

    /// A LAN whose address came from DHCPv6: the /128 is the address, the
    /// /64 a route from the router's advertisements.
    const DHCPV6_ADDRESSES: &str = "\
00000000000000000000000000000001 01 80 10 80       lo
20010db8000200000000000000000123 02 80 00 00     eth0
fe800000000000000a0027fffe8d9a11 02 40 20 80     eth0
";

    const ROUTES: &str = "\
20010db8000200000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00040001     eth0
fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     eth0
fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     tun0
00000000000000000000000000000000 01 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001      wg0
80000000000000000000000000000000 01 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001      wg0
fd420042000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001      wg0
00000000000000000000000000000000 03 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001     tun0
20000000000000000000000000000000 04 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001     tun0
30000000000000000000000000000000 04 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001     tun0
20010db8000500000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     tun0
fd000001000000000000000000000000 30 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     eth0
20010db8000900000000000000000000 30 00000000000000000000000000000000 00 fe80000000000000022a6afffe6f1c41 00000400 00000001 00000000 00000003     eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe80000000000000022a6afffe6f1c41 00000400 00000001 00000000 00450003     eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo
20010db8000200000000000000000123 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000002 00000000 80200001     eth0
00000000000000000000000000000001 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000008 00000000 80200001       lo
20010db8000700000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00200200       lo
ff000000000000000000000000000000 08 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     eth0
garbage
";

    #[test]
    fn reads_the_networks_of_the_addresses_once_each() {
        let networks: Vec<String> = parse_addresses(ADDRESSES).iter().map(ToString::to_string).collect();
        assert_eq!(networks, ["2001:db8:1::/64", "fe80::/64", "fd00::/48"]);
    }

    /// `/sys/class/net` with an Ethernet port, a WireGuard and an OpenVPN
    /// tunnel.
    fn devices(dir: &Path) -> PathBuf {
        let devices = dir.join("class-net");
        for (device, kind) in [("eth0", "1"), ("wg0", "65534"), ("tun0", "65534")] {
            std::fs::create_dir_all(devices.join(device)).unwrap();
            std::fs::write(devices.join(device).join("type"), format!("{kind}\n")).unwrap();
        }
        devices
    }

    #[test]
    fn reads_the_networks_of_at_least_64_reached_without_a_gateway() {
        let routes: Vec<String> =
            parse_routes(ROUTES).iter().map(|(network, device)| format!("{network} {device}")).collect();
        assert_eq!(
            routes,
            [
                "2001:db8:2::/64 eth0",
                "fe80::/64 eth0",
                "fe80::/64 tun0",
                "fd42:42::/64 wg0",
                "2001:db8:5::/64 tun0"
            ],
            "neither the VPNs' routes for the whole internet nor a /48"
        );
    }

    /// With the routes of a VPN that sends all IPv6 through itself, only
    /// what the Ethernet port reaches is on-link.
    #[tokio::test]
    async fn the_lan_of_an_address_from_dhcpv6_is_its_route_and_a_tunnel_is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("if_inet6"), DHCPV6_ADDRESSES).unwrap();
        std::fs::write(dir.path().join("ipv6_route"), ROUTES).unwrap();
        let networks = ProcLocalNetworks::at(dir.path(), devices(dir.path())).ipv6_on_link().await.unwrap();
        let networks: Vec<String> = networks.iter().map(ToString::to_string).collect();
        assert_eq!(networks, ["2001:db8:2::123", "fe80::/64", "2001:db8:2::/64"]);
    }

    #[tokio::test]
    async fn a_route_on_a_device_of_unknown_type_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ipv6_route"), ROUTES).unwrap();
        let networks =
            ProcLocalNetworks::at(dir.path(), dir.path().join("none")).ipv6_on_link().await.unwrap();
        assert!(networks.is_empty(), "{networks:?}");
    }

    #[tokio::test]
    async fn no_ipv6_no_networks() {
        let dir = tempfile::tempdir().unwrap();
        let networks = ProcLocalNetworks::at(dir.path(), devices(dir.path()));
        assert!(networks.ipv6_on_link().await.unwrap().is_empty());
        std::fs::write(dir.path().join("if_inet6"), ADDRESSES).unwrap();
        assert_eq!(networks.ipv6_on_link().await.unwrap().len(), 3);
    }
}
