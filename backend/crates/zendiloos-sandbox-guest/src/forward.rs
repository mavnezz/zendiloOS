//! The guest's side of its network: what nftables redirects to the guest
//! tools goes over vsock to the relay.
//!
//! - every outgoing TCP connection (the guest's own and its containers'),
//!   with its original destination (`SO_ORIGINAL_DST`) in the relay's
//!   handshake; a refused one is reset at once;
//! - DNS: a stub on UDP port 53 (and TCP on 127.0.0.1:53, for clients that
//!   ask again after a truncated answer), each query on to the relay;
//! - the gateway: `127.0.0.1:3129` passed through to the relay's gateway.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use socket2::SockRef;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use zendiloos_sandbox_proto::connect::{self, MAX_REPLY, Reply};
use zendiloos_sandbox_proto::{CONNECT_PORT, DNS_PORT, dns};

use crate::stream::Connector;

/// The port nftables redirects every outgoing TCP connection to.
pub const TRANSPARENT_PORT: u16 = 15001;
/// How long the relay may take to connect to a destination and say so.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a DNS query may take, the relay's tries included.
const DNS_TIMEOUT: Duration = Duration::from_secs(8);
/// DNS queries over UDP in flight at once; more are dropped (the client
/// asks again).
const DNS_IN_FLIGHT: usize = 256;

/// Where a redirected connection was going: the original destination
/// nftables' redirect keeps for it.
pub fn original_destination(stream: &TcpStream) -> io::Result<SocketAddr> {
    let original = SockRef::from(stream).original_dst_v4()?;
    original.as_socket().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not an IPv4 destination"))
}

/// Takes the redirected connections and hands each to the relay with
/// `destination`'s answer for it.
pub async fn serve_transparent<C, D>(listener: TcpListener, connector: Arc<C>, destination: D)
where
    C: Connector,
    D: Fn(&TcpStream) -> io::Result<SocketAddr> + Send + Sync + 'static,
{
    let destination = Arc::new(destination);
    loop {
        let Some(stream) = accept(&listener).await else { continue };
        let (connector, destination) = (Arc::clone(&connector), Arc::clone(&destination));
        tokio::spawn(async move {
            match destination(&stream) {
                Ok(to) => transparent(stream, to, connector.as_ref()).await,
                Err(error) => {
                    tracing::debug!(%error, "a connection without a destination");
                    reset(stream);
                }
            }
        });
    }
}

async fn transparent<C: Connector>(mut stream: TcpStream, to: SocketAddr, connector: &C) {
    let relay = match connector.connect(CONNECT_PORT).await {
        Ok(relay) => relay,
        Err(error) => {
            tracing::warn!(%error, "the relay cannot be reached");
            return reset(stream);
        }
    };
    let mut relay = BufReader::new(relay);
    let answered = async {
        relay.write_all(connect::request(to).as_bytes()).await?;
        let mut line = Vec::new();
        (&mut relay).take(MAX_REPLY as u64).read_until(b'\n', &mut line).await?;
        Ok::<_, io::Error>(Reply::parse(&line))
    };
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, answered).await {
        Ok(Ok(Ok(Reply::Ok))) => {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut relay).await;
        }
        Ok(Ok(Ok(Reply::Refused(reason)))) => {
            tracing::debug!(%to, %reason, "refused by the relay");
            reset(stream);
        }
        _ => reset(stream),
    }
}

/// Ends a connection with a reset, so the client sees at once that it is
/// gone rather than an orderly end.
fn reset(stream: TcpStream) {
    let _ = SockRef::from(&stream).set_linger(Some(Duration::ZERO));
}

/// Passes every connection to the relay's `port` as it is: the gateway,
/// and DNS over TCP (whose framing is the relay's).
pub async fn serve_spliced<C: Connector>(listener: TcpListener, connector: Arc<C>, port: u32) {
    loop {
        let Some(mut stream) = accept(&listener).await else { continue };
        let connector = Arc::clone(&connector);
        tokio::spawn(async move {
            match connector.connect(port).await {
                Ok(mut relay) => {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut relay).await;
                }
                Err(error) => {
                    tracing::warn!(%error, port, "the relay cannot be reached");
                    reset(stream);
                }
            }
        });
    }
}

async fn accept(listener: &TcpListener) -> Option<TcpStream> {
    match listener.accept().await {
        Ok((stream, _)) => Some(stream),
        Err(error) => {
            // No descriptors left: a moment later it may work again.
            tracing::warn!(%error, "cannot take a connection");
            tokio::time::sleep(Duration::from_millis(100)).await;
            None
        }
    }
}

/// The DNS stub on UDP: each query to the relay; an answer longer than the
/// client takes over UDP is sent truncated, so it asks again over TCP.
pub async fn serve_dns<C: Connector>(socket: UdpSocket, connector: Arc<C>) {
    let socket = Arc::new(socket);
    let in_flight = Arc::new(Semaphore::new(DNS_IN_FLIGHT));
    let mut buffer = vec![0u8; dns::MAX_MESSAGE];
    loop {
        let (length, client) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            Err(error) => {
                tracing::warn!(%error, "dns: cannot receive");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&in_flight).try_acquire_owned() else { continue };
        let query = buffer[..length].to_vec();
        let (socket, connector) = (Arc::clone(&socket), Arc::clone(&connector));
        tokio::spawn(async move {
            let answer =
                tokio::time::timeout(DNS_TIMEOUT, ask(connector.as_ref(), &query)).await.ok().flatten();
            if let Some(reply) = udp_reply(&query, answer) {
                let _ = socket.send_to(&reply, client).await;
            }
            drop(permit);
        });
    }
}

/// What a UDP client gets: the answer if it fits, else one marked
/// truncated; SERVFAIL if there was none.
fn udp_reply(query: &[u8], answer: Option<Vec<u8>>) -> Option<Vec<u8>> {
    let parsed = dns::parse_query(query).ok();
    match (parsed, answer) {
        (Some(query), Some(answer)) if answer.len() > query.udp_limit => Some(query.truncated()),
        (_, Some(answer)) => Some(answer),
        (Some(query), None) => Some(query.servfail()),
        (None, None) => None,
    }
}

async fn ask<C: Connector>(connector: &C, query: &[u8]) -> Option<Vec<u8>> {
    let mut relay = connector.connect(DNS_PORT).await.ok()?;
    relay.write_all(&dns::frame(query).ok()?).await.ok()?;
    let mut prefix = [0u8; 2];
    relay.read_exact(&mut prefix).await.ok()?;
    let mut answer = vec![0u8; dns::frame_length(prefix).ok()?];
    relay.read_exact(&mut answer).await.ok()?;
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(id: u16) -> Vec<u8> {
        let mut out = id.to_be_bytes().to_vec();
        out.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1]);
        out
    }

    #[test]
    fn udp_clients_get_what_fits() {
        let query = query(5);
        let small = vec![0u8; 100];
        assert_eq!(udp_reply(&query, Some(small.clone())), Some(small));
        let big = vec![0u8; 600];
        let truncated = udp_reply(&query, Some(big)).unwrap();
        assert!(dns::is_truncated(&truncated));
        assert_eq!(dns::rcode(&udp_reply(&query, None).unwrap()), Some(dns::SERVFAIL));
        // Not a query this stub reads: the relay's answer as it is, or none.
        assert_eq!(udp_reply(b"junk", Some(vec![1, 2, 3])), Some(vec![1, 2, 3]));
        assert_eq!(udp_reply(b"junk", None), None);
    }

    #[tokio::test]
    async fn a_plain_connection_has_no_original_destination() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _client = TcpStream::connect(address).await.unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        // Without a redirect (no conntrack entry, or no netfilter at all)
        // there is either no original destination or the address itself.
        if let Ok(destination) = original_destination(&stream) {
            assert_eq!(destination, address);
        }
    }
}
