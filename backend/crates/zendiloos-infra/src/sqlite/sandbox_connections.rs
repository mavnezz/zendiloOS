//! The sandboxes' connection log: what the relay said of each connection,
//! written in batches (one transaction each), read newest first, and its
//! oldest entries forgotten by age and count.

use async_trait::async_trait;
use zendiloos_kernel::PortError;
use zendiloos_sandboxes::application::ConnectionLog;
use zendiloos_sandboxes::domain::{Connection, LogEntry, LogQuery, Logged, Outcome, Service};

use super::Database;

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("sandbox connection log", error)
}

/// [`ConnectionLog`] on the `sandbox_connections` table.
#[derive(Debug, Clone)]
pub struct SqliteSandboxConnections {
    db: Database,
}

impl SqliteSandboxConnections {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

/// A count as SQLite keeps it.
fn count(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// At most `most` characters of `text`, as the table takes them.
fn cut(text: Option<&str>, most: usize) -> Option<String> {
    text.map(|text| text.chars().take(most).collect())
}

struct Row {
    id: i64,
    at_ms: i64,
    sandbox: Option<String>,
    cid: i64,
    service: String,
    duration_ms: i64,
    destination: Option<String>,
    name: Option<String>,
    status: Option<i64>,
    up: i64,
    down: i64,
    outcome: String,
    reason: Option<String>,
    count: i64,
}

impl Row {
    /// The entry; a row this build cannot read (written by a newer one) is
    /// left out.
    fn logged(self) -> Option<Logged> {
        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
        let entry = if self.service == "lost" {
            LogEntry::Lost { at_ms: self.at_ms, entries: unsigned(self.count) }
        } else {
            LogEntry::Connection(Connection {
                sandbox: self.sandbox,
                cid: u32::try_from(self.cid).unwrap_or(0),
                service: Service::parse(&self.service)?,
                started_ms: self.at_ms,
                duration_ms: unsigned(self.duration_ms),
                destination: self.destination,
                name: self.name,
                status: self.status.and_then(|status| u16::try_from(status).ok()),
                up: unsigned(self.up),
                down: unsigned(self.down),
                outcome: Outcome::parse(&self.outcome)?,
                reason: self.reason,
                suppressed: unsigned(self.count),
            })
        };
        Some(Logged { id: self.id, entry })
    }
}

#[async_trait]
impl ConnectionLog for SqliteSandboxConnections {
    async fn append(&self, entries: &[LogEntry]) -> Result<(), PortError> {
        let mut transaction = self.db.pool().begin().await.map_err(db_error)?;
        for entry in entries {
            match entry {
                LogEntry::Connection(connection) => {
                    let service = connection.service.as_str();
                    let outcome = connection.outcome.as_str();
                    let cid = i64::from(connection.cid);
                    let duration = count(connection.duration_ms);
                    let (up, down) = (count(connection.up), count(connection.down));
                    let status = connection.status.map(i64::from);
                    let suppressed = count(connection.suppressed);
                    let destination = cut(connection.destination.as_deref(), 300);
                    let name = cut(connection.name.as_deref(), 300);
                    let reason = cut(connection.reason.as_deref(), 64);
                    // An id the table does not take (never one the relay
                    // names): kept as no sandbox's.
                    let sandbox = connection.sandbox.as_deref().filter(|id| {
                        id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    });
                    sqlx::query!(
                        "INSERT INTO sandbox_connections (at_ms, sandbox, cid, service, duration_ms, destination,
                             name, status, up, down, outcome, reason, count)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        connection.started_ms,
                        sandbox,
                        cid,
                        service,
                        duration,
                        destination,
                        name,
                        status,
                        up,
                        down,
                        outcome,
                        reason,
                        suppressed
                    )
                    .execute(&mut *transaction)
                    .await
                    .map_err(db_error)?;
                }
                LogEntry::Lost { at_ms, entries } => {
                    let entries = count(*entries);
                    sqlx::query!(
                        "INSERT INTO sandbox_connections (at_ms, service, outcome, count) VALUES (?, 'lost', 'lost', ?)",
                        at_ms,
                        entries
                    )
                    .execute(&mut *transaction)
                    .await
                    .map_err(db_error)?;
                }
            }
        }
        transaction.commit().await.map_err(db_error)
    }

    async fn list(&self, query: &LogQuery) -> Result<Vec<Logged>, PortError> {
        let before = query.before.unwrap_or(i64::MAX);
        let refused = i64::from(query.refused);
        let limit = i64::from(query.limit);
        let rows = sqlx::query_as!(
            Row,
            "SELECT id, at_ms, sandbox, cid, service, duration_ms, destination, name, status, up, down, outcome,
                    reason, count
             FROM sandbox_connections
             WHERE id < ?1
               AND (?2 IS NULL OR sandbox = ?2 OR outcome = 'lost')
               AND (?3 = 0 OR outcome = 'refused')
             ORDER BY id DESC LIMIT ?4",
            before,
            query.sandbox,
            refused,
            limit
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(rows.into_iter().filter_map(Row::logged).collect())
    }

    async fn prune(&self, before_ms: i64, keep: u32) -> Result<u64, PortError> {
        let keep = i64::from(keep);
        let done = sqlx::query!(
            "DELETE FROM sandbox_connections
             WHERE at_ms < ?1
                OR id <= (SELECT id FROM sandbox_connections ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            before_ms,
            keep
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(done.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::tests::temporary_database;

    fn connection(sandbox: Option<&str>, outcome: Outcome, started_ms: i64) -> LogEntry {
        LogEntry::Connection(Connection {
            sandbox: sandbox.map(str::to_owned),
            cid: 1000,
            service: Service::Tcp,
            started_ms,
            duration_ms: 1200,
            destination: Some("140.82.121.4:443".into()),
            name: Some("github.com".into()),
            status: None,
            up: 812,
            down: 40_211,
            outcome,
            reason: (outcome == Outcome::Refused).then(|| "closed_address".into()),
            suppressed: 0,
        })
    }

    fn query(sandbox: Option<&str>, refused: bool) -> LogQuery {
        LogQuery { sandbox: sandbox.map(str::to_owned), refused, before: None, limit: 100 }
    }

    #[tokio::test]
    async fn entries_are_kept_whole_and_read_newest_first() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections::new(db);
        let a = "0a1b2c3d4e5f";
        let gateway = LogEntry::Connection(Connection {
            service: Service::Gateway,
            destination: Some("api.anthropic.com:443".into()),
            name: Some("POST /v1/messages".into()),
            status: Some(401),
            sandbox: Some(a.into()),
            cid: 1000,
            started_ms: 4,
            duration_ms: 90,
            up: 300,
            down: 120,
            outcome: Outcome::Ok,
            reason: None,
            suppressed: 0,
        });
        let host = LogEntry::Connection(Connection {
            sandbox: None,
            cid: 1,
            reason: Some("unknown_peer".into()),
            suppressed: 41,
            ..match connection(None, Outcome::Refused, 5) {
                LogEntry::Connection(connection) => connection,
                LogEntry::Lost { .. } => unreachable!(),
            }
        });
        let entries = [
            connection(Some(a), Outcome::Ok, 1),
            connection(Some(a), Outcome::Refused, 2),
            connection(Some("0a1b2c3d4e60"), Outcome::Failed, 3),
            gateway.clone(),
            host.clone(),
            LogEntry::Lost { at_ms: 6, entries: 12 },
        ];
        log.append(&entries[..3]).await.unwrap();
        log.append(&entries[3..]).await.unwrap();
        let all = log.list(&query(None, false)).await.unwrap();
        let read: Vec<LogEntry> = all.iter().map(|logged| logged.entry.clone()).collect();
        let mut newest_first = entries.to_vec();
        newest_first.reverse();
        assert_eq!(read, newest_first);
        assert!(all.windows(2).all(|pair| pair[0].id > pair[1].id));
        // One sandbox's, with what was lost.
        let ones: Vec<LogEntry> =
            log.list(&query(Some(a), false)).await.unwrap().into_iter().map(|logged| logged.entry).collect();
        assert_eq!(ones, [entries[5].clone(), gateway, entries[1].clone(), entries[0].clone()]);
        // The refused only.
        let refused: Vec<LogEntry> =
            log.list(&query(None, true)).await.unwrap().into_iter().map(|logged| logged.entry).collect();
        assert_eq!(refused, [host, entries[1].clone()]);
        // Pages.
        let first = log.list(&LogQuery { limit: 2, ..query(None, false) }).await.unwrap();
        assert_eq!(first.len(), 2);
        let next = log.list(&LogQuery { before: Some(first[1].id), ..query(None, false) }).await.unwrap();
        assert_eq!(next.len(), 4);
        assert!(next[0].id < first[1].id);
    }

    #[tokio::test]
    async fn the_oldest_go_by_age_and_count() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections::new(db);
        let entries: Vec<LogEntry> = (0..10).map(|at| connection(None, Outcome::Ok, at * 1000)).collect();
        log.append(&entries).await.unwrap();
        // Begun before 3 s: three go.
        assert_eq!(log.prune(3000, 100).await.unwrap(), 3);
        // All but the newest four.
        assert_eq!(log.prune(0, 4).await.unwrap(), 3);
        let kept = log.list(&query(None, false)).await.unwrap();
        let started: Vec<i64> = kept
            .iter()
            .map(|logged| match &logged.entry {
                LogEntry::Connection(connection) => connection.started_ms,
                LogEntry::Lost { at_ms, .. } => *at_ms,
            })
            .collect();
        assert_eq!(started, [9000, 8000, 7000, 6000]);
        assert_eq!(log.prune(0, 100).await.unwrap(), 0);
        assert_eq!(log.prune(0, 0).await.unwrap(), 4);
    }

    #[tokio::test]
    async fn what_the_table_does_not_take_is_cut() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections::new(db);
        let LogEntry::Connection(long) = connection(Some("NOT-AN-ID"), Outcome::Ok, 1) else {
            unreachable!()
        };
        let long = Connection { name: Some("n".repeat(400)), up: u64::MAX, ..long };
        log.append(&[LogEntry::Connection(long)]).await.unwrap();
        let kept = log.list(&query(None, false)).await.unwrap();
        let LogEntry::Connection(kept) = &kept[0].entry else { panic!() };
        assert_eq!(kept.sandbox, None);
        assert_eq!(kept.name.as_ref().unwrap().len(), 300);
        assert_eq!(kept.up, i64::MAX as u64);
    }
}
