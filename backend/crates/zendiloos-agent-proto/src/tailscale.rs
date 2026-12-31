//! Tailscale: the NAS as a device of its owner's Tailscale network, as the
//! agent reads it from `tailscale status --json`.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// The network interface tailscaled makes, always the same.
pub const TAILSCALE_INTERFACE: &str = "tailscale0";

/// Where tailscaled stands, as it says itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TailscaleState {
    /// Its service does not answer.
    NotRunning,
    /// Not signed in, or its key has expired.
    NeedsLogin,
    /// Signed in, but the network's owner must approve the device first.
    NeedsApproval,
    /// Signed in, and disconnected on purpose.
    Stopped,
    Starting,
    Connected,
}

/// Another device of the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleDevice {
    /// Its name in the network, `phone.tail1234.ts.net`, or what it calls
    /// itself where it has none.
    pub name: String,
    pub os: String,
    pub addresses: Vec<IpAddr>,
    pub online: bool,
    /// When it was last there, in RFC 3339 as tailscaled says it; none
    /// where it does not.
    pub last_seen: Option<String>,
    /// The account it belongs to.
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleStatus {
    pub state: TailscaleState,
    /// The page to sign the NAS in at, once one was asked for.
    pub sign_in_url: Option<String>,
    /// The NAS's name in the network, `nas.tail1234.ts.net`.
    pub name: Option<String>,
    pub addresses: Vec<IpAddr>,
    /// The network's name, as Tailscale shows it.
    pub network: Option<String>,
    /// The account the NAS was signed in with.
    pub account: Option<String>,
    /// When the NAS's key expires, in RFC 3339; none for one that does not.
    pub key_expires_at: Option<String>,
    pub key_expired: bool,
    /// What Tailscale itself complains about.
    pub problems: Vec<String>,
    pub devices: Vec<TailscaleDevice>,
}

impl TailscaleStatus {
    /// Nothing but a state.
    pub fn only(state: TailscaleState) -> Self {
        Self {
            state,
            sign_in_url: None,
            name: None,
            addresses: Vec::new(),
            network: None,
            account: None,
            key_expires_at: None,
            key_expired: false,
            problems: Vec::new(),
            devices: Vec::new(),
        }
    }
}
