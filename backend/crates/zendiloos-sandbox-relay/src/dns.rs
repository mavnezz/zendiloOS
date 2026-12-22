//! The guests' DNS queries ([`zendiloos_sandbox_proto::dns`]), asked of the
//! host's resolver as a query made anew from the question alone (class IN
//! only; other classes are REFUSED), so nothing else the guest put in its
//! message reaches the resolver but its flags RD, CD and DO. AAAA is answered empty here: the sandboxes
//! have no IPv6 path, and an empty answer makes clients use IPv4 at once.
//! Names that resolve only to closed addresses still resolve; the
//! connection is what is refused, so a tool says "connection refused"
//! rather than an unknown name.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::{Instant, timeout, timeout_at};
use zendiloos_sandbox_proto::control::{Outcome, Reason, Service};
use zendiloos_sandbox_proto::dns::{self, DnsError, Query};
use zendiloos_sandbox_proto::log_name;

use crate::Relay;
use crate::connections::Began;
use crate::listener::Incoming;

/// How long a guest's stream may sit without a query.
const IDLE: Duration = Duration::from_secs(30);
/// Each try over UDP; two tries.
const UDP_TRY: Duration = Duration::from_secs(2);
/// Asking again over TCP for an answer too long for UDP.
const TCP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn handle<S>(relay: Arc<Relay>, incoming: Incoming<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Incoming { mut stream, cid } = incoming;
    let began = Began::now();
    let Some(sandbox) = relay.registry.get(cid) else {
        relay.log.record(began.refused(None, cid, Service::Dns, Outcome::Refused, Reason::UnknownPeer));
        return;
    };
    let id = Some(sandbox.id.as_str());
    let Some(permit) = relay.dns_limit.take(cid) else {
        relay.log.record(began.refused(id, cid, Service::Dns, Outcome::Refused, Reason::TooMany));
        return;
    };
    queries(&relay, &mut stream, id, cid).await;
    // The place first, then the stream: the guest tools open their next
    // stream only once this one's end came, and it must find the place free.
    drop(permit);
    drop(stream);
}

/// The queries on one stream, until the guest closes it, sends what is no
/// query, or idles.
async fn queries<S>(relay: &Relay, stream: &mut S, id: Option<&str>, cid: u32)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    loop {
        let mut prefix = [0u8; 2];
        if !matches!(timeout(IDLE, stream.read_exact(&mut prefix)).await, Ok(Ok(_))) {
            return;
        }
        let began = Began::now();
        let Ok(length) = dns::frame_length(prefix) else {
            relay.log.record(began.refused(id, cid, Service::Dns, Outcome::Refused, Reason::BadRequest));
            return;
        };
        let mut message = vec![0u8; length];
        if !matches!(timeout(IDLE, stream.read_exact(&mut message)).await, Ok(Ok(_))) {
            return;
        }
        let answered = answer(relay, cid, &message).await;
        let mut entry = began.entry(id, cid, Service::Dns);
        entry.name = answered.name;
        entry.outcome = answered.outcome;
        entry.reason = answered.reason;
        entry.up = length as u64;
        let Some(framed) = answered.answer.and_then(|answer| dns::frame(&answer).ok()) else {
            relay.log.record(entry);
            return;
        };
        entry.down = framed.len() as u64 - 2;
        relay.log.record(entry);
        if stream.write_all(&framed).await.is_err() {
            return;
        }
    }
}

struct Answered {
    answer: Option<Vec<u8>>,
    name: Option<String>,
    outcome: Outcome,
    reason: Option<Reason>,
}

async fn answer(relay: &Relay, cid: u32, message: &[u8]) -> Answered {
    let query = match dns::parse_query(message) {
        Ok(query) => query,
        Err(error) => {
            let rcode = if error == DnsError::NotStandard { dns::NOTIMP } else { dns::FORMERR };
            return Answered {
                answer: dns::refusal(message, rcode),
                name: None,
                outcome: Outcome::Refused,
                reason: Some(Reason::BadRequest),
            };
        }
    };
    let name = Some(log_name(format!("{} {}", query.name, dns::type_name(query.qtype)).as_bytes()));
    if query.qclass != dns::CLASS_IN {
        return Answered {
            answer: Some(query.refused()),
            name,
            outcome: Outcome::Refused,
            reason: Some(Reason::BadRequest),
        };
    }
    if query.qtype == dns::TYPE_AAAA {
        return Answered { answer: Some(query.empty_answer()), name, outcome: Outcome::Ok, reason: None };
    }
    // In its turn: the resolver sees every query as the host's own.
    let Some(wait) = relay.dns_pace.take(cid, std::time::Instant::now()) else {
        return Answered {
            answer: Some(query.servfail()),
            name,
            outcome: Outcome::Refused,
            reason: Some(Reason::TooMany),
        };
    };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    let again = || relay.dns_pace.charge(cid);
    match ask(relay.resolver(), &query.upstream(), &query, &again).await {
        Ok(answer) => Answered { answer: Some(answer), name, outcome: Outcome::Ok, reason: None },
        Err(reason) => {
            Answered { answer: Some(query.servfail()), name, outcome: Outcome::Failed, reason: Some(reason) }
        }
    }
}

/// The resolver's answer: over UDP, and over TCP when that one is
/// truncated (the guest tools truncate it again for a UDP client that
/// cannot take it, which then asks over TCP). `again` hears of every query
/// after the first, as the resolver counts them all.
async fn ask(
    resolver: SocketAddr,
    message: &[u8],
    query: &Query<'_>,
    again: &(dyn Fn() + Sync),
) -> Result<Vec<u8>, Reason> {
    let answer = ask_udp(resolver, message, query, again).await?;
    if !dns::is_truncated(&answer) {
        return Ok(answer);
    }
    again();
    Ok(ask_tcp(resolver, message, query).await.unwrap_or(answer))
}

async fn ask_udp(
    resolver: SocketAddr,
    message: &[u8],
    query: &Query<'_>,
    again: &(dyn Fn() + Sync),
) -> Result<Vec<u8>, Reason> {
    let local = match resolver.ip() {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let socket = UdpSocket::bind(local).await.map_err(|_| Reason::Unreachable)?;
    socket.connect(resolver).await.map_err(|_| Reason::Unreachable)?;
    let mut buffer = vec![0u8; dns::MAX_MESSAGE];
    for attempt in 0..2 {
        if attempt > 0 {
            again();
        }
        socket.send(message).await.map_err(|_| Reason::Unreachable)?;
        let deadline = Instant::now() + UDP_TRY;
        loop {
            match timeout_at(deadline, socket.recv(&mut buffer)).await {
                // Anything else that arrives is not the answer: skipped.
                Ok(Ok(length)) if query.answered_by(&buffer[..length]) => {
                    return Ok(buffer[..length].to_vec());
                }
                Ok(Ok(_)) => continue,
                // The resolver's port is closed (ICMP).
                Ok(Err(_)) => return Err(Reason::Unreachable),
                Err(_) => break,
            }
        }
    }
    Err(Reason::Timeout)
}

async fn ask_tcp(resolver: SocketAddr, message: &[u8], query: &Query<'_>) -> Result<Vec<u8>, Reason> {
    let asked = async {
        let mut stream = TcpStream::connect(resolver).await.ok()?;
        stream.write_all(&dns::frame(message).ok()?).await.ok()?;
        let mut prefix = [0u8; 2];
        stream.read_exact(&mut prefix).await.ok()?;
        let mut answer = vec![0u8; dns::frame_length(prefix).ok()?];
        stream.read_exact(&mut answer).await.ok()?;
        query.answered_by(&answer).then_some(answer)
    };
    timeout(TCP_TIMEOUT, asked).await.ok().flatten().ok_or(Reason::Unreachable)
}

/// The first name server `resolv.conf` names (as an address; one with a
/// zone is skipped), on port 53.
pub fn resolver_from(resolv_conf: &str) -> Option<SocketAddr> {
    resolv_conf.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("nameserver"))
            .then(|| words.next()?.parse::<IpAddr>().ok())
            .flatten()
            .map(|ip| SocketAddr::new(ip, 53))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_usable_name_server() {
        let conf =
            "# generated\nsearch lan\nnameserver fe80::1%eth0\nnameserver 192.168.1.1\nnameserver 1.1.1.1\n";
        assert_eq!(resolver_from(conf), Some("192.168.1.1:53".parse().unwrap()));
        assert_eq!(resolver_from("nameserver ::1\n"), Some("[::1]:53".parse().unwrap()));
        assert_eq!(resolver_from("options edns0\n"), None);
        assert_eq!(resolver_from("nameserver\n"), None);
        assert_eq!(resolver_from(""), None);
    }
}
