//! Tailscale: connects the NAS to its owner's network and reads where it
//! stands (docs/architecture.md, 4.19). The App Center's plugin installs it
//! ([`crate::packages`]).
//!
//! tailscaled does the work in a unit of its own; the agent only runs its
//! command line, which speaks to it over a socket in `/run` and needs no
//! network. The settings are fixed: the NAS takes neither name servers nor
//! routes from the network and offers no routes, no exit and no SSH of
//! Tailscale's, so that it is reached itself and nothing beyond it.
//!
//! Signing in is done by the owner in their browser: `tailscale up` has
//! tailscaled fetch the address of a page for that and then waits for it to
//! be used. It is given a few seconds, for a machine that is signed in
//! already or an address that comes at once; the state tells what came of
//! it, also later.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use serde::Deserialize;
use zendiloos_agent_proto::{Response, TailscaleDevice, TailscaleState, TailscaleStatus};
use zendiloos_exec::{Limits, Program};

use crate::config::Tools;
use crate::operations::OperationError;

/// A network of a few hundred devices, each about a kilobyte.
const LIMITS: Limits = Limits { timeout: Duration::from_secs(20), max_stdout: 8 * 1024 * 1024 };
/// Devices passed on at most.
const MAX_DEVICES: usize = 500;
/// How long `tailscale up` waits for the NAS to be connected.
const WAIT: &str = "--timeout=6s";
/// What it says when that was not enough, which is no failure.
const WAITED: &str = "timeout waiting";

/// What zendiloOS holds the NAS to, given in full: signing in takes no
/// setting left from before.
const SETTINGS: &[&str] =
    &["--reset", "--accept-dns=false", "--accept-routes=false", "--ssh=false", "--advertise-exit-node=false"];
/// The same for a NAS that is signed in, whose other settings stay (the
/// server that coordinates its network among them, which `up` refuses to
/// change without signing in anew).
const KEPT_SETTINGS: &[&str] = &[
    "set",
    "--accept-dns=false",
    "--accept-routes=false",
    "--ssh=false",
    "--advertise-exit-node=false",
    "--advertise-routes=",
];

#[derive(Debug)]
pub(crate) struct Tailscale {
    tailscale: Program,
    tailscaled: Program,
    systemctl: Program,
}

/// `tailscale status --json`, as far as it is used.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Told {
    backend_state: String,
    #[serde(rename = "AuthURL")]
    auth_url: String,
    #[serde(rename = "Self")]
    this: Option<Peer>,
    health: Option<Vec<String>>,
    current_tailnet: Option<Tailnet>,
    peer: Option<HashMap<String, Peer>>,
    user: Option<HashMap<String, User>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Peer {
    host_name: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "OS")]
    os: String,
    #[serde(rename = "UserID")]
    user_id: i64,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    online: bool,
    last_seen: Option<String>,
    key_expiry: Option<String>,
    expired: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Tailnet {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct User {
    login_name: String,
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// A name without the dot DNS ends it with.
fn dns_name(name: &str) -> Option<String> {
    some(name.trim_end_matches('.'))
}

/// A page to open in a browser: nothing but `https`, as it becomes a link.
fn page(url: &str) -> Option<String> {
    let plain = url.len() <= 512 && url.bytes().all(|b| b.is_ascii_graphic() && !b"\"'<>`\\".contains(&b));
    (url.starts_with("https://") && plain).then(|| url.to_owned())
}

/// What `tailscale status --json` printed, in zendiloOS's words.
pub fn status(json: &[u8]) -> Result<TailscaleStatus, serde_json::Error> {
    let told: Told = serde_json::from_slice(json)?;
    let state = match told.backend_state.as_str() {
        "Running" => TailscaleState::Connected,
        "Stopped" => TailscaleState::Stopped,
        "NeedsLogin" => TailscaleState::NeedsLogin,
        "NeedsMachineAuth" => TailscaleState::NeedsApproval,
        // NoState, just started; Starting; InUseOtherUser is Windows'.
        _ => TailscaleState::Starting,
    };
    let users = told.user.unwrap_or_default();
    let account = |id: i64| {
        users
            .get(&id.to_string())
            .and_then(|user| some(&user.login_name))
            .filter(|name| name != "tagged-devices")
    };
    let this = told.this.unwrap_or_default();
    let mut devices: Vec<TailscaleDevice> = told
        .peer
        .unwrap_or_default()
        .into_values()
        .map(|peer| TailscaleDevice {
            name: dns_name(&peer.dns_name).unwrap_or(peer.host_name),
            os: peer.os,
            addresses: peer.addresses.unwrap_or_default(),
            online: peer.online,
            last_seen: peer.last_seen,
            account: account(peer.user_id),
        })
        .collect();
    devices.sort_by(|a, b| (!a.online, &a.name).cmp(&(!b.online, &b.name)));
    devices.truncate(MAX_DEVICES);
    // It calls being disconnected or signed out a problem, too.
    let problems = match state {
        TailscaleState::Connected | TailscaleState::Starting => told.health.unwrap_or_default(),
        _ => Vec::new(),
    };
    Ok(TailscaleStatus {
        state,
        sign_in_url: page(&told.auth_url).filter(|_| state == TailscaleState::NeedsLogin),
        name: dns_name(&this.dns_name),
        addresses: this.addresses.unwrap_or_default(),
        network: told.current_tailnet.and_then(|tailnet| some(&tailnet.name)),
        account: account(this.user_id),
        key_expires_at: this.key_expiry,
        key_expired: this.expired,
        problems,
        devices,
    })
}

impl Tailscale {
    pub(crate) fn new(tools: &Tools) -> Result<Self, zendiloos_exec::ExecError> {
        Ok(Self {
            tailscale: Program::new(&tools.tailscale)?,
            tailscaled: Program::new(&tools.tailscaled)?,
            systemctl: Program::new(&tools.systemctl)?,
        })
    }

    fn installed(&self) -> bool {
        self.tailscale.path().exists() && self.tailscaled.path().exists()
    }

    fn needed(&self) -> Result<(), OperationError> {
        if self.installed() {
            Ok(())
        } else {
            Err(OperationError::Setup("Tailscale is not installed".into()))
        }
    }

    pub(crate) async fn state(&self) -> Result<Response, OperationError> {
        if !self.installed() {
            return Ok(Response::Tailscale { installed: false, node: None });
        }
        Ok(Response::Tailscale { installed: true, node: Some(self.status().await?) })
    }

    async fn status(&self) -> Result<TailscaleStatus, OperationError> {
        let output = zendiloos_exec::run(&self.tailscale, ["status", "--json"], LIMITS).await?;
        if output.stdout.is_empty() {
            // Its service does not run, or does not answer.
            tracing::debug!(complaint = output.stderr.trim(), "tailscale: no state");
            return Ok(TailscaleStatus::only(TailscaleState::NotRunning));
        }
        status(&output.stdout)
            .map_err(|error| OperationError::Failed(format!("tailscale status cannot be read: {error}")))
    }

    async fn run(&self, args: &[&str]) -> Result<(), OperationError> {
        let output = zendiloos_exec::run(&self.tailscale, args, LIMITS).await?;
        if output.status.success() || output.stderr.contains(WAITED) {
            return Ok(());
        }
        let action = args.first().copied().unwrap_or_default();
        Err(OperationError::Failed(format!("tailscale {action}: {}", output.stderr.trim())))
    }

    pub(crate) async fn connect(&self) -> Result<Response, OperationError> {
        self.needed()?;
        let mut before = self.status().await?.state;
        if before == TailscaleState::NotRunning {
            // Stopped by hand, or it failed: its package starts it at boot.
            let started =
                zendiloos_exec::run(&self.systemctl, ["start", "tailscaled.service"], LIMITS).await?;
            if !started.status.success() {
                return Err(OperationError::Failed(format!("tailscaled: {}", started.stderr.trim())));
            }
            before = self.status().await?.state;
        }
        if matches!(before, TailscaleState::NeedsLogin | TailscaleState::NotRunning) {
            let mut args = vec!["up", WAIT];
            args.extend(SETTINGS);
            self.run(&args).await?;
        } else {
            self.run(KEPT_SETTINGS).await?;
            self.run(&["up", WAIT]).await?;
        }
        self.state().await
    }

    pub(crate) async fn disconnect(&self) -> Result<Response, OperationError> {
        self.needed()?;
        self.run(&["down"]).await?;
        self.state().await
    }

    pub(crate) async fn sign_out(&self) -> Result<Response, OperationError> {
        self.needed()?;
        self.run(&["logout"]).await?;
        self.state().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONNECTED: &str = r#"{
        "Version": "1.106.6", "TUN": true, "BackendState": "Running", "AuthURL": "",
        "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"],
        "Self": {"HostName": "nas", "DNSName": "nas.tail1234.ts.net.", "OS": "linux", "UserID": 7,
            "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"], "Online": true,
            "LastSeen": "0001-01-01T00:00:00Z", "KeyExpiry": "2027-06-30T08:00:00Z"},
        "Health": ["Tailscale can't reach the configured DNS servers."],
        "CurrentTailnet": {"Name": "someone@example.org", "MagicDNSSuffix": "tail1234.ts.net"},
        "Peer": {
            "nodekey:1": {"HostName": "phone", "DNSName": "phone.tail1234.ts.net.", "OS": "iOS", "UserID": 7,
                "TailscaleIPs": ["100.64.0.2"], "Online": false, "LastSeen": "2026-12-30T10:00:00Z"},
            "nodekey:2": {"HostName": "zebra", "DNSName": "", "OS": "windows", "UserID": 9,
                "TailscaleIPs": null, "Online": true}
        },
        "User": {"7": {"ID": 7, "LoginName": "someone@example.org"}, "9": {"ID": 9, "LoginName": "tagged-devices"}}
    }"#;

    #[test]
    fn a_connected_nas_names_its_network_its_key_and_the_devices() {
        let told = status(CONNECTED.as_bytes()).unwrap();
        assert_eq!(told.state, TailscaleState::Connected);
        assert_eq!(told.name.as_deref(), Some("nas.tail1234.ts.net"));
        assert_eq!(told.network.as_deref(), Some("someone@example.org"));
        assert_eq!(told.account.as_deref(), Some("someone@example.org"));
        assert_eq!(told.key_expires_at.as_deref(), Some("2027-06-30T08:00:00Z"));
        assert_eq!(told.addresses.len(), 2);
        assert_eq!(told.problems.len(), 1);
        // Those there now first.
        let names: Vec<&str> = told.devices.iter().map(|device| device.name.as_str()).collect();
        assert_eq!(names, ["zebra", "phone.tail1234.ts.net"]);
        assert_eq!(told.devices[0].account, None, "a tag, not a person");
        assert_eq!(told.devices[1].last_seen.as_deref(), Some("2026-12-30T10:00:00Z"));
    }

    #[test]
    fn the_page_to_sign_in_at_is_told_only_while_it_is_needed() {
        let with = |state: &str, url: &str| {
            let json = format!(
                r#"{{"BackendState": "{state}", "AuthURL": "{url}", "TailscaleIPs": null, "Self": null,
                    "Health": ["Tailscale is stopped."], "CurrentTailnet": null, "Peer": null, "User": null}}"#
            );
            status(json.as_bytes()).unwrap()
        };
        let login = "https://login.tailscale.com/a/1b2c3d";
        assert_eq!(with("NeedsLogin", login).sign_in_url.as_deref(), Some(login));
        assert!(with("NeedsLogin", login).problems.is_empty(), "not signed in is a state, no problem");
        assert_eq!(with("Running", login).sign_in_url, None);
        for bad in ["javascript:alert(1)", "http://login.example.org/a", "https://a/<b>"] {
            assert_eq!(with("NeedsLogin", bad).sign_in_url, None, "{bad}");
        }
        assert_eq!(with("Stopped", "").state, TailscaleState::Stopped);
        assert_eq!(with("NeedsMachineAuth", "").state, TailscaleState::NeedsApproval);
        assert_eq!(with("NoState", "").state, TailscaleState::Starting);
    }
}
