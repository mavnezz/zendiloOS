//! The connection log: an entry per connection, query and gateway request
//! of every sandbox, to every control client (zendiloosd keeps it) and,
//! refused ones, to the journal. Never with a key: the entries have no
//! field one could be in.
//!
//! What a peer can make as fast as it likes is bounded twice, so it floods
//! neither the journal nor the clients nor what they keep:
//!
//! - refusals that say nothing new the second time are logged once a minute
//!   per CID, service and reason, the next entry saying how many were left
//!   out: a peer that is no running sandbox (a process on the host, another
//!   VM), a sandbox at its limit (`too_many`), and the gateway's refused
//!   methods and paths (`no_route`);
//! - every CID's entries pass a token bucket, [`BURST`] at once and then
//!   [`RATE`] a second: what goes beyond (DNS queries in a loop, connections
//!   to a closed address or requests that are none, again and again) is
//!   counted, and said as one `dropped` message per CID every
//!   [`DROPPED_EVERY`] at most.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;
use zendiloos_sandbox_proto::control::{Connection, Message, Outcome, Reason, Service};

/// Entries kept for a control client that reads slowly; older ones are
/// counted as lost.
const BACKLOG: usize = 4096;
/// How often refusals of one kind ([`throttled`]) of one CID and service
/// are logged.
const EVERY: Duration = Duration::from_secs(60);
/// Kinds of refusal remembered for that at most; the ones not heard of for
/// a minute go first.
const REMEMBERED: usize = 1024;
/// Entries one CID may make at once before its steady rate applies: a busy
/// `npm install`'s connections and queries fit.
pub const BURST: u32 = 1000;
/// Entries of one CID passed on per second once its burst is spent.
pub const RATE: u32 = 20;
/// How often the entries left out are said, per CID at most.
pub const DROPPED_EVERY: Duration = Duration::from_secs(10);
/// CIDs a bucket is kept for at most: full ones with nothing to say go
/// first (a full bucket is as good as none).
const BUCKETS: usize = 4096;

/// Whether refusals for `reason` are logged once a minute only: those a
/// peer can repeat at will, and that say nothing new the second time.
fn throttled(reason: Reason) -> bool {
    matches!(reason, Reason::UnknownPeer | Reason::TooMany | Reason::NoRoute)
}

#[derive(Debug)]
pub struct ConnectionLog {
    sender: broadcast::Sender<Message>,
    /// When a throttled refusal of a CID, service and reason was last
    /// logged, and how many were left out since.
    shown: Mutex<HashMap<(u32, Service, Reason), Shown>>,
    /// Each CID's token bucket, and what it left out since it was said.
    buckets: Mutex<HashMap<u32, Bucket>>,
}

#[derive(Debug, Clone, Copy)]
struct Shown {
    at: Instant,
    left_out: u64,
}

/// A CID's entries still to pass at once, and those left out.
#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    at: Instant,
    /// Left out since the last `dropped` said, and whose they were.
    dropped: u64,
    sandbox: Option<String>,
}

impl Bucket {
    fn full(now: Instant) -> Self {
        Self { tokens: f64::from(BURST), at: now, dropped: 0, sandbox: None }
    }

    /// Filled up for the time since it was last looked at.
    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = elapsed.mul_add(f64::from(RATE), self.tokens).min(f64::from(BURST));
        self.at = now;
    }

    /// Nothing to say and nothing spent: as good as none.
    fn idle(&self) -> bool {
        self.dropped == 0 && self.tokens >= f64::from(BURST)
    }
}

impl Default for ConnectionLog {
    fn default() -> Self {
        Self { sender: broadcast::channel(BACKLOG).0, shown: Mutex::default(), buckets: Mutex::default() }
    }
}

impl ConnectionLog {
    pub fn record(&self, entry: Connection) {
        self.record_at(entry, Instant::now());
    }

    fn record_at(&self, mut entry: Connection, now: Instant) {
        if let Some(reason) = entry.reason
            && throttled(reason)
        {
            match self.admit(entry.cid, entry.service, reason, now) {
                Some(left_out) => entry.suppressed = left_out,
                None => return,
            }
        }
        if !self.pass(entry.cid, entry.sandbox.as_deref(), now) {
            return;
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
        let _ = self.sender.send(Message::Connection(entry));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Message> {
        self.sender.subscribe()
    }

    /// Whether an entry of `cid` passes its bucket at `now`; one that does
    /// not is counted, to be said by [`Self::say_dropped`].
    fn pass(&self, cid: u32, sandbox: Option<&str>, now: Instant) -> bool {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if !buckets.contains_key(&cid) && buckets.len() >= BUCKETS {
            buckets.retain(|_, bucket| {
                bucket.refill(now);
                !bucket.idle()
            });
            if buckets.len() >= BUCKETS {
                buckets.retain(|_, bucket| bucket.dropped > 0);
            }
        }
        let bucket = buckets.entry(cid).or_insert_with(|| Bucket::full(now));
        bucket.refill(now);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            return true;
        }
        bucket.dropped += 1;
        bucket.sandbox = sandbox.map(str::to_owned);
        false
    }

    /// Says, for each CID whose entries were left out since, how many (one
    /// `dropped` each); buckets as good as none are forgotten.
    pub fn say_dropped(&self, now: Instant) {
        let said: Vec<(Option<String>, u32, u64)> = {
            let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
            let said = buckets
                .iter_mut()
                .filter(|(_, bucket)| bucket.dropped > 0)
                .map(|(cid, bucket)| (bucket.sandbox.take(), *cid, std::mem::take(&mut bucket.dropped)))
                .collect();
            buckets.retain(|_, bucket| {
                bucket.refill(now);
                !bucket.idle()
            });
            said
        };
        for (sandbox, cid, entries) in said {
            tracing::warn!(
                sandbox = sandbox.as_deref().unwrap_or("-"),
                cid,
                entries,
                "connection log: entries left out, made faster than the log takes them"
            );
            let _ = self.sender.send(Message::Dropped { sandbox, cid, entries });
        }
    }

    /// [`Self::say_dropped`] every [`DROPPED_EVERY`], for good.
    pub async fn say_dropped_for_good(&self) {
        let mut every = tokio::time::interval(DROPPED_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            self.say_dropped(Instant::now());
        }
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

    /// The connection a message of the log is.
    fn connection(message: Message) -> Connection {
        match message {
            Message::Connection(connection) => connection,
            other => panic!("not a connection: {other:?}"),
        }
    }

    fn next(client: &mut broadcast::Receiver<Message>) -> Connection {
        connection(client.try_recv().unwrap())
    }

    #[test]
    fn every_subscriber_gets_every_entry() {
        let log = ConnectionLog::default();
        let mut a = log.subscribe();
        let mut b = log.subscribe();
        let began = Began::now();
        log.record(began.entry(Some("0123456789ab"), 42, Service::Tcp));
        log.record(began.refused(None, 1, Service::Dns, Outcome::Refused, Reason::UnknownPeer));
        for receiver in [&mut a, &mut b] {
            assert_eq!(next(receiver).outcome, Outcome::Ok);
            let refused = next(receiver);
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
        // A sandbox's refusals of a destination are each logged, within
        // its bucket.
        for _ in 0..3 {
            log.record(began.refused(
                Some("0123456789ab"),
                42,
                Service::Tcp,
                Outcome::Refused,
                Reason::ClosedAddress,
            ));
        }
        let first = next(&mut client);
        assert_eq!((first.cid, first.suppressed), (9, 0));
        for _ in 0..3 {
            assert_eq!(next(&mut client).reason, Some(Reason::ClosedAddress));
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
        let kinds = [
            (Service::Dns, Reason::TooMany),
            (Service::Gateway, Reason::TooMany),
            (Service::Gateway, Reason::NoRoute),
        ];
        for (service, reason) in kinds {
            for _ in 0..50 {
                log.record(began.refused(Some("0123456789ab"), 42, service, Outcome::Refused, reason));
            }
        }
        for (service, reason) in kinds {
            let entry = next(&mut client);
            assert_eq!((entry.service, entry.reason, entry.suppressed), (service, Some(reason), 0));
            assert_eq!(entry.sandbox.as_deref(), Some("0123456789ab"));
        }
        assert!(client.try_recv().is_err());
        assert!(throttled(Reason::UnknownPeer));
        for reason in [Reason::ClosedAddress, Reason::HostAddress, Reason::Unreachable, Reason::BadRequest] {
            assert!(!throttled(reason), "{reason:?}");
        }
    }

    /// A CID's entries: a burst at once, then the steady rate; the rest is
    /// counted and said as one `dropped`, its own for each CID.
    #[test]
    fn a_cids_entries_pass_a_burst_then_its_rate_and_the_rest_is_said_as_dropped() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        let start = Instant::now();
        let id = Some("0123456789ab");
        // DNS queries in a loop: more than the burst at once.
        for _ in 0..BURST + 500 {
            log.record_at(began.entry(id, 42, Service::Dns), start);
        }
        // Another sandbox's entries are not held up by it.
        log.record_at(began.entry(Some("abcdefabcdef"), 43, Service::Tcp), start);
        let mut passed = 0;
        while let Ok(message) = client.try_recv() {
            if connection(message).cid == 42 {
                passed += 1;
            }
        }
        assert_eq!(passed, BURST);
        log.say_dropped(start);
        assert_eq!(
            client.try_recv().unwrap(),
            Message::Dropped { sandbox: id.map(str::to_owned), cid: 42, entries: 500 }
        );
        assert!(client.try_recv().is_err(), "nothing else to say");
        log.say_dropped(start + Duration::from_millis(1));
        assert!(client.try_recv().is_err(), "said once");
        // A second later, the rate's worth passes again.
        let later = start + Duration::from_secs(1);
        for _ in 0..RATE * 3 {
            log.record_at(began.entry(id, 42, Service::Dns), later);
        }
        let mut passed = 0;
        while client.try_recv().is_ok() {
            passed += 1;
        }
        assert_eq!(passed, RATE);
        log.say_dropped(later);
        assert_eq!(
            client.try_recv().unwrap(),
            Message::Dropped { sandbox: id.map(str::to_owned), cid: 42, entries: u64::from(RATE * 2) }
        );
        // Once full again, its bucket is forgotten.
        log.say_dropped(later + Duration::from_secs(u64::from(BURST / RATE) + 1));
        assert!(log.buckets.lock().unwrap().is_empty());
    }

    /// Connections to a closed address again and again: each logged within
    /// the burst, the rest counted, and the journal and the clients spared.
    #[test]
    fn a_flood_of_refused_connections_is_bounded() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        let now = Instant::now();
        for _ in 0..5000 {
            log.record_at(
                began.refused(
                    Some("0123456789ab"),
                    42,
                    Service::Tcp,
                    Outcome::Refused,
                    Reason::ClosedAddress,
                ),
                now,
            );
        }
        log.say_dropped(now);
        let mut connections = 0;
        let mut dropped = 0;
        while let Ok(message) = client.try_recv() {
            match message {
                Message::Connection(_) => connections += 1,
                Message::Dropped { entries, .. } => dropped += entries,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!((connections, dropped), (BURST, 5000 - u64::from(BURST)));
    }

    /// Buckets are kept for so many CIDs at most.
    #[test]
    fn the_buckets_kept_are_bounded() {
        let log = ConnectionLog::default();
        let began = Began::now();
        let now = Instant::now();
        for cid in 3..3 + 2 * BUCKETS as u32 {
            log.record_at(began.entry(None, cid, Service::Tcp), now);
        }
        assert!(log.buckets.lock().unwrap().len() <= BUCKETS);
        // One with entries left out to say is kept.
        for _ in 0..=BURST {
            log.record_at(began.entry(None, 2, Service::Tcp), now);
        }
        for cid in 10_000..10_000 + 2 * BUCKETS as u32 {
            log.record_at(began.entry(None, cid, Service::Tcp), now);
        }
        assert_eq!(log.buckets.lock().unwrap()[&2].dropped, 1);
    }
}
