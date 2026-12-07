//! The connection log: an entry per connection, query and gateway request
//! of every sandbox, to every control client (zendiloosd keeps it) and,
//! refused ones, to the journal. Never with a key: the entries have no
//! field one could be in. Refusals a peer can repeat as fast as it likes
//! are logged once a minute per CID, service and reason, the next entry
//! saying how many were left out, so they cannot flood the journal or the
//! clients: a peer that is no running sandbox (a process on the host,
//! another VM), a sandbox at its limit (`too_many`), and the gateway's
//! refused methods and paths (`no_route`).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;
use zendiloos_sandbox_proto::control::{Connection, Outcome, Reason, Service};

/// Entries kept for a control client that reads slowly; older ones are
/// counted as lost.
const BACKLOG: usize = 4096;
/// How often refusals of one kind ([`throttled`]) of one CID and service
/// are logged.
const EVERY: Duration = Duration::from_secs(60);
/// Kinds of refusal remembered for that at most; the ones not heard of for
/// a minute go first.
const REMEMBERED: usize = 1024;

/// Whether refusals for `reason` are logged once a minute only: those a
/// peer can repeat at will, and that say nothing new the second time.
fn throttled(reason: Reason) -> bool {
    matches!(reason, Reason::UnknownPeer | Reason::TooMany | Reason::NoRoute)
}

#[derive(Debug)]
pub struct ConnectionLog {
    sender: broadcast::Sender<Connection>,
    /// When a throttled refusal of a CID, service and reason was last
    /// logged, and how many were left out since.
    shown: Mutex<HashMap<(u32, Service, Reason), Shown>>,
}

#[derive(Debug, Clone, Copy)]
struct Shown {
    at: Instant,
    left_out: u64,
}

impl Default for ConnectionLog {
    fn default() -> Self {
        Self { sender: broadcast::channel(BACKLOG).0, shown: Mutex::default() }
    }
}

impl ConnectionLog {
    pub fn record(&self, mut entry: Connection) {
        if let Some(reason) = entry.reason
            && throttled(reason)
        {
            match self.admit(entry.cid, entry.service, reason, Instant::now()) {
                Some(left_out) => entry.suppressed = left_out,
                None => return,
            }
        }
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
                reason = entry.reason.map(Reason::code).unwrap_or("-"), suppressed = entry.suppressed,
                "connection not carried"
            ),
        }
        // Without a client nobody keeps it.
        let _ = self.sender.send(entry);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Connection> {
        self.sender.subscribe()
    }

    /// Whether a refusal of `cid`'s `service` for `reason` is logged at
    /// `now`, with how many like it were left out since the last one;
    /// `None` if it is left out itself.
    fn admit(&self, cid: u32, service: Service, reason: Reason, now: Instant) -> Option<u64> {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = shown.get_mut(&(cid, service, reason)) {
            if now.saturating_duration_since(last.at) < EVERY {
                last.left_out += 1;
                return None;
            }
            let left_out = last.left_out;
            *last = Shown { at: now, left_out: 0 };
            return Some(left_out);
        }
        if shown.len() >= REMEMBERED {
            shown.retain(|_, last| now.saturating_duration_since(last.at) < EVERY);
            if shown.len() >= REMEMBERED {
                shown.clear();
            }
        }
        shown.insert((cid, service, reason), Shown { at: now, left_out: 0 });
        Some(0)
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
            suppressed: 0,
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

    #[test]
    fn refusals_are_logged_once_a_minute_per_service_and_reason_with_a_count() {
        let log = ConnectionLog::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let unknown = Reason::UnknownPeer;
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(0)), Some(0));
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(1)), None);
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(59)), None);
        // Another service, another peer, another reason: their own minute.
        assert_eq!(log.admit(1, Service::Dns, unknown, at(1)), Some(0));
        assert_eq!(log.admit(7, Service::Tcp, unknown, at(1)), Some(0));
        assert_eq!(log.admit(1, Service::Tcp, Reason::TooMany, at(1)), Some(0));
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(60)), Some(2));
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(61)), None);
        assert_eq!(log.admit(1, Service::Tcp, unknown, at(200)), Some(1));
        // What is remembered is bounded: those quiet for a minute go first.
        for cid in 100..100 + REMEMBERED as u32 {
            log.admit(cid, Service::Gateway, unknown, at(300));
        }
        assert!(log.shown.lock().unwrap().len() <= REMEMBERED);
        log.admit(5, Service::Gateway, unknown, at(300));
        assert!(log.shown.lock().unwrap().len() <= REMEMBERED);
        log.admit(6, Service::Gateway, unknown, at(301));
        assert!(log.shown.lock().unwrap().len() <= REMEMBERED);
    }

    #[test]
    fn an_unknown_peers_flood_reaches_the_clients_once() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        for _ in 0..50 {
            log.record(began.refused(None, 9, Service::Tcp, Outcome::Refused, Reason::UnknownPeer));
        }
        // A sandbox's refusals of a destination are never left out.
        for _ in 0..3 {
            log.record(began.refused(
                Some("0123456789ab"),
                42,
                Service::Tcp,
                Outcome::Refused,
                Reason::ClosedAddress,
            ));
        }
        let first = client.try_recv().unwrap();
        assert_eq!((first.cid, first.suppressed), (9, 0));
        for _ in 0..3 {
            assert_eq!(client.try_recv().unwrap().reason, Some(Reason::ClosedAddress));
        }
        assert!(client.try_recv().is_err());
    }

    /// A sandbox at its limit, or asking the gateway for what it does not
    /// pass, again and again: once a minute per service and reason.
    #[test]
    fn a_sandboxs_floods_of_refusals_reach_the_clients_once() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        for (service, reason) in [
            (Service::Dns, Reason::TooMany),
            (Service::Gateway, Reason::TooMany),
            (Service::Gateway, Reason::NoRoute),
        ] {
            for _ in 0..50 {
                log.record(began.refused(Some("0123456789ab"), 42, service, Outcome::Refused, reason));
            }
        }
        for (service, reason) in [
            (Service::Dns, Reason::TooMany),
            (Service::Gateway, Reason::TooMany),
            (Service::Gateway, Reason::NoRoute),
        ] {
            let entry = client.try_recv().unwrap();
            assert_eq!((entry.service, entry.reason, entry.suppressed), (service, Some(reason), 0));
            assert_eq!(entry.sandbox.as_deref(), Some("0123456789ab"));
        }
        assert!(client.try_recv().is_err());
        assert!(throttled(Reason::UnknownPeer));
        for reason in [Reason::ClosedAddress, Reason::HostAddress, Reason::Unreachable, Reason::BadRequest] {
            assert!(!throttled(reason), "{reason:?}");
        }
    }
}
