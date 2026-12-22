//! The relay as the guests and zendiloosd see it, over Unix sockets
//! standing in for vsock (each connection handed in with the CID it is to
//! count as), against a stand-in resolver and stand-in providers on
//! 127.0.0.1, which these tests open in its rules.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Once};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Frame, Incoming as IncomingBody};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixStream};
use tokio::sync::mpsc;
use zendiloos_sandbox_proto::address::{Network, Opening};
use zendiloos_sandbox_proto::control::{
    Connection, Key, KeyKind, Keys, Message, Outcome, Reason, Request as ControlRequest, Sandbox, Secret,
    Service,
};
use zendiloos_sandbox_proto::dns;
use zendiloos_sandbox_relay::listener::{self, Incoming};
use zendiloos_sandbox_relay::netlink::HostNetworks;
use zendiloos_sandbox_relay::{Config, DNS_PER_SANDBOX, GATEWAY_PER_SANDBOX, Relay, Upstream, Upstreams};

const SANDBOX: &str = "0123456789ab";
const CID: u32 = 42;
/// What the keys say; it must show nowhere but in the provider's header.
const ANTHROPIC_KEY: &str = "sk-ant-REAL-KEY-a1";
const OPENAI_KEY: &str = "sk-proj-REAL-KEY-o1";
const TOKEN: &str = "sk-ant-oat01-REAL-KEY-t1";

// --- what the relay logs, kept to look for keys in ---------------------------------

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct Captured;

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOGS.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| Captured)
            .with_ansi(false)
            .init();
    });
}

fn assert_no_key(text: &str) {
    for key in [ANTHROPIC_KEY, OPENAI_KEY, TOKEN, "REAL-KEY"] {
        assert!(!text.contains(key), "a key in: {text}");
    }
}

// --- the relay, its control socket and the guests' connections ---------------------

struct Harness {
    relay: Arc<Relay>,
    connect: mpsc::Sender<Incoming<UnixStream>>,
    dns: mpsc::Sender<Incoming<UnixStream>>,
    gateway: mpsc::Sender<Incoming<UnixStream>>,
    control_path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Harness {
    /// The relay with the host's networks read: none to close but those
    /// a test sets.
    async fn start(resolver: SocketAddr, upstreams: Upstreams) -> Self {
        let harness = Self::unready(resolver, upstreams).await;
        harness.relay.set_host_networks(HostNetworks::default());
        harness
    }

    /// The relay before the host's networks were read.
    async fn unready(resolver: SocketAddr, upstreams: Upstreams) -> Self {
        capture_logs();
        let relay = Relay::new(Config {
            resolver,
            upstreams,
            tls: test_tls(),
            open_for_tests: vec![Network::new("127.0.0.1".parse().unwrap(), 32).unwrap()],
        });
        let (connect, connect_listener) = listener::channel();
        let (dns, dns_listener) = listener::channel();
        let (gateway, gateway_listener) = listener::channel();
        tokio::spawn(Arc::clone(&relay).serve_connect(connect_listener));
        tokio::spawn(Arc::clone(&relay).serve_dns(dns_listener));
        tokio::spawn(Arc::clone(&relay).serve_gateway(gateway_listener));
        let dir = tempfile::tempdir().unwrap();
        let control_path = dir.path().join("control.sock");
        let control = tokio::net::UnixListener::bind(&control_path).unwrap();
        tokio::spawn(Arc::clone(&relay).serve_control(control));
        Self { relay, connect, dns, gateway, control_path, _dir: dir }
    }

    /// The relay with a sandbox running at [`CID`] with every key.
    async fn with_sandbox(resolver: SocketAddr, upstreams: Upstreams, token: bool) -> (Self, Control) {
        let harness = Self::start(resolver, upstreams).await;
        let mut control = harness.control().await;
        control.set(vec![sandbox(CID, SANDBOX, token)]).await;
        (harness, control)
    }

    async fn control(&self) -> Control {
        let (read, write) = UnixStream::connect(&self.control_path).await.unwrap().into_split();
        let mut control = Control { reader: BufReader::new(read), writer: write };
        let Message::Hello { relay } = control.message().await else { panic!("no hello first") };
        assert_eq!(relay, zendiloos_sandbox_proto::PACKAGE_VERSION);
        control
    }

    async fn guest(&self, service: &mpsc::Sender<Incoming<UnixStream>>, cid: u32) -> UnixStream {
        let (guest, relay) = UnixStream::pair().unwrap();
        service.send(Incoming { stream: relay, cid }).await.unwrap();
        guest
    }
}

fn sandbox(cid: u32, id: &str, token: bool) -> Sandbox {
    let key = |kind, secret: &str| Some(Key { kind, secret: Secret::new(secret.to_owned()).unwrap() });
    let anthropic = if token { key(KeyKind::Token, TOKEN) } else { key(KeyKind::ApiKey, ANTHROPIC_KEY) };
    let keys = Keys { anthropic, openai: key(KeyKind::ApiKey, OPENAI_KEY) };
    Sandbox { cid, id: id.to_owned(), keys, open: Vec::new() }
}

struct Control {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Control {
    async fn line(&mut self) -> String {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(10), self.reader.read_line(&mut line)).await;
        assert!(read.expect("the relay answers").unwrap() > 0, "the control connection ended");
        assert_no_key(&line);
        line
    }

    async fn message(&mut self) -> Message {
        Message::parse(self.line().await.trim_end().as_bytes()).unwrap()
    }

    async fn send(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).await.unwrap();
    }

    async fn set(&mut self, sandboxes: Vec<Sandbox>) {
        self.set_with(sandboxes, Vec::new()).await;
    }

    async fn set_with(&mut self, sandboxes: Vec<Sandbox>, host_services: Vec<u16>) {
        self.send(&ControlRequest::SetSandboxes { sandboxes, host_services }.line()).await;
        loop {
            match self.message().await {
                Message::Ok => return,
                Message::Connection(_) | Message::Lost { .. } | Message::Dropped { .. } => continue,
                other => panic!("not ok: {other:?}"),
            }
        }
    }

    /// The next log entry of `service`.
    async fn entry(&mut self, service: Service) -> Connection {
        loop {
            match self.message().await {
                Message::Connection(entry) if entry.service == service => return entry,
                _ => continue,
            }
        }
    }
}

// --- TCP ----------------------------------------------------------------------------

/// A server on 127.0.0.1 that answers each connection with what it got,
/// once the client ended its side.
async fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut got = Vec::new();
                let _ = stream.read_to_end(&mut got).await;
                let _ = stream.write_all(&got).await;
            });
        }
    });
    address
}

/// Everything until the relay ends the connection: closed, or reset when
/// it closed without reading all the guest sent.
async fn read_all(stream: &mut UnixStream) -> Vec<u8> {
    let mut got = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer))
            .await
            .expect("the relay ends it")
        {
            Ok(0) | Err(_) => return got,
            Ok(read) => got.extend_from_slice(&buffer[..read]),
        }
    }
}

#[tokio::test]
async fn a_public_destination_is_connected_and_carried_both_ways() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let server = echo_server().await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    let request = b"GET / HTTP/1.1\r\nHost: registry.npmjs.org\r\n\r\n";
    guest.write_all(format!("C {} {}\n", server.ip(), server.port()).as_bytes()).await.unwrap();
    guest.write_all(request).await.unwrap();
    // The guest's end of file reaches the server, whose answer comes back.
    guest.shutdown().await.unwrap();
    let got = read_all(&mut guest).await;
    assert_eq!(got, [b"OK\n".as_slice(), request].concat());
    let entry = control.entry(Service::Tcp).await;
    assert_eq!(entry.sandbox.as_deref(), Some(SANDBOX));
    assert_eq!(entry.cid, CID);
    assert_eq!(entry.outcome, Outcome::Ok);
    assert_eq!(entry.destination, Some(server.to_string()));
    assert_eq!(entry.name.as_deref(), Some("registry.npmjs.org"));
    assert_eq!((entry.up, entry.down), (request.len() as u64, request.len() as u64));
}

#[tokio::test]
async fn closed_destinations_are_refused_with_their_reason() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    // Its own network, and a LAN of public addresses it has a route to.
    harness.relay.set_host_networks(HostNetworks {
        own: vec![Network::new("203.0.114.10".parse().unwrap(), 32).unwrap()],
        networks: vec![
            Network::new("203.0.114.10".parse().unwrap(), 29).unwrap(),
            Network::new("198.51.0.0".parse().unwrap(), 22).unwrap(),
        ],
    });
    for (line, reason) in [
        ("C 10.0.2.2 22\n", Reason::ClosedAddress),
        ("C 192.168.1.1 445\n", Reason::ClosedAddress),
        ("C 169.254.169.254 80\n", Reason::ClosedAddress),
        ("C 127.0.0.2 80\n", Reason::ClosedAddress),
        ("C ::1 22\n", Reason::ClosedAddress),
        ("C ::ffff:10.0.0.1 80\n", Reason::ClosedAddress),
        ("C fd00::1 22\n", Reason::ClosedAddress),
        // No IPv6 path: public addresses are closed too.
        ("C 2606:4700::1111 443\n", Reason::ClosedAddress),
        ("C 2a02:8070:a1:b201::23 80\n", Reason::ClosedAddress),
        ("C 203.0.114.10 443\n", Reason::HostAddress),
        ("C 203.0.114.13 22\n", Reason::HostAddress),
        ("C 198.51.3.7 445\n", Reason::HostAddress),
        ("C ::ffff:198.51.0.1 445\n", Reason::HostAddress),
        ("C 8.8.8.8 0\n", Reason::BadPort),
        ("C example.com 443\n", Reason::BadRequest),
        ("hello\n", Reason::BadRequest),
    ] {
        let mut guest = harness.guest(&harness.connect, CID).await;
        guest.write_all(line.as_bytes()).await.unwrap();
        let answer = String::from_utf8(read_all(&mut guest).await).unwrap();
        assert_eq!(answer, format!("ERR {reason}\n"), "{line}");
        let entry = control.entry(Service::Tcp).await;
        assert_eq!((entry.outcome, entry.reason), (Outcome::Refused, Some(reason)), "{line}");
    }
}

/// What zendiloosd opens to a sandbox opens through the control socket:
/// the host itself on the port named, until that port is one of its own
/// services'. The host here is the test machine at its first address
/// beside the loopback.
#[tokio::test]
async fn openings_and_the_hosts_services_come_through_the_control_socket() {
    let own = zendiloos_sandbox_relay::netlink::host_networks().unwrap().own.into_iter().find(|network| {
        network.prefix() == 32 && network.address().is_ipv4() && !network.address().is_loopback()
    });
    let Some(own) = own else {
        eprintln!("the test machine has no address beside the loopback: nothing to open");
        return;
    };
    let listener = TcpListener::bind((own.address(), 0)).await.unwrap();
    let server = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut got = Vec::new();
                let _ = stream.read_to_end(&mut got).await;
                let _ = stream.write_all(&got).await;
            });
        }
    });
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    harness.relay.set_host_networks(HostNetworks { own: vec![own], networks: vec![own] });
    let line = format!("C {} {}\n", server.ip(), server.port());
    let try_it = async |control: &mut Control| {
        let mut guest = harness.guest(&harness.connect, CID).await;
        guest.write_all(line.as_bytes()).await.unwrap();
        guest.write_all(b"ping").await.unwrap();
        guest.shutdown().await.unwrap();
        let answer = String::from_utf8(read_all(&mut guest).await).unwrap();
        (answer, control.entry(Service::Tcp).await)
    };
    let (answer, entry) = try_it(&mut control).await;
    assert_eq!(answer, "ERR host_address\n");
    assert_eq!(entry.reason, Some(Reason::HostAddress));
    // Opened by its address alone: the host needs a port named.
    let opened = |opening: &str| Sandbox {
        open: vec![Opening::parse(opening).unwrap()],
        ..sandbox(CID, SANDBOX, false)
    };
    control.set(vec![opened(&server.ip().to_string())]).await;
    assert_eq!(try_it(&mut control).await.0, "ERR host_address\n");
    control.set(vec![opened(&server.to_string())]).await;
    let (answer, entry) = try_it(&mut control).await;
    assert_eq!(answer, "OK\nping");
    assert_eq!((entry.outcome, entry.destination), (Outcome::Ok, Some(server.to_string())));
    // The same port as one of the host's own services: never.
    control.set_with(vec![opened(&server.to_string())], vec![server.port()]).await;
    let (answer, entry) = try_it(&mut control).await;
    assert_eq!(answer, "ERR host_service\n");
    assert_eq!((entry.outcome, entry.reason), (Outcome::Refused, Some(Reason::HostService)));
}

#[tokio::test]
async fn a_request_line_that_never_ends_is_refused() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(&[b'C'; 200]).await.unwrap();
    assert_eq!(read_all(&mut guest).await, b"ERR bad_request\n");
    assert_eq!(control.entry(Service::Tcp).await.reason, Some(Reason::BadRequest));
}

#[tokio::test]
async fn nothing_passes_before_the_hosts_networks_are_known() {
    let harness = Harness::unready(closed_resolver(), local_upstreams(1)).await;
    let mut control = harness.control().await;
    control.set(vec![sandbox(CID, SANDBOX, false)]).await;
    let server = echo_server().await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(format!("C {} {}\n", server.ip(), server.port()).as_bytes()).await.unwrap();
    assert_eq!(read_all(&mut guest).await, b"ERR not_ready\n");
    assert_eq!(control.entry(Service::Tcp).await.reason, Some(Reason::NotReady));
    harness.relay.set_host_networks(HostNetworks::default());
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(format!("C {} {}\n", server.ip(), server.port()).as_bytes()).await.unwrap();
    guest.shutdown().await.unwrap();
    assert_eq!(read_all(&mut guest).await, b"OK\n");
}

#[tokio::test]
async fn a_destination_that_refuses_is_reported_unreachable() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let closed = closed_port().await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(format!("C 127.0.0.1 {closed}\n").as_bytes()).await.unwrap();
    assert_eq!(read_all(&mut guest).await, b"ERR unreachable\n");
    let entry = control.entry(Service::Tcp).await;
    assert_eq!((entry.outcome, entry.reason), (Outcome::Failed, Some(Reason::Unreachable)));
}

#[tokio::test]
async fn connections_from_a_cid_that_is_no_running_sandbox_get_nothing() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let server = echo_server().await;
    // A process on the host (CID 1 or 2), and a sandbox stopped.
    for cid in [1, 2, 99] {
        for (service, kind) in [
            (&harness.connect, Service::Tcp),
            (&harness.dns, Service::Dns),
            (&harness.gateway, Service::Gateway),
        ] {
            let mut guest = harness.guest(service, cid).await;
            let _ = guest.write_all(format!("C {} {}\n", server.ip(), server.port()).as_bytes()).await;
            assert!(read_all(&mut guest).await.is_empty(), "cid {cid} got an answer from {kind:?}");
            let entry = control.entry(kind).await;
            assert_eq!(entry.sandbox, None);
            assert_eq!(
                (entry.cid, entry.outcome, entry.reason),
                (cid, Outcome::Refused, Some(Reason::UnknownPeer))
            );
        }
    }
    // A sandbox no longer named is no longer let through.
    control.set(Vec::new()).await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(format!("C {} {}\n", server.ip(), server.port()).as_bytes()).await.unwrap();
    assert!(read_all(&mut guest).await.is_empty());
}

#[tokio::test]
async fn an_unknown_peer_is_logged_once_a_minute() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    for _ in 0..20 {
        let mut peer = harness.guest(&harness.connect, 7001).await;
        assert!(read_all(&mut peer).await.is_empty());
    }
    // Then something else: the next entry after the first of the peer's.
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(b"C 10.1.2.3 80\n").await.unwrap();
    read_all(&mut guest).await;
    let first = control.entry(Service::Tcp).await;
    assert_eq!((first.cid, first.reason, first.suppressed), (7001, Some(Reason::UnknownPeer), 0));
    assert_eq!(control.entry(Service::Tcp).await.cid, CID, "the peer's other 19 left out");
    let logs = String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned();
    assert_eq!(logs.matches("cid=7001 ").count(), 1, "{logs}");
}

// --- DNS ----------------------------------------------------------------------------

/// A query as a stub resolver sends it.
fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.extend_from_slice(&[0, (qtype >> 8) as u8, qtype as u8, 0, 1]);
    out
}

/// An answer to `query` with `count` A records of 10.0.2.2, truncated (TC)
/// and without records if `truncated`.
fn answer(query: &[u8], count: u16, truncated: bool) -> Vec<u8> {
    let mut out = query.to_vec();
    out[2] = 0x81 | if truncated { 0x02 } else { 0 };
    out[3] = 0x80;
    let records = if truncated { 0 } else { count };
    out[6..8].copy_from_slice(&records.to_be_bytes());
    for _ in 0..records {
        out.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 2, 2]);
    }
    out
}

/// A UDP socket and a TCP listener on one port of 127.0.0.1: a port free
/// for UDP may be taken for TCP meanwhile by another test's listener, so
/// another port is tried then.
async fn same_port() -> (UdpSocket, TcpListener) {
    for _ in 0..50 {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        match TcpListener::bind(udp.local_addr().unwrap()).await {
            Ok(tcp) => return (udp, tcp),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(error) => panic!("cannot listen over TCP: {error}"),
        }
    }
    panic!("no port of 127.0.0.1 free for both UDP and TCP")
}

/// A resolver on 127.0.0.1, over UDP and TCP: `big.example` is too long for
/// UDP (truncated there, 80 records over TCP), everything else one record
/// pointing into the LAN. Keeps the queries it got over UDP.
async fn resolver() -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
    let (udp, tcp) = same_port().await;
    let address = udp.local_addr().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&asked);
    tokio::spawn(async move {
        let mut buffer = [0u8; 2048];
        while let Ok((length, from)) = udp.recv_from(&mut buffer).await {
            let query = buffer[..length].to_vec();
            kept.lock().unwrap().push(query.clone());
            let big = query.windows(3).any(|w| w == b"big");
            // Something that is no answer first: the relay skips it.
            let _ = udp.send_to(&[0u8; 12], from).await;
            let _ = udp.send_to(&answer(&query, 1, big), from).await;
        }
    });
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp.accept().await {
            let mut prefix = [0u8; 2];
            if stream.read_exact(&mut prefix).await.is_err() {
                continue;
            }
            let mut query = vec![0u8; usize::from(u16::from_be_bytes(prefix))];
            if stream.read_exact(&mut query).await.is_err() {
                continue;
            }
            let _ = stream.write_all(&dns::frame(&answer(&query, 80, false)).unwrap()).await;
        }
    });
    (address, asked)
}

/// A resolver address nothing listens on.
fn closed_resolver() -> SocketAddr {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap()
}

async fn ask(stream: &mut UnixStream, message: &[u8]) -> Vec<u8> {
    stream.write_all(&dns::frame(message).unwrap()).await.unwrap();
    let mut prefix = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut prefix)).await.unwrap().unwrap();
    let mut answer = vec![0u8; usize::from(u16::from_be_bytes(prefix))];
    stream.read_exact(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn dns_is_answered_and_aaaa_empty() {
    let (resolver, asked) = resolver().await;
    let (harness, mut control) = Harness::with_sandbox(resolver, local_upstreams(1), false).await;
    let mut guest = harness.guest(&harness.dns, CID).await;
    // A name pointing into the LAN still resolves; the connection to it is
    // what is refused.
    let a = query(0x1111, "lan.example", dns::TYPE_A);
    let answer = ask(&mut guest, &a).await;
    assert_eq!(&answer[..2], &[0x11, 0x11]);
    assert!(answer.ends_with(&[10, 0, 2, 2]));
    // Several queries on one stream; AAAA answered here, empty.
    let aaaa = query(0x2222, "github.com", dns::TYPE_AAAA);
    let empty = ask(&mut guest, &aaaa).await;
    assert_eq!(&empty[..2], &[0x22, 0x22]);
    assert_eq!(&empty[6..8], &[0, 0], "no answers");
    assert_eq!(dns::rcode(&empty), Some(dns::NOERROR));
    assert_eq!(asked.lock().unwrap().len(), 1, "the resolver was asked for AAAA");
    let entry = control.entry(Service::Dns).await;
    assert_eq!(entry.name.as_deref(), Some("lan.example A"));
    assert_eq!((entry.outcome, entry.up), (Outcome::Ok, a.len() as u64));
    assert_eq!(control.entry(Service::Dns).await.name.as_deref(), Some("github.com AAAA"));
    let mut connection = harness.guest(&harness.connect, CID).await;
    connection.write_all(b"C 10.0.2.2 22\n").await.unwrap();
    assert_eq!(read_all(&mut connection).await, b"ERR closed_address\n");
}

/// The resolver is asked the question alone: the guest's EDNS options and
/// other records stay behind (its DO flag goes on), and a class other than
/// IN is refused here.
#[tokio::test]
async fn the_resolver_is_asked_the_question_alone() {
    let (resolver, asked) = resolver().await;
    let (harness, mut control) = Harness::with_sandbox(resolver, local_upstreams(1), false).await;
    let mut guest = harness.guest(&harness.dns, CID).await;
    let mut sent = query(0x3333, "github.com", dns::TYPE_A);
    // EDNS with DO, a client subnet and padding, and a signature-like
    // record.
    sent[11] = 2;
    sent.extend_from_slice(&[0, 0, 41, 0x10, 0, 0, 0, 0x80, 0, 0, 12, 0, 8, 0, 4, 0, 1, 24, 0, 0, 12, 0, 0]);
    sent.extend_from_slice(&[0xc0, 12, 0, 250, 0, 255, 0, 0, 0, 0, 0, 2, 1, 2]);
    let answer = ask(&mut guest, &sent).await;
    assert_eq!(&answer[..2], &[0x33, 0x33]);
    let got = asked.lock().unwrap()[0].clone();
    let question = &query(0x3333, "github.com", dns::TYPE_A)[12..];
    let mut expected = vec![0x33, 0x33, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1];
    expected.extend_from_slice(question);
    expected.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0x80, 0, 0, 0]);
    assert_eq!(got, expected);
    assert_eq!(control.entry(Service::Dns).await.outcome, Outcome::Ok);
    // CHAOS: refused, not asked.
    let mut chaos = query(0x4444, "version.bind", 16);
    let last = chaos.len() - 1;
    chaos[last] = 3;
    let refused = ask(&mut guest, &chaos).await;
    assert_eq!(dns::rcode(&refused), Some(dns::REFUSED));
    assert_eq!(&refused[..2], &[0x44, 0x44]);
    assert_eq!(asked.lock().unwrap().len(), 1);
    let entry = control.entry(Service::Dns).await;
    assert_eq!((entry.outcome, entry.reason), (Outcome::Refused, Some(Reason::BadRequest)));
    assert_eq!(entry.name.as_deref(), Some("version.bind TXT"));
}

/// A sandbox has at most so many DNS streams open; the one beyond gets no
/// answer, only an entry.
#[tokio::test]
async fn too_many_dns_streams_are_refused() {
    let (resolver, _) = resolver().await;
    let (harness, mut control) = Harness::with_sandbox(resolver, local_upstreams(1), false).await;
    let mut open = Vec::new();
    for id in 0..DNS_PER_SANDBOX as u16 {
        let mut guest = harness.guest(&harness.dns, CID).await;
        // Answered: this stream holds its place.
        ask(&mut guest, &query(id, "example.com", dns::TYPE_A)).await;
        open.push(guest);
    }
    let mut beyond = harness.guest(&harness.dns, CID).await;
    let _ = beyond.write_all(&dns::frame(&query(9999, "example.com", dns::TYPE_A)).unwrap()).await;
    assert!(read_all(&mut beyond).await.is_empty());
    loop {
        let entry = control.entry(Service::Dns).await;
        if entry.reason == Some(Reason::TooMany) {
            assert_eq!(entry.sandbox.as_deref(), Some(SANDBOX));
            break;
        }
    }
    // One closed as the guest tools close it: once the relay closed its end
    // too, the place is free again, without waiting a moment more.
    let mut closing = open.pop().unwrap();
    closing.shutdown().await.unwrap();
    assert!(read_all(&mut closing).await.is_empty());
    let mut again = harness.guest(&harness.dns, CID).await;
    assert_eq!(&ask(&mut again, &query(7, "example.com", dns::TYPE_A)).await[..2], &[0, 7]);
}

/// Queries in a loop reach the resolver at a bounded pace, as it takes
/// them for the host's own; one that would wait too long gets SERVFAIL.
/// What the relay answers itself (AAAA) is not held up.
#[tokio::test]
async fn queries_in_a_loop_do_not_reach_the_resolver_as_fast_as_they_come() {
    let (resolver, asked) = resolver().await;
    let (harness, mut control) = Harness::with_sandbox(resolver, local_upstreams(1), false).await;
    let mut asking = Vec::new();
    for _ in 0..DNS_PER_SANDBOX {
        let mut guest = harness.guest(&harness.dns, CID).await;
        asking.push(tokio::spawn(async move {
            let mut failed = 0;
            for id in 0..6 {
                let answer = ask(&mut guest, &query(id, "example.com", dns::TYPE_A)).await;
                failed += usize::from(dns::rcode(&answer) == Some(dns::SERVFAIL));
            }
            failed
        }));
    }
    let mut failed = 0;
    for guest in asking {
        failed += guest.await.unwrap();
    }
    let reached = asked.lock().unwrap().len();
    assert!(failed > 0 && (300..DNS_PER_SANDBOX * 5).contains(&reached), "{failed} failed, {reached} asked");
    let mut guest = harness.guest(&harness.dns, CID).await;
    let answer = ask(&mut guest, &query(1, "example.com", dns::TYPE_AAAA)).await;
    assert_eq!(dns::rcode(&answer), Some(dns::NOERROR));
    loop {
        let entry = control.entry(Service::Dns).await;
        if entry.outcome == Outcome::Refused {
            assert_eq!((entry.reason, entry.name.as_deref()), (Some(Reason::TooMany), Some("example.com A")));
            break;
        }
    }
}

#[tokio::test]
async fn a_truncated_answer_is_asked_again_over_tcp() {
    let (resolver, _) = resolver().await;
    let (harness, _control) = Harness::with_sandbox(resolver, local_upstreams(1), false).await;
    let mut guest = harness.guest(&harness.dns, CID).await;
    let answer = ask(&mut guest, &query(7, "big.example", dns::TYPE_A)).await;
    assert!(!dns::is_truncated(&answer));
    assert_eq!(&answer[6..8], &80u16.to_be_bytes());
}

#[tokio::test]
async fn without_a_resolver_the_answer_is_servfail_and_bad_queries_are_refused() {
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let mut guest = harness.guest(&harness.dns, CID).await;
    let failed = ask(&mut guest, &query(9, "example.com", dns::TYPE_A)).await;
    assert_eq!(dns::rcode(&failed), Some(dns::SERVFAIL));
    let entry = control.entry(Service::Dns).await;
    assert_eq!((entry.outcome, entry.reason), (Outcome::Failed, Some(Reason::Unreachable)));
    // Two questions: FORMERR; an update: NOTIMP.
    let mut two = query(10, "example.com", dns::TYPE_A);
    two[5] = 2;
    assert_eq!(dns::rcode(&ask(&mut guest, &two).await), Some(dns::FORMERR));
    let mut update = query(11, "example.com", dns::TYPE_A);
    update[2] = 5 << 3;
    assert_eq!(dns::rcode(&ask(&mut guest, &update).await), Some(dns::NOTIMP));
    let entry = control.entry(Service::Dns).await;
    assert_eq!((entry.outcome, entry.reason), (Outcome::Refused, Some(Reason::BadRequest)));
    // A frame shorter than a header ends the stream.
    guest.write_all(&[0, 3, 1, 2, 3]).await.unwrap();
    assert!(read_all(&mut guest).await.is_empty());
    // A response is no query, and has no answer at all.
    let mut guest = harness.guest(&harness.dns, CID).await;
    let mut response = query(12, "example.com", dns::TYPE_A);
    response[2] |= 0x80;
    guest.write_all(&dns::frame(&response).unwrap()).await.unwrap();
    assert!(read_all(&mut guest).await.is_empty());
}

// --- the gateway --------------------------------------------------------------------

/// One request as the stand-in provider got it.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn count(&self, name: &str) -> usize {
        self.headers.iter().filter(|(n, _)| n == name).count()
    }
}

type Answer = Response<BoxBody<Bytes, Infallible>>;

fn full(status: StatusCode, body: &'static str) -> Answer {
    let mut response = Response::new(Full::new(Bytes::from(body)).boxed());
    *response.status_mut() = status;
    response
}

/// A stand-in provider over plain HTTP on 127.0.0.1 (or TLS with `tls`):
/// records each request, answers with `answer`.
async fn provider(
    tls: Option<tokio_rustls::TlsAcceptor>,
    answer: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (record, answer, tls) = (Arc::clone(&record), Arc::clone(&answer), tls.clone());
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<IncomingBody>| {
                    let (record, answer) = (Arc::clone(&record), Arc::clone(&answer));
                    async move {
                        let (parts, body) = request.into_parts();
                        let body = body.collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();
                        let seen = Seen {
                            method: parts.method.to_string(),
                            target: parts.uri.to_string(),
                            headers: parts
                                .headers
                                .iter()
                                .map(|(n, v)| (n.to_string(), v.to_str().unwrap_or("?").to_owned()))
                                .collect(),
                            body,
                        };
                        record.lock().unwrap().push(seen.clone());
                        Ok::<_, Infallible>(answer(&seen))
                    }
                });
                let builder = hyper::server::conn::http1::Builder::new();
                match tls {
                    Some(tls) => {
                        if let Ok(stream) = tls.accept(tcp).await {
                            let _ = builder.serve_connection(TokioIo::new(stream), service).await;
                        }
                    }
                    None => {
                        let _ = builder.serve_connection(TokioIo::new(tcp), service).await;
                    }
                }
            });
        }
    });
    (port, seen)
}

/// Both routes to a stand-in at `port` on 127.0.0.1, below `/fake`.
fn local_upstreams(port: u16) -> Upstreams {
    let upstream = Upstream::parse(&format!("http://127.0.0.1:{port}/fake")).unwrap();
    Upstreams { anthropic: upstream.clone(), openai: upstream }
}

/// A guest's HTTP client over the gateway.
async fn client(
    harness: &Harness,
    cid: u32,
) -> hyper::client::conn::http1::SendRequest<BoxBody<Bytes, Infallible>> {
    let stream = harness.guest(&harness.gateway, cid).await;
    let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(connection);
    sender
}

fn request(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &'static str,
) -> Request<BoxBody<Bytes, Infallible>> {
    let mut builder = Request::builder().method(method).uri(path).header("host", "127.0.0.1:3129");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Full::new(Bytes::from(body)).boxed()).unwrap()
}

async fn text(response: Response<IncomingBody>) -> (StatusCode, String) {
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn an_api_key_replaces_claude_codes_placeholder() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, r#"{"type":"message"}"#)).await;
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = client(&harness, CID).await;
    let headers = [
        ("x-api-key", "zendiloos-gateway"),
        ("anthropic-version", "2023-06-01"),
        ("content-type", "application/json"),
    ];
    let response = guest
        .send_request(request("POST", "/anthropic/v1/messages?beta=true", &headers, "{}"))
        .await
        .unwrap();
    assert_eq!(text(response).await, (StatusCode::OK, r#"{"type":"message"}"#.to_owned()));
    let got = seen.lock().unwrap()[0].clone();
    assert_eq!((got.method.as_str(), got.target.as_str()), ("POST", "/fake/v1/messages?beta=true"));
    assert_eq!(got.header("x-api-key"), Some(ANTHROPIC_KEY));
    assert_eq!(got.count("x-api-key"), 1);
    assert_eq!(got.header("authorization"), None);
    assert_eq!(got.header("host"), Some(format!("127.0.0.1:{port}").as_str()));
    assert_eq!(got.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(got.body, b"{}");
    // Claude Code's first request: HEAD /api/hello, passed.
    let response = guest.send_request(request("HEAD", "/anthropic/api/hello", &[], "")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(seen.lock().unwrap()[1].target, "/fake/api/hello");
    let entry = control.entry(Service::Gateway).await;
    assert_eq!(entry.name.as_deref(), Some("POST /anthropic/v1/messages"));
    assert_eq!(entry.destination, Some(format!("127.0.0.1:{port}")));
    assert_eq!((entry.status, entry.up, entry.down), (Some(200), 2, 18));
    assert_no_key(&String::from_utf8_lossy(&LOGS.lock().unwrap()));
}

#[tokio::test]
async fn a_subscription_token_goes_as_bearer_and_keeps_its_beta() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), true).await;
    let mut guest = client(&harness, CID).await;
    let headers = [
        ("authorization", "Bearer zendiloos-gateway"),
        ("anthropic-beta", "claude-code-20250219,oauth-2025-04-20"),
    ];
    let response =
        guest.send_request(request("POST", "/anthropic/v1/messages", &headers, "{}")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let got = seen.lock().unwrap()[0].clone();
    assert_eq!(got.header("authorization"), Some(format!("Bearer {TOKEN}").as_str()));
    assert_eq!(got.count("authorization"), 1);
    assert_eq!(got.header("x-api-key"), None);
    assert_eq!(got.header("anthropic-beta"), Some("claude-code-20250219,oauth-2025-04-20"));
}

#[tokio::test]
async fn codex_gets_its_key_as_bearer() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = client(&harness, CID).await;
    let headers = [("authorization", "Bearer zendiloos-gateway"), ("accept", "text/event-stream")];
    let response = guest.send_request(request("POST", "/openai/v1/responses", &headers, "{}")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let got = seen.lock().unwrap()[0].clone();
    assert_eq!(got.target, "/fake/v1/responses");
    assert_eq!(got.header("authorization"), Some(format!("Bearer {OPENAI_KEY}").as_str()));
}

#[tokio::test]
async fn without_a_key_the_guests_own_login_passes() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let harness = Harness::start(closed_resolver(), local_upstreams(port)).await;
    let mut control = harness.control().await;
    control
        .set(vec![Sandbox { cid: CID, id: SANDBOX.to_owned(), keys: Keys::default(), open: Vec::new() }])
        .await;
    let mut guest = client(&harness, CID).await;
    let headers = [("authorization", "Bearer own-login")];
    guest.send_request(request("POST", "/anthropic/v1/messages", &headers, "{}")).await.unwrap();
    assert_eq!(seen.lock().unwrap()[0].header("authorization"), Some("Bearer own-login"));
}

#[tokio::test]
async fn server_sent_events_stream_as_they_come() {
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let released = Arc::new(Mutex::new(Some(released)));
    let (port, _) = provider(None, move |_| {
        let released = released.lock().unwrap().take().expect("one request");
        let (sender, chunks) = mpsc::channel::<Bytes>(4);
        tokio::spawn(async move {
            let _ = sender.send(Bytes::from("event: message_start\ndata: {}\n\n")).await;
            // The rest only once the guest has the first event.
            let _ = released.await;
            let _ = sender.send(Bytes::from("event: message_stop\ndata: {}\n\n")).await;
        });
        let body = ChannelBody(chunks).boxed();
        let mut response = Response::new(body);
        response.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
        response
    })
    .await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = client(&harness, CID).await;
    let response = guest.send_request(request("POST", "/anthropic/v1/messages", &[], "{}")).await.unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(10), body.frame()).await.unwrap().unwrap().unwrap();
    assert_eq!(first.into_data().unwrap(), "event: message_start\ndata: {}\n\n");
    release.send(()).unwrap();
    let rest = body.collect().await.unwrap().to_bytes();
    assert_eq!(rest, "event: message_stop\ndata: {}\n\n");
}

/// A body that is what a channel brings, as it comes.
struct ChannelBody(mpsc::Receiver<Bytes>);

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx).map(|chunk| chunk.map(|bytes| Ok(Frame::data(bytes))))
    }
}

#[tokio::test]
async fn request_bodies_stream_too() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    // By hand, chunked: the provider gets the whole body.
    let mut guest = harness.guest(&harness.gateway, CID).await;
    guest
        .write_all(b"POST /anthropic/v1/messages HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    guest.write_all(b"6\r\n world\r\n0\r\n\r\n").await.unwrap();
    let mut head = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(10), guest.read_exact(&mut head)).await.unwrap().unwrap();
    assert_eq!(&head, b"HTTP/1.1 200");
    assert_eq!(seen.lock().unwrap()[0].body, b"hello world");
    assert_eq!(seen.lock().unwrap()[0].header("transfer-encoding"), Some("chunked"));
}

#[tokio::test]
async fn an_oversized_request_head_is_refused() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = harness.guest(&harness.gateway, CID).await;
    let huge = format!(
        "POST /anthropic/v1/messages HTTP/1.1\r\nHost: x\r\nX-Big: {}\r\n\r\n",
        "a".repeat(64 * 1024)
    );
    let _ = guest.write_all(huge.as_bytes()).await;
    let answer = String::from_utf8_lossy(&read_all(&mut guest).await).into_owned();
    assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_gateways_own_answers() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = client(&harness, CID).await;
    let (status, body) = text(guest.send_request(request("GET", "/github/x", &[], "")).await.unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("no route"), "{body}");
    assert_eq!(control.entry(Service::Gateway).await.reason, Some(Reason::NoRoute));
    // A sandbox stopped since its connection opened.
    control.set(Vec::new()).await;
    let (status, body) =
        text(guest.send_request(request("POST", "/anthropic/v1/messages", &[], "{}")).await.unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains(r#""type":"error""#), "{body}");
    assert!(seen.lock().unwrap().is_empty());
}

/// What a provider's server could send back as it came: the request's
/// head, key and all.
fn mirror(seen: &Seen) -> Answer {
    let head: String = seen.headers.iter().map(|(name, value)| format!("{name}: {value}\n")).collect();
    let body = format!("{} {}\n{head}", seen.method, seen.target);
    Response::new(Full::new(Bytes::from(body)).boxed())
}

/// A request written as it is, with `Connection: close`: what came back
/// until the gateway closed.
async fn raw(harness: &Harness, request: &str) -> String {
    let mut guest = harness.guest(&harness.gateway, CID).await;
    guest.write_all(request.as_bytes()).await.unwrap();
    String::from_utf8_lossy(&read_all(&mut guest).await).into_owned()
}

#[tokio::test]
async fn only_the_methods_and_paths_the_agents_use_reach_the_provider() {
    let (port, seen) = provider(None, mirror).await;
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    for (line, status) in [
        ("TRACE /anthropic/v1/messages", 403),
        ("TRACE /openai/v1/responses", 403),
        ("OPTIONS /anthropic/v1/messages", 403),
        ("OPTIONS *", 403),
        ("CONNECT api.anthropic.com:443", 403),
        ("PUT /anthropic/v1/messages", 403),
        ("DELETE /openai/v1/files/x", 403),
        ("PATCH /anthropic/v1/messages", 403),
        ("GET /anthropic/api/oauth/token", 403),
        ("GET /anthropic/", 403),
        ("POST /anthropic/v1/../admin", 403),
        ("POST /anthropic/v1/%2e%2e/admin", 403),
        ("POST /anthropic/v1/..;/admin", 403),
        ("POST /anthropic/v1/.;/x", 403),
        ("POST /anthropic/v1/%252e%252e/admin", 403),
        ("GET /anthropic/v1/%c0%ae%c0%ae/admin", 403),
        ("POST /anthropic/v1/x/..%00/y", 403),
        ("POST /openai/v1//responses", 403),
        ("GET /openai/api/hello", 403),
        ("GET /github/x", 404),
    ] {
        let request =
            format!("{line} HTTP/1.1\r\nHost: x\r\nx-api-key: placeholder\r\nConnection: close\r\n\r\n");
        let answer = raw(&harness, &request).await;
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{line}: {answer}");
        assert_no_key(&answer);
    }
    assert!(seen.lock().unwrap().is_empty(), "the provider was asked");
    // Refused again and again: logged once a minute, naming the sandbox.
    let entry = control.entry(Service::Gateway).await;
    assert_eq!((entry.outcome, entry.reason, entry.suppressed), (Outcome::Refused, Some(Reason::NoRoute), 0));
    assert_eq!(entry.sandbox.as_deref(), Some(SANDBOX));
    assert_eq!(entry.name.as_deref(), Some("TRACE /anthropic/v1/messages"));
    // What Claude Code and Codex send still passes, with the key; the
    // refusals above left out.
    for (line, target) in [
        ("GET /anthropic/v1/models", "/fake/v1/models"),
        ("POST /anthropic/v1/messages?beta=true", "/fake/v1/messages?beta=true"),
        ("HEAD /anthropic/api/hello", "/fake/api/hello"),
        ("POST /openai/v1/responses", "/fake/v1/responses"),
    ] {
        let request = format!("{line} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let answer = raw(&harness, &request).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{line}: {answer}");
        let entry = control.entry(Service::Gateway).await;
        assert_eq!((entry.outcome, entry.status), (Outcome::Ok, Some(200)), "{line}");
        assert_eq!(seen.lock().unwrap().last().unwrap().target, target);
    }
    assert_eq!(seen.lock().unwrap()[0].header("x-api-key"), Some(ANTHROPIC_KEY));
    assert_eq!(
        seen.lock().unwrap()[3].header("authorization"),
        Some(format!("Bearer {OPENAI_KEY}").as_str())
    );
}

/// Content-Length and Transfer-Encoding together, in either order: the
/// body is read chunked, the length dropped, and the guest's connection
/// closed after the one answer; a request hidden after the chunked body is
/// never read, and the provider gets no length that disagrees with a body.
#[tokio::test]
async fn a_request_with_both_lengths_smuggles_nothing() {
    let (port, seen) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let hidden = "0\r\n\r\nTRACE /anthropic/v1/x HTTP/1.1\r\nHost: x\r\n\r\n";
    for lengths in
        ["Content-Length: 4\r\nTransfer-Encoding: chunked", "Transfer-Encoding: chunked\r\nContent-Length: 4"]
    {
        let request = format!("POST /anthropic/v1/messages HTTP/1.1\r\nHost: x\r\n{lengths}\r\n\r\n{hidden}");
        let answer = raw(&harness, &request).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{lengths}: {answer}");
        assert_eq!(answer.matches("HTTP/1.1 ").count(), 1, "{lengths}: {answer}");
        assert!(answer.contains("connection: close"), "{lengths}: {answer}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for request in seen.iter() {
        assert_eq!((request.method.as_str(), request.body.as_slice()), ("POST", b"".as_slice()));
        assert!(request.header("content-length").is_none_or(|length| length == "0"), "{request:?}");
    }
}

/// A sandbox has at most so many gateway connections open; the one beyond
/// gets no answer, only an entry.
#[tokio::test]
async fn too_many_gateway_connections_are_refused() {
    let (port, _) = provider(None, |_| full(StatusCode::OK, "{}")).await;
    let (harness, mut control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut open = Vec::new();
    for _ in 0..GATEWAY_PER_SANDBOX {
        let mut guest = client(&harness, CID).await;
        // Answered: this connection holds its place.
        let response =
            guest.send_request(request("POST", "/anthropic/v1/messages", &[], "{}")).await.unwrap();
        assert_eq!(text(response).await.0, StatusCode::OK);
        open.push(guest);
    }
    let mut beyond = harness.guest(&harness.gateway, CID).await;
    let _ = beyond
        .write_all(b"POST /anthropic/v1/messages HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}")
        .await;
    assert!(read_all(&mut beyond).await.is_empty());
    loop {
        let entry = control.entry(Service::Gateway).await;
        if entry.reason == Some(Reason::TooMany) {
            assert_eq!(entry.sandbox.as_deref(), Some(SANDBOX));
            break;
        }
    }
}

#[tokio::test]
async fn an_unreachable_provider_is_a_bad_gateway_without_the_key() {
    let closed = closed_port().await;
    let (harness, mut control) =
        Harness::with_sandbox(closed_resolver(), local_upstreams(closed), false).await;
    let mut guest = client(&harness, CID).await;
    let headers = [("x-api-key", "zendiloos-gateway")];
    let (status, body) =
        text(guest.send_request(request("POST", "/anthropic/v1/messages", &headers, "{}")).await.unwrap())
            .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("cannot reach 127.0.0.1"), "{body}");
    assert_no_key(&body);
    let (status, body) =
        text(guest.send_request(request("POST", "/openai/v1/responses", &[], "{}")).await.unwrap()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains(r#""type":"server_error""#), "{body}");
    let entry = control.entry(Service::Gateway).await;
    assert_eq!((entry.outcome, entry.reason), (Outcome::Failed, Some(Reason::Unreachable)));
}

#[tokio::test]
async fn a_closed_provider_connection_is_opened_again() {
    // Each answer closes the provider's connection; the guest's stays.
    let (port, seen) = provider(None, |_| {
        let mut response = full(StatusCode::OK, "{}");
        response.headers_mut().insert("connection", "close".parse().unwrap());
        response
    })
    .await;
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), local_upstreams(port), false).await;
    let mut guest = client(&harness, CID).await;
    for _ in 0..3 {
        let response =
            guest.send_request(request("POST", "/anthropic/v1/messages", &[], "{}")).await.unwrap();
        assert_eq!(text(response).await.0, StatusCode::OK);
    }
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_provider_is_reached_over_tls() {
    let (port, seen) = provider(Some(test_acceptor()), |_| full(StatusCode::OK, "{}")).await;
    let upstream = Upstream::parse(&format!("https://localhost:{port}")).unwrap();
    let upstreams = Upstreams { anthropic: upstream.clone(), openai: upstream };
    let (harness, _control) = Harness::with_sandbox(closed_resolver(), upstreams, false).await;
    let mut guest = client(&harness, CID).await;
    let response = guest.send_request(request("POST", "/anthropic/v1/messages", &[], "{}")).await.unwrap();
    assert_eq!(text(response).await.0, StatusCode::OK);
    assert_eq!(seen.lock().unwrap()[0].header("x-api-key"), Some(ANTHROPIC_KEY));
    assert_eq!(seen.lock().unwrap()[0].header("host"), Some(format!("localhost:{port}").as_str()));
}

// --- the control socket -------------------------------------------------------------

#[tokio::test]
async fn the_control_socket_refuses_what_is_no_request() {
    let harness = Harness::start(closed_resolver(), local_upstreams(1)).await;
    let mut control = harness.control().await;
    control
        .send("{\"v\":1,\"type\":\"set_sandboxes\",\"sandboxes\":[{\"cid\":2,\"id\":\"0123456789ab\"}]}\n")
        .await;
    let Message::Error { message } = control.message().await else { panic!("no error") };
    assert!(message.contains("CID 2"), "{message}");
    control.send("{\"v\":7,\"type\":\"set_sandboxes\",\"sandboxes\":[]}\n").await;
    assert!(matches!(control.message().await, Message::Error { .. }));
    // Still there after errors.
    control.set(vec![sandbox(CID, SANDBOX, false)]).await;
    // A line without end: refused, and the connection ends.
    control.send(&"x".repeat(zendiloos_sandbox_proto::control::MAX_LINE + 2)).await;
    let Message::Error { message } = control.message().await else { panic!("no error") };
    assert!(message.contains("too long"), "{message}");
    let mut rest = String::new();
    assert_eq!(control.reader.read_line(&mut rest).await.unwrap(), 0);
}

#[tokio::test]
async fn every_control_client_gets_the_log() {
    let (harness, mut first) = Harness::with_sandbox(closed_resolver(), local_upstreams(1), false).await;
    let mut second = harness.control().await;
    let mut guest = harness.guest(&harness.connect, CID).await;
    guest.write_all(b"C 10.1.2.3 80\n").await.unwrap();
    assert_eq!(read_all(&mut guest).await, b"ERR closed_address\n");
    for control in [&mut first, &mut second] {
        let entry = control.entry(Service::Tcp).await;
        assert_eq!(entry.destination.as_deref(), Some("10.1.2.3:80"));
    }
}

// --- helpers ------------------------------------------------------------------------

/// A port on 127.0.0.1 nothing listens on.
async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    // Nothing takes it again before the test connects.
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    port
}

/// The test certificate authority (made for these tests alone, as
/// zendiloos-infra's), the certificate of `localhost` and `127.0.0.1` and
/// its key.
const CA: &str = "
MIIBnzCCAUWgAwIBAgIUGCNbQ8h7thaQ1r/Ripj9GZkoffEwCgYIKoZIzj0EAwIw
HDEaMBgGA1UEAwwRemVuZGlsb09TIHRlc3QgQ0EwIBcNMjYxMTA3MDkwOTA4WhgP
MjEyNjEwMTQwOTA5MDhaMBwxGjAYBgNVBAMMEXplbmRpbG9PUyB0ZXN0IENBMFkw
EwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE1ppAhYRSA7A9QCOlNBZJUmePXrq2dzct
xFbYFthucZPvq6f7PIst8xEvt4DL+gJxxrjJD0Mgu3Vp7GpbR094DaNjMGEwHQYD
VR0OBBYEFLgbWjwRFRvaTi7J9ka3DpxyU8pTMB8GA1UdIwQYMBaAFLgbWjwRFRva
Ti7J9ka3DpxyU8pTMA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgIEMAoG
CCqGSM49BAMCA0gAMEUCIG+q8/34KsSSLwGYE+DODwDU8+89yuQFTSThMrxVCEk3
AiEA7z+cZJZxm4KTY0+LGgy6TfVBXD30WCSIE+8448bO4CE=";

const SERVER: &str = "
MIIBxzCCAW2gAwIBAgIUV6jduiBcYULgPuJPAZ2/p9rpFgYwCgYIKoZIzj0EAwIw
HDEaMBgGA1UEAwwRemVuZGlsb09TIHRlc3QgQ0EwIBcNMjYxMTA3MDkwOTA4WhgP
MjEyNjEwMTQwOTA5MDhaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49
AgEGCCqGSM49AwEHA0IABPsHy9jy96E/qNROI4G1c3Qkrw4FyGQidMyDOLuCVwTi
HgBtxw67mdl1q9ngZqnka43wVlRNRJdM1XefxzcaYPmjgZIwgY8wGgYDVR0RBBMw
EYIJbG9jYWxob3N0hwR/AAABMAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQDAgeA
MBMGA1UdJQQMMAoGCCsGAQUFBwMBMB0GA1UdDgQWBBR7aRrWbyFBfTuxAajyv4Vk
gTleVzAfBgNVHSMEGDAWgBS4G1o8ERUb2k4uyfZGtw6cclPKUzAKBggqhkjOPQQD
AgNIADBFAiEAsbRDEBJmeoz8bk5jOKg1CPFv3gDx6FjkBK6cKqYN8b8CIDGf2UUi
i8jjnYUM5QYpuyQPHPu0Cyh0IlF952We3sKg";

const SERVER_KEY: &str = "
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgIEIA2qbnxcpMBLXU
E5V2g3RTqj1N1xqu0neObIsGe1+hRANCAAT7B8vY8vehP6jUTiOBtXN0JK8OBchk
InTMgzi7glcE4h4AbccOu5nZdavZ4Gap5GuN8FZUTUSXTNV3n8c3GmD5";

fn der(text: &str) -> Vec<u8> {
    let joined: String = text.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD.decode(joined).unwrap()
}

fn test_tls() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(der(CA))).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(tls)
}

fn test_acceptor() -> tokio_rustls::TlsAcceptor {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der(SERVER_KEY)));
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(der(SERVER))], key)
        .unwrap();
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

#[test]
fn the_systems_authorities_make_a_tls_configuration() {
    let tls = zendiloos_sandbox_relay::system_tls();
    assert!(tls.alpn_protocols.is_empty());
}
