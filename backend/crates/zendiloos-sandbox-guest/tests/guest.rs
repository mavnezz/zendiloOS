//! The guest tools against stand-ins: the relay as Unix sockets (one per
//! port), the terminal's port as a Unix socket pair, and windows running
//! `sh` on real pseudo terminals.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixListener, UnixStream};
use tokio::sync::Mutex;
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
        tokio::spawn(forward::serve_spliced(listener, Arc::new(Relay(dir.path().to_owned())), port, None));
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(b"GET /anthropic/api/hello HTTP/1.1\r\n\r\n").await.unwrap();
        client.shutdown().await.unwrap();
        assert_eq!(read_until_end(&mut client).await.unwrap(), b"GET /anthropic/api/hello HTTP/1.1\r\n\r\n");
    }
    // No relay: reset.
    let empty = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(forward::serve_spliced(
        listener,
        Arc::new(Relay(empty.path().to_owned())),
        GATEWAY_PORT,
        None,
    ));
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

/// The stub on a free port of 127.0.0.1 and every address, as the guest
/// runs it, and a client of it on 127.0.0.1.
async fn stub(dir: &std::path::Path) -> (UdpSocket, SocketAddr) {
    let sockets = forward::dns_sockets(0).unwrap();
    let address = sockets[0].local_addr().unwrap();
    tokio::spawn(forward::serve_dns(sockets, Arc::new(Relay(dir.to_owned())), forward::dns_streams()));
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

/// A query nftables redirected comes to 127.0.0.1 from another address of
/// the guest's (`198.18.0.1`, the dummy's): the answer must leave from
/// 127.0.0.1, or conntrack does not give it the resolver's address back and
/// the client, which waits for an answer from where it asked, drops it.
/// Here the client sits on an address of the machine's other than the
/// loopback, which the kernel answers from on a socket of every address.
#[tokio::test]
async fn the_stub_answers_from_the_address_it_was_asked_at() {
    // An address of this machine's other than the loopback: the one a
    // packet out would leave from (none, as in a container without a
    // network: nothing to show).
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let Some(own) = probe
        .connect("192.0.2.1:9")
        .ok()
        .and_then(|()| probe.local_addr().ok())
        .map(|address| address.ip())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    dns_port(dir.path());
    let sockets = forward::dns_sockets(0).unwrap();
    let port = sockets[0].local_addr().unwrap().port();
    tokio::spawn(forward::serve_dns(sockets, Arc::new(Relay(dir.path().to_owned())), forward::dns_streams()));
    let client = UdpSocket::bind(SocketAddr::new(own, 0)).await.unwrap();
    client.connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
    client.send(&query(6, "example.com")).await.unwrap();
    let mut buffer = [0u8; 2048];
    let length = tokio::time::timeout(Duration::from_secs(5), client.recv(&mut buffer))
        .await
        .expect("an answer from 127.0.0.1")
        .unwrap();
    assert_eq!(&buffer[..2], &[0, 6]);
    assert!(length > 12);
}

/// The relay at its limit closes a stream without an answer: the client
/// gets none either (it asks again), not a SERVFAIL that ends its lookup.
#[tokio::test]
async fn a_query_the_relay_does_not_answer_gets_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    relay_port(dir.path(), DNS_PORT, |stream| async move { drop(stream) });
    let (client, _) = stub(dir.path()).await;
    client.send(&query(7, "example.com")).await.unwrap();
    let mut buffer = [0u8; 2048];
    let got = tokio::time::timeout(Duration::from_millis(1500), client.recv(&mut buffer)).await;
    assert!(got.is_err(), "an answer: {:?}", got.map(|length| buffer[..length.unwrap()].to_vec()));
}

/// The stub never has more streams open at the relay than it takes from a
/// sandbox; queries beyond are dropped.
#[tokio::test]
async fn the_stub_keeps_to_the_relays_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (open, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    {
        let (open, most) = (Arc::clone(&open), Arc::clone(&most));
        relay_port(dir.path(), DNS_PORT, move |mut stream| {
            let (open, most) = (Arc::clone(&open), Arc::clone(&most));
            async move {
                let now = open.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                // Held, never answered, until the stub gives up.
                let mut rest = Vec::new();
                let _ = stream.read_to_end(&mut rest).await;
                open.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }
    let (client, _) = stub(dir.path()).await;
    for id in 0..dns::MAX_STREAMS as u16 + 64 {
        client.send(&query(id, "example.com")).await.unwrap();
    }
    for _ in 0..100 {
        if open.load(Ordering::SeqCst) >= dns::MAX_STREAMS {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(most.load(Ordering::SeqCst), dns::MAX_STREAMS);
}

/// The relay's DNS port as the relay keeps its limit: each stream takes a
/// place of the sandbox's [`dns::MAX_STREAMS`] as it is taken (or is refused
/// and counted), answers its queries until the guest closes its end, and
/// gives the place back a moment later, before it closes its own end.
fn limited_dns_port(dir: &std::path::Path) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (open, refused) = (Arc::new(std::sync::Mutex::new(0usize)), Arc::new(AtomicUsize::new(0)));
    let answered = Arc::new(AtomicUsize::new(0));
    let (counted, answers) = (Arc::clone(&refused), Arc::clone(&answered));
    relay_port(dir, DNS_PORT, move |mut stream| {
        let (open, refused, answered) = (Arc::clone(&open), Arc::clone(&counted), Arc::clone(&answers));
        async move {
            {
                let mut open = open.lock().unwrap();
                if *open >= dns::MAX_STREAMS {
                    refused.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                *open += 1;
            }
            loop {
                let mut prefix = [0u8; 2];
                if stream.read_exact(&mut prefix).await.is_err() {
                    break;
                }
                let mut query = vec![0u8; usize::from(u16::from_be_bytes(prefix))];
                if stream.read_exact(&mut query).await.is_err() {
                    break;
                }
                query[2] |= 0x80;
                if stream.write_all(&dns::frame(&query).unwrap()).await.is_err() {
                    break;
                }
                answered.fetch_add(1, Ordering::SeqCst);
            }
            // The relay notices the end a moment later, then gives the
            // place back, and closes its end last.
            tokio::time::sleep(Duration::from_millis(2)).await;
            *open.lock().unwrap() -= 1;
            drop(stream);
        }
    });
    (refused, answered)
}

/// Many clients at once, more than the relay takes streams from one
/// sandbox: the stub opens a stream only once the relay gave the last one's
/// place back, so the relay never refuses one (queries beyond the limit wait
/// in the stub or are dropped there, and their clients ask again).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_relay_never_refuses_a_stream_of_the_stubs() {
    const CLIENTS: u16 = 160;
    const EACH: u16 = 16;
    let dir = tempfile::tempdir().unwrap();
    let (refused, answered) = limited_dns_port(dir.path());
    let sockets = forward::dns_sockets(0).unwrap();
    let address = sockets[0].local_addr().unwrap();
    tokio::spawn(forward::serve_dns(sockets, Arc::new(Relay(dir.path().to_owned())), forward::dns_streams()));
    let mut clients = tokio::task::JoinSet::new();
    for client in 0..CLIENTS {
        clients.spawn(async move {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            socket.connect(address).await.unwrap();
            for n in 0..EACH {
                let id = client * EACH + n;
                let mut buffer = [0u8; 2048];
                // A query the stub dropped is asked again, as a client does.
                loop {
                    socket.send(&query(id, "example.com")).await.unwrap();
                    match tokio::time::timeout(Duration::from_millis(500), socket.recv(&mut buffer)).await {
                        Ok(Ok(length)) if length >= 2 && buffer[..2] == id.to_be_bytes() => break,
                        _ => continue,
                    }
                }
            }
        });
    }
    let all = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(done) = clients.join_next().await {
            done.unwrap();
        }
    });
    all.await.expect("every query answered in time");
    assert!(answered.load(Ordering::SeqCst) >= usize::from(CLIENTS * EACH));
    assert_eq!(refused.load(Ordering::SeqCst), 0, "streams the relay refused");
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
    deaf) stty raw -echo; echo ready; exec sleep 600 ;;
    family)
        trap '' HUP
        sh -c 'trap "" HUP; while :; do sleep 0.1; done' & echo $! > "$2/child-$3"
        setsid sh -c 'trap "" HUP; while :; do sleep 0.1; done' & echo $! > "$2/session-$3"
        echo ready; while :; do sleep 0.1; done ;;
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
    reader: OwnedReadHalf,
    writer: Arc<Mutex<OwnedWriteHalf>>,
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
        let serving = tokio::spawn(terminal::serve_connection(read, write, Arc::new(shell), None));
        let (reader, writer) = host.into_split();
        let mut host = Self {
            reader,
            writer: Arc::new(Mutex::new(writer)),
            decoder: Decoder::new(),
            dir: dir.path().to_owned(),
            _dir: dir,
        };
        let Frame::Ready { version, tools } = host.frame().await else { panic!("not ready first") };
        assert_eq!(version, zendiloos_sandbox_proto::terminal::VERSION);
        assert_eq!(tools, zendiloos_sandbox_proto::PACKAGE_VERSION);
        (host, serving)
    }

    async fn send(&mut self, frame: Frame) {
        self.writer.lock().await.write_all(&frame.encode().unwrap()).await.unwrap();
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
            let read = tokio::time::timeout(Duration::from_secs(10), self.reader.read(&mut buffer))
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
    host.writer.lock().await.write_all(&[9, 0, 0, 0, 1, 0, 0, 0, 0]).await.unwrap();
    host.hung_up(4).await;
    // What comes after is read and dropped until the host goes.
    host.send(Frame::Close { session: 4, reason: String::new() }).await;
    drop(host.writer);
    tokio::time::timeout(Duration::from_secs(10), serving).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_host_leaving_hangs_up_its_windows() {
    let (mut host, serving) = Host::connect().await;
    host.open(6, "hup-6").await;
    host.output_until(6, "ready").await;
    let dir = host.dir.clone();
    let Host { reader, writer, _dir, .. } = host;
    drop((reader, writer));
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

/// A window whose program reads nothing, flooded with input: it is closed
/// with a reason, and the other windows go on all the while.
#[tokio::test]
async fn a_window_that_takes_no_input_holds_up_no_other() {
    let (mut host, _) = Host::connect().await;
    host.open(1, "deaf").await;
    host.output_until(1, "ready").await;
    host.open(2, "echo").await;
    host.output_until(2, "ready").await;
    let writer = Arc::clone(&host.writer);
    let flooding = tokio::spawn(async move {
        let frame = Frame::Data { session: 1, bytes: vec![b'x'; 64 * 1024] }.encode().unwrap();
        let mut writer = writer.lock().await;
        for _ in 0..100 {
            writer.write_all(&frame).await.unwrap();
        }
        let line = Frame::Data { session: 2, bytes: b"after\n".to_vec() }.encode().unwrap();
        writer.write_all(&line).await.unwrap();
    });
    let (session, reason) = host.closed().await;
    assert_eq!(session, 1);
    assert!(reason.contains("no input"), "{reason}");
    // Window 2 still answers, while the rest of the flood for window 1 is
    // refused as for no window.
    let mut output = String::new();
    while !output.contains("got:after") {
        match host.frame().await {
            Frame::Data { session: 2, bytes } => output.push_str(&String::from_utf8_lossy(&bytes)),
            Frame::Close { session: 1, reason } => assert_eq!(reason, "no such window"),
            other => panic!("{other:?}"),
        }
    }
    tokio::time::timeout(Duration::from_secs(10), flooding).await.unwrap().unwrap();
}

/// Whether a process is gone: no longer there, or a zombie its new parent
/// has not reaped yet.
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

/// A window whose program ignores the hang-up is killed with all its
/// session: a child in it, and one in a session of its own it started.
#[tokio::test]
async fn a_stubborn_window_is_killed_with_its_whole_session() {
    let (mut host, _) = Host::connect().await;
    host.open(5, "family-5").await;
    host.output_until(5, "ready").await;
    let pid =
        |name: &str| -> u32 { std::fs::read_to_string(host.dir.join(name)).unwrap().trim().parse().unwrap() };
    let (child, session) = (pid("child-5"), pid("session-5"));
    assert!(!gone(child) && !gone(session));
    host.send(Frame::Close { session: 5, reason: String::new() }).await;
    let mut waited = 0;
    while !(gone(child) && gone(session)) && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    let (child_gone, session_gone) = (gone(child), gone(session));
    // Whatever the outcome, nothing is left running.
    for pid in [child, session] {
        if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
    assert!(child_gone, "the child in the window's session runs on");
    assert!(session_gone, "the child in a session of its own runs on");
}
