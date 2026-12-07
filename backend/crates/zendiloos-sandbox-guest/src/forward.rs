//! The guest's side of its network: what nftables redirects to the guest
//! tools goes over vsock to the relay.
//!
//! - every outgoing TCP connection (the guest's own and its containers'),
//!   with its original destination (`SO_ORIGINAL_DST`) in the relay's
//!   handshake; a refused one is reset at once;
//! - DNS: a stub on UDP port 53 (and TCP on 127.0.0.1:53, for clients that
//!   ask again after a truncated answer), each query on to the relay, at
//!   most as many at once as the relay takes from one sandbox
//!   ([`dns::MAX_STREAMS`]), each one's place freed only once the relay
//!   closed its end ([`close`]);
//! - the gateway: `127.0.0.1:3129` passed through to the relay's gateway.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use socket2::{Domain, SockRef, Socket, Type};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};
use zendiloos_sandbox_proto::connect::{self, MAX_REPLY, Reply};
use zendiloos_sandbox_proto::{CONNECT_PORT, DNS_PORT, dns};

use crate::stream::Connector;

/// The port nftables redirects every outgoing TCP connection to.
pub const TRANSPARENT_PORT: u16 = 15001;
/// How long the relay may take to connect to a destination and say so.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a DNS query may take, the relay's tries included; also how
/// long a DNS client over TCP waits for a stream to the relay.
const DNS_TIMEOUT: Duration = Duration::from_secs(8);
/// How long the relay may take to close a DNS stream once the guest tools
/// closed theirs: the query it may still be asking (UDP twice for two
/// seconds, then TCP for five), and a margin.
const DNS_CLOSE_TIMEOUT: Duration = Duration::from_secs(15);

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
/// and DNS over TCP (whose framing is the relay's). With `streams`, each
/// connection to the relay takes one of them first, waiting for one for
/// [`DNS_TIMEOUT`] at most, and gives it back once the relay closed its end
/// ([`close`]).
pub async fn serve_spliced<C: Connector>(
    listener: TcpListener,
    connector: Arc<C>,
    port: u32,
    streams: Option<Arc<Semaphore>>,
) {
    loop {
        let Some(mut stream) = accept(&listener).await else { continue };
        let (connector, streams) = (Arc::clone(&connector), streams.clone());
        tokio::spawn(async move {
            let permit = match streams {
                Some(streams) => match tokio::time::timeout(DNS_TIMEOUT, streams.acquire_owned()).await {
                    Ok(Ok(permit)) => Some(permit),
                    _ => return reset(stream),
                },
                None => None,
            };
            match connector.connect(port).await {
                Ok(mut relay) => {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut relay).await;
                    // Mostly the relay closed already; not when the client
                    // went first (a reset).
                    if permit.is_some() {
                        drop(stream);
                        close(relay).await;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, port, "the relay cannot be reached");
                    reset(stream);
                }
            }
            drop(permit);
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

/// The DNS streams to the relay, shared by the stub's queries over UDP and
/// DNS over TCP: as many as the relay takes from one sandbox
/// ([`dns::MAX_STREAMS`]), so it never has to refuse one.
pub fn dns_streams() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(dns::MAX_STREAMS))
}

/// The DNS stub's sockets on UDP `port` (0: any free one): one on
/// 127.0.0.1 and one on every address. The guest's own queries to any
/// resolver arrive at 127.0.0.1 (nftables' redirect of what the guest
/// sends), and their answers must leave from there, or conntrack does not
/// give them the address the client asked and the client drops them. The
/// containers' arrive at their bridge's address, which the kernel answers
/// from by itself.
pub fn dns_sockets(port: u16) -> io::Result<Vec<UdpSocket>> {
    let bind = |address: SocketAddr| -> io::Result<UdpSocket> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        // Both on one port: each needs SO_REUSEADDR.
        socket.set_reuse_address(true)?;
        socket.set_nonblocking(true)?;
        socket.bind(&address.into())?;
        UdpSocket::from_std(socket.into())
    };
    let every = bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?;
    let port = every.local_addr()?.port();
    let loopback = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    Ok(vec![loopback, every])
}

/// The DNS stub on UDP, on each of `sockets` ([`dns_sockets`]): each query
/// to the relay, answered from the socket it came to; an answer longer
/// than the client takes over UDP is sent truncated, so it asks again over
/// TCP. With every stream to the relay in use a query is dropped, as one
/// the relay closes without an answer: the client asks again.
pub async fn serve_dns<C: Connector>(sockets: Vec<UdpSocket>, connector: Arc<C>, streams: Arc<Semaphore>) {
    let mut serving = tokio::task::JoinSet::new();
    for socket in sockets {
        serving.spawn(serve_dns_on(socket, Arc::clone(&connector), Arc::clone(&streams)));
    }
    while serving.join_next().await.is_some() {}
}

async fn serve_dns_on<C: Connector>(socket: UdpSocket, connector: Arc<C>, streams: Arc<Semaphore>) {
    let socket = Arc::new(socket);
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
        let Ok(permit) = Arc::clone(&streams).try_acquire_owned() else { continue };
        let query = buffer[..length].to_vec();
        let (socket, connector) = (Arc::clone(&socket), Arc::clone(&connector));
        tokio::spawn(async move {
            let (asked, relay) = ask(connector.as_ref(), &query).await;
            if let Some(reply) = udp_reply(&query, asked) {
                let _ = socket.send_to(&reply, client).await;
            }
            if let Some(relay) = relay {
                close(relay).await;
            }
            drop(permit);
        });
    }
}

/// What came of asking the relay.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Answer(Vec<u8>),
    /// The relay cannot be reached: no answer will come soon.
    NoRelay,
    /// The relay took the query but gave no answer (at its limit, or
    /// gone), or not in time: the client asks again.
    Unanswered,
}

/// What a UDP client gets: the answer if it fits, else one marked
/// truncated; SERVFAIL without a relay; nothing if the relay gave no
/// answer.
fn udp_reply(query: &[u8], asked: Asked) -> Option<Vec<u8>> {
    let parsed = dns::parse_query(query).ok();
    match (parsed, asked) {
        (Some(query), Asked::Answer(answer)) if answer.len() > query.udp_limit => Some(query.truncated()),
        (_, Asked::Answer(answer)) => Some(answer),
        (Some(query), Asked::NoRelay) => Some(query.servfail()),
        (_, Asked::NoRelay | Asked::Unanswered) => None,
    }
}

/// Asks the relay on a stream of its own, within [`DNS_TIMEOUT`]; the
/// stream, if one was opened, comes back to be closed ([`close`]).
async fn ask<C: Connector>(connector: &C, query: &[u8]) -> (Asked, Option<C::Stream>) {
    let deadline = Instant::now() + DNS_TIMEOUT;
    let mut relay = match timeout_at(deadline, connector.connect(DNS_PORT)).await {
        Ok(Ok(relay)) => relay,
        Ok(Err(_)) => return (Asked::NoRelay, None),
        Err(_) => return (Asked::Unanswered, None),
    };
    let answered = async {
        relay.write_all(&dns::frame(query).ok()?).await.ok()?;
        let mut prefix = [0u8; 2];
        relay.read_exact(&mut prefix).await.ok()?;
        let mut answer = vec![0u8; dns::frame_length(prefix).ok()?];
        relay.read_exact(&mut answer).await.ok()?;
        Some(answer)
    };
    let asked = timeout_at(deadline, answered).await.ok().flatten().map_or(Asked::Unanswered, Asked::Answer);
    (asked, Some(relay))
}

/// Closes a stream to the relay's DNS port and waits, [`DNS_CLOSE_TIMEOUT`]
/// at most, until the relay closed its end too: the relay gives a stream's
/// place back before it closes it, so after that end of file the stream no
/// longer counts there, and the stream opened next is never one too many.
/// What the relay still sends (an answer that came too late) is dropped.
async fn close<S: AsyncRead + AsyncWrite + Unpin>(mut relay: S) {
    let closed = async {
        let _ = relay.shutdown().await;
        let mut rest = [0u8; 512];
        while matches!(relay.read(&mut rest).await, Ok(length) if length > 0) {}
    };
    let _ = tokio::time::timeout(DNS_CLOSE_TIMEOUT, closed).await;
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
        assert_eq!(udp_reply(&query, Asked::Answer(small.clone())), Some(small));
        let big = vec![0u8; 600];
        let truncated = udp_reply(&query, Asked::Answer(big)).unwrap();
        assert!(dns::is_truncated(&truncated));
        assert_eq!(dns::rcode(&udp_reply(&query, Asked::NoRelay).unwrap()), Some(dns::SERVFAIL));
        // The relay gave no answer (at its limit): none, the client asks
        // again.
        assert_eq!(udp_reply(&query, Asked::Unanswered), None);
        // Not a query this stub reads: the relay's answer as it is, or none.
        assert_eq!(udp_reply(b"junk", Asked::Answer(vec![1, 2, 3])), Some(vec![1, 2, 3]));
        assert_eq!(udp_reply(b"junk", Asked::NoRelay), None);
    }

    /// As many streams as the relay takes from one sandbox, no more.
    #[test]
    fn the_stub_takes_the_relays_limit() {
        assert_eq!(dns_streams().available_permits(), dns::MAX_STREAMS);
    }

    #[tokio::test]
    async fn the_stub_listens_on_the_loopback_and_every_address_of_one_port() {
        let sockets = dns_sockets(0).unwrap();
        let (loopback, every) = (sockets[0].local_addr().unwrap(), sockets[1].local_addr().unwrap());
        assert_eq!(loopback.ip(), Ipv4Addr::LOCALHOST);
        assert_eq!(every.ip(), Ipv4Addr::UNSPECIFIED);
        assert_eq!(loopback.port(), every.port());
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
