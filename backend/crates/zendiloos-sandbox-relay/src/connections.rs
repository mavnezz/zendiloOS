//! The connection log: an entry per connection, query and gateway request
//! of every sandbox, to every control client (zendiloosd keeps it) and,
//! refused ones, to the journal, one line a minute per CID, service and
//! reason with how many it stands for, so that no sandbox fills the
//! journal. Never with a key: the entries have no field one could be in.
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
//!
//! What was carried out of a sandbox (its TCP connections and gateway
//! requests) has a bucket of its own, so no flood of queries or refusals
//! hides it, and what goes beyond that one is not dropped but gathered by
//! destination, one entry for each every [`DROPPED_EVERY`] with the bytes
//! of all.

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
/// Destinations one CID's carried connections beyond its bucket are
/// gathered by at most, those most was sent to; the others are gathered
/// as one without a destination.
const GATHERED: usize = 64;
/// Buckets kept at most: full ones with nothing to say go first (a full
/// bucket is as good as none).
const BUCKETS: usize = 4096;

/// Whether refusals for `reason` are logged once a minute only: those a
/// peer can repeat at will, and that say nothing new the second time.
fn throttled(reason: Reason) -> bool {
    matches!(reason, Reason::UnknownPeer | Reason::TooMany | Reason::NoRoute)
}

/// Whose bucket an entry passes: what a sandbox carried, or all else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Class {
    Carried,
    Other,
}

impl Class {
    fn of(entry: &Connection) -> Self {
        if entry.outcome == Outcome::Ok && entry.service != Service::Dns {
            Self::Carried
        } else {
            Self::Other
        }
    }
}

#[derive(Debug)]
pub struct ConnectionLog {
    sender: broadcast::Sender<Message>,
    /// When a throttled refusal of a CID, service and reason was last
    /// logged, and how many were left out since.
    shown: OnceAMinute,
    /// The same for what the journal is told of the others.
    journaled: OnceAMinute,
    /// Each CID's token buckets, and what they left out since it was said.
    buckets: Mutex<HashMap<(u32, Class), Bucket>>,
}

/// What was said at most a minute ago, by CID, service and reason.
#[derive(Debug, Default)]
struct OnceAMinute(Mutex<HashMap<(u32, Service, Reason), Shown>>);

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
    /// Carried ones beyond the bucket, by service and destination.
    gathered: HashMap<(Service, Option<String>), Connection>,
}

impl Bucket {
    fn full(now: Instant) -> Self {
        Self { tokens: f64::from(BURST), at: now, dropped: 0, sandbox: None, gathered: HashMap::new() }
    }

    /// Filled up for the time since it was last looked at.
    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = elapsed.mul_add(f64::from(RATE), self.tokens).min(f64::from(BURST));
        self.at = now;
    }

    /// Nothing left out that is still to be said.
    fn quiet(&self) -> bool {
        self.dropped == 0 && self.gathered.is_empty()
    }

    /// Nothing to say and nothing spent: as good as none.
    fn idle(&self) -> bool {
        self.quiet() && self.tokens >= f64::from(BURST)
    }

    /// Adds a carried connection to the entry of its destination, which
    /// says as `suppressed` how many more like it there were.
    fn gather(&mut self, mut entry: Connection) {
        let key = (entry.service, entry.destination.clone());
        if self.gathered.len() >= GATHERED && !self.gathered.contains_key(&key) {
            // The least sent to loses its name, so none hides what much was
            // sent to behind many of little.
            let least = self
                .gathered
                .iter()
                .filter(|((_, destination), _)| destination.is_some())
                .min_by_key(|(_, sum)| sum.up)
                .map(|(key, sum)| (key.clone(), sum.up));
            if let Some((least, up)) = least
                && up < entry.up
                && let Some(sum) = self.gathered.remove(&least)
            {
                self.add(nameless(sum));
            } else {
                entry = nameless(entry);
            }
        }
        self.add(entry);
    }

    fn add(&mut self, entry: Connection) {
        let key = (entry.service, entry.destination.clone());
        let Some(sum) = self.gathered.get_mut(&key) else {
            self.gathered.insert(key, entry);
            return;
        };
        let end = (sum.started_ms + sum.duration_ms).max(entry.started_ms + entry.duration_ms);
        sum.started_ms = sum.started_ms.min(entry.started_ms);
        sum.duration_ms = end - sum.started_ms;
        sum.up = sum.up.saturating_add(entry.up);
        sum.down = sum.down.saturating_add(entry.down);
        sum.suppressed += entry.suppressed + 1;
        if sum.name != entry.name {
            sum.name = None;
        }
        if sum.status != entry.status {
            sum.status = None;
        }
    }
}

/// An entry without where it went.
fn nameless(mut entry: Connection) -> Connection {
    entry.destination = None;
    entry.name = None;
    entry
}

impl Default for ConnectionLog {
    fn default() -> Self {
        Self {
            sender: broadcast::channel(BACKLOG).0,
            shown: OnceAMinute::default(),
            journaled: OnceAMinute::default(),
            buckets: Mutex::default(),
        }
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
            match self.shown.admit(entry.cid, entry.service, reason, now) {
                Some(left_out) => entry.suppressed = left_out,
                None => return,
            }
        }
        let Some(entry) = self.pass(entry, now) else { return };
        self.journal(&entry, now);
        // Without a client nobody keeps it.
        let _ = self.sender.send(Message::Connection(entry));
    }

    /// One line of the journal for the entry; for what was not carried,
    /// once a minute only.
    fn journal(&self, entry: &Connection, now: Instant) {
        let sandbox = entry.sandbox.as_deref().unwrap_or("-");
        let destination = entry.destination.as_deref().unwrap_or("-");
        let name = entry.name.as_deref().unwrap_or("-");
        match entry.outcome {
            Outcome::Ok => tracing::debug!(
                sandbox, cid = entry.cid, service = ?entry.service, destination, name,
                up = entry.up, down = entry.down, "connection"
            ),
            outcome => {
                let left_out = match entry.reason {
                    Some(reason) => self.journaled.admit(entry.cid, entry.service, reason, now),
                    None => Some(0),
                };
                let Some(left_out) = left_out else { return };
                tracing::info!(
                    sandbox, cid = entry.cid, service = ?entry.service, destination, name, ?outcome,
                    reason = entry.reason.map(Reason::code).unwrap_or("-"),
                    suppressed = entry.suppressed + left_out,
                    "connection not carried"
                );
            }
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Message> {
        self.sender.subscribe()
    }

    /// The entry, if it passes its bucket at `now`; one that does not is
    /// gathered or counted, to be said by [`Self::say_dropped`].
    fn pass(&self, entry: Connection, now: Instant) -> Option<Connection> {
        let class = Class::of(&entry);
        let key = (entry.cid, class);
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if !buckets.contains_key(&key) && buckets.len() >= BUCKETS {
            buckets.retain(|_, bucket| {
                bucket.refill(now);
                !bucket.idle()
            });
            if buckets.len() >= BUCKETS {
                buckets.retain(|_, bucket| !bucket.quiet());
            }
        }
        let bucket = buckets.entry(key).or_insert_with(|| Bucket::full(now));
        bucket.refill(now);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            return Some(entry);
        }
        match class {
            Class::Carried => bucket.gather(entry),
            Class::Other => {
                bucket.dropped += 1;
                bucket.sandbox = entry.sandbox;
            }
        }
        None
    }

    /// Says, for each CID whose entries were left out since, what was
    /// gathered of those carried and how many others there were (one
    /// `dropped` each); buckets as good as none are forgotten.
    pub fn say_dropped(&self, now: Instant) {
        let (gathered, said) = {
            let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
            let gathered: Vec<Connection> = buckets
                .values_mut()
                .flat_map(|bucket| std::mem::take(&mut bucket.gathered))
                .map(|(_, e)| e)
                .collect();
            let said: Vec<(Option<String>, u32, u64)> = buckets
                .iter_mut()
                .filter(|(_, bucket)| bucket.dropped > 0)
                .map(|((cid, _), bucket)| (bucket.sandbox.take(), *cid, std::mem::take(&mut bucket.dropped)))
                .collect();
            buckets.retain(|_, bucket| {
                bucket.refill(now);
                !bucket.idle()
            });
            (gathered, said)
        };
        for entry in gathered {
            self.journal(&entry, now);
            let _ = self.sender.send(Message::Connection(entry));
        }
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
}

impl OnceAMinute {
    /// Whether a refusal of `cid`'s `service` for `reason` is logged at
    /// `now`, with how many like it were left out since the last one;
    /// `None` if it is left out itself.
    fn admit(&self, cid: u32, service: Service, reason: Reason, now: Instant) -> Option<u64> {
        let mut shown = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(0)), Some(0));
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(1)), None);
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(59)), None);
        // Another service, another peer, another reason: their own minute.
        assert_eq!(log.shown.admit(1, Service::Dns, unknown, at(1)), Some(0));
        assert_eq!(log.shown.admit(7, Service::Tcp, unknown, at(1)), Some(0));
        assert_eq!(log.shown.admit(1, Service::Tcp, Reason::TooMany, at(1)), Some(0));
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(60)), Some(2));
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(61)), None);
        assert_eq!(log.shown.admit(1, Service::Tcp, unknown, at(200)), Some(1));
        // What is remembered is bounded: those quiet for a minute go first.
        for cid in 100..100 + REMEMBERED as u32 {
            log.shown.admit(cid, Service::Gateway, unknown, at(300));
        }
        assert!(log.shown.0.lock().unwrap().len() <= REMEMBERED);
        log.shown.admit(5, Service::Gateway, unknown, at(300));
        assert!(log.shown.0.lock().unwrap().len() <= REMEMBERED);
        log.shown.admit(6, Service::Gateway, unknown, at(301));
        assert!(log.shown.0.lock().unwrap().len() <= REMEMBERED);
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
            log.record_at(began.entry(None, 2, Service::Dns), now);
        }
        for cid in 10_000..10_000 + 2 * BUCKETS as u32 {
            log.record_at(began.entry(None, cid, Service::Tcp), now);
        }
        assert_eq!(log.buckets.lock().unwrap()[&(2, Class::Other)].dropped, 1);
    }

    /// Queries in a loop take nothing from what is told of the connections
    /// that carried something out.
    #[test]
    fn a_flood_of_queries_hides_no_connection() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        let now = Instant::now();
        let id = Some("0123456789ab");
        for _ in 0..2 * BURST {
            log.record_at(began.entry(id, 42, Service::Dns), now);
        }
        let upload = Connection { up: 5_000_000, ..began.entry(id, 42, Service::Tcp) };
        log.record_at(upload.clone(), now);
        let mut last = None;
        while let Ok(message) = client.try_recv() {
            last = Some(connection(message));
        }
        assert_eq!(last, Some(upload));
    }

    /// Carried connections beyond the bucket: none is lost, they are said
    /// by destination with their bytes, and as one beyond so many of them.
    #[test]
    fn carried_connections_beyond_the_bucket_are_gathered_by_destination() {
        let log = ConnectionLog::default();
        let mut client = log.subscribe();
        let began = Began::now();
        let now = Instant::now();
        let carried = |destination: &str, up| Connection {
            destination: Some(destination.to_owned()),
            name: Some("example.com".to_owned()),
            up,
            down: 1,
            ..began.entry(Some("0123456789ab"), 42, Service::Tcp)
        };
        for _ in 0..BURST {
            log.record_at(carried("198.51.100.1:443", 1), now);
        }
        while client.try_recv().is_ok() {}
        for _ in 0..3 {
            log.record_at(carried("203.0.113.7:443", 700), now);
        }
        assert!(client.try_recv().is_err());
        log.say_dropped(now);
        let gathered = next(&mut client);
        assert_eq!(gathered.destination.as_deref(), Some("203.0.113.7:443"));
        assert_eq!(gathered.name.as_deref(), Some("example.com"));
        assert_eq!((gathered.up, gathered.down, gathered.suppressed), (2100, 3, 2));
        assert!(client.try_recv().is_err(), "nothing was dropped");
        for n in 0..GATHERED + 10 {
            log.record_at(carried(&format!("203.0.113.7:{}", 1000 + n), 5), now);
        }
        log.say_dropped(now);
        let mut entries = Vec::new();
        while let Ok(message) = client.try_recv() {
            entries.push(connection(message));
        }
        assert_eq!(entries.len(), GATHERED + 1);
        assert_eq!(entries.iter().map(|entry| entry.up).sum::<u64>(), 5 * (GATHERED as u64 + 10));
        let rest = entries.iter().find(|entry| entry.destination.is_none()).unwrap();
        assert_eq!((rest.suppressed, rest.up), (9, 50));
        // Much sent once so many others are gathered is said by its name.
        for n in 0..BURST as usize + GATHERED {
            log.record_at(carried(&format!("203.0.113.7:{}", 1000 + n % GATHERED), 5), now);
        }
        log.record_at(carried("198.51.100.9:443", 5_000_000), now);
        log.say_dropped(now);
        let mut entries = Vec::new();
        while let Ok(message) = client.try_recv() {
            entries.push(connection(message));
        }
        let upload = entries.iter().find(|entry| entry.destination.as_deref() == Some("198.51.100.9:443"));
        assert_eq!(upload.unwrap().up, 5_000_000);
    }

    /// The journal hears of a flood of refusals once a minute, with how
    /// many it stands for, though each is an entry of the log.
    #[test]
    fn the_journal_hears_of_a_kind_of_refusal_once_a_minute() {
        #[derive(Clone, Default)]
        struct Lines(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Lines {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber =
            tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
        tracing::subscriber::with_default(subscriber, || {
            let log = ConnectionLog::default();
            let mut client = log.subscribe();
            let began = Began::now();
            let now = Instant::now();
            for second in 0..=60 {
                log.record_at(
                    began.refused(
                        Some("0123456789ab"),
                        42,
                        Service::Tcp,
                        Outcome::Refused,
                        Reason::ClosedAddress,
                    ),
                    now + Duration::from_secs(second),
                );
            }
            assert_eq!(std::iter::from_fn(|| client.try_recv().ok()).count(), 61);
        });
        let said = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert_eq!(said.lines().count(), 2, "{said}");
        assert!(said.lines().last().unwrap().contains("suppressed=59"), "{said}");
    }
}
