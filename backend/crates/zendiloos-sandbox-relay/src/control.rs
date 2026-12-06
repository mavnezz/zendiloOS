//! The control socket ([`zendiloos_sandbox_proto::control`]): zendiloosd
//! names the running sandboxes with their keys and reads the connection
//! log. The socket's permissions keep everyone else out (zendiloosd's group
//! and root); the peer's credentials are checked again on every connection.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, broadcast};
use zendiloos_sandbox_proto::PACKAGE_VERSION;
use zendiloos_sandbox_proto::control::{MAX_LINE, Message, Request};

use crate::Relay;

pub(crate) async fn serve(relay: Arc<Relay>, listener: UnixListener) {
    let peers = Peers::of(&listener);
    loop {
        match listener.accept().await {
            Ok((stream, _)) if peers.allowed(&stream) => {
                tokio::spawn(client(Arc::clone(&relay), stream));
            }
            Ok(_) => tracing::warn!("control: a client that is neither root nor in the socket's group"),
            Err(error) => {
                tracing::warn!(%error, "control: cannot take a connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Who may talk to the relay: root, its own account, and the socket file's
/// group (zendiloosd's).
struct Peers {
    own: u32,
    group: Option<u32>,
}

impl Peers {
    fn of(listener: &UnixListener) -> Self {
        let path = listener.local_addr().ok().and_then(|address| address.as_pathname().map(Path::to_owned));
        let group = path.and_then(|path| rustix::fs::stat(&path).ok()).map(|stat| stat.st_gid);
        Self { own: rustix::process::getuid().as_raw(), group }
    }

    fn allowed(&self, stream: &UnixStream) -> bool {
        rustix::net::sockopt::socket_peercred(stream).is_ok_and(|peer| {
            peer.uid.is_root() || peer.uid.as_raw() == self.own || Some(peer.gid.as_raw()) == self.group
        })
    }
}

async fn client(relay: Arc<Relay>, stream: UnixStream) {
    let (read, write) = stream.into_split();
    let writer = Arc::new(Mutex::new(write));
    // Subscribed before the hello, so nothing after it is missed.
    let mut log = relay.log.subscribe();
    if send(&writer, &Message::Hello { relay: PACKAGE_VERSION.to_owned() }).await.is_err() {
        return;
    }
    let events = {
        let writer = Arc::clone(&writer);
        tokio::spawn(async move {
            loop {
                let message = match log.recv().await {
                    Ok(entry) => Message::Connection(entry),
                    Err(broadcast::error::RecvError::Lagged(entries)) => Message::Lost { entries },
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if send(&writer, &message).await.is_err() {
                    return;
                }
            }
        })
    };
    let mut reader = BufReader::new(read);
    loop {
        let mut line = Vec::new();
        match (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Some(line) = line.strip_suffix(b"\n") else {
            // Too long, or cut off: where the next line starts is unknown.
            let _ = send(&writer, &Message::Error { message: "a line too long or cut off".to_owned() }).await;
            break;
        };
        let reply = match Request::parse(line) {
            Ok(Request::SetSandboxes { sandboxes }) => {
                tracing::info!(running = sandboxes.len(), "control: running sandboxes set");
                relay.registry.set(sandboxes);
                Message::Ok
            }
            Err(error) => {
                tracing::warn!(%error, "control: a request refused");
                Message::Error { message: error.to_string() }
            }
        };
        if send(&writer, &reply).await.is_err() {
            break;
        }
    }
    events.abort();
}

async fn send(writer: &Mutex<OwnedWriteHalf>, message: &Message) -> std::io::Result<()> {
    writer.lock().await.write_all(message.line().as_bytes()).await
}
