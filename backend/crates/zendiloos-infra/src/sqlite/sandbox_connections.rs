//! The sandboxes' connection log: what the relay said of each connection,
//! written in batches (one transaction each), read newest first, and its
//! oldest entries forgotten by age and count, overall and per sandbox, a
//! few thousand at a time.

use async_trait::async_trait;
use zendiloos_kernel::PortError;
use zendiloos_sandboxes::application::ConnectionLog;
use zendiloos_sandboxes::domain::{
    Connection, LogEntry, LogQuery, LogRetention, Logged, LostWhy, Outcome, Service,
};

use super::Database;

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("sandbox connection log", error)
}

/// Rows forgotten in one transaction at most: short enough that whatever
/// else writes to the database waits for it a moment only.
const PRUNE_CHUNK: i64 = 2_000;

/// A lost entry's reason where one peer made its entries too fast.
const TOO_FAST: &str = "too_fast";

/// Whether `id` is a sandbox's id as the table takes it.
fn sandbox_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// [`ConnectionLog`] on the `sandbox_connections` table.
#[derive(Debug, Clone)]
pub struct SqliteSandboxConnections {
    db: Database,
    /// [`PRUNE_CHUNK`]; fewer in tests.
    chunk: i64,
}

impl SqliteSandboxConnections {
    pub fn new(db: Database) -> Self {
        Self { db, chunk: PRUNE_CHUNK }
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
            let why =
                if self.reason.as_deref() == Some(TOO_FAST) { LostWhy::TooFast } else { LostWhy::Lagged };
            LogEntry::Lost {
                at_ms: self.at_ms,
                entries: unsigned(self.count),
                why,
                sandbox: self.sandbox,
                cid: u32::try_from(self.cid).unwrap_or(0),
            }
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
                    let sandbox = connection.sandbox.as_deref().filter(|id| sandbox_id(id));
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
                LogEntry::Lost { at_ms, entries, why, sandbox, cid } => {
                    let entries = count(*entries);
                    let sandbox = sandbox.as_deref().filter(|id| sandbox_id(id));
                    let cid = i64::from(*cid);
                    let reason = match why {
                        LostWhy::Lagged => None,
                        LostWhy::TooFast => Some(TOO_FAST),
                    };
                    sqlx::query!(
                        "INSERT INTO sandbox_connections (at_ms, sandbox, cid, service, outcome, reason, count)
                         VALUES (?, ?, ?, 'lost', 'lost', ?, ?)",
                        at_ms,
                        sandbox,
                        cid,
                        reason,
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
               AND (?2 IS NULL OR sandbox = ?2 OR (outcome = 'lost' AND sandbox IS NULL AND reason IS NULL))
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

    async fn prune(&self, retention: &LogRetention) -> Result<u64, PortError> {
        let pool = self.db.pool();
        let mut gone = 0;
        // Each DELETE is a transaction of its own, of `chunk` rows at most;
        // between them, other writers get their turn.
        loop {
            let done = sqlx::query!(
                "DELETE FROM sandbox_connections WHERE id IN
                     (SELECT id FROM sandbox_connections WHERE at_ms < ?1 ORDER BY at_ms LIMIT ?2)",
                retention.before_ms,
                self.chunk
            )
            .execute(pool)
            .await
            .map_err(db_error)?
            .rows_affected();
            gone += done;
            if done < self.chunk as u64 {
                break;
            }
            tokio::task::yield_now().await;
        }
        // Each sandbox's beyond its share: the oldest of it go.
        let keep_each = i64::from(retention.keep_each);
        let over = sqlx::query_scalar!(
            r#"SELECT sandbox AS "sandbox!" FROM sandbox_connections WHERE sandbox IS NOT NULL
               GROUP BY sandbox HAVING count(*) > ?1"#,
            keep_each
        )
        .fetch_all(pool)
        .await
        .map_err(db_error)?;
        for sandbox in over {
            loop {
                let done = sqlx::query!(
                    "DELETE FROM sandbox_connections WHERE id IN
                         (SELECT id FROM sandbox_connections
                          WHERE sandbox = ?1
                            AND id <= (SELECT id FROM sandbox_connections WHERE sandbox = ?1
                                       ORDER BY id DESC LIMIT 1 OFFSET ?2)
                          ORDER BY id LIMIT ?3)",
                    sandbox,
                    keep_each,
                    self.chunk
                )
                .execute(pool)
                .await
                .map_err(db_error)?
                .rows_affected();
                gone += done;
                if done < self.chunk as u64 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        // All but the newest `keep`.
        let keep = i64::from(retention.keep);
        loop {
            let done = sqlx::query!(
                "DELETE FROM sandbox_connections WHERE id IN
                     (SELECT id FROM sandbox_connections
                      WHERE id <= (SELECT id FROM sandbox_connections ORDER BY id DESC LIMIT 1 OFFSET ?1)
                      ORDER BY id LIMIT ?2)",
                keep,
                self.chunk
            )
            .execute(pool)
            .await
            .map_err(db_error)?
            .rows_affected();
            gone += done;
            if done < self.chunk as u64 {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(gone)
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

    fn too_fast(sandbox: &str, at_ms: i64, entries: u64) -> LogEntry {
        LogEntry::Lost { at_ms, entries, why: LostWhy::TooFast, sandbox: Some(sandbox.into()), cid: 1000 }
    }

    fn query(sandbox: Option<&str>, refused: bool) -> LogQuery {
        LogQuery { sandbox: sandbox.map(str::to_owned), refused, before: None, limit: 100 }
    }

    fn keeping(before_ms: i64, keep: u32, keep_each: u32) -> LogRetention {
        LogRetention { before_ms, keep, keep_each }
    }

    async fn count(log: &SqliteSandboxConnections, sandbox: Option<&str>) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM sandbox_connections WHERE sandbox IS ?")
            .bind(sandbox)
            .fetch_one(log.db.pool())
            .await
            .unwrap()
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
            LogEntry::lagged(6, 12),
            too_fast(a, 7, 300),
            too_fast("0a1b2c3d4e60", 8, 9),
        ];
        log.append(&entries[..3]).await.unwrap();
        log.append(&entries[3..]).await.unwrap();
        let all = log.list(&query(None, false)).await.unwrap();
        let read: Vec<LogEntry> = all.iter().map(|logged| logged.entry.clone()).collect();
        let mut newest_first = entries.to_vec();
        newest_first.reverse();
        assert_eq!(read, newest_first);
        assert!(all.windows(2).all(|pair| pair[0].id > pair[1].id));
        // One sandbox's, with what it made too fast and what was read too
        // slowly (which may have been its), not what another made too fast.
        let ones: Vec<LogEntry> =
            log.list(&query(Some(a), false)).await.unwrap().into_iter().map(|logged| logged.entry).collect();
        assert_eq!(
            ones,
            [entries[6].clone(), entries[5].clone(), gateway, entries[1].clone(), entries[0].clone()]
        );
        // The refused only.
        let refused: Vec<LogEntry> =
            log.list(&query(None, true)).await.unwrap().into_iter().map(|logged| logged.entry).collect();
        assert_eq!(refused, [host, entries[1].clone()]);
        // Pages.
        let first = log.list(&LogQuery { limit: 2, ..query(None, false) }).await.unwrap();
        assert_eq!(first.len(), 2);
        let next = log.list(&LogQuery { before: Some(first[1].id), ..query(None, false) }).await.unwrap();
        assert_eq!(next.len(), 6);
        assert!(next[0].id < first[1].id);
    }

    #[tokio::test]
    async fn the_oldest_go_by_age_and_count() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections::new(db);
        let entries: Vec<LogEntry> = (0..10).map(|at| connection(None, Outcome::Ok, at * 1000)).collect();
        log.append(&entries).await.unwrap();
        // Begun before 3 s: three go.
        assert_eq!(log.prune(&keeping(3000, 100, 100)).await.unwrap(), 3);
        // All but the newest four.
        assert_eq!(log.prune(&keeping(0, 4, 100)).await.unwrap(), 3);
        let kept = log.list(&query(None, false)).await.unwrap();
        let started: Vec<i64> = kept
            .iter()
            .map(|logged| match &logged.entry {
                LogEntry::Connection(connection) => connection.started_ms,
                LogEntry::Lost { at_ms, .. } => *at_ms,
            })
            .collect();
        assert_eq!(started, [9000, 8000, 7000, 6000]);
        assert_eq!(log.prune(&keeping(0, 100, 100)).await.unwrap(), 0);
        assert_eq!(log.prune(&keeping(0, 0, 100)).await.unwrap(), 4);
    }

    /// Each sandbox keeps its newest share, the others' entries stay; the
    /// rows go a few at a time, each chunk on its own.
    #[tokio::test]
    async fn each_sandbox_keeps_its_share_and_the_rows_go_in_chunks() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections { chunk: 3, ..SqliteSandboxConnections::new(db) };
        let (a, b) = ("0a1b2c3d4e5f", "0a1b2c3d4e60");
        let mut entries: Vec<LogEntry> = Vec::new();
        for at in 0..20 {
            entries.push(connection(Some(a), Outcome::Ok, 100 + at));
            if at % 4 == 0 {
                entries.push(connection(Some(b), Outcome::Ok, 100 + at));
            }
        }
        entries.push(too_fast(a, 200, 5000));
        entries.extend((0..3).map(|at| connection(None, Outcome::Refused, 300 + at)));
        log.append(&entries).await.unwrap();
        // a: 21 rows (its lost entry among them), 6 kept, its newest.
        assert_eq!(log.prune(&keeping(0, 100, 6)).await.unwrap(), 15);
        assert_eq!(
            (count(&log, Some(a)).await, count(&log, Some(b)).await, count(&log, None).await),
            (6, 5, 3)
        );
        let as_kept = log.list(&query(Some(a), false)).await.unwrap();
        assert_eq!(as_kept[0].entry, too_fast(a, 200, 5000));
        let LogEntry::Connection(oldest) = &as_kept[5].entry else { panic!() };
        assert_eq!(oldest.started_ms, 115);
        // Then the overall bound: the oldest of all go, whoever's.
        assert_eq!(log.prune(&keeping(0, 8, 6)).await.unwrap(), 6);
        assert_eq!(log.list(&query(None, false)).await.unwrap().len(), 8);
        assert_eq!(count(&log, None).await, 3, "the newest stayed");
    }

    /// A sandbox that floods the log (as many as the relay and zendiloosd
    /// let through, batch after batch) keeps its share alone, and the log
    /// stays within its bound however many came; another's entries stay.
    #[tokio::test]
    async fn the_bound_holds_under_a_flood() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections { chunk: 500, ..SqliteSandboxConnections::new(db) };
        let (flood, quiet) = ("0a1b2c3d4e5f", "0a1b2c3d4e60");
        log.append(&(0..50).map(|at| connection(Some(quiet), Outcome::Ok, at)).collect::<Vec<_>>())
            .await
            .unwrap();
        let rules = keeping(0, 3000, 1000);
        let slack = 600;
        let mut since = 0;
        for batch in 0..40 {
            let entries: Vec<LogEntry> = (0..512)
                .map(|at| connection(Some(flood), Outcome::Refused, 1000 + batch * 512 + at))
                .collect();
            log.append(&entries).await.unwrap();
            since += entries.len();
            if since >= slack {
                log.prune(&rules).await.unwrap();
                since = 0;
            }
            let all: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_connections")
                .fetch_one(log.db.pool())
                .await
                .unwrap();
            assert!(all <= 1050 + slack as i64 + 512, "{all} rows after batch {batch}");
        }
        log.prune(&rules).await.unwrap();
        assert_eq!((count(&log, Some(flood)).await, count(&log, Some(quiet)).await), (1000, 50));
    }

    #[tokio::test]
    async fn what_the_table_does_not_take_is_cut() {
        let (_dir, db) = temporary_database().await;
        let log = SqliteSandboxConnections::new(db);
        let LogEntry::Connection(long) = connection(Some("NOT-AN-ID"), Outcome::Ok, 1) else {
            unreachable!()
        };
        let long = Connection { name: Some("n".repeat(400)), up: u64::MAX, ..long };
        log.append(&[LogEntry::Connection(long), too_fast("NOT-AN-ID", 2, 1)]).await.unwrap();
        let kept = log.list(&query(None, false)).await.unwrap();
        assert!(matches!(&kept[0].entry, LogEntry::Lost { sandbox: None, why: LostWhy::TooFast, .. }));
        let LogEntry::Connection(kept) = &kept[1].entry else { panic!() };
        assert_eq!(kept.sandbox, None);
        assert_eq!(kept.name.as_ref().unwrap().len(), 300);
        assert_eq!(kept.up, i64::MAX as u64);
    }
}
