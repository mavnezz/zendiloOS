//! zendiloosd's side of the relay's control socket (docs/architecture.md,
//! 4.18): one connection, kept open and made again whenever it ends; the
//! set of running sandboxes sent on it and again after every reconnect; the
//! relay's connection log handed to whoever subscribes.
//!
//! The relay knows a sandbox by its CID. A CID may still be held by the
//! relay until it answered `ok` to a set without it, so [`RelayClient`]
//! keeps, as held, every CID of the last set it asked for and of the last
//! one the relay took; the sandboxes' use cases never give one of them to
//! another sandbox.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use zendiloos_sandbox_proto::control::{self, Keys, Message, Request};
use zendiloos_sandboxes::application::{RelayControl, RelayError};

/// Where the relay listens for zendiloosd.
pub const CONTROL_SOCKET: &str = "/run/zendiloos-sandbox-relay/control.sock";
/// How long the relay has to answer a request, and to say hello.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// The wait before connecting again, doubled up to the most.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(30);
/// Log entries kept for a subscriber that reads slowly.
const EVENTS: usize = 4096;

/// A request on its way, and where its answer goes.
struct Asked {
    line: String,
    answer: oneshot::Sender<Result<(), RelayError>>,
}

#[derive(Default)]
struct State {
    /// The connection's way in, while there is one.
    connection: Option<mpsc::Sender<Asked>>,
    /// The last set asked for: sent again on every new connection.
    wanted: Option<Vec<(u32, String)>>,
    /// The CIDs of the last set the relay took.
    taken: BTreeSet<u32>,
}

struct Inner {
    socket: PathBuf,
    state: Mutex<State>,
    events: broadcast::Sender<Message>,
}

/// The relay's control connection. Cloning shares it.
#[derive(Clone)]
pub struct RelayClient {
    inner: Arc<Inner>,
}

impl RelayClient {
    /// Connects to the relay's control socket at `socket`, and again
    /// whenever the connection ends, for as long as the runtime runs.
    pub fn start(socket: impl Into<PathBuf>) -> Self {
        let client = Self {
            inner: Arc::new(Inner {
                socket: socket.into(),
                state: Mutex::default(),
                events: broadcast::channel(EVENTS).0,
            }),
        };
        let following = client.clone();
        tokio::spawn(async move { following.keep_connected().await });
        client
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The relay's connection log and what else it says unasked, from now
    /// on.
    pub fn subscribe(&self) -> broadcast::Receiver<Message> {
        self.inner.events.subscribe()
    }

    async fn keep_connected(&self) {
        let mut retry = RETRY_FIRST;
        loop {
            match UnixStream::connect(&self.inner.socket).await {
                Ok(stream) => {
                    match self.serve(stream).await {
                        Ok(()) => tracing::info!("sandboxes: the relay closed its control connection"),
                        Err(error) => {
                            tracing::warn!(%error, "sandboxes: the relay's control connection ended")
                        }
                    }
                    retry = RETRY_FIRST;
                }
                Err(error) => tracing::debug!(%error, "sandboxes: the relay is not there"),
            }
            tokio::time::sleep(retry).await;
            retry = (retry * 2).min(RETRY_MOST);
        }
    }

    /// One connection: its hello, the wanted set again, then requests and
    /// what the relay says.
    async fn serve(&self, stream: UnixStream) -> Result<(), String> {
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let hello = tokio::time::timeout(ANSWER_WITHIN, lines.next_line())
            .await
            .map_err(|_| "no hello".to_owned())?
            .map_err(|e| e.to_string())?
            .ok_or("closed before its hello")?;
        match Message::parse(hello.as_bytes()) {
            Ok(Message::Hello { relay }) => tracing::info!(relay, "sandboxes: connected to the relay"),
            Ok(other) => return Err(format!("it said {other:?} first")),
            Err(error) => return Err(error.to_string()),
        }
        let (asking, mut asked) = mpsc::channel::<Asked>(16);
        let again = self.state().wanted.clone();
        self.state().connection = Some(asking.clone());
        if let Some(running) = again {
            let line = Request::SetSandboxes { sandboxes: sandboxes(&running) }.line();
            let (answer, answered) = oneshot::channel();
            let _ = asking.send(Asked { line, answer }).await;
            let this = self.clone();
            tokio::spawn(async move {
                match answered.await {
                    Ok(Ok(())) => this.took(&running),
                    Ok(Err(error)) => tracing::warn!(%error, "sandboxes: the relay refused the running set"),
                    Err(_) => {}
                }
            });
        }
        let mut waiting: std::collections::VecDeque<oneshot::Sender<Result<(), RelayError>>> =
            std::collections::VecDeque::new();
        let ended = loop {
            tokio::select! {
                next = asked.recv() => {
                    let Some(Asked { line, answer }) = next else { break Ok(()) };
                    if let Err(error) = writer.write_all(line.as_bytes()).await {
                        let _ = answer.send(Err(RelayError::Absent));
                        break Err(error.to_string());
                    }
                    waiting.push_back(answer);
                }
                line = lines.next_line() => match line {
                    Ok(Some(line)) => match Message::parse(line.as_bytes()) {
                        Ok(Message::Ok) => {
                            if let Some(answer) = waiting.pop_front() {
                                let _ = answer.send(Ok(()));
                            }
                        }
                        Ok(Message::Error { message }) => {
                            if let Some(answer) = waiting.pop_front() {
                                let _ = answer.send(Err(RelayError::Refused(message)));
                            }
                        }
                        Ok(other) => {
                            let _ = self.inner.events.send(other);
                        }
                        Err(error) => tracing::warn!(%error, "sandboxes: the relay said something odd"),
                    },
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error.to_string()),
                },
            }
        };
        self.state().connection = None;
        for answer in waiting {
            let _ = answer.send(Err(RelayError::Absent));
        }
        ended
    }

    /// The relay took `running`.
    fn took(&self, running: &[(u32, String)]) {
        let mut state = self.state();
        // Only the newest set counts: one asked for meanwhile stays wanted.
        if state.wanted.as_deref() == Some(running) {
            state.taken = running.iter().map(|(cid, _)| *cid).collect();
        }
    }
}

/// The running set as the relay reads it; keys come with a later part.
fn sandboxes(running: &[(u32, String)]) -> Vec<control::Sandbox> {
    running
        .iter()
        .map(|(cid, id)| control::Sandbox { cid: *cid, id: id.clone(), keys: Keys::default() })
        .collect()
}

#[async_trait]
impl RelayControl for RelayClient {
    fn connected(&self) -> bool {
        self.state().connection.is_some()
    }

    async fn set_running(&self, running: &[(u32, String)]) -> Result<(), RelayError> {
        let connection = {
            let mut state = self.state();
            state.wanted = Some(running.to_vec());
            state.connection.clone()
        };
        let connection = connection.ok_or(RelayError::Absent)?;
        let line = Request::SetSandboxes { sandboxes: sandboxes(running) }.line();
        let (answer, answered) = oneshot::channel();
        connection.send(Asked { line, answer }).await.map_err(|_| RelayError::Absent)?;
        let answer = tokio::time::timeout(ANSWER_WITHIN, answered)
            .await
            .map_err(|_| RelayError::Absent)?
            .map_err(|_| RelayError::Absent)?;
        answer?;
        self.took(running);
        Ok(())
    }

    fn held_cids(&self) -> BTreeSet<u32> {
        let state = self.state();
        let mut held = state.taken.clone();
        held.extend(state.wanted.iter().flatten().map(|(cid, _)| *cid));
        held
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::UnixListener;

    use super::*;

    /// A relay of the test's: says hello, answers each request with `ok`
    /// (or `error` for a set naming CID 13) and records the lines; its
    /// first connection ends after a set naming CID 99.
    async fn relay(listener: UnixListener, heard: Arc<Mutex<Vec<String>>>, connections: usize) {
        for connection in 0..connections {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            writer.write_all(Message::Hello { relay: "0.6.0".into() }.line().as_bytes()).await.unwrap();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request = Request::parse(line.as_bytes()).unwrap();
                heard.lock().unwrap().push(line);
                let Request::SetSandboxes { sandboxes } = request;
                let answer = if sandboxes.iter().any(|sandbox| sandbox.cid == 13) {
                    Message::Error { message: "CID 13 cannot be a sandbox's".into() }
                } else {
                    Message::Ok
                };
                let entry = Message::Lost { entries: 2 };
                writer.write_all(entry.line().as_bytes()).await.unwrap();
                writer.write_all(answer.line().as_bytes()).await.unwrap();
                if connection == 0 && sandboxes.iter().any(|sandbox| sandbox.cid == 99) {
                    break;
                }
            }
        }
    }

    async fn connected(client: &RelayClient) {
        for _ in 0..200 {
            if client.connected() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never connected");
    }

    #[tokio::test]
    async fn the_running_set_goes_to_the_relay_and_again_after_a_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let client = RelayClient::start(&socket);
        assert!(!client.connected());
        assert_eq!(client.set_running(&[(1000, "0a1b2c3d4e5f".into())]).await, Err(RelayError::Absent));
        assert_eq!(client.held_cids(), [1000].into(), "asked for: maybe held");
        let heard = Arc::new(Mutex::new(Vec::new()));
        let listener = UnixListener::bind(&socket).unwrap();
        let mut events = client.subscribe();
        tokio::spawn(relay(listener, Arc::clone(&heard), 2));
        connected(&client).await;
        // What was wanted while it was away is sent at once.
        let first = events.recv().await.unwrap();
        assert_eq!(first, Message::Lost { entries: 2 });
        let running = [(1001, "0a1b2c3d4e60".to_owned())];
        client.set_running(&running).await.unwrap();
        assert_eq!(client.held_cids(), [1001].into());
        assert_eq!(heard.lock().unwrap().len(), 2);
        assert!(heard.lock().unwrap()[0].contains("\"cid\":1000"));
        assert!(heard.lock().unwrap()[1].starts_with("{\"v\":1,\"type\":\"set_sandboxes\""));
        match client.set_running(&[(13, "0a1b2c3d4e61".into())]).await {
            Err(RelayError::Refused(message)) => assert!(message.contains("CID 13")),
            other => panic!("{other:?}"),
        }
        assert_eq!(client.held_cids(), [13, 1001].into(), "refused: the last taken stays held");
        // The relay drops the connection: the client comes back and says
        // the set again.
        let _ = client.set_running(&[(99, "0a1b2c3d4e62".into())]).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        connected(&client).await;
        for _ in 0..300 {
            if heard.lock().unwrap().len() >= 5 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let heard = heard.lock().unwrap();
        assert!(heard[4].contains("\"cid\":99"), "{heard:?}");
    }
}
