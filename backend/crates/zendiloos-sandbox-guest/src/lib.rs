//! zendiloos-sandbox-guest: the guest tools of a sandbox
//! (docs/architecture.md, 4.18), run as root in every sandbox from the
//! tools disk, which zendiloOS makes from what its package ships in
//! `/usr/lib/zendiloos/sandbox-guest/`:
//!
//! - [`config`]: the sandbox's configuration from fw_cfg, applied;
//! - [`network`] and [`forward`]: no network card, so a dummy route,
//!   nftables' redirect, and every TCP connection, DNS query and gateway
//!   request over vsock to the relay on the host;
//! - [`terminal`]: the windows of the terminal channel, each a tmux
//!   session's client as the agent's account;
//! - [`agent`]: the sandbox's agent installed from its publisher, brought
//!   up to date, and the command run at start.
//!
//! Nothing in the guest is a boundary: the guest is the agent's, root
//! included. The relay decides; the guest tools only must not break on
//! bad input.

use std::path::Path;

use anyhow::bail;
use zendiloos_exec::Program;

pub mod agent;
pub mod config;
pub mod files;
pub mod forward;
pub mod network;
pub mod stream;
pub mod systemd;
pub mod terminal;

/// A program of the guest's system, wherever Debian puts it.
pub fn program(name: &str) -> anyhow::Result<Program> {
    for folder in ["/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
        let path = Path::new(folder).join(name);
        if path.is_file() {
            return Ok(Program::new(path)?);
        }
    }
    bail!("{name} is not installed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_found_where_debian_puts_them() {
        assert!(program("sh").unwrap().path().is_absolute());
        assert!(program("no-such-program-here").is_err());
    }
}
