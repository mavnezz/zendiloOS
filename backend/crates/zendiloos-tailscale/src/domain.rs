//! Where the NAS stands in its Tailscale network, and when the expiry of
//! its key is to be told.

use std::net::IpAddr;

use zendiloos_kernel::Timestamp;

const DAY: i64 = 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Tailscale's service does not answer.
    NotRunning,
    /// Not signed in, or the key has expired.
    SignedOut,
    /// Signed in, but the network's owner must approve the NAS first.
    NeedsApproval,
    /// Signed in, and disconnected on purpose.
    Disconnected,
    Connecting,
    Connected,
}

/// Another device of the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub os: String,
    pub addresses: Vec<IpAddr>,
    pub online: bool,
    /// When it was last there; none where that is not known.
    pub last_seen: Option<Timestamp>,
    pub account: Option<String>,
}

/// The NAS in its network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub state: State,
    /// The page to sign the NAS in at.
    pub sign_in_url: Option<String>,
    /// Its name in the network.
    pub name: Option<String>,
    pub addresses: Vec<IpAddr>,
    pub network: Option<String>,
    pub account: Option<String>,
    /// None for a key that does not expire.
    pub key_expires_at: Option<Timestamp>,
    pub key_expired: bool,
    /// What Tailscale itself complains about.
    pub problems: Vec<String>,
    pub devices: Vec<Device>,
}

impl Node {
    /// Nothing but a state.
    pub fn only(state: State) -> Self {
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

/// How near the key's end is, the nearer the greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Within 14 days.
    Soon,
    /// Within 3 days.
    VerySoon,
    Expired,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Soon => "soon",
            Self::VerySoon => "very_soon",
            Self::Expired => "expired",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Soon, Self::VerySoon, Self::Expired].into_iter().find(|stage| stage.as_str() == text)
    }

    fn of(expires_at: Timestamp, now: Timestamp) -> Option<Self> {
        match expires_at.unix_seconds() - now.unix_seconds() {
            ..=0 => Some(Self::Expired),
            left if left <= 3 * DAY => Some(Self::VerySoon),
            left if left <= 14 * DAY => Some(Self::Soon),
            _ => None,
        }
    }
}

/// The key's expiry as last seen, and what of it was told. Kept across
/// starts, so that each stage is told once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Watched {
    pub expires_at: Option<Timestamp>,
    pub told: Option<Stage>,
}

impl Watched {
    /// What is to be kept after a look at `node`, and the stage to tell
    /// now, if one was reached since the last look.
    pub fn look(self, node: &Node, now: Timestamp) -> (Self, Option<Stage>) {
        let expires_at = match (node.key_expires_at, node.state) {
            (Some(at), _) => Some(at),
            // Connected with a key that does not expire (any more).
            (None, State::Connected) => None,
            // Tailscale no longer says when: the one seen last counts.
            (None, _) => self.expires_at,
        };
        // Signed in anew, the key has another end: all stages lie ahead.
        let told = self.told.filter(|_| self.expires_at == expires_at);
        let Some(at) = expires_at else {
            return (Self::default(), None);
        };
        let reached = if node.key_expired { Some(Stage::Expired) } else { Stage::of(at, now) };
        let news = reached.filter(|stage| told.is_none_or(|told| *stage > told));
        (Self { expires_at, told: news.or(told) }, news)
    }
}

/// Days until `at`, a day begun counted whole.
pub fn days_until(at: Timestamp, now: Timestamp) -> i64 {
    let left = at.unix_seconds() - now.unix_seconds();
    (left.max(0) + DAY - 1) / DAY
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: i64 = 200 * DAY;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_unix_seconds(seconds)
    }

    fn node(state: State, expires: Option<i64>) -> Node {
        Node { key_expires_at: expires.map(at), ..Node::only(state) }
    }

    #[test]
    fn each_stage_is_told_once_and_a_skipped_one_not_at_all() {
        let connected = node(State::Connected, Some(END));
        let (kept, news) = Watched::default().look(&connected, at(END - 20 * DAY));
        assert_eq!(news, None);
        let (kept, news) = kept.look(&connected, at(END - 14 * DAY));
        assert_eq!(news, Some(Stage::Soon));
        assert_eq!(kept.look(&connected, at(END - 5 * DAY)), (kept, None));
        let (kept, news) = kept.look(&connected, at(END - 2 * DAY));
        assert_eq!(news, Some(Stage::VerySoon));
        let (kept, news) = kept.look(&connected, at(END));
        assert_eq!(news, Some(Stage::Expired));
        assert_eq!(kept.look(&connected, at(END + DAY)).1, None);

        // Off for weeks: only what is true now.
        let (_, news) = Watched::default().look(&connected, at(END - DAY));
        assert_eq!(news, Some(Stage::VerySoon));
    }

    #[test]
    fn an_expired_key_is_told_though_tailscale_forgets_its_end() {
        let kept = Watched { expires_at: Some(at(END)), told: Some(Stage::VerySoon) };
        let (kept, news) = kept.look(&node(State::SignedOut, None), at(END + 60));
        assert_eq!(news, Some(Stage::Expired));
        assert_eq!(kept.expires_at, Some(at(END)));
        // It says so itself, whatever this machine's clock says.
        let expired = Node { key_expired: true, ..node(State::SignedOut, Some(END)) };
        assert_eq!(Watched::default().look(&expired, at(0)).1, Some(Stage::Expired));
    }

    #[test]
    fn a_new_key_begins_anew_and_one_without_end_is_never_told() {
        let kept = Watched { expires_at: Some(at(END)), told: Some(Stage::Expired) };
        let (kept, news) = kept.look(&node(State::Connected, Some(END + 180 * DAY)), at(END + DAY));
        assert_eq!((kept.told, news), (None, None));
        let (kept, news) = kept.look(&node(State::Connected, None), at(END + 179 * DAY));
        assert_eq!((kept, news), (Watched::default(), None));
        // Never signed in: nothing to tell either.
        assert_eq!(Watched::default().look(&node(State::SignedOut, None), at(END)).1, None);
    }

    #[test]
    fn days_and_stages_read_as_people_count_them() {
        assert_eq!(days_until(at(END), at(END - 3 * DAY)), 3);
        assert_eq!(days_until(at(END), at(END - 3 * DAY + 1)), 3);
        assert_eq!(days_until(at(END), at(END - 1)), 1);
        assert_eq!(days_until(at(END), at(END + 1)), 0);
        for stage in [Stage::Soon, Stage::VerySoon, Stage::Expired] {
            assert_eq!(Stage::parse(stage.as_str()), Some(stage));
        }
        assert_eq!(Stage::parse("never"), None);
    }
}
