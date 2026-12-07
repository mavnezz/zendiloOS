//! zendiloos-sandbox-guest: the guest tools, one program for the units in
//! `/opt/zendiloos-guest/` (docs/architecture.md, 4.18). Wires the parts
//! together; they live in the library.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use zendiloos_sandbox_guest::agent::{self, Agent};
use zendiloos_sandbox_guest::config::{self, Root};
use zendiloos_sandbox_guest::forward::{self, TRANSPARENT_PORT};
use zendiloos_sandbox_guest::network::{self, Programs};
use zendiloos_sandbox_guest::stream::Vsock;
use zendiloos_sandbox_guest::terminal::{self, AgentLink, Tmux};
use zendiloos_sandbox_guest::{program, systemd};
use zendiloos_sandbox_proto::{DNS_PORT, GATEWAY_PORT};

#[derive(Parser)]
#[command(version, about = "The guest tools of a zendiloOS sandbox")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Apply the sandbox's configuration from fw_cfg: host name, time zone,
    /// environment, Codex's provider
    Config {
        #[arg(long, default_value = config::FW_CFG)]
        from: PathBuf,
    },
    /// Set up the network and carry it over vsock to the relay
    Network,
    /// Serve the terminal channel: a tmux client per window; install the
    /// sandbox's agent or bring it up to date, and start the command run at
    /// start
    Terminal {
        #[arg(long, default_value = terminal::PORT)]
        port: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    zendiloos_logging::init("info", zendiloos_logging::Format::Text)?;
    match cli.command {
        Command::Config { from } => {
            let modprobe = program("modprobe").ok();
            let config = config::read(modprobe.as_ref(), &from).await?;
            let set_hostname = |name: &str| rustix::system::sethostname(name.as_bytes()).map_err(Into::into);
            config::apply(&config, &Root::new("/"), &set_hostname)?;
            tracing::info!(name = config.name, agent = ?config.agent, "configuration applied");
        }
        Command::Network => network().await?,
        Command::Terminal { port } => terminal(&port).await?,
    }
    Ok(())
}

async fn network() -> anyhow::Result<()> {
    network::set_up(&Programs::find()?, Path::new("/etc/resolv.conf")).await?;
    let any = |port| SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    let loopback = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listen = |address| async move {
        TcpListener::bind(address).await.with_context(|| format!("cannot listen on {address}"))
    };
    // Redirected connections arrive on the address of the interface they
    // came in by (a Docker bridge's): every address.
    let transparent = listen(any(TRANSPARENT_PORT)).await?;
    let gateway = listen(loopback(GATEWAY_PORT as u16)).await?;
    let dns_tcp = listen(loopback(53)).await?;
    let dns_udp = forward::dns_sockets(53).context("cannot listen on UDP port 53")?;
    let vsock = Arc::new(Vsock);
    let dns_streams = forward::dns_streams();
    tokio::spawn(forward::serve_transparent(transparent, Arc::clone(&vsock), forward::original_destination));
    tokio::spawn(forward::serve_spliced(gateway, Arc::clone(&vsock), GATEWAY_PORT, None));
    tokio::spawn(forward::serve_spliced(
        dns_tcp,
        Arc::clone(&vsock),
        DNS_PORT,
        Some(Arc::clone(&dns_streams)),
    ));
    tokio::spawn(forward::serve_dns(dns_udp, vsock, dns_streams));
    systemd::notify_ready();
    tracing::info!("the network goes over vsock to the relay");
    std::future::pending::<()>().await;
    Ok(())
}

async fn terminal(port: &Path) -> anyhow::Result<()> {
    // The account, variables and agent the configuration names; the
    // account `agent`, no variables and no agent if there is none.
    let config = match config::read(None, Path::new(config::FW_CFG)).await {
        Ok(config) => Some(config),
        Err(error) => {
            tracing::warn!(%error, "no configuration: the terminal is the account agent's");
            None
        }
    };
    let (account, variables) = match &config {
        Some(config) => (config.account.clone(), config.environment.clone()),
        None => ("agent".to_owned(), BTreeMap::new()),
    };
    let home = std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| agent::home_of(&passwd, &account))
        .unwrap_or_else(|| PathBuf::from("/home").join(&account));
    let installed = config.as_ref().and_then(|config| Agent::of(config.agent));
    let tmux = Tmux::new(&account, &variables)?.with_agent(installed.map(|agent| home.join(agent.program())));
    // The agent installed or brought up to date, and the command run at
    // start, beside the channel: its windows open meanwhile.
    let (status, statuses) = tokio::sync::watch::channel(None);
    let (again, asked) = tokio::sync::mpsc::channel(1);
    let run_at_start = config.as_ref().and_then(|config| config.run_at_start.clone());
    let installer = agent::Installer::new(installed, &account, home, tmux.clone(), run_at_start)?;
    tokio::spawn(installer.run(status, asked));
    let link = AgentLink { status: statuses, again };
    terminal::serve_port(port, Arc::new(tmux), Some(link)).await?;
    Ok(())
}
