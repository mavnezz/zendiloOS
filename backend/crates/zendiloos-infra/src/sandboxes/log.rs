//! The relay's connection log into zendiloosd's keeping (docs/architecture.md,
//! 4.18): what the relay says unasked ([`super::RelayClient::subscribe`]),
//! gathered for up to [`GATHER`] or [`BATCH`] entries and kept in one go, so
//! a busy `npm install`'s thousands of connections cost a few writes. What
//! this side reads too slowly is kept as lost, as the relay's own `lost`;
//! what the relay left out of a peer that made too many (`dropped`) is
//! kept as lost too, with whose it was.

use std::future::Future;
use std::time::Duration;

use tokio::sync::broadcast;
use zendiloos_sandbox_proto::control::{self, Message};
use zendiloos_sandboxes::domain::{Connection, LogEntry, LostWhy, Outcome, Service};

/// The most entries kept in one go.
pub const BATCH: usize = 512;
/// How long entries are gathered before they are kept.
pub const GATHER: Duration = Duration::from_secs(1);

/// The entry of the log a message of the relay's is, if it is one.
pub fn entry(message: Message, now_ms: i64) -> Option<LogEntry> {
    match message {
        Message::Connection(connection) => Some(LogEntry::Connection(Connection {
            sandbox: connection.sandbox,
            cid: connection.cid,
            service: match connection.service {
                control::Service::Tcp => Service::Tcp,
                control::Service::Dns => Service::Dns,
                control::Service::Gateway => Service::Gateway,
            },
            started_ms: i64::try_from(connection.started_ms).unwrap_or(now_ms),
            duration_ms: connection.duration_ms,
            destination: connection.destination,
            name: connection.name,
            status: connection.status,
            up: connection.up,
            down: connection.down,
            outcome: match connection.outcome {
                control::Outcome::Ok => Outcome::Ok,
                control::Outcome::Refused => Outcome::Refused,
                control::Outcome::Failed => Outcome::Failed,
            },
            reason: connection.reason.map(|reason| reason.code().to_owned()),
            suppressed: connection.suppressed,
        })),
        Message::Lost { entries } => Some(LogEntry::lagged(now_ms, entries)),
        // A sandbox id the table does not take is kept as no sandbox's.
        Message::Dropped { sandbox, cid, entries } => Some(LogEntry::Lost {
            at_ms: now_ms,
            entries,
            why: LostWhy::TooFast,
            sandbox: sandbox.filter(|id| control::sandbox_id(id)),
            cid,
        }),
        Message::Hello { .. } | Message::Ok | Message::Error { .. } => None,
    }
}

/// Milliseconds since 1970, now.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// Follows the relay's messages for as long as they come, handing each
/// batch of log entries to `keep`, and once a while an empty one (so the
/// log's oldest entries are forgotten also when nothing comes).
pub async fn follow<F, Fut>(mut messages: broadcast::Receiver<Message>, keep: F)
where
    F: Fn(Vec<LogEntry>) -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let mut batch = Vec::new();
        let mut closed = match tokio::time::timeout(IDLE, messages.recv()).await {
            Err(_) => false,
            Ok(received) => take(received, &mut batch),
        };
        if !batch.is_empty() {
            let until = tokio::time::Instant::now() + GATHER;
            while batch.len() < BATCH && !closed {
                match tokio::time::timeout_at(until, messages.recv()).await {
                    Err(_) => break,
                    Ok(received) => closed = take(received, &mut batch),
                }
            }
        }
        if !batch.is_empty() || !closed {
            keep(batch).await;
        }
        if closed {
            return;
        }
    }
}

/// How long the follower waits for a first entry before it hands on an
/// empty batch.
pub const IDLE: Duration = Duration::from_secs(300);

/// Adds what was received to `batch`; true once the messages ended.
fn take(received: Result<Message, broadcast::error::RecvError>, batch: &mut Vec<LogEntry>) -> bool {
    match received {
        Ok(message) => {
            batch.extend(entry(message, now_ms()));
            false
        }
        // Read too slowly here: as lost as what the relay says it lost.
        Err(broadcast::error::RecvError::Lagged(missed)) => {
            batch.push(LogEntry::lagged(now_ms(), missed));
            false
        }
        Err(broadcast::error::RecvError::Closed) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use zendiloos_sandbox_proto::control::Reason;

    use super::*;

    fn connection(cid: u32, outcome: control::Outcome) -> control::Connection {
        control::Connection {
            sandbox: Some("0a1b2c3d4e5f".into()),
            cid,
            service: control::Service::Gateway,
            started_ms: 1_765_000_000_000,
            duration_ms: 40,
            destination: Some("api.anthropic.com:443".into()),
            name: Some("POST /v1/messages".into()),
            status: Some(401),
            up: 300,
            down: 120,
            outcome,
            reason: (outcome == control::Outcome::Refused).then_some(Reason::HostAddress),
            suppressed: 3,
        }
    }

    #[test]
    fn the_relays_entries_become_the_logs() {
        let Some(LogEntry::Connection(kept)) =
            entry(Message::Connection(connection(1000, control::Outcome::Refused)), 5)
        else {
            panic!()
        };
        assert_eq!(kept.service, Service::Gateway);
        assert_eq!(kept.outcome, Outcome::Refused);
        assert_eq!(kept.reason.as_deref(), Some("host_address"));
        assert_eq!((kept.started_ms, kept.status, kept.suppressed), (1_765_000_000_000, Some(401), 3));
        assert_eq!(entry(Message::Lost { entries: 7 }, 5), Some(LogEntry::lagged(5, 7)));
        let dropped = Message::Dropped { sandbox: Some("0a1b2c3d4e5f".into()), cid: 1000, entries: 4000 };
        assert_eq!(
            entry(dropped, 6),
            Some(LogEntry::Lost {
                at_ms: 6,
                entries: 4000,
                why: LostWhy::TooFast,
                sandbox: Some("0a1b2c3d4e5f".into()),
                cid: 1000
            })
        );
        let odd = Message::Dropped { sandbox: Some("NOT-AN-ID".into()), cid: 1, entries: 1 };
        assert!(matches!(entry(odd, 6), Some(LogEntry::Lost { sandbox: None, cid: 1, .. })));
        assert_eq!(entry(Message::Ok, 5), None);
        assert_eq!(entry(Message::Hello { relay: "0.6.0".into() }, 5), None);
        let odd = control::Connection { started_ms: u64::MAX, ..connection(1, control::Outcome::Ok) };
        let Some(LogEntry::Connection(odd)) = entry(Message::Connection(odd), 9) else { panic!() };
        assert_eq!(odd.started_ms, 9, "a time past i64 is taken as now");
    }

    #[tokio::test]
    async fn entries_are_kept_in_batches_and_what_lagged_as_lost() {
        let (sender, receiver) = broadcast::channel(4);
        let batches: Arc<Mutex<Vec<Vec<LogEntry>>>> = Arc::default();
        let kept = Arc::clone(&batches);
        let following = tokio::spawn(follow(receiver, move |batch| {
            let kept = Arc::clone(&kept);
            async move { kept.lock().unwrap().push(batch) }
        }));
        // Six at once into a channel of four: two are missed.
        for cid in 0..6 {
            sender.send(Message::Connection(connection(1000 + cid, control::Outcome::Ok))).unwrap();
        }
        sender.send(Message::Ok).unwrap();
        drop(sender);
        tokio::time::timeout(Duration::from_secs(10), following).await.unwrap().unwrap();
        let batches = batches.lock().unwrap();
        let all: Vec<&LogEntry> = batches.iter().flatten().collect();
        assert!(matches!(all[0], LogEntry::Lost { entries: 3, .. }), "{all:?}");
        let cids: Vec<u32> = all
            .iter()
            .filter_map(|entry| match entry {
                LogEntry::Connection(connection) => Some(connection.cid),
                LogEntry::Lost { .. } => None,
            })
            .collect();
        assert_eq!(cids, [1003, 1004, 1005]);
        assert_eq!(batches.len(), 1, "gathered into one");
    }
}
