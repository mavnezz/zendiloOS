//! What the sandboxes reach (docs/architecture.md, 4.18): the relay's
//! connection log as zendiloosd keeps it, and where a sandbox's agent
//! stands.

/// How long the connection log keeps an entry, in days.
pub const LOG_KEEP_DAYS: i64 = 14;
/// The most entries the connection log keeps: a busy `npm install` makes
/// thousands of connections; queries and refusals go first, then the oldest
/// of what was carried ([`LogEntry::carried`]).
pub const LOG_KEEP_ENTRIES: u32 = 100_000;
/// The most entries of one sandbox the connection log keeps of what it
/// carried, its oldest going first, those with little sent before
/// those with much ([`LOG_LARGE_UP`]): one that makes many cannot push every
/// other's out.
pub const LOG_KEEP_CARRIED: u32 = 15_000;
/// What a sandbox sent at least with an entry that goes only after those of
/// less: many small connections push out none of these.
pub const LOG_LARGE_UP: u64 = 1 << 20;
/// The same for its queries, refusals and failures, counted for themselves:
/// no flood of them pushes out what the sandbox sent.
pub const LOG_KEEP_OTHERS: u32 = 10_000;
/// Entries of one sandbox and kind (carried, all else) kept at once before
/// its steady rate applies, as
/// they come from the relay (which bounds them itself, tighter: this is
/// the second line).
pub const LOG_BURST: u32 = 2_000;
/// Entries of one sandbox kept per second once its burst is spent; what
/// goes beyond is counted and kept as one lost entry a minute.
pub const LOG_RATE: u32 = 40;
/// The most entries one look at the log shows.
pub const LOG_PAGE_MOST: u32 = 500;

/// The relay's service a connection used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// A TCP connection of the guest's.
    Tcp,
    /// A DNS query.
    Dns,
    /// A request through the gateway, which adds the sandbox's key.
    Gateway,
}

impl Service {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Dns => "dns",
            Self::Gateway => "gateway",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Tcp, Self::Dns, Self::Gateway].into_iter().find(|service| service.as_str() == text)
    }
}

/// How a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Carried through.
    Ok,
    /// Refused by the relay's rules: a closed address (the NAS, the LAN), a
    /// peer that is no running sandbox, too many at once.
    Refused,
    /// Allowed, but it could not be carried out.
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Ok, Self::Refused, Self::Failed].into_iter().find(|outcome| outcome.as_str() == text)
    }
}

/// One connection of a sandbox, as the relay told it when it ended or was
/// refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// The sandbox's id; none for a peer that is no running sandbox (a
    /// process of the NAS, a sandbox just stopped).
    pub sandbox: Option<String>,
    /// Its vsock address.
    pub cid: u32,
    pub service: Service,
    /// When it began, in milliseconds since 1970 (UTC).
    pub started_ms: i64,
    pub duration_ms: u64,
    /// `address:port`, or the provider's host for the gateway; none for DNS.
    pub destination: Option<String>,
    /// The TLS server name or HTTP `Host` (TCP), the question (DNS), the
    /// method and path (gateway).
    pub name: Option<String>,
    /// The provider's HTTP status (gateway).
    pub status: Option<u16>,
    /// Bytes from the sandbox, and to it.
    pub up: u64,
    pub down: u64,
    pub outcome: Outcome,
    /// The relay's word for a refusal or failure: `closed_address`,
    /// `host_address`, `unknown_peer`, `timeout`, …
    pub reason: Option<String>,
    /// Refusals like it the relay left out since its last entry; carried
    /// ones to the same destination this entry stands for besides.
    pub suppressed: u64,
}

/// Why entries never reached the connection log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostWhy {
    /// It was read too slowly: they may have been any sandbox's.
    Lagged,
    /// One peer made them faster than the log takes them (the relay's
    /// bound, or zendiloosd's).
    TooFast,
}

/// An entry of the connection log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntry {
    Connection(Connection),
    /// Entries that never reached the log, when that was said, and, made
    /// too fast, whose they were.
    Lost {
        at_ms: i64,
        entries: u64,
        why: LostWhy,
        /// The sandbox that made them; none for a peer that is no running
        /// sandbox, and for those read too slowly.
        sandbox: Option<String>,
        /// Its vsock address; 0 for those read too slowly.
        cid: u32,
    },
}

impl LogEntry {
    /// Whether it says what a sandbox carried out or in: a TCP connection or
    /// a gateway request that went through.
    pub fn carried(&self) -> bool {
        matches!(self, Self::Connection(connection)
            if connection.outcome == Outcome::Ok && connection.service != Service::Dns)
    }

    /// Entries read too slowly, said at `at_ms`.
    pub fn lagged(at_ms: i64, entries: u64) -> Self {
        Self::Lost { at_ms, entries, why: LostWhy::Lagged, sandbox: None, cid: 0 }
    }
}

/// What the connection log keeps: entries begun at `before_ms` or later,
/// `keep` of them (carried ones before others, newer ones before older),
/// and of each sandbox's the newest `keep_carried` carried and the newest
/// `keep_others` others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRetention {
    pub before_ms: i64,
    pub keep: u32,
    pub keep_carried: u32,
    pub keep_others: u32,
}

/// An entry as it is kept, with its place in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Logged {
    /// Counted up as entries arrive: the newest is the highest.
    pub id: i64,
    pub entry: LogEntry,
}

/// Which entries a look at the log wants: newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogQuery {
    /// One sandbox's (and the entries lost, which may have been its).
    pub sandbox: Option<String>,
    /// Refused connections only.
    pub refused: bool,
    /// Those before this entry (older), for the next page.
    pub before: Option<i64>,
    /// 1 to [`LOG_PAGE_MOST`].
    pub limit: u32,
}

/// Where a sandbox's agent stands, as its guest tools said it last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    /// Its installer runs, on the first start or again after a failure.
    Installing,
    /// It is there and brought up to date.
    Updating,
    Installed,
    /// Its installer failed: it can be tried again.
    Failed,
}

impl AgentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installing => "installing",
            Self::Updating => "updating",
            Self::Installed => "installed",
            Self::Failed => "failed",
        }
    }
}

/// Where a sandbox's agent stands, and its version or why it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStatus {
    pub state: AgentState,
    /// As the sandbox's guest said it, cleaned ([`AgentStatus::reported`]):
    /// the sandbox's words, not zendiloOS's.
    pub detail: String,
}

/// The most characters of an agent's detail kept.
pub const AGENT_DETAIL_MOST: usize = 200;

impl AgentStatus {
    /// What the sandbox's guest reports, made fit to show: control and
    /// format characters left out (the bidirectional overrides and
    /// isolates, zero-width ones, tags), line and paragraph separators and
    /// runs of white space one space each, [`AGENT_DETAIL_MOST`] characters
    /// at most. The guest is untrusted: its text may try to look like
    /// something else on the page.
    pub fn reported(state: AgentState, detail: &str) -> Self {
        let mut cleaned = String::with_capacity(detail.len().min(4 * AGENT_DETAIL_MOST));
        let mut space = false;
        for c in detail.chars() {
            if c.is_whitespace() {
                space = !cleaned.is_empty();
                continue;
            }
            if c.is_control() || is_format(c) {
                continue;
            }
            if cleaned.chars().count() >= AGENT_DETAIL_MOST {
                break;
            }
            if space {
                cleaned.push(' ');
                space = false;
            }
            cleaned.push(c);
        }
        Self { state, detail: cleaned }
    }
}

/// Unicode's format characters (general category Cf) and the tags: they
/// show nothing themselves but change how text around them shows.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_kept_by_name() {
        for service in [Service::Tcp, Service::Dns, Service::Gateway] {
            assert_eq!(Service::parse(service.as_str()), Some(service));
        }
        for outcome in [Outcome::Ok, Outcome::Refused, Outcome::Failed] {
            assert_eq!(Outcome::parse(outcome.as_str()), Some(outcome));
        }
        assert_eq!(Service::parse("udp"), None);
        assert_eq!(Outcome::parse("lost"), None);
        assert_eq!(AgentState::Failed.as_str(), "failed");
    }

    #[test]
    fn what_the_sandbox_reports_is_cleaned() {
        let shown = |detail: &str| AgentStatus::reported(AgentState::Failed, detail).detail;
        assert_eq!(shown("2.1.400 (Claude Code)"), "2.1.400 (Claude Code)");
        // Controls, escape sequences' escapes, bidirectional overrides and
        // isolates, zero-width characters and tags go.
        assert_eq!(shown("ok\u{1b}[31m red\u{7}"), "ok[31m red");
        assert_eq!(shown("evil\u{202E}txt.exe\u{202C} \u{2066}x\u{2069}"), "eviltxt.exe x");
        assert_eq!(shown("a\u{200B}b\u{FEFF}c\u{E0041}d\u{00AD}e"), "abcde");
        // Lines and runs of white space: one space each, none at the ends.
        assert_eq!(shown("  first\n\r\n second\u{2028}third\t "), "first second third");
        // Letters of every kind stay.
        assert_eq!(shown("✗ Échec: ENOSPC — 空き容量なし"), "✗ Échec: ENOSPC — 空き容量なし");
        let long = shown(&"x".repeat(1000));
        assert_eq!(long.chars().count(), AGENT_DETAIL_MOST);
        assert_eq!(shown(&"ä".repeat(300)).chars().count(), AGENT_DETAIL_MOST);
        assert_eq!(shown(""), "");
        assert_eq!(AgentStatus::reported(AgentState::Installed, "v").state, AgentState::Installed);
    }
}
