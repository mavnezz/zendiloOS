//! The sandboxes' terminals on zendiloosd's side (docs/architecture.md,
//! 4.18): QEMU's channel takes one client at a time, so zendiloosd keeps
//! one connection per running sandbox (its socket opened by the agent and
//! handed over), opened by one caller at a time (a second connection would
//! wait behind the first for good), and carries every window over it in the
//! guest tools' frames: `Open` with the window's size and tmux session, `Data` both
//! ways, `Resize`, `Close`. The guest says `Ready` first on every
//! connection; a second `Ready` means its tools started again, which ends
//! the windows.
//!
//! Reading and writing go apart, so a guest that reads slowly never keeps
//! another window's output from coming; a window that takes nothing while
//! more comes is closed, never the others.
//!
//! The guest also says where its agent stands (`Agent`, after `Ready` and
//! whenever it changes), which is kept here while it runs; `Install` asks
//! it for the agent's installer again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use zendiloos_agent_proto::{AgentTransport, Request, RequestId, Response, SandboxId};
use zendiloos_kernel::{PortError, RequestContext};
use zendiloos_sandbox_proto::terminal::{self, Decoder, Frame, MAX_PAYLOAD, Size, valid_name};
use zendiloos_sandboxes::application::{SandboxTerminals, TerminalError, Window, WindowInput, WindowOutput};
use zendiloos_sandboxes::domain::{AgentState, AgentStatus};

const WHAT: &str = "a sandbox's terminal";
/// Frames waiting for the channel, and output waiting for a window.
const QUEUE: usize = 64;
/// How often a channel that is not there yet is tried while waiting.
const RETRY: Duration = Duration::from_millis(500);
/// Frames the guest may send in a row that belong to no open window: some
/// for a window just closed are on their way still, more is a guest that
/// only keeps zendiloosd busy.
const STRAY: u32 = 4096;
/// What a window waits for an already open connection to be ready.
const OPEN_WITHIN: Duration = Duration::from_secs(20);

/// One sandbox's connection.
struct Connection {
    frames: mpsc::Sender<Frame>,
    windows: Arc<Mutex<BTreeMap<u32, mpsc::Sender<WindowOutput>>>>,
    ready: watch::Receiver<bool>,
    /// Ended: gone, or forgotten.
    ended: watch::Sender<bool>,
    next: Mutex<u32>,
}

impl Connection {
    fn is_ended(&self) -> bool {
        *self.ended.borrow()
    }
}

/// [`SandboxTerminals`] through the agent's hand-over of the channel.
#[derive(Clone)]
pub struct TerminalHub {
    transport: Arc<dyn AgentTransport>,
    connections: Arc<Mutex<BTreeMap<String, Arc<Connection>>>>,
    /// Held by whoever opens a sandbox's connection, so two windows opened
    /// at once never make two.
    opening: Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Where each running sandbox's agent stands, as its guest said last.
    agents: Arc<Mutex<BTreeMap<String, AgentStatus>>>,
}

fn windows_of(
    connection: &Connection,
) -> std::sync::MutexGuard<'_, BTreeMap<u32, mpsc::Sender<WindowOutput>>> {
    connection.windows.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes every window of `windows`, saying why.
fn close_all(windows: &Mutex<BTreeMap<u32, mpsc::Sender<WindowOutput>>>, why: &str) {
    let all = std::mem::take(&mut *windows.lock().unwrap_or_else(PoisonError::into_inner));
    for window in all.into_values() {
        let _ = window.try_send(WindowOutput::Closed(why.to_owned()));
    }
}

impl TerminalHub {
    pub fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self { transport, connections: Arc::default(), opening: Arc::default(), agents: Arc::default() }
    }

    fn agents(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, AgentStatus>> {
        self.agents.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn connections(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Connection>>> {
        self.connections.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sandbox's connection while it has one that has not ended.
    fn open_connection(&self, id: &str) -> Option<Arc<Connection>> {
        self.connections().get(id).filter(|connection| !connection.is_ended()).map(Arc::clone)
    }

    /// The sandbox's connection, opened if there is none (or it ended): by
    /// one caller at a time, the others then take the one it opened.
    async fn connection(&self, id: &str) -> Result<Arc<Connection>, TerminalError> {
        if let Some(connection) = self.open_connection(id) {
            return Ok(connection);
        }
        let gate = Arc::clone(
            self.opening.lock().unwrap_or_else(PoisonError::into_inner).entry(id.to_owned()).or_default(),
        );
        let _opening = gate.lock().await;
        if let Some(connection) = self.open_connection(id) {
            return Ok(connection);
        }
        let sandbox = SandboxId::parse(id).map_err(|_| TerminalError::Refused("not a sandbox".into()))?;
        let request_id =
            RequestContext::default().request_id.as_deref().and_then(|id| RequestId::parse(id).ok());
        let answer = self
            .transport
            .call_with_file(Request::OpenSandboxTerminal { id: sandbox }, request_id)
            .await
            .map_err(|e| PortError::new(WHAT, e))?;
        let socket = match answer {
            (Response::SandboxTerminal {}, Some(socket)) => socket,
            (Response::Error { message, .. }, _) => {
                return Err(TerminalError::Refused(message.trim_start_matches("refused: ").to_owned()));
            }
            (other, _) => return Err(PortError::new(WHAT, format!("unexpected answer: {other:?}")).into()),
        };
        let socket = std::os::unix::net::UnixStream::from(socket);
        socket.set_nonblocking(true).map_err(|e| PortError::new(WHAT, e))?;
        let socket = tokio::net::UnixStream::from_std(socket).map_err(|e| PortError::new(WHAT, e))?;
        let connection = self.serve(id, socket);
        self.connections().insert(id.to_owned(), Arc::clone(&connection));
        Ok(connection)
    }

    /// Reads and writes the channel in tasks of their own.
    fn serve(&self, id: &str, socket: tokio::net::UnixStream) -> Arc<Connection> {
        let (frames, mut to_write) = mpsc::channel::<Frame>(QUEUE);
        let (set_ready, ready) = watch::channel(false);
        let (ended, mut end) = watch::channel(false);
        let windows: Arc<Mutex<BTreeMap<u32, mpsc::Sender<WindowOutput>>>> = Arc::default();
        let connection = Arc::new(Connection {
            frames: frames.clone(),
            windows: Arc::clone(&windows),
            ready,
            ended,
            next: Mutex::new(0),
        });
        let (mut reader, mut writer) = socket.into_split();
        let mut ending = end.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    frame = to_write.recv() => {
                        let Some(frame) = frame else { break };
                        let Ok(bytes) = frame.encode() else { continue };
                        if writer.write_all(&bytes).await.is_err() {
                            break;
                        }
                    }
                    _ = ending.changed() => break,
                }
            }
        });
        let (hub, sandbox, held) = (self.clone(), id.to_owned(), Arc::downgrade(&connection));
        tokio::spawn(async move {
            let mut decoder = Decoder::new();
            let mut buffer = vec![0_u8; 64 * 1024];
            let mut stray = 0_u32;
            let why = 'read: loop {
                let read = tokio::select! {
                    read = reader.read(&mut buffer) => read,
                    _ = end.changed() => break 'read "the sandbox stopped",
                };
                let count = match read {
                    Ok(0) | Err(_) => break 'read "the sandbox stopped",
                    Ok(count) => count,
                };
                decoder.push(&buffer[..count]);
                if stray > STRAY {
                    tracing::warn!(sandbox, "sandboxes: the terminal writes to windows nobody opened");
                    break 'read "the sandbox's terminal said something odd";
                }
                loop {
                    match decoder.next_frame() {
                        Ok(Some(Frame::Ready { .. })) => {
                            if *set_ready.borrow() {
                                close_all(&windows, "the sandbox's guest tools started again");
                            }
                            set_ready.send_replace(true);
                        }
                        Ok(Some(Frame::Data { session, bytes })) => {
                            let window =
                                windows.lock().unwrap_or_else(PoisonError::into_inner).get(&session).cloned();
                            stray = if window.is_some() { 0 } else { stray.saturating_add(1) };
                            if let Some(window) = window
                                && window.try_send(WindowOutput::Data(bytes)).is_err()
                            {
                                // A window that takes nothing: it goes, the
                                // others go on.
                                windows.lock().unwrap_or_else(PoisonError::into_inner).remove(&session);
                                let _ =
                                    window.try_send(WindowOutput::Closed("the window fell behind".into()));
                                let _ = frames.try_send(Frame::Close { session, reason: String::new() });
                            }
                        }
                        Ok(Some(Frame::Close { session, reason })) => {
                            let window =
                                windows.lock().unwrap_or_else(PoisonError::into_inner).remove(&session);
                            match window {
                                Some(window) => {
                                    let _ = window.try_send(WindowOutput::Closed(reason));
                                }
                                None => stray = stray.saturating_add(1),
                            }
                        }
                        Ok(Some(Frame::Agent { state, detail })) => {
                            let state = match state {
                                terminal::AgentState::Installing => AgentState::Installing,
                                terminal::AgentState::Updating => AgentState::Updating,
                                terminal::AgentState::Installed => AgentState::Installed,
                                terminal::AgentState::Failed => AgentState::Failed,
                            };
                            // The guest's words, cleaned before anything shows them.
                            hub.agents().insert(sandbox.clone(), AgentStatus::reported(state, &detail));
                        }
                        // Only the host opens, resizes and asks for the installer.
                        Ok(Some(Frame::Open { .. } | Frame::Resize { .. } | Frame::Install)) => {}
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(%error, sandbox, "sandboxes: the terminal's channel cannot be read");
                            break 'read "the sandbox's terminal said something odd";
                        }
                    }
                }
            };
            close_all(&windows, why);
            // This connection is gone; a newer one stays.
            let mut connections = hub.connections();
            if let Some(connection) = held.upgrade() {
                connection.ended.send_replace(true);
                if connections.get(&sandbox).is_some_and(|kept| Arc::ptr_eq(kept, &connection)) {
                    connections.remove(&sandbox);
                }
            }
        });
        connection
    }

    async fn ready(connection: &Connection, within: Duration) -> bool {
        let mut ready = connection.ready.clone();
        tokio::time::timeout(within, ready.wait_for(|ready| *ready)).await.is_ok_and(|waited| waited.is_ok())
    }
}

#[async_trait]
impl SandboxTerminals for TerminalHub {
    async fn wait_ready(&self, id: &str, within: Duration) -> Result<(), TerminalError> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            match self.connection(id).await {
                Ok(connection) => {
                    if Self::ready(&connection, left).await {
                        return Ok(());
                    }
                    if !connection.is_ended() {
                        return Err(TerminalError::NotReady);
                    }
                }
                // QEMU has not made its socket yet.
                Err(TerminalError::Refused(_)) if !left.is_zero() => {}
                Err(error) => return Err(error),
            }
            if left.is_zero() {
                return Err(TerminalError::NotReady);
            }
            tokio::time::sleep(RETRY.min(left)).await;
        }
    }

    async fn open_window(
        &self,
        id: &str,
        columns: u16,
        rows: u16,
        session: &str,
    ) -> Result<Window, TerminalError> {
        if !valid_name(session) {
            return Err(TerminalError::Refused("not a tmux session's name".into()));
        }
        let size =
            Size::new(columns.max(1), rows.max(1)).map_err(|e| TerminalError::Refused(e.to_string()))?;
        let connection = self.connection(id).await?;
        if !Self::ready(&connection, OPEN_WITHIN).await {
            return Err(TerminalError::NotReady);
        }
        let number = {
            let mut next = connection.next.lock().unwrap_or_else(PoisonError::into_inner);
            *next = next.wrapping_add(1).max(1);
            *next
        };
        let (output, from_window) = mpsc::channel(QUEUE);
        windows_of(&connection).insert(number, output);
        let opened = Frame::Open { session: number, size, name: session.to_owned() };
        if connection.frames.send(opened).await.is_err() {
            windows_of(&connection).remove(&number);
            return Err(TerminalError::Refused("the sandbox stopped".into()));
        }
        let (input, mut typed) = mpsc::channel::<WindowInput>(QUEUE);
        let (frames, windows) = (connection.frames.clone(), Arc::clone(&connection.windows));
        tokio::spawn(async move {
            while let Some(input) = typed.recv().await {
                let sent = match input {
                    WindowInput::Data(bytes) => {
                        let mut sent = true;
                        for piece in bytes.chunks(MAX_PAYLOAD) {
                            let frame = Frame::Data { session: number, bytes: piece.to_vec() };
                            sent &= frames.send(frame).await.is_ok();
                        }
                        sent
                    }
                    WindowInput::Resize { columns, rows } => match Size::new(columns.max(1), rows.max(1)) {
                        Ok(size) => frames.send(Frame::Resize { session: number, size }).await.is_ok(),
                        Err(_) => true,
                    },
                };
                if !sent {
                    break;
                }
            }
            // The window was closed: its tmux client goes, its session stays.
            if windows.lock().unwrap_or_else(PoisonError::into_inner).remove(&number).is_some() {
                let _ = frames.send(Frame::Close { session: number, reason: String::new() }).await;
            }
        });
        Ok(Window { output: from_window, input })
    }

    fn forget(&self, id: &str) {
        // Its gate goes where nobody opens meanwhile.
        let mut opening = self.opening.lock().unwrap_or_else(PoisonError::into_inner);
        if opening.get(id).is_some_and(|gate| Arc::strong_count(gate) == 1) {
            opening.remove(id);
        }
        drop(opening);
        self.agents().remove(id);
        if let Some(connection) = self.connections().remove(id) {
            connection.ended.send_replace(true);
            close_all(&connection.windows, "the sandbox stopped");
        }
    }

    fn agent(&self, id: &str) -> Option<AgentStatus> {
        self.agents().get(id).cloned()
    }

    async fn install_agent(&self, id: &str) -> Result<(), TerminalError> {
        let connection = self.connection(id).await?;
        if !Self::ready(&connection, OPEN_WITHIN).await {
            return Err(TerminalError::NotReady);
        }
        connection
            .frames
            .send(Frame::Install)
            .await
            .map_err(|_| TerminalError::Refused("the sandbox stopped".into()))
    }

    async fn follow(&self, id: &str) {
        if let Err(error) = self.connection(id).await {
            tracing::debug!(%error, sandbox = id, "sandboxes: the terminal's channel is not there yet");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use zendiloos_agent_proto::{ErrorCode, TransportError};

    use super::*;

    /// An agent that hands over one end of a socket pair per open, the
    /// other end to the test, as a guest's channel.
    #[derive(Default)]
    struct Channels {
        guests: Mutex<Vec<tokio::net::UnixStream>>,
        missing: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl AgentTransport for Channels {
        async fn call(&self, _: Request, _: Option<RequestId>) -> Result<Response, TransportError> {
            unreachable!("the terminal is opened with its file")
        }

        async fn call_with_file(
            &self,
            _: Request,
            _: Option<RequestId>,
        ) -> Result<(Response, Option<OwnedFd>), TransportError> {
            if self.missing.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                self.missing.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                let message = "refused: the sandbox is not running".to_owned();
                return Ok((Response::Error { code: ErrorCode::Forbidden, message }, None));
            }
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            theirs.set_nonblocking(true).unwrap();
            self.guests.lock().unwrap().push(tokio::net::UnixStream::from_std(theirs).unwrap());
            Ok((Response::SandboxTerminal {}, Some(OwnedFd::from(ours))))
        }
    }

    const ID: &str = "0a1b2c3d4e5f";

    async fn connected_guest(channels: &Channels) -> tokio::net::UnixStream {
        for _ in 0..500 {
            if let Some(guest) = channels.guests.lock().unwrap().pop() {
                return guest;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never connected");
    }

    async fn read_frame(guest: &mut tokio::net::UnixStream, decoder: &mut Decoder) -> Frame {
        loop {
            if let Some(frame) = decoder.next_frame().unwrap() {
                return frame;
            }
            let mut buffer = [0_u8; 4096];
            let count = guest.read(&mut buffer).await.unwrap();
            assert!(count > 0, "the channel closed");
            decoder.push(&buffer[..count]);
        }
    }

    async fn ready(guest: &mut tokio::net::UnixStream) {
        let frame = Frame::Ready { version: 1, tools: "0.6.0".into() };
        guest.write_all(&frame.encode().unwrap()).await.unwrap();
    }

    #[tokio::test]
    async fn a_start_waits_for_ready_and_windows_share_one_connection() {
        let channels = Arc::new(Channels::default());
        // QEMU makes its socket a moment after the domain starts.
        channels.missing.store(2, std::sync::atomic::Ordering::SeqCst);
        let hub = TerminalHub::new(channels.clone());
        let waiting = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.wait_ready(ID, Duration::from_secs(10)).await })
        };
        let mut guest = connected_guest(&channels).await;
        ready(&mut guest).await;
        waiting.await.unwrap().unwrap();

        let first = hub.open_window(ID, 120, 40, "main").await.unwrap();
        let mut second = hub.open_window(ID, 80, 24, "main").await.unwrap();
        let mut decoder = Decoder::new();
        let Frame::Open { session: one, size, name } = read_frame(&mut guest, &mut decoder).await else {
            panic!()
        };
        assert_eq!((size.columns(), size.rows(), name.as_str()), (120, 40, "main"));
        let Frame::Open { session: two, .. } = read_frame(&mut guest, &mut decoder).await else { panic!() };
        assert_ne!(one, two);
        assert!(channels.guests.lock().unwrap().is_empty(), "one connection for both");

        first.input.send(WindowInput::Data(b"ls\r".to_vec())).await.unwrap();
        assert_eq!(
            read_frame(&mut guest, &mut decoder).await,
            Frame::Data { session: one, bytes: b"ls\r".to_vec() }
        );
        first.input.send(WindowInput::Resize { columns: 132, rows: 50 }).await.unwrap();
        let Frame::Resize { session, size } = read_frame(&mut guest, &mut decoder).await else { panic!() };
        assert_eq!((session, size.columns(), size.rows()), (one, 132, 50));
        // What the guest writes reaches its window alone.
        let data = Frame::Data { session: two, bytes: b"hello".to_vec() };
        guest.write_all(&data.encode().unwrap()).await.unwrap();
        assert_eq!(second.output.recv().await, Some(WindowOutput::Data(b"hello".to_vec())));
        // A window closed: its tmux client goes, the other stays.
        drop(first);
        assert_eq!(
            read_frame(&mut guest, &mut decoder).await,
            Frame::Close { session: one, reason: String::new() }
        );
        // The guest ends a window's program.
        let close = Frame::Close { session: two, reason: "exited".into() };
        guest.write_all(&close.encode().unwrap()).await.unwrap();
        assert_eq!(second.output.recv().await, Some(WindowOutput::Closed("exited".into())));
        assert!(hub.open_window(ID, 80, 24, "no spaces here").await.is_err());
    }

    #[tokio::test]
    async fn the_sandbox_stopping_closes_its_windows_and_a_new_start_connects_anew() {
        let channels = Arc::new(Channels::default());
        let hub = TerminalHub::new(channels.clone());
        let opening = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.open_window(ID, 80, 24, "main").await })
        };
        let mut guest = connected_guest(&channels).await;
        ready(&mut guest).await;
        let mut window = opening.await.unwrap().unwrap();
        drop(guest);
        assert_eq!(window.output.recv().await, Some(WindowOutput::Closed("the sandbox stopped".into())));
        // Started again: a fresh connection.
        let waiting = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.wait_ready(ID, Duration::from_secs(10)).await })
        };
        let mut guest = connected_guest(&channels).await;
        ready(&mut guest).await;
        waiting.await.unwrap().unwrap();
        let mut window = hub.open_window(ID, 80, 24, "main").await.unwrap();
        hub.forget(ID);
        assert_eq!(window.output.recv().await, Some(WindowOutput::Closed("the sandbox stopped".into())));
    }

    #[tokio::test]
    async fn a_guest_that_never_says_ready_is_not_ready() {
        let channels = Arc::new(Channels::default());
        let hub = TerminalHub::new(channels.clone());
        assert!(matches!(hub.wait_ready(ID, Duration::from_millis(200)).await, Err(TerminalError::NotReady)));
        // Its tools starting again end the windows.
        let mut guest = connected_guest(&channels).await;
        ready(&mut guest).await;
        let mut window = hub.open_window(ID, 80, 24, "main").await.unwrap();
        ready(&mut guest).await;
        assert!(matches!(window.output.recv().await, Some(WindowOutput::Closed(_))));
        // A frame that cannot be read ends the connection.
        guest.write_all(&[9, 0, 0, 0, 0, 0, 0, 0, 0]).await.unwrap();
        for _ in 0..200 {
            if hub.connections().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the connection stayed");
    }

    /// A few frames for a window just closed are passed by; a guest that
    /// only sends such ones loses its connection.
    #[tokio::test]
    async fn a_guest_that_floods_windows_nobody_opened_is_cut_off() {
        let channels = Arc::new(Channels::default());
        let hub = TerminalHub::new(channels.clone());
        let opening = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.open_window(ID, 80, 24, "main").await })
        };
        let mut guest = connected_guest(&channels).await;
        ready(&mut guest).await;
        let mut window = opening.await.unwrap().unwrap();
        let stray = Frame::Data { session: 999, bytes: b"x".to_vec() }.encode().unwrap();
        guest.write_all(&stray.repeat(100)).await.unwrap();
        let mine = Frame::Data { session: 1, bytes: b"hello".to_vec() };
        guest.write_all(&mine.encode().unwrap()).await.unwrap();
        assert_eq!(window.output.recv().await, Some(WindowOutput::Data(b"hello".to_vec())));
        // Written until the other end hangs up.
        let flood = stray.repeat(1000);
        for _ in 0..20 {
            if guest.write_all(&flood).await.is_err() {
                break;
            }
        }
        let closed = tokio::time::timeout(Duration::from_secs(10), window.output.recv()).await.unwrap();
        assert_eq!(closed, Some(WindowOutput::Closed("the sandbox's terminal said something odd".into())));
    }

    /// Where the agent stands is kept from what the guest says, the
    /// installer asked for goes to it, and a stop forgets both.
    #[tokio::test]
    async fn the_guest_says_where_its_agent_stands_and_is_asked_for_its_installer() {
        let channels = Arc::new(Channels::default());
        let hub = TerminalHub::new(channels.clone());
        let following = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.follow(ID).await })
        };
        let mut guest = connected_guest(&channels).await;
        following.await.unwrap();
        assert_eq!(hub.agent(ID), None);
        ready(&mut guest).await;
        let said = Frame::Agent { state: terminal::AgentState::Failed, detail: "curl: (6) no host".into() };
        guest.write_all(&said.encode().unwrap()).await.unwrap();
        for _ in 0..200 {
            if hub.agent(ID).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            hub.agent(ID),
            Some(AgentStatus { state: AgentState::Failed, detail: "curl: (6) no host".into() })
        );
        hub.install_agent(ID).await.unwrap();
        let mut decoder = Decoder::new();
        assert_eq!(read_frame(&mut guest, &mut decoder).await, Frame::Install);
        // Followed again: the one connection stays.
        hub.follow(ID).await;
        assert!(channels.guests.lock().unwrap().is_empty());
        // What the guest says is cleaned here: it may try to look like
        // something else on the page.
        let installed = Frame::Agent {
            state: terminal::AgentState::Installed,
            detail: "2.1.400\u{202E}\n\u{1b}[1m ok".into(),
        };
        guest.write_all(&installed.encode().unwrap()).await.unwrap();
        for _ in 0..200 {
            if hub.agent(ID).is_some_and(|status| status.state == AgentState::Installed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(hub.agent(ID).unwrap().detail, "2.1.400 [1m ok");
        hub.forget(ID);
        assert_eq!(hub.agent(ID), None);
    }

    /// An agent that connects to a channel as QEMU has it: a listening
    /// socket whose guest serves one client at a time; the hand-over takes
    /// a moment, as the agent's does.
    struct OneClientAtATime {
        socket: std::path::PathBuf,
        opened: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl AgentTransport for OneClientAtATime {
        async fn call(&self, _: Request, _: Option<RequestId>) -> Result<Response, TransportError> {
            unreachable!("the terminal is opened with its file")
        }

        async fn call_with_file(
            &self,
            _: Request,
            _: Option<RequestId>,
        ) -> Result<(Response, Option<OwnedFd>), TransportError> {
            self.opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            let stream = std::os::unix::net::UnixStream::connect(&self.socket).unwrap();
            Ok((Response::SandboxTerminal {}, Some(OwnedFd::from(stream))))
        }
    }

    #[tokio::test]
    async fn two_windows_opened_at_once_share_the_one_connection_the_channel_takes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("term.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let named = Arc::new(Mutex::new(Vec::new()));
        let (guest_served, guest_named) = (Arc::clone(&served), Arc::clone(&named));
        // The guest: one client at a time, Ready first, the windows it is
        // asked to open; the next client only once this one went.
        tokio::spawn(async move {
            loop {
                let (mut guest, _) = listener.accept().await.unwrap();
                guest_served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ready(&mut guest).await;
                let mut decoder = Decoder::new();
                let mut buffer = [0_u8; 4096];
                loop {
                    while let Ok(Some(frame)) = decoder.next_frame() {
                        if let Frame::Open { name, .. } = frame {
                            guest_named.lock().unwrap().push(name);
                        }
                    }
                    match guest.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(count) => decoder.push(&buffer[..count]),
                    }
                }
            }
        });
        let agent = Arc::new(OneClientAtATime { socket, opened: 0.into() });
        let hub = TerminalHub::new(agent.clone());
        let (one, two) = tokio::join!(hub.open_window(ID, 80, 24, "one"), hub.open_window(ID, 80, 24, "two"));
        let (_one, _two) = (one.unwrap(), two.unwrap());
        for _ in 0..200 {
            if named.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut names = named.lock().unwrap().clone();
        names.sort();
        assert_eq!(names, ["one", "two"]);
        assert_eq!(agent.opened.load(std::sync::atomic::Ordering::SeqCst), 1, "one hand-over");
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1, "one client");
        // Stopped: its gate goes with it.
        hub.forget(ID);
        assert!(hub.opening.lock().unwrap().is_empty());
    }
}
