//! What the sandboxes reach (docs/architecture.md, 4.18): the relay's
//! connection log kept, in batches, for [`LOG_KEEP_DAYS`] days and
//! [`LOG_KEEP_ENTRIES`] entries at most ([`LOG_KEEP_CARRIED`] of what one
//! sandbox carried, [`LOG_KEEP_OTHERS`] of its queries and refusals), and
//! looked at across the sandboxes or one's.
//!
//! A sandbox can make entries as fast as it likes (DNS queries in a loop,
//! connections to the NAS again and again). The relay passes each one's at
//! a bounded rate and counts the rest; here each sandbox's pass a looser
//! bucket of their own as a second line ([`LOG_BURST`], then [`LOG_RATE`] a
//! second), what goes beyond kept as one lost entry a minute. What it
//! carried has another bucket than its queries and refusals, so no flood of
//! those hides or pushes out where its data went. The bounds
//! hold all along: the oldest entries are forgotten once
//! [`PRUNE_SLACK`] were kept since they last were, and every ten minutes,
//! in short transactions of a few thousand rows, so nothing else that
//! writes waits long.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;
use zendiloos_kernel::{PortError, RequestContext};

use super::{Sandboxes, SandboxesError};
use crate::domain::{
    LOG_BURST, LOG_KEEP_CARRIED, LOG_KEEP_DAYS, LOG_KEEP_ENTRIES, LOG_KEEP_OTHERS, LOG_PAGE_MOST, LOG_RATE,
    LogEntry, LogQuery, LogRetention, Logged, LostWhy,
};

/// How often the log's oldest entries are forgotten when few come.
pub const PRUNE_EVERY: Duration = Duration::from_secs(600);
/// Entries kept since the oldest were last forgotten that make them
/// forgotten again: the log's bounds hold within this many.
pub const PRUNE_SLACK: u64 = 2_000;
/// How often entries a sandbox made too fast are kept as a lost entry, at
/// most.
pub const TOO_FAST_EVERY: Duration = Duration::from_secs(60);
/// Sandboxes a bucket is kept for at most; full ones with nothing to say
/// go first.
const BUCKETS: usize = 1024;

/// The connection log as zendiloosd keeps it.
#[async_trait]
pub trait ConnectionLog: Send + Sync {
    /// Keeps the entries in their order, in one go.
    async fn append(&self, entries: &[LogEntry]) -> Result<(), PortError>;
    /// Those the query asks for, newest first.
    async fn list(&self, query: &LogQuery) -> Result<Vec<Logged>, PortError>;
    /// Forgets the entries `retention` does not keep, a few thousand at a
    /// time, each in a short transaction of its own; how many went.
    async fn prune(&self, retention: &LogRetention) -> Result<u64, PortError>;
}

/// The ports of the NAS's own services (4.18), which the relay keeps closed
/// at the NAS's addresses whatever is opened to a sandbox; from the other
/// contexts.
#[async_trait]
pub trait HostServices: Send + Sync {
    /// The ports the NAS's own services listen on or may: its web
    /// interface's (also those of a change waiting for confirmation), its
    /// SSH server's, Samba's, NFS's, being found's and NUT's server's. What
    /// cannot be read now is as it was read last.
    async fn ports(&self, context: &RequestContext) -> Vec<u16>;
}

/// A look at the log: its entries, and the names of the sandboxes they
/// name that are still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsView {
    pub entries: Vec<Logged>,
    pub names: BTreeMap<String, String>,
}

/// What zendiloosd keeps in memory of the log's intake: each sandbox's
/// bucket, and when its oldest entries were last forgotten.
#[derive(Debug, Default)]
pub(super) struct LogIntake {
    /// By sandbox (`None` for the peers that are no running sandbox), and
    /// whether for what it carried or for all else.
    buckets: HashMap<(Option<String>, bool), Bucket>,
    /// Entries kept since the oldest were last forgotten.
    kept_since: u64,
    pruned_at: Option<Instant>,
}

/// A sandbox's entries still to keep at once, and those left out.
#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    at: Instant,
    /// Left out since the last lost entry kept for them.
    dropped: u64,
    cid: u32,
    said: Option<Instant>,
}

impl Bucket {
    fn full(now: Instant) -> Self {
        Self { tokens: f64::from(LOG_BURST), at: now, dropped: 0, cid: 0, said: None }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = elapsed.mul_add(f64::from(LOG_RATE), self.tokens).min(f64::from(LOG_BURST));
        self.at = now;
    }
}

impl LogIntake {
    /// Those of `entries` that are kept, in their order, then a lost entry
    /// for each sandbox whose entries were left out (once a minute at most
    /// each). Lost entries the relay says are always kept: it says them
    /// seldom.
    fn admit(&mut self, entries: &[LogEntry], now: Instant, now_ms: i64) -> Vec<LogEntry> {
        let mut kept = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                LogEntry::Connection(connection) => {
                    let key = (connection.sandbox.clone(), entry.carried());
                    if self.buckets.len() >= BUCKETS && !self.buckets.contains_key(&key) {
                        self.buckets.retain(|_, bucket| {
                            bucket.refill(now);
                            bucket.dropped > 0 || bucket.tokens < f64::from(LOG_BURST)
                        });
                    }
                    let bucket = self.buckets.entry(key).or_insert_with(|| Bucket::full(now));
                    bucket.refill(now);
                    if bucket.tokens >= 1.0 {
                        bucket.tokens -= 1.0;
                        kept.push(entry.clone());
                    } else {
                        bucket.dropped += 1;
                        bucket.cid = connection.cid;
                    }
                }
                LogEntry::Lost { .. } => kept.push(entry.clone()),
            }
        }
        for ((sandbox, _), bucket) in &mut self.buckets {
            if bucket.dropped > 0 && bucket.said.is_none_or(|said| now.duration_since(said) >= TOO_FAST_EVERY)
            {
                kept.push(LogEntry::Lost {
                    at_ms: now_ms,
                    entries: std::mem::take(&mut bucket.dropped),
                    why: LostWhy::TooFast,
                    sandbox: sandbox.clone(),
                    cid: bucket.cid,
                });
                bucket.said = Some(now);
            }
        }
        kept
    }

    /// Whether the oldest entries are to be forgotten now, `kept` having
    /// been kept: once [`PRUNE_SLACK`] came since they last were, or
    /// [`PRUNE_EVERY`] passed.
    fn prune_due(&mut self, kept: usize, now: Instant) -> bool {
        self.kept_since += kept as u64;
        let due = self.kept_since >= PRUNE_SLACK
            || self.pruned_at.is_none_or(|then| now.duration_since(then) >= PRUNE_EVERY);
        if due {
            self.kept_since = 0;
            self.pruned_at = Some(now);
        }
        due
    }
}

impl Sandboxes {
    /// Keeps what the relay said, each sandbox's within its bounds, in one
    /// go, and forgets the oldest entries once enough came or some time
    /// passed.
    pub async fn record_connections(&self, entries: &[LogEntry]) -> Result<(), SandboxesError> {
        let now = Instant::now();
        let now_ms = self.ports.clock.now().unix_seconds().saturating_mul(1000);
        let (kept, due) = {
            let mut intake = self.life.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let kept = intake.admit(entries, now, now_ms);
            let due = intake.prune_due(kept.len(), now);
            (kept, due)
        };
        if !kept.is_empty() {
            self.ports.connections.append(&kept).await?;
        }
        if due {
            let retention = LogRetention {
                before_ms: (self.ports.clock.now().unix_seconds() - LOG_KEEP_DAYS * 86_400) * 1000,
                keep: LOG_KEEP_ENTRIES,
                keep_carried: LOG_KEEP_CARRIED,
                keep_others: LOG_KEEP_OTHERS,
            };
            let gone = self.ports.connections.prune(&retention).await?;
            if gone > 0 {
                tracing::debug!(gone, "sandboxes: the connection log's oldest entries forgotten");
            }
        }
        Ok(())
    }

    /// The connection log, newest first: across the sandboxes, or one's
    /// (with what was lost while it was read too slowly, which may have
    /// been its), or the refused only.
    pub async fn connections(&self, query: LogQuery) -> Result<ConnectionsView, SandboxesError> {
        if let Some(id) = &query.sandbox {
            self.ports.sandboxes.find(id).await?.ok_or(SandboxesError::NotFound)?;
        }
        let query = LogQuery { limit: query.limit.clamp(1, LOG_PAGE_MOST), ..query };
        let entries = self.ports.connections.list(&query).await?;
        let names = self
            .ports
            .sandboxes
            .list()
            .await?
            .into_iter()
            .map(|sandbox| (sandbox.id, sandbox.name))
            .collect();
        Ok(ConnectionsView { entries, names })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Connection, Outcome, Service};

    fn entry(sandbox: Option<&str>, cid: u32) -> LogEntry {
        LogEntry::Connection(Connection {
            sandbox: sandbox.map(str::to_owned),
            cid,
            service: Service::Dns,
            started_ms: 1,
            duration_ms: 0,
            destination: None,
            name: Some("example.com A".into()),
            status: None,
            up: 29,
            down: 45,
            outcome: Outcome::Ok,
            reason: None,
            suppressed: 0,
        })
    }

    fn lost_of(kept: &[LogEntry]) -> Vec<(Option<String>, u64)> {
        kept.iter()
            .filter_map(|entry| match entry {
                LogEntry::Lost { why: LostWhy::TooFast, sandbox, entries, .. } => {
                    Some((sandbox.clone(), *entries))
                }
                _ => None,
            })
            .collect()
    }

    /// A sandbox's entries: a burst, then the rate; the rest kept as one
    /// lost entry a minute, others' and the relay's lost entries untouched.
    #[tokio::test(start_paused = true)]
    async fn each_sandboxs_entries_are_kept_within_its_bounds() {
        let mut intake = LogIntake::default();
        let now = Instant::now();
        let flood: Vec<LogEntry> = (0..LOG_BURST + 300).map(|_| entry(Some("0a1b2c3d4e5f"), 1000)).collect();
        let mut batch = flood.clone();
        batch.push(entry(Some("0a1b2c3d4e60"), 1001));
        batch.push(LogEntry::lagged(5, 7));
        // What it carried meanwhile is not held up by its queries.
        let LogEntry::Connection(query) = entry(Some("0a1b2c3d4e5f"), 1000) else { panic!() };
        let upload = LogEntry::Connection(Connection { service: Service::Tcp, up: 9_000_000, ..query });
        batch.push(upload.clone());
        let kept = intake.admit(&batch, now, 9_000);
        let connections = kept.iter().filter(|entry| matches!(entry, LogEntry::Connection(_))).count();
        assert_eq!(connections, LOG_BURST as usize + 2, "the burst, the other's and the upload");
        assert!(kept.contains(&upload));
        assert!(kept.contains(&LogEntry::lagged(5, 7)));
        assert_eq!(lost_of(&kept), [(Some("0a1b2c3d4e5f".to_owned()), 300)]);
        let LogEntry::Lost { cid, at_ms, .. } = kept.last().unwrap() else { panic!() };
        assert_eq!((*cid, *at_ms), (1000, 9_000));
        // A second on: the rate's worth; the rest waits for its minute.
        let later = now + Duration::from_secs(1);
        let kept = intake.admit(&flood, later, 10_000);
        assert_eq!(kept.len(), LOG_RATE as usize);
        // A minute on: said again, with all that was left out meanwhile.
        let minute = now + TOO_FAST_EVERY;
        let kept = intake.admit(&[], minute, 69_000);
        let left_out = u64::from(LOG_BURST + 300 - LOG_RATE);
        assert_eq!(lost_of(&kept), [(Some("0a1b2c3d4e5f".to_owned()), left_out)]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_oldest_are_forgotten_once_enough_came_or_ten_minutes_passed() {
        let mut intake = LogIntake::default();
        let now = Instant::now();
        assert!(intake.prune_due(0, now), "at first");
        assert!(!intake.prune_due(PRUNE_SLACK as usize - 1, now));
        assert!(intake.prune_due(1, now), "the slack came");
        assert!(!intake.prune_due(10, now + Duration::from_secs(1)));
        assert!(intake.prune_due(0, now + PRUNE_EVERY + Duration::from_secs(1)), "ten minutes on");
    }

    #[tokio::test(start_paused = true)]
    async fn the_buckets_kept_are_bounded() {
        let mut intake = LogIntake::default();
        let now = Instant::now();
        let many: Vec<LogEntry> =
            (0..2 * BUCKETS).map(|n| entry(Some(&format!("{n:012x}")), 1000 + n as u32)).collect();
        intake.admit(&many, now, 0);
        // Each spent one token: none is full yet, so they stay until they are.
        let later = now + Duration::from_secs(60);
        intake.admit(&[entry(Some("ffffffffffff"), 3)], later, 0);
        assert!(intake.buckets.len() <= BUCKETS + 1, "{}", intake.buckets.len());
    }
}
