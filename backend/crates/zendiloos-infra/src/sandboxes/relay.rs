//! zendiloosd's side of the relay's control socket (docs/architecture.md,
//! 4.18): one connection, kept open and made again whenever it ends; the
//! set of running sandboxes with their keys sent on it and again after
//! every reconnect; the relay's connection log handed to whoever
//! subscribes. The keys are in zendiloosd's memory as the last set asked
//! for, and in the relay's; never in a log line.
//!
//! The relay knows a sandbox by its CID. A CID may still be held by the
//! relay until it answered `ok` to a set without it, so [`RelayClient`]
//! keeps, as held, every CID of the last set the relay took, of every set
//! sent and not answered yet, and of the last one asked for; the
//! sandboxes' use cases never give one of them to another sandbox. Sets go
//! out in the order they were asked for, the set sent again after a
//! reconnect before any newer one, and each answer counts for the set it
//! answers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use zendiloos_sandbox_proto::address::Opening;
use zendiloos_sandbox_proto::control::{self, Keys, MAX_LINE, Message, Request};
use zendiloos_sandboxes::application::{RelayControl, RelayError, RunningSandbox};
use zendiloos_sandboxes::domain::{GatewayKey, KeyKind};

/// Where the relay listens for zendiloosd.
pub const CONTROL_SOCKET: &str = "/run/zendiloos-sandbox-relay/control.sock";
/// How long the relay has to answer a request, and to say hello.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// The wait before connecting again, doubled up to the most.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(30);
/// Log entries kept for a subscriber that reads slowly.
const EVENTS: usize = 4096;
/// Requests waiting to be written.
const QUEUE: usize = 16;

/// A set on its way, its number, and where its answer goes.
struct Asked {
    line: String,
    number: u64,
    answer: oneshot::Sender<Result<(), RelayError>>,
}

#[derive(Default)]
struct State {
    /// The connection's way in, while there is one.
    connection: Option<mpsc::Sender<Asked>>,
    /// The last set asked for, with the ports of the NAS's services: sent
    /// again on every new connection.
    wanted: Option<(Vec<RunningSandbox>, Vec<u16>)>,
    /// The CIDs of the last set the relay took.
    taken: BTreeSet<u32>,
    /// The CIDs of each set sent (or about to be) and not answered yet, by
    /// its number: the relay may hold any of them.
    pending: BTreeMap<u64, BTreeSet<u32>>,
    next: u64,
}

impl State {
    /// A set numbered and counted as pending.
    fn number(&mut self, running: &[RunningSandbox]) -> u64 {
        let number = self.next;
        self.next += 1;
        self.pending.insert(number, running.iter().map(|sandbox| sandbox.cid).collect());
        number
    }
}

struct Inner {
    socket: PathBuf,
    state: Mutex<State>,
    /// Held while a set is asked for and put on its way, so sets are sent
    /// in the order they were asked for.
    order: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Message>,
}

/// The relay's control connection. Cloning shares it.
#[derive(Clone)]
pub struct RelayClient {
    inner: Arc<Inner>,
}

/// The relay's lines, none longer than [`MAX_LINE`]. What was read of a
/// line stays for the next call, so a call cut off in a `select!` loses
/// nothing.
struct Lines<R> {
    reader: BufReader<R>,
    line: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    fn new(reader: R) -> Self {
        Self { reader: BufReader::new(reader), line: Vec::new() }
    }

    /// The next line without its end; none once the relay closed. A line
    /// longer than [`MAX_LINE`] is an error: the connection ends.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, String> {
        loop {
            let room = (MAX_LINE + 1).saturating_sub(self.line.len());
            let read = (&mut self.reader)
                .take(room as u64)
                .read_until(b'\n', &mut self.line)
                .await
                .map_err(|e| e.to_string())?;
            if self.line.last() == Some(&b'\n') {
                self.line.pop();
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                return Ok(Some(std::mem::take(&mut self.line)));
            }
            if self.line.len() > MAX_LINE {
                return Err(format!("it said a line longer than {MAX_LINE} bytes"));
            }
            if read == 0 {
                return Ok(None);
            }
        }
    }
}

impl RelayClient {
    /// Connects to the relay's control socket at `socket`, and again
    /// whenever the connection ends, for as long as the runtime runs.
    pub fn start(socket: impl Into<PathBuf>) -> Self {
        let client = Self {
            inner: Arc::new(Inner {
                socket: socket.into(),
                state: Mutex::default(),
                order: tokio::sync::Mutex::new(()),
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
        let mut lines = Lines::new(reader);
        let hello = tokio::time::timeout(ANSWER_WITHIN, lines.next())
            .await
            .map_err(|_| "no hello".to_owned())??
            .ok_or("closed before its hello")?;
        match Message::parse(&hello) {
            Ok(Message::Hello { relay }) => tracing::info!(relay, "sandboxes: connected to the relay"),
            Ok(other) => return Err(format!("it said {other:?} first")),
            Err(error) => return Err(error.to_string()),
        }
        let (asking, mut asked) = mpsc::channel::<Asked>(QUEUE);
        {
            // The wanted set first, before any newer one can be asked for on
            // this connection.
            let _order = self.inner.order.lock().await;
            let mut state = self.state();
            if let Some((running, host_services)) = state.wanted.clone() {
                let number = state.number(&running);
                let line = Request::SetSandboxes { sandboxes: sandboxes(&running), host_services }.line();
                // Nobody waits for it; what the relay answers counts all the same.
                let (answer, _) = oneshot::channel();
                if asking.try_send(Asked { line, number, answer }).is_err() {
                    state.pending.remove(&number);
                }
            }
            state.connection = Some(asking);
        }
        let mut waiting: VecDeque<(u64, oneshot::Sender<Result<(), RelayError>>)> = VecDeque::new();
        let ended = loop {
            tokio::select! {
                next = asked.recv() => {
                    let Some(Asked { line, number, answer }) = next else { break Ok(()) };
                    if let Err(error) = writer.write_all(line.as_bytes()).await {
                        let _ = answer.send(Err(RelayError::Absent));
                        break Err(error.to_string());
                    }
                    waiting.push_back((number, answer));
                }
                line = lines.next() => match line {
                    Ok(Some(line)) => match Message::parse(&line) {
                        Ok(Message::Ok) => {
                            if let Some((number, answer)) = waiting.pop_front() {
                                self.answered(number, true);
                                let _ = answer.send(Ok(()));
                            }
                        }
                        Ok(Message::Error { message }) => {
                            if let Some((number, answer)) = waiting.pop_front() {
                                self.answered(number, false);
                                if answer.send(Err(RelayError::Refused(message.clone()))).is_err() {
                                    tracing::warn!(%message, "sandboxes: the relay refused the running set");
                                }
                            }
                        }
                        Ok(other) => {
                            let _ = self.inner.events.send(other);
                        }
                        Err(error) => tracing::warn!(%error, "sandboxes: the relay said something odd"),
                    },
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                },
            }
        };
        // Nothing more goes on this connection: what waits for it is
        // answered as absent.
        asked.close();
        while let Ok(Asked { answer, .. }) = asked.try_recv() {
            let _ = answer.send(Err(RelayError::Absent));
        }
        for (_, answer) in waiting {
            let _ = answer.send(Err(RelayError::Absent));
        }
        let mut state = self.state();
        state.connection = None;
        // What was sent and not answered the relay may have taken: held
        // until a set after the reconnect is answered.
        let pending = std::mem::take(&mut state.pending);
        state.taken.extend(pending.into_values().flatten());
        ended
    }

    /// The relay answered the set `number`: took it, or refused it and kept
    /// the one it had.
    fn answered(&self, number: u64, took: bool) {
        let mut state = self.state();
        if let Some(cids) = state.pending.remove(&number)
            && took
        {
            state.taken = cids;
        }
    }
}

/// A key as the relay reads it: an Anthropic key as an API key or a token,
/// OpenAI's as an API key. None for a key of another provider than the
/// one it is given for, which the use cases never send.
fn key(key: &GatewayKey, anthropic: bool) -> Option<control::Key> {
    let kind = match (key.kind, anthropic) {
        (KeyKind::AnthropicApiKey, true) | (KeyKind::OpenaiApiKey, false) => control::KeyKind::ApiKey,
        (KeyKind::ClaudeToken, true) => control::KeyKind::Token,
        _ => return None,
    };
    // A checked key always is one; the error would name nothing of it.
    let secret = control::Secret::new(key.secret.expose().to_owned()).ok()?;
    Some(control::Key { kind, secret })
}

/// The running set as the relay reads it, with each sandbox's keys and
/// openings.
fn sandboxes(running: &[RunningSandbox]) -> Vec<control::Sandbox> {
    running
        .iter()
        .map(|sandbox| control::Sandbox {
            cid: sandbox.cid,
            id: sandbox.id.clone(),
            keys: Keys {
                anthropic: sandbox.anthropic.as_ref().and_then(|given| key(given, true)),
                openai: sandbox.openai.as_ref().and_then(|given| key(given, false)),
            },
            // Each is checked as the relay reads it: one written by the
            // domain always is one.
            open: sandbox
                .open
                .iter()
                .filter_map(|opening| Opening::parse(&opening.to_string()).ok())
                .collect(),
        })
        .collect()
}

#[async_trait]
impl RelayControl for RelayClient {
    fn connected(&self) -> bool {
        self.state().connection.is_some()
    }

    async fn set_running(&self, running: &[RunningSandbox], host_services: &[u16]) -> Result<(), RelayError> {
        let order = self.inner.order.lock().await;
        let (connection, number) = {
            let mut state = self.state();
            state.wanted = Some((running.to_vec(), host_services.to_vec()));
            let connection = state.connection.clone().ok_or(RelayError::Absent)?;
            (connection, state.number(running))
        };
        let host_services = host_services.to_vec();
        let line = Request::SetSandboxes { sandboxes: sandboxes(running), host_services }.line();
        let (answer, answered) = oneshot::channel();
        if connection.send(Asked { line, number, answer }).await.is_err() {
            self.state().pending.remove(&number);
            return Err(RelayError::Absent);
        }
        drop(order);
        tokio::time::timeout(ANSWER_WITHIN, answered)
            .await
            .map_err(|_| RelayError::Absent)?
            .map_err(|_| RelayError::Absent)?
    }

    fn held_cids(&self) -> BTreeSet<u32> {
        let state = self.state();
        let mut held = state.taken.clone();
        held.extend(state.pending.values().flatten());
        held.extend(state.wanted.iter().flat_map(|(running, _)| running).map(|sandbox| sandbox.cid));
        held
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::UnixListener;
    use zendiloos_sandboxes::domain::KeySecret;

    use super::*;

    /// A running sandbox without keys.
    fn running(cid: u32, id: &str) -> RunningSandbox {
        RunningSandbox { cid, id: id.to_owned(), anthropic: None, openai: None, open: Vec::new() }
    }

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
                let Request::SetSandboxes { sandboxes, .. } = request;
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
        assert_eq!(client.set_running(&[running(1000, "0a1b2c3d4e5f")], &[]).await, Err(RelayError::Absent));
        assert_eq!(client.held_cids(), [1000].into(), "asked for: maybe held");
        let heard = Arc::new(Mutex::new(Vec::new()));
        let listener = UnixListener::bind(&socket).unwrap();
        let mut events = client.subscribe();
        tokio::spawn(relay(listener, Arc::clone(&heard), 2));
        connected(&client).await;
        // What was wanted while it was away is sent at once.
        let first = events.recv().await.unwrap();
        assert_eq!(first, Message::Lost { entries: 2 });
        let set = [running(1001, "0a1b2c3d4e60")];
        client.set_running(&set, &[]).await.unwrap();
        assert_eq!(client.held_cids(), [1001].into());
        assert_eq!(heard.lock().unwrap().len(), 2);
        assert!(heard.lock().unwrap()[0].contains("\"cid\":1000"));
        assert!(heard.lock().unwrap()[1].starts_with("{\"v\":1,\"type\":\"set_sandboxes\""));
        match client.set_running(&[running(13, "0a1b2c3d4e61")], &[]).await {
            Err(RelayError::Refused(message)) => assert!(message.contains("CID 13")),
            other => panic!("{other:?}"),
        }
        assert_eq!(client.held_cids(), [13, 1001].into(), "refused: the last taken stays held");
        // The relay drops the connection: the client comes back and says
        // the set again.
        let _ = client.set_running(&[running(99, "0a1b2c3d4e62")], &[]).await;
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

    async fn heard_at_least(heard: &Mutex<Vec<String>>, count: usize) {
        for _ in 0..500 {
            if heard.lock().unwrap().len() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the relay heard {:?}", heard.lock().unwrap());
    }

    #[tokio::test]
    async fn a_set_not_answered_yet_keeps_its_cids_held_and_a_newer_one_goes_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let client = RelayClient::start(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        // A relay that answers each set only when the test lets it.
        let (release, mut released) = mpsc::unbounded_channel::<()>();
        let relay_heard = Arc::clone(&heard);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            writer.write_all(Message::Hello { relay: "0.6.0".into() }.line().as_bytes()).await.unwrap();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                relay_heard.lock().unwrap().push(line);
                released.recv().await.unwrap();
                writer.write_all(Message::Ok.line().as_bytes()).await.unwrap();
            }
        });
        connected(&client).await;
        let started = {
            let client = client.clone();
            tokio::spawn(async move { client.set_running(&[running(1000, "0a1b2c3d4e5f")], &[]).await })
        };
        heard_at_least(&heard, 1).await;
        // It stopped again before the relay answered: the relay may still
        // take the first set, so its CID stays held.
        let stopped = {
            let client = client.clone();
            tokio::spawn(async move { client.set_running(&[], &[]).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(client.held_cids(), [1000].into());
        release.send(()).unwrap();
        started.await.unwrap().unwrap();
        assert_eq!(client.held_cids(), [1000].into(), "taken by the relay");
        heard_at_least(&heard, 2).await;
        release.send(()).unwrap();
        stopped.await.unwrap().unwrap();
        assert_eq!(client.held_cids(), BTreeSet::new(), "the relay took the empty set");
        let heard = heard.lock().unwrap();
        assert!(heard[0].contains("\"cid\":1000") && !heard[1].contains("\"cid\""), "{heard:?}");
    }

    #[tokio::test]
    async fn sets_asked_for_at_once_reach_the_relay_in_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let client = RelayClient::start(&socket);
        let heard = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(relay(UnixListener::bind(&socket).unwrap(), Arc::clone(&heard), 1));
        connected(&client).await;
        let callers: Vec<_> = (0..20_u32)
            .map(|i| {
                let client = client.clone();
                tokio::spawn(async move {
                    client.set_running(&[running(1000 + i, &format!("0a1b2c3d{i:04x}"))], &[]).await
                })
            })
            .collect();
        for caller in callers {
            caller.await.unwrap().unwrap();
        }
        // The relay's last set is the one wanted last, and nothing is held
        // but it.
        let (wanted, _) = client.state().wanted.clone().unwrap();
        let last = heard.lock().unwrap().last().cloned().unwrap();
        assert!(last.contains(&format!("\"cid\":{}", wanted[0].cid)), "{last} {wanted:?}");
        assert_eq!(client.held_cids(), [wanted[0].cid].into());
        assert!(client.state().pending.is_empty());
    }

    #[tokio::test]
    async fn a_line_longer_than_a_mib_ends_the_connection_and_the_set_is_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let client = RelayClient::start(&socket);
        assert_eq!(client.set_running(&[running(1000, "0a1b2c3d4e5f")], &[]).await, Err(RelayError::Absent));
        let listener = UnixListener::bind(&socket).unwrap();
        let (dropped, was_dropped) = oneshot::channel();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let relay_heard = Arc::clone(&heard);
        tokio::spawn(async move {
            // Its first connection says a line without end.
            let (stream, _) = listener.accept().await.unwrap();
            let (mut reader, mut writer) = stream.into_split();
            writer.write_all(Message::Hello { relay: "0.6.0".into() }.line().as_bytes()).await.unwrap();
            let _ = writer.write_all(&vec![b'x'; MAX_LINE + 1]).await;
            let mut ignored = Vec::new();
            let _ = reader.read_to_end(&mut ignored).await;
            let _ = dropped.send(());
            // The next one hears the set again.
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            writer.write_all(Message::Hello { relay: "0.6.0".into() }.line().as_bytes()).await.unwrap();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                relay_heard.lock().unwrap().push(line);
                writer.write_all(Message::Ok.line().as_bytes()).await.unwrap();
            }
        });
        tokio::time::timeout(Duration::from_secs(10), was_dropped).await.unwrap().unwrap();
        heard_at_least(&heard, 1).await;
        assert!(heard.lock().unwrap()[0].contains("\"cid\":1000"));
        connected(&client).await;
    }

    fn gateway_key(kind: KeyKind, secret: &str) -> GatewayKey {
        GatewayKey { kind, secret: KeySecret::new(secret).unwrap() }
    }

    /// The keys reach the relay with the set, and again after a reconnect;
    /// each only for its provider, a token for Anthropic only.
    #[tokio::test]
    async fn the_keys_go_with_the_set_and_again_after_a_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let client = RelayClient::start(&socket);
        let heard = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(relay(UnixListener::bind(&socket).unwrap(), Arc::clone(&heard), 2));
        connected(&client).await;
        let set = [
            RunningSandbox {
                cid: 1000,
                id: "0a1b2c3d4e5f".into(),
                anthropic: Some(gateway_key(KeyKind::ClaudeToken, "sk-ant-oat01-SECRET")),
                openai: Some(gateway_key(KeyKind::OpenaiApiKey, "sk-proj-SECRET")),
                open: vec![
                    zendiloos_sandboxes::domain::Opening::parse("192.168.1.20").unwrap(),
                    zendiloos_sandboxes::domain::Opening::parse("10.20.30.79:5432").unwrap(),
                ],
            },
            RunningSandbox {
                cid: 1001,
                id: "0a1b2c3d4e60".into(),
                // Of another provider: never sent.
                anthropic: Some(gateway_key(KeyKind::OpenaiApiKey, "sk-proj-ELSEWHERE")),
                openai: None,
                open: Vec::new(),
            },
        ];
        client.set_running(&set, &[22, 443]).await.unwrap();
        let line = heard.lock().unwrap().last().cloned().unwrap();
        let Request::SetSandboxes { sandboxes, host_services } = Request::parse(line.as_bytes()).unwrap();
        // What is opened, and the NAS's services, go with it.
        let open: Vec<String> = sandboxes[0].open.iter().map(ToString::to_string).collect();
        assert_eq!(open, ["192.168.1.20", "10.20.30.79:5432"]);
        assert!(sandboxes[1].open.is_empty());
        assert_eq!(host_services, [22, 443]);
        let anthropic = sandboxes[0].keys.anthropic.as_ref().unwrap();
        assert_eq!(
            (anthropic.kind, anthropic.secret.expose()),
            (control::KeyKind::Token, "sk-ant-oat01-SECRET")
        );
        let openai = sandboxes[0].keys.openai.as_ref().unwrap();
        assert_eq!((openai.kind, openai.secret.expose()), (control::KeyKind::ApiKey, "sk-proj-SECRET"));
        assert_eq!(sandboxes[1].keys, Keys::default());
        assert!(!line.contains("ELSEWHERE"), "{line}");
        // The relay's first connection ends on a set naming CID 99; the
        // next one hears the set wanted last, keys and all.
        let ending = [running(99, "0a1b2c3d4e62")];
        let _ = client.set_running(&ending, &[]).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        client.set_running(&set, &[22, 443]).await.ok();
        heard_at_least(&heard, 3).await;
        connected(&client).await;
        for _ in 0..300 {
            if heard.lock().unwrap().iter().filter(|line| line.contains("sk-proj-SECRET")).count() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(heard.lock().unwrap().iter().filter(|line| line.contains("sk-proj-SECRET")).count() >= 2);
        let again = heard.lock().unwrap().last().cloned().unwrap();
        assert!(again.contains(r#""open":["192.168.1.20","10.20.30.79:5432"]"#), "{again}");
        assert!(again.contains(r#""host_services":[22,443]"#), "{again}");
        // Nothing of a key in what the client shows of its state.
        let shown = format!("{:?}", client.state().wanted);
        assert!(!shown.contains("SECRET"), "{shown}");
    }

    #[tokio::test]
    async fn lines_are_read_whole_across_reads_and_cut_at_a_mib() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut lines = Lines::new(ours);
        theirs.write_all(b"{\"v\":1,").await.unwrap();
        // Cut off in a select!, nothing of what was read is lost.
        assert!(tokio::time::timeout(Duration::from_millis(20), lines.next()).await.is_err());
        let writing = tokio::spawn(async move {
            theirs.write_all(b"\"type\":\"ok\"}\r\n").await.unwrap();
            let mut exactly = vec![b'y'; MAX_LINE];
            exactly.push(b'\n');
            theirs.write_all(&exactly).await.unwrap();
            let _ = theirs.write_all(&vec![b'z'; MAX_LINE + 1]).await;
            theirs
        });
        assert_eq!(lines.next().await.unwrap().unwrap(), b"{\"v\":1,\"type\":\"ok\"}");
        assert_eq!(lines.next().await.unwrap().unwrap().len(), MAX_LINE);
        assert!(lines.next().await.unwrap_err().contains("longer than"));
        drop(lines);
        drop(writing.await.unwrap());
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert_eq!(Lines::new(ours).next().await, Ok(None));
    }
}
