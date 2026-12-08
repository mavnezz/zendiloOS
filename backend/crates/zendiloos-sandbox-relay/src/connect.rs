//! The guests' TCP connections ([`zendiloos_sandbox_proto::connect`]): the
//! destination the guest tools name is checked, connected to, and the bytes
//! carried both ways as they are. TLS is never opened; its server name is
//! only read for the log.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use zendiloos_sandbox_proto::connect::{self, MAX_REQUEST, Reason, Reply};
use zendiloos_sandbox_proto::control::{Outcome, Service};

use crate::connections::Began;
use crate::listener::Incoming;
use crate::metered::Metered;
use crate::{HANDSHAKE_TIMEOUT, Relay};

/// How long a destination may take to accept.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// TCP keepalive towards the destination, so a connection whose far end
/// vanished does not hold its descriptors for ever.
const KEEPALIVE: Duration = Duration::from_secs(60);

pub(crate) async fn handle<S>(relay: Arc<Relay>, incoming: Incoming<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let began = Began::now();
    let Incoming { stream, cid } = incoming;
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
    let line = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_line(&mut guest, MAX_REQUEST)).await;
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
    let mut upstream = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target)).await {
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
    if guest.write_all(Reply::Ok.line().as_bytes()).await.is_err() {
        relay.log.record(named(Outcome::Failed, Reason::BadRequest));
        return;
    }
    let mut metered = Metered::new(guest);
    // Each side's end of file is passed on (a half-close), until both ended
    // or one failed.
    let _ = tokio::io::copy_bidirectional(&mut metered, &mut upstream).await;
    let mut entry = began.entry(id, cid, Service::Tcp);
    entry.destination = Some(target.to_string());
    entry.name = metered.sniffer.name();
    entry.up = metered.up;
    entry.down = metered.down;
    relay.log.record(entry);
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
    let _ = guest.write_all(Reply::Refused(reason).line().as_bytes()).await;
    let _ = guest.shutdown().await;
}
