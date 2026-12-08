//! zendiloos-sandbox-relay: the sandboxes' one way out (docs/architecture.md,
//! 4.18). A sandbox has no network card; its guest tools hand every TCP
//! connection, every DNS query and every request to the key gateway to this
//! process over vsock, which knows each sandbox by its CID:
//!
//! - TCP ([`zendiloos_sandbox_proto::CONNECT_PORT`]): to public IPv4
//!   addresses only, never the host's own, its networks or those it has
//!   routes or routing rules to but what is opened to the sandbox (the
//!   host itself only on a port named, never its own services'), bytes
//!   carried as they are (TLS is never opened);
//! - DNS ([`zendiloos_sandbox_proto::DNS_PORT`]): the question asked of the
//!   host's resolver, AAAA answered empty;
//! - the gateway ([`zendiloos_sandbox_proto::GATEWAY_PORT`]): plain HTTP
//!   from the guest, made an HTTPS request to the provider with the
//!   sandbox's key, which never enters the guest; only the methods and
//!   paths the agents use;
//! - the control socket: zendiloosd names the running sandboxes, their
//!   keys and openings and the host's services' ports, and reads the
//!   connection log.
//!
//! The services are generic over the stream ([`listener::Listener`]), so
//! the tests run them over Unix sockets where there is no vsock.

use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use zendiloos_sandbox_proto::address::Network;

use crate::connections::ConnectionLog;
use crate::listener::{Incoming, Listener};
use crate::policy::Policy;
use crate::registry::{Limit, Registry};

pub mod connections;
pub mod listener;
pub mod netlink;
pub mod policy;
pub mod registry;
pub mod sniff;
pub mod stream;

mod connect;
mod control;
mod dns;
mod gateway;
mod metered;

pub use dns::resolver_from;
pub use gateway::{Upstream, Upstreams};

/// The control socket, as `zendiloos-sandbox-relay.socket` makes it: the
/// relay's group's (zendiloosd's) and root's.
pub const CONTROL_SOCKET: &str = "/run/zendiloos-sandbox-relay/control.sock";

/// What the relay is set up with.
pub struct Config {
    /// The host's resolver, asked for the sandboxes' DNS queries.
    pub resolver: SocketAddr,
    /// Where the gateway's routes go: the providers' APIs, or a test's
    /// stand-in.
    pub upstreams: Upstreams,
    /// TLS to the providers.
    pub tls: Arc<rustls::ClientConfig>,
    /// Destinations open despite the rules, for tests with no public server
    /// at hand; the program never sets any.
    pub open_for_tests: Vec<Network>,
}

/// Connections of one service a sandbox may have open at once; DNS's is
/// the guest tools' too, so they wait rather than be refused.
pub const TCP_PER_SANDBOX: usize = 1024;
pub const DNS_PER_SANDBOX: usize = zendiloos_sandbox_proto::dns::MAX_STREAMS;
pub const GATEWAY_PER_SANDBOX: usize = 64;

/// How long the guest tools may take to say where a connection goes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Relay {
    registry: Registry,
    policy: Policy,
    log: ConnectionLog,
    resolver: RwLock<SocketAddr>,
    upstreams: Upstreams,
    tls: Arc<rustls::ClientConfig>,
    tcp_limit: Arc<Limit>,
    dns_limit: Arc<Limit>,
    gateway_limit: Arc<Limit>,
}

impl Relay {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            registry: Registry::default(),
            policy: Policy::new(config.open_for_tests),
            log: ConnectionLog::default(),
            resolver: RwLock::new(config.resolver),
            upstreams: config.upstreams,
            tls: config.tls,
            tcp_limit: Limit::new(TCP_PER_SANDBOX),
            dns_limit: Limit::new(DNS_PER_SANDBOX),
            gateway_limit: Limit::new(GATEWAY_PER_SANDBOX),
        })
    }

    /// The host's addresses and networks and the networks it has routes or
    /// routing rules to, which no sandbox reaches but where one is opened
    /// to it. Until they are set once, the relay lets no connection through.
    pub fn set_host_networks(&self, host: netlink::HostNetworks) {
        self.policy.set_host_networks(host);
    }

    pub fn set_resolver(&self, resolver: SocketAddr) {
        *self.resolver.write().unwrap_or_else(PoisonError::into_inner) = resolver;
    }

    fn resolver(&self) -> SocketAddr {
        *self.resolver.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The guests' TCP connections, until the listener ends.
    pub async fn serve_connect<L: Listener>(self: Arc<Self>, listener: L) {
        serve(listener, move |incoming| connect::handle(Arc::clone(&self), incoming)).await;
    }

    /// The guests' DNS queries, until the listener ends.
    pub async fn serve_dns<L: Listener>(self: Arc<Self>, listener: L) {
        serve(listener, move |incoming| dns::handle(Arc::clone(&self), incoming)).await;
    }

    /// The gateway, until the listener ends.
    pub async fn serve_gateway<L: Listener>(self: Arc<Self>, listener: L) {
        serve(listener, move |incoming| gateway::handle(Arc::clone(&self), incoming)).await;
    }

    /// The control socket's clients: zendiloosd, and root. Runs as long as
    /// the listener does.
    pub async fn serve_control(self: Arc<Self>, listener: tokio::net::UnixListener) {
        // What the connection log left out of a peer that made too much is
        // said as long as there are clients to hear it.
        let saying = {
            let relay = Arc::clone(&self);
            tokio::spawn(async move { relay.log.say_dropped_for_good().await })
        };
        control::serve(self, listener).await;
        saying.abort();
    }
}

/// TLS to the providers: rustls with ring and the system's certificate
/// authorities (`ca-certificates`), read once.
pub fn system_tls() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    for error in &found.errors {
        tracing::warn!(%error, "tls: cannot read a certificate authority");
    }
    let (added, _) = roots.add_parsable_certificates(found.certs);
    if added == 0 {
        tracing::warn!("tls: no certificate authorities found; is ca-certificates installed?");
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map(|builder| builder.with_root_certificates(roots).with_no_client_auth())
        .unwrap_or_else(|_| unreachable!("ring supports the default protocol versions"));
    Arc::new(tls)
}

/// Takes connections and gives each a task of its own.
async fn serve<L, F, T>(mut listener: L, handle: F)
where
    L: Listener,
    F: Fn(Incoming<L::Stream>) -> T,
    T: Future<Output = ()> + Send + 'static,
{
    loop {
        match listener.accept().await {
            Ok(Some(incoming)) => {
                tokio::spawn(handle(incoming));
            }
            Ok(None) => return,
            Err(error) => {
                // No descriptors left, or a peer gone before it was taken:
                // a moment later it may work again.
                tracing::warn!(%error, "cannot take a connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}
