//! The host's own addresses and the networks they are in, asked of the
//! kernel over rtnetlink (`RTM_GETADDR`), as `ip address` does, without
//! running anything.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use rustix::net::netlink::SocketAddrNetlink;
use rustix::net::sockopt::Timeout;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType};
use zendiloos_sandbox_proto::address::Network;

const NLMSG_HEADER: usize = 16;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const IFADDRMSG: usize = 8;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;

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

/// The request to dump every address, of both families.
pub fn request(seq: u32) -> Vec<u8> {
    let length = (NLMSG_HEADER + IFADDRMSG) as u32;
    let mut out = Vec::with_capacity(NLMSG_HEADER + IFADDRMSG);
    out.extend_from_slice(&length.to_ne_bytes());
    out.extend_from_slice(&RTM_GETADDR.to_ne_bytes());
    out.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&[0; IFADDRMSG]);
    out
}

/// The addresses in one datagram of the answer to [`request`]`(seq)`:
/// each address with its prefix, which is the network it is in.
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
    let mut at = IFADDRMSG;
    while at + 4 <= payload.len() {
        let length = usize::from(read_u16(payload, at)?);
        let kind = read_u16(payload, at + 2)?;
        if length < 4 || at + length > payload.len() {
            return Err(NetlinkError::Malformed);
        }
        let data = &payload[at + 4..at + length];
        if kind == IFA_ADDRESS || kind == IFA_LOCAL {
            let ip = match (family, data.len()) {
                (AF_INET, 4) => Some(IpAddr::V4(Ipv4Addr::new(data[0], data[1], data[2], data[3]))),
                (AF_INET6, 16) => {
                    let octets: [u8; 16] = data.try_into().map_err(|_| NetlinkError::Malformed)?;
                    Some(IpAddr::V6(Ipv6Addr::from(octets)))
                }
                _ => None,
            };
            if let Some(network) = ip.and_then(|ip| Network::new(ip, prefix))
                && !found.contains(&network)
            {
                found.push(network);
            }
        }
        at += align(length);
    }
    Ok(found)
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

/// The host's addresses with their networks, asked of the kernel now.
/// Blocking, two seconds at most per answer.
pub fn host_networks() -> io::Result<Vec<Network>> {
    let socket =
        rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC, None)?;
    rustix::net::sockopt::set_socket_timeout(&socket, Timeout::Recv, Some(Duration::from_secs(2)))?;
    let seq = 1;
    rustix::net::sendto(&socket, &request(seq), SendFlags::empty(), &SocketAddrNetlink::new(0, 0))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut networks = Vec::new();
    // A dump of a few thousand addresses comes in a few dozen datagrams.
    for _ in 0..10_000 {
        let (length, _) = rustix::net::recv(&socket, &mut buffer[..], RecvFlags::empty())?;
        if length == 0 {
            break;
        }
        let batch = parse(&buffer[..length], seq)?;
        networks.extend(batch.networks);
        if batch.done {
            return Ok(networks);
        }
    }
    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the kernel's list of addresses did not end"))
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
    fn the_request_asks_for_a_dump() {
        let request = request(7);
        assert_eq!(request.len(), 24);
        assert_eq!(u32::from_ne_bytes(request[..4].try_into().unwrap()), 24);
        assert_eq!(u16::from_ne_bytes([request[4], request[5]]), RTM_GETADDR);
        assert_eq!(u16::from_ne_bytes([request[6], request[7]]), 0x301);
        assert_eq!(u32::from_ne_bytes(request[8..12].try_into().unwrap()), 7);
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
        let valid = message(RTM_NEWADDR, 1, &address(AF_INET, 24, &[(IFA_LOCAL, &[192, 168, 1, 10])]));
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

    /// The machine the tests run on has at least its loopback address.
    #[test]
    fn the_kernel_lists_the_loopback() {
        let networks = host_networks().unwrap();
        assert!(
            networks.iter().any(|network| network.contains("127.0.0.1".parse().unwrap())),
            "{networks:?}"
        );
    }
}
