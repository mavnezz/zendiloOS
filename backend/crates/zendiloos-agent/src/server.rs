use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use std::os::fd::OwnedFd;

use tokio::io::{AsyncReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use zendiloos_agent_proto::{
    Envelope, ErrorCode, FrameError, MAX_REQUEST_BYTES, PROTOCOL_VERSION, Request, Response, Role,
    read_message, write_message_with_file,
};

use crate::operations::Operations;
use crate::waiting::Turn;

/// A client must send its request within this time.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Quick operations running at once; further connections wait.
const MAX_CONCURRENT: usize = 4;
/// Operations that walk whole trees or disks, which may take hours, running
/// at once. They have places of their own, so one user's large copies never
/// keep everyone else from listing, downloading or uploading.
const MAX_CONCURRENT_LONG: usize = 2;
/// Changes of whole shares' permissions running at once, beside the long
/// ones.
const MAX_CONCURRENT_WALKS: usize = 2;
/// Disks read from at once to make them blink, beside everything else;
/// more wait for their turn.
const MAX_CONCURRENT_BURSTS: usize = 2;
/// Backups and restores of volumes and VMs running at once, beside the
/// long operations: each takes up to hours in a unit of its own.
const MAX_CONCURRENT_VOLUME_WORK: usize = 2;
/// Ends of those backups and restores, and removals of old backups, at
/// once, beside their work: minutes at most, so that canceling a VM's
/// backup never waits for another's to end, nor removing a backup.
const MAX_CONCURRENT_VOLUME_ENDS: usize = 4;
/// Backup tasks' runs, restores and retention at once, beside everything
/// else: each up to a day in a unit of its own, one per task.
const MAX_CONCURRENT_BACKUP_WORK: usize = 4;
/// Sandboxes' folders copied back from checkpoints at once, beside the
/// long operations: each up to two hours in a unit of its own.
const MAX_CONCURRENT_UNDOS: usize = 2;
/// `zfs diff`s for sandboxes' checkpoints at once, beside the long
/// operations: a page asks for one per checkpoint, one after another.
const MAX_CONCURRENT_DIFFS: usize = 2;
/// Searches and folder counts of people at once, beside everything else:
/// each walks a tree for up to half a minute, one at a time per user.
const MAX_CONCURRENT_LOOKS: usize = 2;

type UserPlaces = std::collections::HashMap<(String, bool), Arc<Semaphore>>;

/// Accepts connections from one account and answers one request each.
#[derive(Debug, Clone)]
pub struct Server {
    operations: Arc<Operations>,
    client_uid: u32,
    permits: Arc<Semaphore>,
    long_permits: Arc<Semaphore>,
    walk_permits: Arc<Semaphore>,
    burst_permits: Arc<Semaphore>,
    volume_permits: Arc<Semaphore>,
    end_permits: Arc<Semaphore>,
    backup_permits: Arc<Semaphore>,
    /// Counting the volumes' data, one at a time.
    count_permit: Arc<Semaphore>,
    undo_permits: Arc<Semaphore>,
    diff_permits: Arc<Semaphore>,
    look_permits: Arc<Semaphore>,
    /// One long place per user at a time, and one for a search or a count
    /// (`true`), which never waits behind the user's own copy.
    users: Arc<std::sync::Mutex<UserPlaces>>,
    /// Set once the agent is asked to stop: what has not started yet does
    /// not start any more.
    stopping: Arc<watch::Sender<bool>>,
}

impl Server {
    pub fn new(operations: Operations, client_uid: u32) -> Self {
        Self {
            operations: Arc::new(operations),
            client_uid,
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            long_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_LONG)),
            walk_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_WALKS)),
            burst_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_BURSTS)),
            volume_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_VOLUME_WORK)),
            end_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_VOLUME_ENDS)),
            backup_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_BACKUP_WORK)),
            count_permit: Arc::new(Semaphore::new(1)),
            undo_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_UNDOS)),
            diff_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DIFFS)),
            look_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_LOOKS)),
            users: Arc::default(),
            stopping: Arc::new(watch::channel(false).0),
        }
    }

    async fn handle(&self, stream: UnixStream) {
        let peer = match stream.peer_cred() {
            Ok(peer) => peer,
            Err(error) => {
                tracing::warn!(%error, "cannot identify the peer; closing");
                return;
            }
        };
        let (uid, pid) = (peer.uid(), peer.pid());
        let (reader, writer) = stream.into_split();

        let (response, file) = if uid != self.client_uid {
            // The socket's permissions should already prevent this.
            tracing::warn!(uid, pid, "refused a connection from a foreign account");
            (error_response(ErrorCode::Forbidden, "not the zendiloosd account"), None)
        } else {
            self.respond(BufReader::new(reader), writer.as_ref(), uid, pid).await
        };
        if let Err(error) = write_message_with_file(writer.as_ref(), &response, file.as_ref()).await {
            tracing::debug!(%error, "cannot send the response");
        }
    }

    async fn respond(
        &self,
        mut reader: BufReader<impl tokio::io::AsyncRead + Unpin>,
        writer: &UnixStream,
        uid: u32,
        pid: Option<i32>,
    ) -> (Response, Option<OwnedFd>) {
        let received = tokio::time::Instant::now();
        let envelope: Envelope =
            match tokio::time::timeout(READ_TIMEOUT, read_message(&mut reader, MAX_REQUEST_BYTES)).await {
                Ok(Ok(envelope)) => envelope,
                Ok(Err(FrameError::Malformed(error))) => {
                    tracing::warn!(uid, pid, %error, "refused a malformed request");
                    return (error_response(ErrorCode::InvalidRequest, "malformed request"), None);
                }
                Ok(Err(error)) => {
                    tracing::warn!(uid, pid, %error, "refused an unreadable request");
                    return (error_response(ErrorCode::InvalidRequest, "unreadable request"), None);
                }
                Err(_) => {
                    return (error_response(ErrorCode::InvalidRequest, "no request received in time"), None);
                }
            };

        let request_id = envelope.request_id.as_ref().map(|id| id.as_str()).unwrap_or("-");
        let op = envelope.request.name();
        let reads = envelope.request.only_reads();
        let files = envelope.request.role() == Role::Files;
        if envelope.version != PROTOCOL_VERSION {
            tracing::warn!(
                request_id,
                op,
                uid,
                pid,
                version = envelope.version,
                "refused another protocol version"
            );
            let message = "zendiloosd and the agent are from different releases";
            return (error_response(ErrorCode::VersionMismatch, message), None);
        }

        let permits = self.places(&envelope.request);
        let own = self.own_place(&envelope.request);
        // The request is read whole, so the connection says nothing more
        // until the client closes it: it gave up (zendiloosd's own timeout)
        // and reported a failure. While the request waits for a place or a
        // lock, that ends the wait (see `waiting`); once it runs, it is
        // seen through, except by work that stops when it hears so (a
        // search, a volume's unit).
        let (gone_tx, gone) = watch::channel(false);
        let until = envelope.wait_ms.map(|ms| received + Duration::from_millis(ms) / 2);
        let turn = Turn::new(gone, self.stopping.subscribe(), until);
        let (steps_out, mut steps) = tokio::sync::mpsc::unbounded_channel();
        let work = turn.scope(crate::progress::scope(steps_out, async {
            // The user's own place first: a second long request (or search)
            // of theirs waits behind their first, not in a place of
            // everybody's.
            let _own = match &own {
                Some(place) => Some(crate::waiting::wait(place.acquire()).await?),
                None => None,
            };
            let _permit = crate::waiting::wait(permits.acquire()).await?;
            Ok::<_, crate::operations::OperationError>(
                self.operations.execute_with_file(&envelope.request).await,
            )
        }));
        tokio::pin!(work);
        let mut more = [0u8; 1];
        let mut watching = true;
        let outcome = loop {
            tokio::select! {
                outcome = &mut work => break outcome,
                _ = reader.read(&mut more), if watching => {
                    watching = false;
                    let _ = gone_tx.send(true);
                }
                // Steps and lines go out as they come; a client that hung up
                // hears none.
                Some(note) = steps.recv() => {
                    if watching {
                        let _ = write_message_with_file(writer, &note.into_response(), None).await;
                    }
                }
            }
        };
        // What came just before the end still goes out before the answer:
        // the last lines are often what matters ("… Started").
        while let Ok(note) = steps.try_recv() {
            if watching {
                let _ = write_message_with_file(writer, &note.into_response(), None).await;
            }
        }
        let (response, file) = match outcome {
            Ok(answer) => answer,
            Err(error) => {
                tracing::warn!(request_id, op, uid, pid, %error, "not carried out");
                return (error_response(ErrorCode::Failed, &error.to_string()), None);
            }
        };
        match &response {
            // More people read the journal than may see the files of all:
            // what is wrong with one goes to whoever asked alone.
            Response::Error { code, .. } if files => {
                tracing::warn!(request_id, op, uid, pid, ?code, "operation failed");
            }
            Response::Error { code, message } => {
                tracing::warn!(request_id, op, uid, pid, ?code, message, "operation failed");
            }
            // Looking, asked for many times a minute, would fill the journal.
            _ if reads => tracing::debug!(request_id, op, uid, pid, "read"),
            _ => tracing::info!(request_id, op, uid, pid, "operation done"),
        }
        (response, file)
    }

    /// The places `request` takes one of.
    fn places(&self, request: &Request) -> &Arc<Semaphore> {
        if request.is_walk() {
            &self.walk_permits
        } else if request.is_burst() {
            &self.burst_permits
        } else if request.is_volume_work() {
            &self.volume_permits
        } else if request.is_volume_end() {
            &self.end_permits
        } else if request.is_backup_work() {
            &self.backup_permits
        } else if request.is_count() {
            &self.count_permit
        } else if request.is_sandbox_undo() {
            &self.undo_permits
        } else if request.is_sandbox_changes() {
            &self.diff_permits
        } else if request.is_look() {
            &self.look_permits
        } else if request.is_long() {
            &self.long_permits
        } else {
            &self.permits
        }
    }

    /// The place of the user's own `request` takes besides, if it takes one.
    fn own_place(&self, request: &Request) -> Option<Arc<Semaphore>> {
        let user = request.acting_user()?;
        let mut users = self.users.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let place = users.entry((user.as_str().to_owned(), request.is_look()));
        Some(Arc::clone(place.or_insert_with(|| Arc::new(Semaphore::new(1)))))
    }

    /// Nothing that has not started yet starts any more.
    fn stop(&self) {
        let _ = self.stopping.send(true);
    }
}

fn error_response(code: ErrorCode, message: &str) -> Response {
    Response::Error { code, message: message.to_owned() }
}

/// Serves connections until `shutdown` resolves.
pub async fn serve(listener: UnixListener, server: Server, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    let mut running = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let server = server.clone();
                    running.spawn(async move { server.handle(stream).await });
                }
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            Some(_) = running.join_next(), if !running.is_empty() => {}
            () = &mut shutdown => break,
        }
    }
    // Asked to stop (a package upgrade, a restart): nothing new is taken,
    // what waits for its turn is refused, and what runs is seen through, or
    // a pool's change or a copy of Docker's data would stop halfway.
    // systemd's TimeoutStopSec bounds it.
    drop(listener);
    server.stop();
    if !running.is_empty() {
        tracing::info!(running = running.len(), "stopping once the running operations are done");
    }
    while running.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Tools;
    use crate::pools::{Erasable, ErasePolicy};

    #[test]
    fn searches_and_counts_take_places_of_their_own_one_per_user() {
        let policy = Erasable::Policy(ErasePolicy::None);
        let server = Server::new(Operations::new(Role::Files, &Tools::default(), policy).unwrap(), 0);
        let request = |op: &str, user: &str| -> Request {
            let at = r#"{"volume":1,"root":{"share":"media"},"path":"a"}"#;
            let rest = match op {
                "search_files" => format!(r#""location":{at},"text":"x""#),
                "copy_entry" => format!(r#""from":{at},"to":{at}"#),
                _ => format!(r#""location":{at}"#),
            };
            serde_json::from_str(&format!(r#"{{"op":"{op}","user":"{user}",{rest}}}"#)).unwrap()
        };
        let (search, facts) = (request("search_files", "anna"), request("entry_facts", "anna"));
        let list = request("list_directory", "anna");
        assert!(Arc::ptr_eq(server.places(&list), &server.permits), "a listing is a quick one");
        assert!(server.own_place(&list).is_none());
        for look in [&search, &facts] {
            assert!(Arc::ptr_eq(server.places(look), &server.look_permits), "{}", look.name());
        }

        let own = server.own_place(&search).unwrap();
        assert_eq!(own.available_permits(), 1);
        assert!(Arc::ptr_eq(&own, &server.own_place(&facts).unwrap()), "one for both");
        let copy = server.own_place(&request("copy_entry", "anna")).unwrap();
        assert!(!Arc::ptr_eq(&own, &copy), "not behind an hour's copy of the same user");
        let bens = server.own_place(&request("search_files", "ben")).unwrap();
        assert!(!Arc::ptr_eq(&own, &bens));
    }
}
