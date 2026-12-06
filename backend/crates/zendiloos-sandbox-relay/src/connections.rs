//! The connection log: an entry per connection, query and gateway request
//! of every sandbox, to every control client (zendiloosd keeps it) and,
//! refused ones, to the journal. Never with a key: the entries have no
//! field one could be in.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;
use zendiloos_sandbox_proto::control::{Connection, Outcome, Reason, Service};

/// Entries kept for a control client that reads slowly; older ones are
/// counted as lost.
const BACKLOG: usize = 4096;

#[derive(Debug)]
pub struct ConnectionLog {
    sender: broadcast::Sender<Connection>,
}

impl Default for ConnectionLog {
    fn default() -> Self {
        Self { sender: broadcast::channel(BACKLOG).0 }
    }
}

impl ConnectionLog {
    pub fn record(&self, entry: Connection) {
        let sandbox = entry.sandbox.as_deref().unwrap_or("-");
        let destination = entry.destination.as_deref().unwrap_or("-");
        let name = entry.name.as_deref().unwrap_or("-");
        match entry.outcome {
            Outcome::Ok => tracing::debug!(
                sandbox, cid = entry.cid, service = ?entry.service, destination, name,
                up = entry.up, down = entry.down, "connection"
            ),
            outcome => tracing::info!(
                sandbox, cid = entry.cid, service = ?entry.service, destination, name, ?outcome,
                reason = entry.reason.map(Reason::code).unwrap_or("-"), "connection not carried"
            ),
        }
        // Without a client nobody keeps it.
        let _ = self.sender.send(entry);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Connection> {
        self.sender.subscribe()
    }
}

/// When a connection began, for its entry's time and duration.
#[derive(Debug, Clone, Copy)]
pub struct Began {
    unix_ms: u64,
    instant: Instant,
}

impl Began {
    pub fn now() -> Self {
        let unix_ms =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_millis() as u64).unwrap_or(0);
        Self { unix_ms, instant: Instant::now() }
    }

    /// Milliseconds since.
    pub fn elapsed_ms(&self) -> u64 {
        self.instant.elapsed().as_millis() as u64
    }

    /// An entry for it, as far as it went until now: no bytes yet, carried.
    pub fn entry(&self, sandbox: Option<&str>, cid: u32, service: Service) -> Connection {
        Connection {
            sandbox: sandbox.map(str::to_owned),
            cid,
            service,
            started_ms: self.unix_ms,
            duration_ms: self.elapsed_ms(),
            destination: None,
            name: None,
            status: None,
            up: 0,
            down: 0,
            outcome: Outcome::Ok,
            reason: None,
        }
    }

    /// An entry for a connection refused, or one that failed.
    pub fn refused(
        &self,
        sandbox: Option<&str>,
        cid: u32,
        service: Service,
        outcome: Outcome,
        reason: Reason,
    ) -> Connection {
        Connection { outcome, reason: Some(reason), ..self.entry(sandbox, cid, service) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_subscriber_gets_every_entry() {
        let log = ConnectionLog::default();
        let mut a = log.subscribe();
        let mut b = log.subscribe();
        let began = Began::now();
        log.record(began.entry(Some("0123456789ab"), 42, Service::Tcp));
        log.record(began.refused(None, 1, Service::Dns, Outcome::Refused, Reason::UnknownPeer));
        for receiver in [&mut a, &mut b] {
            assert_eq!(receiver.try_recv().unwrap().outcome, Outcome::Ok);
            let refused = receiver.try_recv().unwrap();
            assert_eq!(refused.reason, Some(Reason::UnknownPeer));
            assert_eq!(refused.sandbox, None);
        }
        assert!(began.entry(None, 3, Service::Gateway).started_ms > 1_700_000_000_000);
    }
}
