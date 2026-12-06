//! The guest tools against stand-ins: the relay as Unix sockets (one per
//! port), the terminal's port as a Unix socket pair, and windows running
//! `sh` on real pseudo terminals.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixListener, UnixStream};
use zendiloos_exec::{OnTerminal, Program, Surroundings};
use zendiloos_sandbox_guest::forward;
use zendiloos_sandbox_guest::stream::Connector;
use zendiloos_sandbox_guest::terminal::{self, MAX_WINDOWS, Spawner};
use zendiloos_sandbox_proto::terminal::{Decoder, Frame, Size};
use zendiloos_sandbox_proto::{CONNECT_PORT, DNS_PORT, GATEWAY_PORT, dns};

// --- the relay, as Unix sockets -----------------------------------------------------

/// The relay's ports as `<port>.sock` in a folder.
struct Relay(PathBuf);

impl Connector for Relay {
    type Stream = UnixStream;

    async fn connect(&self, port: u32) -> io::Result<UnixStream> {
        UnixStream::connect(self.0.join(format!("{port}.sock"))).await
    }
}

/// A stand-in relay port answering each connection with `serve`.
fn relay_port<F, T>(dir: &std::path::Path, port: u32, serve: F)
where
    F: Fn(UnixStream) -> T + Send + 'static,
    T: Future<Output = ()> + Send + 'static,
{
    let listener = UnixListener::bind(dir.join(format!("{port}.sock"))).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream));
        }
    });
}

/// The relay's connect port: answers `answer` to the request, records it,
/// then echoes what comes until the end.
fn connect_port(dir: &std::path::Path, answer: &'static str) -> tokio::sync::mpsc::Receiver<String> {
    let (requests, received) = tokio::sync::mpsc::channel(8);
    relay_port(dir, CONNECT_PORT, move |stream| {
        let requests = requests.clone();
        async move {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            requests.send(line).await.unwrap();
            stream.write_all(answer.as_bytes()).await.unwrap();
            if answer == "OK\n" {
                let mut got = Vec::new();
                stream.read_to_end(&mut got).await.unwrap();
                stream.write_all(&got).await.unwrap();
            }
        }
    });
    received
}

async fn forwarder(dir: &std::path::Path, destination: io::Result<SocketAddr>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let relay = Arc::new(Relay(dir.to_owned()));
    let destination = destination.map_err(|error| error.kind());
    let original = move |_: &TcpStream| destination.map_err(io::Error::from);
    tokio::spawn(forward::serve_transparent(listener, relay, original));
    address
}

/// What a client gets until the end: an orderly end or a reset.
async fn read_until_end(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut got))
        .await
        .expect("an end in time")?;
    Ok(got)
}

#[tokio::test]
async fn a_connection_goes_to_the_relay_with_its_destination() {
    let dir = tempfile::tempdir().unwrap();
    let mut requests = connect_port(dir.path(), "OK\n");
    let address = forwarder(dir.path(), Ok("140.82.121.4:443".parse().unwrap())).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    client.write_all(b"hello").await.unwrap();
    client.shutdown().await.unwrap();
    assert_eq!(read_until_end(&mut client).await.unwrap(), b"hello");
    assert_eq!(requests.recv().await.unwrap(), "C 140.82.121.4 443\n");
}

#[tokio::test]
async fn a_refused_connection_is_reset() {
    let dir = tempfile::tempdir().unwrap();
    let mut requests = connect_port(dir.path(), "ERR closed_address\n");
    let address = forwarder(dir.path(), Ok("10.0.0.1:80".parse().unwrap())).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    let error = read_until_end(&mut client).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(requests.recv().await.unwrap(), "C 10.0.0.1 80\n");
}

#[tokio::test]
async fn without_a_relay_or_a_destination_connections_are_reset() {
    let dir = tempfile::tempdir().unwrap();
    let nowhere = forwarder(dir.path(), Ok("1.1.1.1:443".parse().unwrap())).await;
    let mut client = TcpStream::connect(nowhere).await.unwrap();
    assert_eq!(read_until_end(&mut client).await.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    let _requests = connect_port(dir.path(), "OK\n");
    let unknown = forwarder(dir.path(), Err(io::ErrorKind::NotFound.into())).await;
    let mut client = TcpStream::connect(unknown).await.unwrap();
    assert_eq!(read_until_end(&mut client).await.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    // An answer that is none.
    let other = tempfile::tempdir().unwrap();
    let _requests = connect_port(other.path(), "MAYBE\n");
    let odd = forwarder(other.path(), Ok("1.1.1.1:443".parse().unwrap())).await;
    let mut client = TcpStream::connect(odd).await.unwrap();
    assert_eq!(read_until_end(&mut client).await.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn the_gateway_and_dns_over_tcp_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    for port in [GATEWAY_PORT, DNS_PORT] {
        relay_port(dir.path(), port, |mut stream| async move {
            let mut got = Vec::new();
            stream.read_to_end(&mut got).await.unwrap();
            stream.write_all(&got).await.unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(forward::serve_spliced(listener, Arc::new(Relay(dir.path().to_owned())), port));
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(b"GET /anthropic/api/hello HTTP/1.1\r\n\r\n").await.unwrap();
        client.shutdown().await.unwrap();
        assert_eq!(read_until_end(&mut client).await.unwrap(), b"GET /anthropic/api/hello HTTP/1.1\r\n\r\n");
    }
    // No relay: reset.
    let empty = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(forward::serve_spliced(listener, Arc::new(Relay(empty.path().to_owned())), GATEWAY_PORT));
    let mut client = TcpStream::connect(address).await.unwrap();
    assert_eq!(read_until_end(&mut client).await.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
}

// --- DNS ----------------------------------------------------------------------------

fn query(id: u16, name: &str) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.extend_from_slice(&[0, 0, 1, 0, 1]);
    out
}

/// The relay's DNS port: answers each framed query with the query marked as
/// an answer, padded to 700 bytes for `big.example`.
fn dns_port(dir: &std::path::Path) {
    relay_port(dir, DNS_PORT, |mut stream| async move {
        let mut prefix = [0u8; 2];
        if stream.read_exact(&mut prefix).await.is_err() {
            return;
        }
        let mut query = vec![0u8; usize::from(u16::from_be_bytes(prefix))];
        stream.read_exact(&mut query).await.unwrap();
        let mut answer = query.clone();
        answer[2] |= 0x80;
        if query.windows(3).any(|w| w == b"big") {
            answer.resize(700, 0);
        }
        stream.write_all(&dns::frame(&answer).unwrap()).await.unwrap();
    });
}

async fn stub(dir: &std::path::Path) -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    tokio::spawn(forward::serve_dns(socket, Arc::new(Relay(dir.to_owned()))));
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.connect(address).await.unwrap();
    (client, address)
}

async fn answer(client: &UdpSocket, query: &[u8]) -> Vec<u8> {
    client.send(query).await.unwrap();
    let mut buffer = [0u8; 2048];
    let length =
        tokio::time::timeout(Duration::from_secs(15), client.recv(&mut buffer)).await.unwrap().unwrap();
    buffer[..length].to_vec()
}

#[tokio::test]
async fn the_dns_stub_asks_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    dns_port(dir.path());
    let (client, _) = stub(dir.path()).await;
    let small = answer(&client, &query(1, "example.com")).await;
    assert_eq!(&small[..2], &[0, 1]);
    assert_eq!(small[2] & 0x80, 0x80);
    assert!(!dns::is_truncated(&small));
    // Too long for a client without EDNS: truncated, so it asks over TCP.
    let big = answer(&client, &query(2, "big.example")).await;
    assert!(dns::is_truncated(&big));
    assert!(big.len() < 512);
}

#[tokio::test]
async fn without_a_relay_the_stub_answers_servfail() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _) = stub(dir.path()).await;
    let failed = answer(&client, &query(3, "example.com")).await;
    assert_eq!(dns::rcode(&failed), Some(dns::SERVFAIL));
    // What is no query gets no answer; the stub goes on.
    client.send(b"junk").await.unwrap();
    let again = answer(&client, &query(4, "example.com")).await;
    assert_eq!(&again[..2], &[0, 4]);
}

// --- the terminal -------------------------------------------------------------------

/// Windows running `sh`, a script per name; `fail` cannot start.
struct Shell {
    setsid: Program,
    sh: Program,
    dir: PathBuf,
}

const SCRIPT: &str = r#"
case "$1" in
    echo) stty -echo; echo ready; while read -r line; do echo "got:$line"; done ;;
    size) stty size; read -r x; stty size; read -r x ;;
    quick) echo bye ;;
    hup) trap 'echo hup > "$2/hup-$3"; exit 0' HUP; echo ready; while :; do sleep 0.1; done ;;
    stubborn) trap '' HUP; echo ready; while :; do sleep 0.1; done ;;
esac
"#;

impl Spawner for Shell {
    async fn spawn(&self, name: &str, size: Size) -> io::Result<OnTerminal> {
        if name == "fail" {
            return Err(io::Error::other("no such program"));
        }
        let (kind, number) = name.split_once('-').unwrap_or((name, "0"));
        let dir = self.dir.display().to_string();
        let surroundings = Surroundings {
            variables: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
            directory: None,
        };
        zendiloos_exec::start_on_terminal(
            &self.setsid,
            &self.sh,
            ["-c", SCRIPT, "sh", kind, dir.as_str(), number],
            &surroundings,
            size.columns(),
            size.rows(),
        )
        .await
        .map_err(io::Error::other)
    }
}

/// The host's side of a terminal connection.
struct Host {
    stream: UnixStream,
    decoder: Decoder,
    _dir: tempfile::TempDir,
    dir: PathBuf,
}

impl Host {
    async fn connect() -> (Self, tokio::task::JoinHandle<()>) {
        let dir = tempfile::tempdir().unwrap();
        let shell = Shell {
            setsid: zendiloos_sandbox_guest::program("setsid").unwrap(),
            sh: Program::new("/bin/sh").unwrap(),
            dir: dir.path().to_owned(),
        };
        let (host, guest) = UnixStream::pair().unwrap();
        let (read, write) = guest.into_split();
        let serving = tokio::spawn(terminal::serve_connection(read, write, Arc::new(shell)));
        let mut host = Self { stream: host, decoder: Decoder::new(), dir: dir.path().to_owned(), _dir: dir };
        let Frame::Ready { version, tools } = host.frame().await else { panic!("not ready first") };
        assert_eq!(version, zendiloos_sandbox_proto::terminal::VERSION);
        assert_eq!(tools, zendiloos_sandbox_proto::PACKAGE_VERSION);
        (host, serving)
    }

    async fn send(&mut self, frame: Frame) {
        self.stream.write_all(&frame.encode().unwrap()).await.unwrap();
    }

    async fn open(&mut self, session: u32, name: &str) {
        self.send(Frame::Open { session, size: Size::new(80, 24).unwrap(), name: name.to_owned() }).await;
    }

    async fn frame(&mut self) -> Frame {
        let mut buffer = [0u8; 4096];
        loop {
            if let Some(frame) = self.decoder.next_frame().unwrap() {
                return frame;
            }
            let read = tokio::time::timeout(Duration::from_secs(10), self.stream.read(&mut buffer))
                .await
                .expect("a frame in time")
                .unwrap();
            assert!(read > 0, "the guest ended the connection");
            self.decoder.push(&buffer[..read]);
        }
    }

    /// What `session` writes until it has written `text`.
    async fn output_until(&mut self, session: u32, text: &str) -> String {
        let mut output = String::new();
        while !output.contains(text) {
            match self.frame().await {
                Frame::Data { session: s, bytes } if s == session => {
                    output.push_str(&String::from_utf8_lossy(&bytes))
                }
                Frame::Data { .. } => {}
                other => panic!("waiting for {text:?} in {output:?}: {other:?}"),
            }
        }
        output
    }

    /// The next `Close`, skipping output.
    async fn closed(&mut self) -> (u32, String) {
        loop {
            match self.frame().await {
                Frame::Close { session, reason } => return (session, reason),
                Frame::Data { .. } => {}
                other => panic!("not closed: {other:?}"),
            }
        }
    }

    async fn hung_up(&self, number: u32) {
        let marker = self.dir.join(format!("hup-{number}"));
        for _ in 0..100 {
            if marker.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("window {number} was not hung up");
    }
}

#[tokio::test]
async fn a_window_carries_typing_and_output() {
    let (mut host, _) = Host::connect().await;
    host.open(1, "echo").await;
    host.output_until(1, "ready").await;
    host.send(Frame::Data { session: 1, bytes: b"hello\n".to_vec() }).await;
    host.output_until(1, "got:hello").await;
}

#[tokio::test]
async fn a_window_takes_its_new_size() {
    let (mut host, _) = Host::connect().await;
    host.open(7, "size").await;
    host.output_until(7, "24 80").await;
    host.send(Frame::Resize { session: 7, size: Size::new(132, 50).unwrap() }).await;
    host.send(Frame::Data { session: 7, bytes: b"\n".to_vec() }).await;
    host.output_until(7, "50 132").await;
}

#[tokio::test]
async fn several_windows_at_once_and_their_ends() {
    let (mut host, _) = Host::connect().await;
    host.open(1, "echo").await;
    host.open(2, "quick").await;
    // The program of 2 ends: the host is told; 1 goes on.
    assert_eq!(host.closed().await, (2, "the program ended".to_owned()));
    host.send(Frame::Data { session: 1, bytes: b"still\n".to_vec() }).await;
    host.output_until(1, "got:still").await;
    // Closed by the host: its program is hung up, nothing is said back.
    host.open(3, "hup-3").await;
    host.output_until(3, "ready").await;
    host.send(Frame::Close { session: 3, reason: String::new() }).await;
    host.hung_up(3).await;
    // The number can be used again.
    host.open(3, "echo").await;
    host.output_until(3, "ready").await;
}

#[tokio::test]
async fn windows_the_guest_refuses() {
    let (mut host, _) = Host::connect().await;
    host.open(1, "fail").await;
    let (session, reason) = host.closed().await;
    assert_eq!(session, 1);
    assert!(reason.starts_with("cannot start: "), "{reason}");
    host.send(Frame::Data { session: 9, bytes: b"x".to_vec() }).await;
    assert_eq!(host.closed().await, (9, "no such window".to_owned()));
    host.open(5, "echo").await;
    host.output_until(5, "ready").await;
    host.open(5, "echo").await;
    assert_eq!(host.closed().await, (5, "a window of that number is open".to_owned()));
    for session in 10..10 + MAX_WINDOWS as u32 - 1 {
        host.open(session, "echo").await;
    }
    host.open(99, "echo").await;
    assert_eq!(host.closed().await, (99, "too many windows".to_owned()));
    // A resize for no window, and a Ready from the host, change nothing.
    host.send(Frame::Resize { session: 77, size: Size::new(1, 1).unwrap() }).await;
    host.send(Frame::Ready { version: 1, tools: String::new() }).await;
    host.send(Frame::Data { session: 5, bytes: b"alive\n".to_vec() }).await;
    host.output_until(5, "got:alive").await;
}

#[tokio::test]
async fn a_program_that_ignores_the_hang_up_is_ended() {
    let (mut host, _) = Host::connect().await;
    host.open(1, "stubborn").await;
    host.output_until(1, "ready").await;
    host.send(Frame::Close { session: 1, reason: String::new() }).await;
    // Killed two seconds later; its slot is free then.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    host.open(1, "echo").await;
    host.output_until(1, "ready").await;
}

#[tokio::test]
async fn bad_frames_close_every_window_and_the_host_leaving_ends_it() {
    let (mut host, serving) = Host::connect().await;
    host.open(4, "hup-4").await;
    host.output_until(4, "ready").await;
    host.stream.write_all(&[9, 0, 0, 0, 1, 0, 0, 0, 0]).await.unwrap();
    host.hung_up(4).await;
    // What comes after is read and dropped until the host goes.
    host.stream
        .write_all(&Frame::Close { session: 4, reason: String::new() }.encode().unwrap())
        .await
        .unwrap();
    drop(host.stream);
    tokio::time::timeout(Duration::from_secs(10), serving).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_host_leaving_hangs_up_its_windows() {
    let (mut host, serving) = Host::connect().await;
    host.open(6, "hup-6").await;
    host.output_until(6, "ready").await;
    let dir = host.dir.clone();
    let Host { stream, _dir, .. } = host;
    drop(stream);
    tokio::time::timeout(Duration::from_secs(10), serving).await.unwrap().unwrap();
    let marker = dir.join("hup-6");
    for _ in 0..100 {
        if marker.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the window was not hung up");
}
