//! The control socket ([`zendiloos_sandbox_proto::control`]): zendiloosd
//! names the running sandboxes with their keys and reads the connection
//! log. A set also ends the open connections to what it closed. The
//! socket's permissions keep everyone else out (zendiloosd's group and
//! root); the peer's credentials are checked again on every connection.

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
        rustix::net::sockopt::socket_peercred(stream)
            .is_ok_and(|peer| self.allows(peer.uid.as_raw(), peer.gid.as_raw()))
    }

    /// Whether a peer of `uid` and (primary) `gid` may talk to the relay.
    fn allows(&self, uid: u32, gid: u32) -> bool {
        uid == 0 || uid == self.own || Some(gid) == self.group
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
                    Ok(message) => message,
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
            Ok(Request::SetSandboxes { sandboxes, host_services }) => {
                tracing::info!(running = sandboxes.len(), "control: running sandboxes set");
                relay.policy.set_host_services(host_services);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_root_the_relays_account_and_the_sockets_group_are_let_in() {
        let peers = Peers { own: 990, group: Some(991) };
        assert!(peers.allows(0, 0));
        assert!(peers.allows(0, 12345));
        assert!(peers.allows(990, 990));
        assert!(peers.allows(1000, 991), "zendiloosd's group");
        assert!(!peers.allows(1000, 1000), "a foreign account and group");
        assert!(!peers.allows(1000, 990), "the relay's own gid is no pass");
        assert!(!peers.allows(991, 1000), "a uid equal to the group's id is no pass");
        // A socket whose group could not be read: root and the relay only.
        let alone = Peers { own: 990, group: None };
        assert!(alone.allows(0, 0) && alone.allows(990, 5));
        assert!(!alone.allows(1000, 991));
    }

    /// The check on a real connection: a peer of a foreign account and
    /// group (as the tests' own account, which is neither root nor the
    /// relay's here) gets nothing; the same peer named as the relay's
    /// account gets the hello.
    #[tokio::test]
    async fn a_foreign_peer_is_refused_on_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let client = UnixStream::connect(&path).await.unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let me = rustix::process::getuid().as_raw();
        let my_group = rustix::process::getgid().as_raw();
        if me == 0 {
            // Root is always let in; nothing foreign to show here.
            assert!(Peers { own: 990, group: Some(991) }.allowed(&accepted));
            return;
        }
        let foreign = Peers { own: me.wrapping_add(1), group: Some(my_group.wrapping_add(1)) };
        assert!(!foreign.allowed(&accepted));
        assert!(Peers { own: me, group: None }.allowed(&accepted));
        assert!(Peers { own: me.wrapping_add(1), group: Some(my_group) }.allowed(&accepted));
        drop(client);
    }

    /// The socket's group is the file's.
    #[tokio::test]
    async fn the_group_is_the_socket_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let peers = Peers::of(&listener);
        assert_eq!(peers.group, Some(rustix::fs::stat(&path).unwrap().st_gid));
        assert_eq!(peers.own, rustix::process::getuid().as_raw());
    }
}
