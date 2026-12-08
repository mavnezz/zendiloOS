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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::{Mode, OFlags};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch};
use zendiloos_exec::{OnTerminal, Program, Surroundings};
use zendiloos_sandbox_proto::PACKAGE_VERSION;
use zendiloos_sandbox_proto::terminal::{Decoder, Frame, MAX_TEXT, Size, VERSION};

use crate::agent::Status;

/// The port in the guest.
pub const PORT: &str = "/dev/virtio-ports/org.zendiloos.terminal";
/// Windows open at once on one connection.
pub const MAX_WINDOWS: usize = 16;
/// How much is read at once, from the port or a window's terminal.
const CHUNK: usize = 16 * 1024;
/// How often the port is looked at while nobody is connected.
const POLL: Duration = Duration::from_millis(100);
/// Frames waiting for a window's program to take them; a window whose
/// program takes nothing while more come is closed, so it never holds up
/// the others.
const WINDOW_QUEUE: usize = 64;
/// How long a window's program has after the hang-up before its session is
/// killed.
const HANG_UP_GRACE: Duration = Duration::from_secs(2);

/// Starts a window's program on a terminal of its own.
pub trait Spawner: Send + Sync + 'static {
    fn spawn(&self, name: &str, size: Size) -> impl Future<Output = io::Result<OnTerminal>> + Send;
}

/// The locale of every login in a window, unless the sandbox's variables
/// name another: `runuser -l` starts a login with none, and tmux then takes
/// the terminal for one without UTF-8 and draws every character past ASCII
/// as `_`, the agent's own output and a file name with an umlaut alike.
const LOCALE: (&str, &str) = ("LANG", "C.UTF-8");

/// `runuser -w <variables> -l <account> -c 'tmux new-session -A -s <name>'`:
/// a login of the account attached to the tmux session of that name, made
/// if there is none. The sandbox's variables come along (`-w` keeps them
/// through the login's fresh environment): Debian's `runuser -l` reads no
/// `/etc/environment`, and a tmux server started here hands them to every
/// shell in it, whose login also reads them from `/etc/profile.d`. So does
/// the locale ([`LOCALE`]).
///
/// Two sessions mean more ([`crate::agent`]): `agent` runs the sandbox's
/// agent in the folder (a shell once it ends), `install` shows what its
/// installer wrote.
#[derive(Debug, Clone)]
pub struct Tmux {
    setsid: Program,
    runuser: Program,
    /// Arguments before runuser's own: none but in tests.
    prefix: Vec<String>,
    account: String,
    variables: Vec<(String, String)>,
    /// The command the login runs: `tmux`, as the account's `PATH` finds it.
    tmux: String,
    /// The agent's program, for the session `agent`.
    agent: Option<PathBuf>,
    /// Where the agent works: the folder, where the sandbox has one.
    workspace: PathBuf,
}

impl Tmux {
    pub fn new(account: &str, variables: &BTreeMap<String, String>) -> anyhow::Result<Self> {
        let mut variables = variables.clone();
        variables.entry(LOCALE.0.to_owned()).or_insert_with(|| LOCALE.1.to_owned());
        Ok(Self {
            setsid: crate::program("setsid")?,
            runuser: crate::program("runuser")?,
            prefix: Vec::new(),
            account: account.to_owned(),
            variables: variables.into_iter().collect(),
            tmux: "tmux".to_owned(),
            agent: None,
            workspace: PathBuf::from("/workspace"),
        })
    }

    /// The agent's program the session `agent` runs.
    pub fn with_agent(self, program: Option<PathBuf>) -> Self {
        Self { agent: program, ..self }
    }

    /// `program` with `prefix` in runuser's place, for tests.
    #[cfg(test)]
    pub(crate) fn stand_in(&mut self, program: Program, prefix: Vec<String>) {
        self.runuser = program;
        self.prefix = prefix;
    }

    /// What the session `name` runs when it is made: the agent for
    /// `agent` (in the folder; a login shell once it ends), the installer's
    /// output for `install`, else the account's shell.
    fn session(&self, name: &str) -> String {
        match (name, &self.agent) {
            (crate::agent::AGENT_SESSION, Some(program)) => {
                let program = crate::agent::quote(&program.to_string_lossy());
                let script = format!(
                    "if [ -x {program} ]; then {program}; else echo 'The agent is not installed yet: \
                     the window install shows its installer.'; fi; exec \"${{SHELL:-/bin/sh}}\" -l"
                );
                let folder = if self.workspace.is_dir() {
                    format!(" -c {}", crate::agent::quote(&self.workspace.to_string_lossy()))
                } else {
                    String::new()
                };
                format!("{} new-session -A -s {name}{folder} {}", self.tmux, crate::agent::quote(&script))
            }
            (crate::agent::INSTALL_SESSION, _) => {
                let script = format!("tail -n +1 -F {}", crate::agent::LOG);
                format!("{} new-session -A -s {name} {}", self.tmux, crate::agent::quote(&script))
            }
            _ => format!("{} new-session -A -s {name}", self.tmux),
        }
    }

    /// The arguments to runuser for the window `name`.
    fn arguments(&self, name: &str) -> Vec<String> {
        // The protocol lets a name be letters, digits, `-` and `_` only, so
        // it is safe in the command line runuser hands to the shell.
        self.login(self.session(name))
    }

    /// runuser's arguments for `command`, run by the account's login with
    /// the sandbox's variables.
    fn login(&self, command: String) -> Vec<String> {
        let mut args = self.prefix.clone();
        if !self.variables.is_empty() {
            let names: Vec<&str> = self.variables.iter().map(|(name, _)| name.as_str()).collect();
            args.extend(["-w".to_owned(), names.join(",")]);
        }
        args.extend(["-l".to_owned(), self.account.clone(), "-c".to_owned(), command]);
        args
    }

    fn surroundings(&self) -> Surroundings<'static> {
        let mut variables = vec![("TERM".to_owned(), "xterm-256color".to_owned())];
        variables.extend(self.variables.iter().cloned());
        Surroundings { variables, directory: None }
    }

    /// Starts `command` in the detached tmux session `name`, as the account
    /// with the sandbox's variables: the command run at start.
    pub async fn start_detached(&self, name: &str, command: &str) -> anyhow::Result<()> {
        let line = format!("{} new-session -d -s {name} {}", self.tmux, crate::agent::quote(command));
        let limits = zendiloos_exec::Limits { timeout: Duration::from_secs(30), max_stdout: 64 * 1024 };
        let output =
            zendiloos_exec::run_with(&self.runuser, self.login(line), None, &self.surroundings(), limits)
                .await?;
        output.success(&self.runuser)?;
        Ok(())
    }
}

impl Spawner for Tmux {
    async fn spawn(&self, name: &str, size: Size) -> io::Result<OnTerminal> {
        let surroundings = self.surroundings();
        zendiloos_exec::start_on_terminal(
            &self.setsid,
            &self.runuser,
            self.arguments(name),
            &surroundings,
            size.columns(),
            size.rows(),
        )
        .await
        .map_err(io::Error::other)
    }
}

/// What the terminal's connections share with the agent's installer
/// ([`crate::agent::Installer`]): where the agent stands, said to the host,
/// and the host's asking for its installer again.
#[derive(Clone)]
pub struct AgentLink {
    pub status: watch::Receiver<Option<Status>>,
    pub again: mpsc::Sender<()>,
}

/// Serves the port at `path` for good: waits for it to appear, then for
/// each host connection in turn.
pub async fn serve_port<S: Spawner>(
    path: &Path,
    spawner: Arc<S>,
    agent: Option<AgentLink>,
) -> io::Result<()> {
    let port = open_port(path).await?;
    serve_device(port, spawner, agent).await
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
async fn serve_device<S: Spawner>(
    port: OwnedFd,
    spawner: Arc<S>,
    agent: Option<AgentLink>,
) -> io::Result<()> {
    loop {
        wait_for_host(&port).await?;
        tracing::info!("terminal: the host connected");
        let read = pipe::Receiver::from_owned_fd_unchecked(port.try_clone()?)?;
        let write = pipe::Sender::from_owned_fd_unchecked(port.try_clone()?)?;
        serve_connection(read, write, Arc::clone(&spawner), agent.clone()).await;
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
/// use its session number again after closing it). Dropped, it closes: its
/// program is hung up even while it takes no input.
struct Window {
    input: mpsc::Sender<Input>,
    serial: u64,
    _open: oneshot::Sender<()>,
}

/// The frame that says `status`.
fn agent_frame(status: &Status) -> Frame {
    Frame::Agent { state: status.state, detail: status.detail.clone() }
}

/// The next change of where the agent stands; never for a sandbox without
/// an agent, or once its installer is gone.
async fn agent_changed(agent: &mut Option<AgentLink>) -> Option<Status> {
    let Some(link) = agent else { return std::future::pending().await };
    if link.status.changed().await.is_err() {
        *agent = None;
        return std::future::pending().await;
    }
    link.status.borrow_and_update().clone()
}

/// One host connection: `Ready` first, then where the agent stands (and
/// whenever that changes), then the windows the host opens, until it goes.
/// Its windows close with it; their tmux sessions stay.
pub async fn serve_connection<R, W, S>(
    mut reader: R,
    writer: W,
    spawner: Arc<S>,
    mut agent: Option<AgentLink>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    S: Spawner,
{
    let (out, frames) = mpsc::channel::<Frame>(64);
    let writing = tokio::spawn(write_frames(writer, frames));
    let _ = out.send(Frame::Ready { version: VERSION, tools: PACKAGE_VERSION.to_owned() }).await;
    let said = agent.as_mut().and_then(|link| link.status.borrow_and_update().clone());
    if let Some(status) = said {
        let _ = out.send(agent_frame(&status)).await;
    }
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
                            let (input, inputs) = mpsc::channel(WINDOW_QUEUE);
                            let (open, closed) = oneshot::channel();
                            windows.insert(session, Window { input, serial: serials, _open: open });
                            let opened = (Arc::clone(&spawner), out.clone(), ended.clone());
                            tokio::spawn(window(opened, session, serials, size, name, (inputs, closed)));
                        }
                        Frame::Data { session, bytes } => {
                            if windows.contains_key(&session) {
                                pass(&mut windows, session, Input::Data(bytes), &out).await;
                            } else {
                                let reason = "no such window".to_owned();
                                let _ = out.send(Frame::Close { session, reason }).await;
                            }
                        }
                        Frame::Resize { session, size } => {
                            pass(&mut windows, session, Input::Resize(size), &out).await;
                        }
                        // Its input closing closes it.
                        Frame::Close { session, .. } => {
                            windows.remove(&session);
                        }
                        Frame::Install => {
                            if let Some(link) = &agent {
                                // One asked for is enough while it runs.
                                let _ = link.again.try_send(());
                            }
                        }
                        // Said by the guest only.
                        Frame::Ready { .. } | Frame::Agent { .. } => {}
                    }
                }
            }
            Some(status) = agent_changed(&mut agent) => {
                let _ = out.send(agent_frame(&status)).await;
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

/// Hands `input` to a window without waiting for it: a window whose queue
/// is full (its program took nothing of the last [`WINDOW_QUEUE`] frames)
/// is closed and the host told, rather than holding up every other window.
async fn pass(windows: &mut HashMap<u32, Window>, session: u32, input: Input, out: &mpsc::Sender<Frame>) {
    let Some(window) = windows.get(&session) else { return };
    match window.input.try_send(input) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            tracing::warn!(session, "terminal: a window's program takes no input; the window is closed");
            windows.remove(&session);
            let reason = "its program took no input while more came".to_owned();
            let _ = out.send(Frame::Close { session, reason }).await;
        }
        // Its program ended: the window says so itself.
        Err(TrySendError::Closed(_)) => {}
    }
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
    (inputs, closed): (mpsc::Receiver<Input>, oneshot::Receiver<()>),
) {
    let reason = match spawner.spawn(&name, size).await {
        Ok(terminal) => carry(terminal, session, inputs, closed, &out).await.err(),
        Err(error) => Some(format!("cannot start: {error}")),
    };
    if let Some(mut reason) = reason {
        reason.truncate(reason.floor_char_boundary(MAX_TEXT));
        let _ = out.send(Frame::Close { session, reason }).await;
    }
    let _ = ended.send((session, serial)).await;
}

/// Carries a window both ways; `Ok` when the host closed it (or it was
/// closed for taking no input: `closed` ends), the reason when the program
/// ended.
async fn carry(
    terminal: OnTerminal,
    session: u32,
    mut inputs: mpsc::Receiver<Input>,
    closed: oneshot::Receiver<()>,
    out: &mpsc::Sender<Frame>,
) -> Result<(), String> {
    let OnTerminal { master, mut child } = terminal;
    let opened = (|| {
        // tokio's pipe ends wait for a descriptor that does not block; one
        // that blocks would hold up the thread, and every window on it,
        // while the program takes no input.
        rustix::io::ioctl_fionbio(&master, true)?;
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
        _ = closed => true,
    };
    // Closing the terminal hangs it up: the tmux client detaches, the
    // session goes on. A program that ignores the hang-up is killed, with
    // every process of its session (runuser itself takes no hang-up).
    drop((reader, writer, sizing));
    if tokio::time::timeout(HANG_UP_GRACE, child.wait()).await.is_err() {
        if let Some(leader) = child.id() {
            kill_session(leader);
        }
        let _ = child.kill().await;
    }
    if closed_by_host { Ok(()) } else { Err("the program ended".to_owned()) }
}

/// A process as `/proc/<pid>/stat` shows it: its id, its parent's and its
/// session's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Process {
    pid: u32,
    parent: u32,
    session: u32,
}

/// Kills, with `SIGKILL`, every process of the window whose program
/// `leader` is ([`window_processes`]), twice over: what one of them started
/// in the meantime is in one of its sessions.
fn kill_session(leader: u32) {
    let own = rustix::process::getsid(None).map(|pid| pid.as_raw_nonzero().get().unsigned_abs()).ok();
    let mut sessions = HashSet::new();
    for _ in 0..2 {
        let table = processes();
        let (victims, found) = window_processes(leader, &table, &sessions, own);
        sessions.extend(found);
        for pid in victims {
            if let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}

/// The processes of the window whose program `leader` is, and their
/// sessions: the session `leader` leads (`setsid --ctty` made it), every
/// process descended from it, and every session one of those started (su
/// starts one for its command) or that `known` names, with what is in
/// them. Never the session `own` (the guest tools'), never init's. A tmux
/// server is none of them: it starts a session of its own and leaves for
/// init as it starts.
fn window_processes(
    leader: u32,
    table: &[Process],
    known: &HashSet<u32>,
    own: Option<u32>,
) -> (Vec<u32>, HashSet<u32>) {
    let spared = |session: u32| session <= 1 || Some(session) == own;
    let mut members: HashSet<u32> = HashSet::from([leader]);
    let mut sessions: HashSet<u32> = known.iter().copied().filter(|session| !spared(*session)).collect();
    if !spared(leader) {
        sessions.insert(leader);
    }
    loop {
        let before = (members.len(), sessions.len());
        for process in table {
            if process.pid <= 1 {
                continue;
            }
            if members.contains(&process.parent) || sessions.contains(&process.session) {
                members.insert(process.pid);
                if !spared(process.session) {
                    sessions.insert(process.session);
                }
            }
        }
        if (members.len(), sessions.len()) == before {
            break;
        }
    }
    let mut victims: Vec<u32> = members.into_iter().filter(|pid| *pid > 1).collect();
    victims.sort_unstable();
    (victims, sessions)
}

/// Every process now, from `/proc`.
fn processes() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            parse_stat(&stat)
        })
        .collect()
}

/// `pid (comm) state ppid pgrp session …`; the name may hold spaces and
/// parentheses, so the fields are counted from the last `)`.
fn parse_stat(stat: &str) -> Option<Process> {
    let pid = stat.split_once(' ')?.0.parse().ok()?;
    let mut fields = stat.get(stat.rfind(')')? + 1..)?.split_whitespace();
    let _state = fields.next()?;
    let parent = fields.next()?.parse().ok()?;
    let _group = fields.next()?;
    let session = fields.next()?.parse().ok()?;
    Some(Process { pid, parent, session })
}

#[cfg(test)]
mod tests {
    use zendiloos_sandbox_proto::terminal::AgentState;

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
        let serving = tokio::spawn(serve_device(OwnedFd::from(guest), Arc::new(Never), None));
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

    fn variables() -> BTreeMap<String, String> {
        [
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:3129/anthropic"),
            ("ANTHROPIC_API_KEY", "zendiloos-gateway"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
    }

    #[test]
    fn the_programs_of_a_window_are_found() {
        // runuser and setsid come with util-linux, everywhere the tests run.
        let tmux = Tmux::new("agent", &BTreeMap::new()).unwrap();
        assert_eq!(tmux.account, "agent");
        assert_eq!(
            tmux.arguments("main"),
            ["-w", "LANG", "-l", "agent", "-c", "tmux new-session -A -s main"]
        );
        assert!(tmux.surroundings().variables.contains(&("LANG".to_owned(), "C.UTF-8".to_owned())));
        // Without an agent, its session is a shell like any other.
        assert_eq!(tmux.arguments("agent").last().unwrap(), "tmux new-session -A -s agent");
        // A locale the sandbox's variables name is kept.
        let german = BTreeMap::from([("LANG".to_owned(), "de_DE.UTF-8".to_owned())]);
        let tmux = Tmux::new("agent", &german).unwrap();
        assert_eq!(tmux.variables, [("LANG".to_owned(), "de_DE.UTF-8".to_owned())]);
    }

    /// The session `agent` runs the agent in the folder, a login shell once
    /// it ends; `install` shows the installer's log. Each line is run by
    /// the account's shell, so what it runs is quoted for it.
    #[test]
    fn the_agent_and_its_installer_have_sessions_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let mut tmux = Tmux::new("agent", &BTreeMap::new())
            .unwrap()
            .with_agent(Some(PathBuf::from("/home/agent/.local/bin/claude")));
        tmux.workspace = dir.path().to_path_buf();
        let line = tmux.arguments("agent").last().unwrap().clone();
        assert!(
            line.starts_with(&format!(
                "tmux new-session -A -s agent -c '{}' 'if [ -x ",
                dir.path().display()
            )),
            "{line}"
        );
        // Read as the account's shell reads it: the script tmux is given.
        let words = std::process::Command::new("sh")
            .arg("-c")
            .arg(line.replacen("tmux new-session -A -s agent", "printf '%s\\n'", 1))
            .output()
            .unwrap();
        let words = String::from_utf8(words.stdout).unwrap();
        let script = words.lines().last().unwrap();
        assert_eq!(
            script,
            "if [ -x '/home/agent/.local/bin/claude' ]; then '/home/agent/.local/bin/claude'; else echo \
             'The agent is not installed yet: the window install shows its installer.'; fi; \
             exec \"${SHELL:-/bin/sh}\" -l"
        );
        tmux.workspace = dir.path().join("none");
        assert!(!tmux.arguments("agent").last().unwrap().contains(" -c "), "no folder, no -c");
        assert_eq!(
            tmux.arguments("install").last().unwrap(),
            "tmux new-session -A -s install 'tail -n +1 -F /var/log/zendiloos-sandbox/agent.log'"
        );
    }

    fn agent_state(state: AgentState, detail: &str) -> Status {
        Status { state, detail: detail.to_owned() }
    }

    /// The agent's state reaches the host after `Ready` and whenever it
    /// changes; the host's `Install` asks for the installer again.
    #[tokio::test]
    async fn the_host_hears_where_the_agent_stands_and_asks_for_it_again() {
        let (host, guest) = tokio::net::UnixStream::pair().unwrap();
        let (reader, writer) = guest.into_split();
        let (status, statuses) = watch::channel(Some(agent_state(AgentState::Installing, "")));
        let (again, mut asked) = mpsc::channel(1);
        let link = AgentLink { status: statuses, again };
        let serving = tokio::spawn(serve_connection(reader, writer, Arc::new(Never), Some(link)));
        let (mut host_reader, mut host_writer) = host.into_split();
        let mut decoder = Decoder::new();
        let mut frames = Vec::new();
        let mut buffer = [0u8; 512];
        while frames.len() < 2 {
            let read = tokio::time::timeout(Duration::from_secs(10), host_reader.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            decoder.push(&buffer[..read]);
            while let Some(frame) = decoder.next_frame().unwrap() {
                frames.push(frame);
            }
        }
        assert!(matches!(frames[0], Frame::Ready { .. }));
        assert_eq!(frames[1], agent_frame(&agent_state(AgentState::Installing, "")));
        status.send_replace(Some(agent_state(AgentState::Failed, "curl: (7) Failed to connect")));
        while frames.len() < 3 {
            let read = tokio::time::timeout(Duration::from_secs(10), host_reader.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            decoder.push(&buffer[..read]);
            while let Some(frame) = decoder.next_frame().unwrap() {
                frames.push(frame);
            }
        }
        assert_eq!(
            frames[2],
            Frame::Agent { state: AgentState::Failed, detail: "curl: (7) Failed to connect".into() }
        );
        host_writer.write_all(&Frame::Install.encode().unwrap()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), asked.recv()).await.unwrap().unwrap();
        // The installer gone: the connection goes on without it, until the
        // host leaves.
        drop(status);
        host_writer.write_all(&Frame::Install.encode().unwrap()).await.unwrap();
        drop(host_writer);
        drop(host_reader);
        tokio::time::timeout(Duration::from_secs(10), serving).await.unwrap().unwrap();
    }

    /// The window's real way in, with a stand-in for runuser that writes
    /// down what it was given: the sandbox's variables in its environment,
    /// and named for `-w`, so the login keeps them.
    #[tokio::test]
    async fn a_window_gets_the_sandboxs_variables() {
        let dir = tempfile::tempdir().unwrap();
        let runuser = dir.path().join("runuser");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}/arguments'\nenv > '{0}/environment'\n",
            dir.path().display()
        );
        std::fs::write(&runuser, script).unwrap();
        let mut tmux = Tmux::new("agent", &variables()).unwrap();
        tmux.stand_in(Program::new("/bin/sh").unwrap(), vec![runuser.display().to_string()]);
        let mut started = tmux.spawn("main", Size::new(80, 24).unwrap()).await.unwrap();
        let status =
            tokio::time::timeout(Duration::from_secs(10), started.child.wait()).await.unwrap().unwrap();
        assert!(status.success());
        let arguments = std::fs::read_to_string(dir.path().join("arguments")).unwrap();
        assert_eq!(
            arguments,
            "-w\nANTHROPIC_API_KEY,ANTHROPIC_BASE_URL,LANG\n-l\nagent\n-c\ntmux new-session -A -s main\n"
        );
        let environment = std::fs::read_to_string(dir.path().join("environment")).unwrap();
        for line in [
            "ANTHROPIC_BASE_URL=http://127.0.0.1:3129/anthropic",
            "ANTHROPIC_API_KEY=zendiloos-gateway",
            "TERM=xterm-256color",
            "LANG=C.UTF-8",
        ] {
            assert!(environment.lines().any(|got| got == line), "{line} not in {environment}");
        }
    }

    /// With the real runuser, where the tests run as root (in a Debian
    /// container, not in CI): the login keeps the variables named, and
    /// drops what is not named.
    #[tokio::test]
    async fn the_real_runuser_keeps_the_variables_named() {
        let Ok(runuser) = crate::program("runuser") else { return };
        if !rustix::process::getuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().join("shown");
        let tmux_stand_in = dir.path().join("tmux");
        std::fs::write(&tmux_stand_in, format!("#!/bin/sh\nenv > '{}'\n", shown.display())).unwrap();
        std::fs::set_permissions(&tmux_stand_in, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut tmux = Tmux::new("root", &variables()).unwrap();
        tmux.runuser = runuser;
        tmux.tmux = tmux_stand_in.display().to_string();
        let mut started = tmux.spawn("main", Size::new(80, 24).unwrap()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), started.child.wait()).await.unwrap().unwrap();
        let environment = std::fs::read_to_string(&shown).unwrap();
        assert!(
            environment.contains("ANTHROPIC_BASE_URL=http://127.0.0.1:3129/anthropic\n"),
            "{environment}"
        );
        assert!(environment.contains("ANTHROPIC_API_KEY=zendiloos-gateway\n"), "{environment}");
        assert!(environment.contains("TERM=xterm-256color\n"), "{environment}");
        assert!(environment.contains("LANG=C.UTF-8\n"), "{environment}");
    }

    fn process(pid: u32, parent: u32, session: u32) -> Process {
        Process { pid, parent, session }
    }

    #[test]
    fn a_windows_processes_are_its_session_its_descendants_and_their_sessions() {
        // init 1; the guest tools 50 (session 50); the window's runuser 100
        // leads session 100; su's command 101 started session 101, and a
        // child 102 of it; 103 in session 100 whose parent died (init's
        // now); a tmux server 200 that left for init and a session of its
        // own; something else 300.
        let table = [
            process(1, 0, 1),
            process(50, 1, 50),
            process(100, 50, 100),
            process(101, 100, 101),
            process(102, 101, 101),
            process(103, 1, 100),
            process(104, 102, 104),
            process(200, 1, 200),
            process(300, 1, 300),
            process(301, 300, 1),
        ];
        let (victims, sessions) = window_processes(100, &table, &HashSet::new(), Some(50));
        assert_eq!(victims, [100, 101, 102, 103, 104]);
        assert_eq!(sessions, HashSet::from([100, 101, 104]));
        // In a second look, a process of a known session whose parents are
        // gone is still found.
        let later = [process(1, 0, 1), process(105, 1, 104), process(200, 1, 200)];
        let (victims, _) = window_processes(100, &later, &sessions, Some(50));
        assert_eq!(victims, [100, 105]);
        // Never the guest tools' session nor init's, also if a process of
        // the window were in one.
        let odd = [process(1, 0, 1), process(100, 50, 50), process(110, 100, 1), process(51, 1, 50)];
        let (victims, sessions) = window_processes(100, &odd, &HashSet::from([1, 50]), Some(50));
        assert_eq!(victims, [100, 110]);
        assert_eq!(sessions, HashSet::from([100]));
    }

    #[test]
    fn stat_lines_are_read_from_the_last_parenthesis() {
        assert_eq!(parse_stat("42 (sh) S 7 42 42 34816 42 4194560 0"), Some(process(42, 7, 42)));
        assert_eq!(parse_stat("43 (a) b (c) R 1 43 9 0"), Some(process(43, 1, 9)));
        assert_eq!(parse_stat("44 (x"), None);
        assert_eq!(parse_stat(""), None);
        let own = std::process::id();
        let me = processes().into_iter().find(|process| process.pid == own).unwrap();
        assert_eq!(me.parent, rustix::process::getppid().map_or(0, |pid| pid.as_raw_nonzero().get() as u32));
    }
}
