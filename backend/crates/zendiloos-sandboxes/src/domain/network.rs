//! What the sandboxes reach (docs/architecture.md, 4.18): the relay's
//! connection log as zendiloosd keeps it, and where a sandbox's agent
//! stands.

/// How long the connection log keeps an entry, in days.
pub const LOG_KEEP_DAYS: i64 = 14;
/// The most entries the connection log keeps: a busy `npm install` makes
/// thousands of connections; the oldest go first.
pub const LOG_KEEP_ENTRIES: u32 = 100_000;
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
    /// Refusals like it the relay left out since its last entry.
    pub suppressed: u64,
}

/// An entry of the connection log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntry {
    Connection(Connection),
    /// Entries that never reached the log (it was read too slowly), and
    /// when that was said.
    Lost {
        at_ms: i64,
        entries: u64,
    },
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
    pub detail: String,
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
}
