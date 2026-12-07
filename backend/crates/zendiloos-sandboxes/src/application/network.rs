//! What the sandboxes reach (docs/architecture.md, 4.18): the relay's
//! connection log kept, in batches, for [`LOG_KEEP_DAYS`] days and
//! [`LOG_KEEP_ENTRIES`] entries at most, and looked at across the sandboxes
//! or one's.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_kernel::PortError;

use super::{Sandboxes, SandboxesError};
use crate::domain::{LOG_KEEP_DAYS, LOG_KEEP_ENTRIES, LOG_PAGE_MOST, LogEntry, LogQuery, Logged};

/// How often the log's oldest entries are forgotten, at most.
pub const PRUNE_EVERY: Duration = Duration::from_secs(600);

/// The connection log as zendiloosd keeps it.
#[async_trait]
pub trait ConnectionLog: Send + Sync {
    /// Keeps the entries in their order, in one go.
    async fn append(&self, entries: &[LogEntry]) -> Result<(), PortError>;
    /// Those the query asks for, newest first.
    async fn list(&self, query: &LogQuery) -> Result<Vec<Logged>, PortError>;
    /// Forgets the entries begun before `before_ms` and all but the newest
    /// `keep`; how many went.
    async fn prune(&self, before_ms: i64, keep: u32) -> Result<u64, PortError>;
}

/// A look at the log: its entries, and the names of the sandboxes they
/// name that are still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsView {
    pub entries: Vec<Logged>,
    pub names: BTreeMap<String, String>,
}

impl Sandboxes {
    /// Keeps what the relay said, in one go, and forgets the oldest entries
    /// now and then.
    pub async fn record_connections(&self, entries: &[LogEntry]) -> Result<(), SandboxesError> {
        if !entries.is_empty() {
            self.ports.connections.append(entries).await?;
        }
        let due = {
            let mut pruned = self.life.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = tokio::time::Instant::now();
            let due = pruned.is_none_or(|then| now.duration_since(then) >= PRUNE_EVERY);
            if due {
                *pruned = Some(now);
            }
            due
        };
        if due {
            let before_ms = (self.ports.clock.now().unix_seconds() - LOG_KEEP_DAYS * 86_400) * 1000;
            let gone = self.ports.connections.prune(before_ms, LOG_KEEP_ENTRIES).await?;
            if gone > 0 {
                tracing::debug!(gone, "sandboxes: the connection log's oldest entries forgotten");
            }
        }
        Ok(())
    }

    /// The connection log, newest first: across the sandboxes, or one's
    /// (with what was lost, which may have been its), or the refused only.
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
