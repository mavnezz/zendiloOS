//! zendiloos-sandbox-relay: the sandboxes' one way out. Listens on vsock
//! for the guests and on its control socket for zendiloosd
//! (docs/architecture.md, 4.18). Wires the parts together; they live in the
//! library.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use listenfd::ListenFd;
use tokio::signal::unix::{SignalKind, signal};
use zendiloos_sandbox_proto::{CONNECT_PORT, DNS_PORT, GATEWAY_PORT};
use zendiloos_sandbox_relay::stream::VsockListener;
use zendiloos_sandbox_relay::{CONTROL_SOCKET, Config, Relay, Upstreams, netlink, resolver_from, system_tls};

#[derive(Parser)]
#[command(version, about = "The sandboxes' one way out: TCP, DNS and the key gateway over vsock")]
struct Cli {
    /// The control socket, unless systemd passes it
    #[arg(long, value_name = "PATH", default_value = CONTROL_SOCKET)]
    control: PathBuf,
    /// The resolver the sandboxes' DNS queries go to [default: the first
    /// name server in /etc/resolv.conf, read again every 30 seconds]
    #[arg(long, value_name = "ADDRESS:PORT")]
    resolver: Option<SocketAddr>,
}

/// How often the host's addresses and resolver are read again.
const REFRESH: Duration = Duration::from_secs(30);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    zendiloos_logging::init("info", zendiloos_logging::Format::Text)?;
    let relay = Relay::new(Config {
        resolver: cli.resolver.unwrap_or_else(system_resolver),
        upstreams: Upstreams::providers(),
        tls: system_tls(),
        open_for_tests: Vec::new(),
    });
    refresh(&relay, cli.resolver.is_none()).await;

    // vsock first: once a client hears the hello, the guests can connect.
    let listen =
        |port| VsockListener::bind(port).with_context(|| format!("cannot listen on vsock port {port}"));
    let (connect, dns, gateway) = (listen(CONNECT_PORT)?, listen(DNS_PORT)?, listen(GATEWAY_PORT)?);
    let control = control_listener(&cli.control)?;
    tokio::spawn(Arc::clone(&relay).serve_connect(connect));
    tokio::spawn(Arc::clone(&relay).serve_dns(dns));
    tokio::spawn(Arc::clone(&relay).serve_gateway(gateway));
    tokio::spawn(Arc::clone(&relay).serve_control(control));
    tracing::info!("listening on vsock ports {CONNECT_PORT}, {DNS_PORT} and {GATEWAY_PORT}");

    let refreshing = Arc::clone(&relay);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REFRESH).await;
            refresh(&refreshing, cli.resolver.is_none()).await;
        }
    });

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    tracing::info!("stopping");
    Ok(())
}

/// The host's addresses and networks; the resolver too, unless one was
/// given.
async fn refresh(relay: &Relay, resolver: bool) {
    match tokio::task::spawn_blocking(netlink::host_networks).await {
        Ok(Ok(networks)) => relay.set_host_networks(networks),
        Ok(Err(error)) => {
            tracing::warn!(%error, "cannot read the host's addresses; the last ones known stay")
        }
        Err(error) => tracing::warn!(%error, "cannot read the host's addresses"),
    }
    if resolver {
        relay.set_resolver(system_resolver());
    }
}

/// The first name server of `/etc/resolv.conf`, or the local one.
fn system_resolver() -> SocketAddr {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|text| resolver_from(&text))
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 53)))
}

/// The socket systemd passes (`zendiloos-sandbox-relay.socket`), or one
/// made at `path` (a stale one there removed).
fn control_listener(path: &Path) -> anyhow::Result<tokio::net::UnixListener> {
    if let Some(listener) = ListenFd::from_env().take_unix_listener(0)? {
        listener.set_nonblocking(true)?;
        return Ok(tokio::net::UnixListener::from_std(listener)?);
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("cannot remove {}", path.display())),
    }
    tokio::net::UnixListener::bind(path).with_context(|| format!("cannot listen on {}", path.display()))
}
