//! The relay's connect handshake, on vsock port [`crate::CONNECT_PORT`].
//!
//! The guest tools open a vsock stream for every TCP connection the guest
//! makes and send one line with its original destination,
//! `C <address> <port>\n`; the relay answers `OK\n` and from then on
//! carries bytes both ways, or `ERR <reason>\n` and closes.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// The longest request line, `\n` included. The longest one there can be,
/// an IPv6 address of eight groups and port 65535, has 48 bytes.
pub const MAX_REQUEST: usize = 64;
/// The longest reply line, `\n` included.
pub const MAX_REPLY: usize = 64;

/// Why a connection was refused or failed: in the relay's `ERR` reply and
/// in the connection log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// Not a public IPv4 address (loopback, private, link-local,
    /// carrier-grade NAT, multicast, reserved, documentation), or an IPv6
    /// address: the sandboxes have no IPv6 path yet.
    ClosedAddress,
    /// An address of the host itself, or in a network it is on or has a
    /// route or routing rule to (other than a default route, or one wider
    /// than a /8).
    HostAddress,
    /// A port of one of the host's own services (its web interface, SSH,
    /// the file services, being found, NUT's server) at one of its
    /// addresses, which no opening opens.
    HostService,
    /// The relay does not know the host's addresses and routes yet, so it
    /// lets nothing through.
    NotReady,
    /// Port 0.
    BadPort,
    /// The connection came from a CID that is no running sandbox.
    UnknownPeer,
    /// What the guest sent could not be read.
    BadRequest,
    /// The destination refused, or there is no way to it.
    Unreachable,
    /// The destination did not answer in time.
    Timeout,
    /// The gateway has no route for the request: not a provider it serves,
    /// or a method or path the agents do not use.
    NoRoute,
    /// The sandbox has as many connections of this kind open as it may.
    TooMany,
}

impl Reason {
    pub fn code(self) -> &'static str {
        match self {
            Self::ClosedAddress => "closed_address",
            Self::HostAddress => "host_address",
            Self::HostService => "host_service",
            Self::NotReady => "not_ready",
            Self::BadPort => "bad_port",
            Self::UnknownPeer => "unknown_peer",
            Self::BadRequest => "bad_request",
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::NoRoute => "no_route",
            Self::TooMany => "too_many",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            Self::ClosedAddress,
            Self::HostAddress,
            Self::HostService,
            Self::NotReady,
            Self::BadPort,
            Self::UnknownPeer,
            Self::BadRequest,
            Self::Unreachable,
            Self::Timeout,
            Self::NoRoute,
            Self::TooMany,
        ]
        .into_iter()
        .find(|reason| reason.code() == code)
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandshakeError {
    #[error("the line is longer than {0} bytes")]
    TooLong(usize),
    #[error("the line does not end with a newline")]
    Unterminated,
    #[error("the line is not a request or a reply")]
    Malformed,
    #[error("not an IP address")]
    BadAddress,
    #[error("not a port")]
    BadPort,
    #[error("an unknown reason")]
    UnknownReason,
}

/// The request line for a connection to `destination`.
pub fn request(destination: SocketAddr) -> String {
    format!("C {} {}\n", destination.ip(), destination.port())
}

/// The destination a request line names. The line ends with `\n`; the
/// address is as Rust writes it (no leading zeros), the port plain digits.
/// Port 0 is read; the relay refuses it.
pub fn parse_request(line: &[u8]) -> Result<SocketAddr, HandshakeError> {
    let text = line_text(line, MAX_REQUEST)?;
    let mut words = text.split(' ');
    let (Some("C"), Some(address), Some(port), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err(HandshakeError::Malformed);
    };
    let address: IpAddr = address.parse().map_err(|_| HandshakeError::BadAddress)?;
    Ok(SocketAddr::new(address, port_number(port)?))
}

/// The relay's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Ok,
    Refused(Reason),
}

impl Reply {
    pub fn line(self) -> String {
        match self {
            Self::Ok => "OK\n".to_owned(),
            Self::Refused(reason) => format!("ERR {reason}\n"),
        }
    }

    pub fn parse(line: &[u8]) -> Result<Self, HandshakeError> {
        let text = line_text(line, MAX_REPLY)?;
        if text == "OK" {
            return Ok(Self::Ok);
        }
        let code = text.strip_prefix("ERR ").ok_or(HandshakeError::Malformed)?;
        Reason::from_code(code).map(Self::Refused).ok_or(HandshakeError::UnknownReason)
    }
}

/// The line without its `\n`, as text.
fn line_text(line: &[u8], max: usize) -> Result<&str, HandshakeError> {
    if line.len() > max {
        return Err(HandshakeError::TooLong(max));
    }
    let line = line.strip_suffix(b"\n").ok_or(HandshakeError::Unterminated)?;
    if !line.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') {
        return Err(HandshakeError::Malformed);
    }
    std::str::from_utf8(line).map_err(|_| HandshakeError::Malformed)
}

/// Plain digits, no sign, no leading zero, at most 65535.
fn port_number(text: &str) -> Result<u16, HandshakeError> {
    let digits = !text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return Err(HandshakeError::BadPort);
    }
    text.parse().map_err(|_| HandshakeError::BadPort)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{ROUNDS, Rng};

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn requests_name_their_destination() {
        for text in ["1.2.3.4:443", "[2606:4700::1111]:80", "[::ffff:8.8.8.8]:53", "0.0.0.0:0"] {
            let destination = address(text);
            let line = request(destination);
            assert_eq!(parse_request(line.as_bytes()), Ok(destination), "{line}");
        }
        assert_eq!(request(address("1.2.3.4:443")), "C 1.2.3.4 443\n");
        let longest = request(address("[1111:2222:3333:4444:5555:6666:7777:8888]:65535"));
        assert!(longest.len() <= MAX_REQUEST, "{}", longest.len());
    }

    #[test]
    fn malformed_requests_are_refused() {
        let cases: [(&[u8], HandshakeError); 14] = [
            (b"C 1.2.3.4 443", HandshakeError::Unterminated),
            (b"C 1.2.3.4 443\r\n", HandshakeError::Malformed),
            (b"C 1.2.3.4  443\n", HandshakeError::Malformed),
            (b"X 1.2.3.4 443\n", HandshakeError::Malformed),
            (b"C 1.2.3.4\n", HandshakeError::Malformed),
            (b"C 1.2.3.4 443 1\n", HandshakeError::Malformed),
            (b"C example.com 443\n", HandshakeError::BadAddress),
            (b"C 010.0.0.1 443\n", HandshakeError::BadAddress),
            (b"C 1.2.3.4 0443\n", HandshakeError::BadPort),
            (b"C 1.2.3.4 65536\n", HandshakeError::BadPort),
            (b"C 1.2.3.4 +443\n", HandshakeError::BadPort),
            (b"C 1.2.3.4 \n", HandshakeError::BadPort),
            (b"C 1.2.3.\xff 443\n", HandshakeError::Malformed),
            (b"\n", HandshakeError::Malformed),
        ];
        for (line, expected) in cases {
            assert_eq!(parse_request(line), Err(expected), "{}", String::from_utf8_lossy(line));
        }
        let long = format!("C {} 443\n", "1".repeat(80));
        assert_eq!(parse_request(long.as_bytes()), Err(HandshakeError::TooLong(MAX_REQUEST)));
    }

    #[test]
    fn replies_go_both_ways() {
        assert_eq!(Reply::Ok.line(), "OK\n");
        assert_eq!(Reply::parse(b"OK\n"), Ok(Reply::Ok));
        for reason in [
            Reason::ClosedAddress,
            Reason::HostAddress,
            Reason::HostService,
            Reason::NotReady,
            Reason::BadPort,
            Reason::UnknownPeer,
            Reason::BadRequest,
            Reason::Unreachable,
            Reason::Timeout,
            Reason::NoRoute,
            Reason::TooMany,
        ] {
            let line = Reply::Refused(reason).line();
            assert!(line.len() <= MAX_REPLY);
            assert_eq!(Reply::parse(line.as_bytes()), Ok(Reply::Refused(reason)));
            assert_eq!(serde_json::to_string(&reason).unwrap(), format!("\"{}\"", reason.code()));
        }
        assert_eq!(Reply::parse(b"ERR the host itself\n"), Err(HandshakeError::UnknownReason));
        assert_eq!(Reply::parse(b"OK"), Err(HandshakeError::Unterminated));
        assert_eq!(Reply::parse(b"NO\n"), Err(HandshakeError::Malformed));
        assert_eq!(Reply::parse(&[b'O'; 100]), Err(HandshakeError::TooLong(MAX_REPLY)));
    }

    #[test]
    fn no_input_makes_the_decoders_panic() {
        let valid: Vec<Vec<u8>> = ["C 1.2.3.4 443\n", "C ::1 22\n", "OK\n", "ERR closed_address\n"]
            .iter()
            .map(|line| line.as_bytes().to_vec())
            .collect();
        let mut rng = Rng::new(0xc0de);
        for _ in 0..ROUNDS {
            let input = rng.input(&valid, 80);
            if let Ok(destination) = parse_request(&input) {
                // What is read is what a request for it says.
                assert_eq!(parse_request(request(destination).as_bytes()), Ok(destination));
            }
            let _ = Reply::parse(&input);
        }
    }
}
