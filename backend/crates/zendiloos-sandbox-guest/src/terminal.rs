//! The terminal: the virtio-serial port `org.zendiloos.terminal`, whose
//! other end is a Unix socket on the host that only root opens and hands to
//! zendiloosd. A port is no tty, so each window gets a pseudo terminal here,
//! with `tmux new-session -A` run as the agent's account on it: closing the
//! window ends the tmux client only, and the next window finds the session
//! as it was. QEMU's channel takes one host connection at a time, so that
//! connection carries every window ([`zendiloos_sandbox_proto::terminal`]).
//!
//! The port says nothing when the host connects: while nobody is connected
//! it reports `POLLHUP`, so it is looked at every 100 ms until it stops.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::{Mode, OFlags};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::mpsc;
use zendiloos_exec::{OnTerminal, Program, Surroundings};
use zendiloos_sandbox_proto::PACKAGE_VERSION;
use zendiloos_sandbox_proto::terminal::{Decoder, Frame, MAX_TEXT, Size, VERSION};

/// The port in the guest.
pub const PORT: &str = "/dev/virtio-ports/org.zendiloos.terminal";
/// Windows open at once on one connection.
pub const MAX_WINDOWS: usize = 16;
/// How much is read at once, from the port or a window's terminal.
const CHUNK: usize = 16 * 1024;
/// How often the port is looked at while nobody is connected.
const POLL: Duration = Duration::from_millis(100);

/// Starts a window's program on a terminal of its own.
pub trait Spawner: Send + Sync + 'static {
    fn spawn(&self, name: &str, size: Size) -> impl Future<Output = io::Result<OnTerminal>> + Send;
}

/// `runuser -l <account> -c 'tmux new-session -A -s <name>'`: a login of
/// the account (its environment, `/etc/environment` included) attached to
/// the tmux session of that name, made if there is none.
#[derive(Debug, Clone)]
pub struct Tmux {
    setsid: Program,
    runuser: Program,
    account: String,
}

impl Tmux {
    pub fn new(account: &str) -> anyhow::Result<Self> {
        Ok(Self {
            setsid: crate::program("setsid")?,
            runuser: crate::program("runuser")?,
            account: account.to_owned(),
        })
    }
}

impl Spawner for Tmux {
    async fn spawn(&self, name: &str, size: Size) -> io::Result<OnTerminal> {
        // The protocol lets a name be letters, digits, `-` and `_` only, so
        // it is safe in the command line runuser hands to the shell.
        let command = format!("tmux new-session -A -s {name}");
        let surroundings = Surroundings {
            variables: vec![("TERM".to_owned(), "xterm-256color".to_owned())],
            directory: None,
        };
        let args = ["-l", self.account.as_str(), "-c", command.as_str()];
        zendiloos_exec::start_on_terminal(
            &self.setsid,
            &self.runuser,
            args,
            &surroundings,
            size.columns(),
            size.rows(),
        )
        .await
        .map_err(io::Error::other)
    }
}

/// Serves the port at `path` for good: waits for it to appear, then for
/// each host connection in turn.
pub async fn serve_port<S: Spawner>(path: &Path, spawner: Arc<S>) -> io::Result<()> {
    let port = open_port(path).await?;
    serve_device(port, spawner).await
}

/// The port, once it is there.
async fn open_port(path: &Path) -> io::Result<OwnedFd> {
    while !path.exists() {
        tokio::time::sleep(POLL).await;
    }
    Ok(rustix::fs::open(
        path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    )?)
}

/// Each host connection on `port` in turn.
async fn serve_device<S: Spawner>(port: OwnedFd, spawner: Arc<S>) -> io::Result<()> {
    loop {
        wait_for_host(&port).await?;
        tracing::info!("terminal: the host connected");
        let read = pipe::Receiver::from_owned_fd_unchecked(port.try_clone()?)?;
        let write = pipe::Sender::from_owned_fd_unchecked(port.try_clone()?)?;
        serve_connection(read, write, Arc::clone(&spawner)).await;
        tracing::info!("terminal: the host left");
    }
}

async fn wait_for_host(port: &OwnedFd) -> io::Result<()> {
    loop {
        let mut fds = [PollFd::new(port, PollFlags::IN)];
        rustix::event::poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 0 }))?;
        if !fds[0].revents().contains(PollFlags::HUP) {
            return Ok(());
        }
        tokio::time::sleep(POLL).await;
    }
}

/// What the host sends a window.
enum Input {
    Data(Vec<u8>),
    Resize(Size),
}

/// A window open on this connection, and which one it is (the host may
/// use its session number again after closing it).
struct Window {
    input: mpsc::Sender<Input>,
    serial: u64,
}

/// One host connection: `Ready` first, then the windows the host opens,
/// until it goes. Its windows close with it; their tmux sessions stay.
pub async fn serve_connection<R, W, S>(mut reader: R, writer: W, spawner: Arc<S>)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    S: Spawner,
{
    let (out, frames) = mpsc::channel::<Frame>(64);
    let writing = tokio::spawn(write_frames(writer, frames));
    let _ = out.send(Frame::Ready { version: VERSION, tools: PACKAGE_VERSION.to_owned() }).await;
    let (ended, mut endings) = mpsc::channel::<(u32, u64)>(MAX_WINDOWS);
    let mut windows: HashMap<u32, Window> = HashMap::new();
    let mut serials = 0u64;
    let mut decoder = Decoder::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        tokio::select! {
            read = reader.read(&mut buffer) => {
                let read = match read {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                decoder.push(&buffer[..read]);
                loop {
                    let frame = match decoder.next_frame() {
                        Ok(Some(frame)) => frame,
                        Ok(None) => break,
                        Err(error) => {
                            // Where the next frame starts is unknown: the
                            // windows close, the rest is read and dropped
                            // until the host goes.
                            tracing::warn!(%error, "terminal: the host's frames cannot be read");
                            windows.clear();
                            while matches!(reader.read(&mut buffer).await, Ok(read) if read > 0) {}
                            writing.abort();
                            return;
                        }
                    };
                    match frame {
                        Frame::Open { session, size, name } => {
                            let refused = if windows.contains_key(&session) {
                                Some("a window of that number is open")
                            } else if windows.len() >= MAX_WINDOWS {
                                Some("too many windows")
                            } else {
                                None
                            };
                            if let Some(reason) = refused {
                                let _ = out.send(Frame::Close { session, reason: reason.to_owned() }).await;
                                continue;
                            }
                            serials += 1;
                            let (input, inputs) = mpsc::channel(64);
                            windows.insert(session, Window { input, serial: serials });
                            let opened = (Arc::clone(&spawner), out.clone(), ended.clone());
                            tokio::spawn(window(opened, session, serials, size, name, inputs));
                        }
                        Frame::Data { session, bytes } => match windows.get(&session) {
                            Some(window) => {
                                let _ = window.input.send(Input::Data(bytes)).await;
                            }
                            None => {
                                let reason = "no such window".to_owned();
                                let _ = out.send(Frame::Close { session, reason }).await;
                            }
                        },
                        Frame::Resize { session, size } => {
                            if let Some(window) = windows.get(&session) {
                                let _ = window.input.send(Input::Resize(size)).await;
                            }
                        }
                        // Its input closing closes it.
                        Frame::Close { session, .. } => {
                            windows.remove(&session);
                        }
                        // Said by the guest only.
                        Frame::Ready { .. } => {}
                    }
                }
            }
            Some((session, serial)) = endings.recv() => {
                if windows.get(&session).is_some_and(|window| window.serial == serial) {
                    windows.remove(&session);
                }
            }
        }
    }
    // The host is gone: what it had not read yet goes nowhere, and a
    // writer still waiting would write into the next connection.
    writing.abort();
}

async fn write_frames<W: AsyncWrite + Unpin>(mut writer: W, mut frames: mpsc::Receiver<Frame>) {
    while let Some(frame) = frames.recv().await {
        let Ok(bytes) = frame.encode() else { continue };
        if writer.write_all(&bytes).await.is_err() {
            return;
        }
    }
}

type Opened<S> = (Arc<S>, mpsc::Sender<Frame>, mpsc::Sender<(u32, u64)>);

/// A window: its program started, carried until the host closes it or the
/// program ends, which the host is told.
async fn window<S: Spawner>(
    (spawner, out, ended): Opened<S>,
    session: u32,
    serial: u64,
    size: Size,
    name: String,
    inputs: mpsc::Receiver<Input>,
) {
    let reason = match spawner.spawn(&name, size).await {
        Ok(terminal) => carry(terminal, session, inputs, &out).await.err(),
        Err(error) => Some(format!("cannot start: {error}")),
    };
    if let Some(mut reason) = reason {
        reason.truncate(reason.floor_char_boundary(MAX_TEXT));
        let _ = out.send(Frame::Close { session, reason }).await;
    }
    let _ = ended.send((session, serial)).await;
}

/// Carries a window both ways; `Ok` when the host closed it, the reason
/// when the program ended.
async fn carry(
    terminal: OnTerminal,
    session: u32,
    mut inputs: mpsc::Receiver<Input>,
    out: &mpsc::Sender<Frame>,
) -> Result<(), String> {
    let OnTerminal { master, mut child } = terminal;
    let opened = (|| {
        let sizing = master.try_clone()?;
        let reader = pipe::Receiver::from_owned_fd_unchecked(master.try_clone()?)?;
        let writer = pipe::Sender::from_owned_fd_unchecked(master)?;
        Ok::<_, io::Error>((sizing, reader, writer))
    })();
    let (sizing, mut reader, mut writer) = opened.map_err(|error| format!("its terminal: {error}"))?;
    // Reading and writing apart, so a program that does not read what is
    // typed never keeps its output from being read.
    let output = async {
        let mut buffer = vec![0u8; CHUNK];
        loop {
            // EIO once the program ended and the terminal's other side is
            // gone.
            let read = match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            if out.send(Frame::Data { session, bytes: buffer[..read].to_vec() }).await.is_err() {
                return;
            }
        }
    };
    let input = async {
        while let Some(input) = inputs.recv().await {
            match input {
                Input::Data(bytes) => {
                    if writer.write_all(&bytes).await.is_err() {
                        return false;
                    }
                }
                Input::Resize(size) => {
                    let size = rustix::termios::Winsize {
                        ws_row: size.rows(),
                        ws_col: size.columns(),
                        ws_xpixel: 0,
                        ws_ypixel: 0,
                    };
                    // The program learns of it by SIGWINCH.
                    let _ = rustix::termios::tcsetwinsize(&sizing, size);
                }
            }
        }
        true
    };
    let closed_by_host = tokio::select! {
        () = output => false,
        closed = input => closed,
    };
    // Closing the terminal hangs it up: the tmux client detaches, the
    // session goes on. A program that ignores the hang-up is killed.
    drop((reader, writer, sizing));
    if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    if closed_by_host { Ok(()) } else { Err("the program ended".to_owned()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_port_is_opened_once_it_appears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("port");
        let appearing = {
            let path = path.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                rustix::fs::mknodat(
                    rustix::fs::CWD,
                    &path,
                    rustix::fs::FileType::Fifo,
                    Mode::RUSR | Mode::WUSR,
                    0,
                )
                .unwrap();
            }
        };
        let (opened, ()) = tokio::join!(open_port(&path), appearing);
        let port = opened.unwrap();
        // Both ends open on a FIFO: no hang-up, so a host is there.
        wait_for_host(&port).await.unwrap();
    }

    /// A spawner for connections that open no window.
    struct Never;

    impl Spawner for Never {
        async fn spawn(&self, _name: &str, _size: Size) -> io::Result<OnTerminal> {
            Err(io::Error::other("no windows here"))
        }
    }

    #[tokio::test]
    async fn the_port_serves_one_host_after_another() {
        // A socket pair stands in for the port, the guest's end as the
        // device: open, a host is there; closed, it hangs up for good.
        let (host, guest) = std::os::unix::net::UnixStream::pair().unwrap();
        guest.set_nonblocking(true).unwrap();
        let serving = tokio::spawn(serve_device(OwnedFd::from(guest), Arc::new(Never)));
        host.set_nonblocking(true).unwrap();
        let mut host = tokio::net::UnixStream::from_std(host).unwrap();
        let mut decoder = Decoder::new();
        let mut buffer = [0u8; 256];
        let read =
            tokio::time::timeout(Duration::from_secs(10), host.read(&mut buffer)).await.unwrap().unwrap();
        decoder.push(&buffer[..read]);
        assert!(matches!(decoder.next_frame().unwrap(), Some(Frame::Ready { .. })));
        drop(host);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!serving.is_finished(), "it waits for the next host");
        serving.abort();
    }

    #[test]
    fn the_programs_of_a_window_are_found() {
        // runuser and setsid come with util-linux, everywhere the tests run.
        let tmux = Tmux::new("agent").unwrap();
        assert_eq!(tmux.account, "agent");
    }
}
