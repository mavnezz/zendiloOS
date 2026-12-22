//! The guests' TCP connections ([`zendiloos_sandbox_proto::connect`]): the
//! destination the guest tools name is checked, connected to, and the bytes
//! carried both ways as they are. TLS is never opened; its server name is
//! only read for the log, which hears of a connection when it ends and,
//! one that stays open, every few minutes until then.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use zendiloos_sandbox_proto::connect::{self, MAX_REQUEST, Reason, Reply};
use zendiloos_sandbox_proto::control::{Connection, Outcome, Service};

use crate::connections::Began;
use crate::listener::Incoming;
use crate::metered::Metered;
use crate::registry::Running;
use crate::{HANDSHAKE_TIMEOUT, REPLY_TIMEOUT, Relay};

/// How long a destination may take to accept.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// TCP keepalive towards the destination, so a connection whose far end
/// vanished does not hold its descriptors for ever.
const KEEPALIVE: Duration = Duration::from_secs(60);
/// Connections of one sandbox whose socket buffers the kernel may grow as
/// it likes (several MiB each); those beyond have [`BUFFER`] each way. A
/// guest that opens all it may and reads none of what it asked for would
/// fill the relay's memory limit otherwise, which ends every sandbox's.
const UNBOUNDED: usize = 64;
const BUFFER: usize = 128 << 10;
/// A connection open for so long is logged though it goes on, and again
/// every [`LOGGED_EVERY`] if it carried something since; each entry says
/// what went since the one before it.
const LOGGED_FIRST: Duration = Duration::from_secs(30);
const LOGGED_EVERY: Duration = Duration::from_secs(300);

pub(crate) async fn handle<S>(relay: Arc<Relay>, incoming: Incoming<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let began = Began::now();
    let Incoming { stream, cid } = incoming;
    // From before the check on, so no set between the two is missed.
    let sets = relay.registry.changes();
    let Some(sandbox) = relay.registry.get(cid) else {
        // No answer at all: a process on the host learns nothing.
        relay.log.record(began.refused(None, cid, Service::Tcp, Outcome::Refused, Reason::UnknownPeer));
        return;
    };
    let id = Some(sandbox.id.as_str());
    let mut guest = BufReader::new(stream);
    let Some(_permit) = relay.tcp_limit.take(cid) else {
        refuse(&mut guest, Reason::TooMany).await;
        relay.log.record(began.refused(id, cid, Service::Tcp, Outcome::Refused, Reason::TooMany));
        return;
    };
    let line = timeout(HANDSHAKE_TIMEOUT, read_line(&mut guest, MAX_REQUEST)).await;
    let Some(destination) =
        line.ok().and_then(Result::ok).and_then(|line| connect::parse_request(&line).ok())
    else {
        refuse(&mut guest, Reason::BadRequest).await;
        relay.log.record(began.refused(id, cid, Service::Tcp, Outcome::Refused, Reason::BadRequest));
        return;
    };
    let named = |outcome, reason| {
        let mut entry = began.refused(id, cid, Service::Tcp, outcome, reason);
        entry.destination = Some(destination.to_string());
        entry
    };
    let target = match relay.policy.check(destination, &sandbox.open) {
        Ok(target) => target,
        Err(reason) => {
            refuse(&mut guest, reason).await;
            relay.log.record(named(Outcome::Refused, reason));
            return;
        }
    };
    let bounded = relay.tcp_limit.open(cid) > UNBOUNDED;
    let upstream = match timeout(CONNECT_TIMEOUT, connect_to(target, bounded)).await {
        Ok(Ok(upstream)) => upstream,
        failed => {
            let reason = if failed.is_err() { Reason::Timeout } else { Reason::Unreachable };
            refuse(&mut guest, reason).await;
            relay.log.record(named(Outcome::Failed, reason));
            return;
        }
    };
    let keepalive = socket2::TcpKeepalive::new().with_time(KEEPALIVE).with_interval(KEEPALIVE);
    let _ = socket2::SockRef::from(&upstream).set_tcp_keepalive(&keepalive);
    let _ = upstream.set_nodelay(true);
    if !matches!(timeout(REPLY_TIMEOUT, guest.write_all(Reply::Ok.line().as_bytes())).await, Ok(Ok(()))) {
        relay.log.record(named(Outcome::Failed, Reason::BadRequest));
        return;
    }
    let carried = Carried { sandbox: &sandbox, cid, began, target };
    carried.carry(&relay, sets, guest, upstream).await;
}

/// Connects; the buffers are `bounded` before, which the window offered to
/// the far end goes by.
async fn connect_to(target: SocketAddr, bounded: bool) -> io::Result<TcpStream> {
    let socket = if target.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    if bounded {
        socket.set_recv_buffer_size(BUFFER as u32)?;
        socket.set_send_buffer_size(BUFFER as u32)?;
    }
    socket.connect(target).await
}

/// A connection as it is carried.
struct Carried<'a> {
    sandbox: &'a Running,
    cid: u32,
    /// When it began, then when it was logged last.
    began: Began,
    target: SocketAddr,
}

impl Carried<'_> {
    /// Carries the bytes both ways until both sides ended or one failed
    /// (each side's end of file is passed on, a half-close), or until a set
    /// (`sets`) closed the destination to the sandbox.
    async fn carry<G, U>(mut self, relay: &Relay, mut sets: watch::Receiver<()>, guest: G, mut upstream: U)
    where
        G: AsyncRead + AsyncWrite + Unpin,
        U: AsyncRead + AsyncWrite + Unpin,
    {
        let mut metered = Metered::new(guest);
        let meter = metered.meter();
        let copying = tokio::io::copy_bidirectional(&mut metered, &mut upstream);
        tokio::pin!(copying);
        let mut logged = None;
        let mut next = Instant::now() + LOGGED_FIRST;
        let mut closed = None;
        loop {
            tokio::select! {
                _ = &mut copying => break,
                () = sleep_until(next) => {
                    next = Instant::now() + LOGGED_EVERY;
                    let bytes = meter.bytes();
                    if logged != Some(bytes) {
                        relay.log.record(self.entry(bytes, logged, meter.name(), None));
                        self.began = Began::now();
                        logged = Some(bytes);
                    }
                }
                Ok(()) = sets.changed() => {
                    closed = self.closed(relay);
                    if closed.is_some() {
                        break;
                    }
                }
            }
        }
        relay.log.record(self.entry(meter.bytes(), logged, meter.name(), closed));
    }

    /// Why the destination is no longer open to the sandbox, if it is not;
    /// one no longer named keeps what it has until its guest is gone.
    fn closed(&self, relay: &Relay) -> Option<Reason> {
        let now = relay.registry.get(self.cid).filter(|now| now.id == self.sandbox.id)?;
        relay.policy.check(self.target, &now.open).err()
    }

    /// An entry of what went since the last one, at `logged` bytes.
    fn entry(
        &self,
        (up, down): (u64, u64),
        logged: Option<(u64, u64)>,
        name: Option<String>,
        reason: Option<Reason>,
    ) -> Connection {
        let (up_before, down_before) = logged.unwrap_or_default();
        Connection {
            destination: Some(self.target.to_string()),
            name,
            up: up - up_before,
            down: down - down_before,
            reason,
            ..self.began.entry(Some(self.sandbox.id.as_str()), self.cid, Service::Tcp)
        }
    }
}

/// One line, `\n` included, of at most `max` bytes; what follows stays in
/// the reader.
pub(crate) async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max: usize,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    reader.take(max as u64).read_until(b'\n', &mut line).await?;
    Ok(line)
}

async fn refuse<S: AsyncWrite + Unpin>(guest: &mut S, reason: Reason) {
    let answer = async {
        let _ = guest.write_all(Reply::Refused(reason).line().as_bytes()).await;
        let _ = guest.shutdown().await;
    };
    let _ = timeout(REPLY_TIMEOUT, answer).await;
}

#[cfg(test)]
mod tests {
    use zendiloos_sandbox_proto::address::Opening;
    use zendiloos_sandbox_proto::control::Message;

    use super::*;
    use crate::tests::{relay, sandbox};

    fn entry(log: &mut tokio::sync::broadcast::Receiver<Message>) -> Connection {
        match log.try_recv() {
            Ok(Message::Connection(entry)) => entry,
            other => panic!("no entry: {other:?}"),
        }
    }

    /// Carries a connection of the sandbox's to `target`: the guest's end
    /// and the destination's.
    fn carried(relay: &Arc<Relay>, target: &str) -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
        let (guest, inner) = tokio::io::duplex(1024);
        let (server, upstream) = tokio::io::duplex(1024);
        let (relay, target) = (Arc::clone(relay), target.parse().unwrap());
        let sets = relay.registry.changes();
        tokio::spawn(async move {
            let sandbox = relay.registry.get(42).unwrap();
            let carried = Carried { sandbox: &sandbox, cid: 42, began: Began::now(), target };
            carried.carry(&relay, sets, inner, upstream).await;
        });
        (guest, server)
    }

    /// A connection that stays open is in the log before it ends, each
    /// entry with what went since the last; one that is quiet makes none.
    #[tokio::test(start_paused = true)]
    async fn a_connection_still_open_is_logged() {
        let relay = relay();
        let mut log = relay.log.subscribe();
        let (mut guest, mut server) = carried(&relay, "140.82.121.4:443");
        let mut buffer = [0; 64];
        guest.write_all(b"upload").await.unwrap();
        assert_eq!(server.read(&mut buffer).await.unwrap(), 6);
        assert!(log.try_recv().is_err());
        tokio::time::sleep(LOGGED_FIRST + Duration::from_secs(1)).await;
        let first = entry(&mut log);
        assert_eq!((first.up, first.down, first.outcome), (6, 0, Outcome::Ok));
        assert_eq!(first.destination.as_deref(), Some("140.82.121.4:443"));
        tokio::time::sleep(LOGGED_EVERY).await;
        assert!(log.try_recv().is_err(), "nothing went since");
        guest.write_all(b"more").await.unwrap();
        assert_eq!(server.read(&mut buffer).await.unwrap(), 4);
        tokio::time::sleep(LOGGED_EVERY).await;
        assert_eq!(entry(&mut log).up, 4);
        drop((guest, server));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let last = entry(&mut log);
        assert_eq!((last.up, last.down, last.reason), (0, 0, None));
    }

    /// A set that closes a destination ends the connections to it; one that
    /// leaves it open, or no longer names the sandbox, ends none.
    #[tokio::test(start_paused = true)]
    async fn a_closed_opening_ends_its_connections() {
        let relay = relay();
        let opened = || sandbox(vec![Opening::parse("192.168.1.20").unwrap()]);
        relay.registry.set(vec![opened()]);
        let mut log = relay.log.subscribe();
        let (mut guest, _server) = carried(&relay, "192.168.1.20:22");
        let (mut public, _public_server) = carried(&relay, "140.82.121.4:443");
        let second = Duration::from_secs(1);
        let mut buffer = [0; 1];
        for set in [vec![opened()], Vec::new()] {
            relay.registry.set(set);
            assert!(timeout(second, guest.read(&mut buffer)).await.is_err(), "still open");
        }
        relay.registry.set(vec![sandbox(Vec::new())]);
        assert_eq!(timeout(second, guest.read(&mut buffer)).await.unwrap().unwrap(), 0);
        let ended = entry(&mut log);
        assert_eq!((ended.outcome, ended.reason), (Outcome::Ok, Some(Reason::ClosedAddress)));
        assert!(timeout(second, public.read(&mut buffer)).await.is_err(), "still open");
    }
}
