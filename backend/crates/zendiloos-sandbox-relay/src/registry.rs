//! The running sandboxes as zendiloosd last named them, by CID, with their
//! keys and openings; how many connections each has open, and how fast it
//! may ask the host's resolver.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use zendiloos_sandbox_proto::address::Opening;
use zendiloos_sandbox_proto::control::{Keys, Sandbox};

/// A running sandbox: its id, its keys (in memory only) and what is opened
/// to it.
#[derive(Debug)]
pub struct Running {
    pub id: String,
    pub keys: Keys,
    pub open: Vec<Opening>,
}

#[derive(Debug, Default)]
pub struct Registry {
    running: RwLock<HashMap<u32, Arc<Running>>>,
    /// Tells the open connections that a set came.
    changed: watch::Sender<()>,
}

impl Registry {
    /// The whole set: a CID not named is no running sandbox any more. Its
    /// open connections go on until the guest is gone; new ones, and its
    /// next request through the gateway, are refused. A sandbox still named
    /// loses the connections to what is no longer open to it
    /// ([`Self::changes`]).
    pub fn set(&self, sandboxes: Vec<Sandbox>) {
        let running = sandboxes
            .into_iter()
            .map(|sandbox| {
                let running = Running { id: sandbox.id, keys: sandbox.keys, open: sandbox.open };
                (sandbox.cid, Arc::new(running))
            })
            .collect();
        *self.running.write().unwrap_or_else(PoisonError::into_inner) = running;
        self.changed.send_replace(());
    }

    /// Changes at every set from now on.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn get(&self, cid: u32) -> Option<Arc<Running>> {
        self.running.read().unwrap_or_else(PoisonError::into_inner).get(&cid).cloned()
    }
}

/// At most so many connections of one service per sandbox at once, so one
/// sandbox cannot take every descriptor the relay has.
#[derive(Debug)]
pub struct Limit {
    per_sandbox: usize,
    open: Mutex<HashMap<u32, usize>>,
}

/// One connection counted against its sandbox, until dropped.
#[derive(Debug)]
pub struct Permit {
    limit: Arc<Limit>,
    cid: u32,
}

impl Limit {
    pub fn new(per_sandbox: usize) -> Arc<Self> {
        Arc::new(Self { per_sandbox, open: Mutex::default() })
    }

    /// How many the sandbox has open.
    pub fn open(&self, cid: u32) -> usize {
        self.open.lock().unwrap_or_else(PoisonError::into_inner).get(&cid).copied().unwrap_or_default()
    }

    /// A permit, or `None` if the sandbox has as many open as it may.
    pub fn take(self: &Arc<Self>, cid: u32) -> Option<Permit> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let count = open.entry(cid).or_default();
        if *count >= self.per_sandbox {
            return None;
        }
        *count += 1;
        Some(Permit { limit: Arc::clone(self), cid })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut open = self.limit.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = open.get_mut(&self.cid) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.cid);
            }
        }
    }
}

/// How often each sandbox may do something: so many at once, then a steady
/// rate, for which it may be made to wait a moment.
#[derive(Debug)]
pub struct Pace {
    burst: f64,
    rate: f64,
    patience: Duration,
    /// What each may still do at once; below zero, others wait already.
    left: Mutex<HashMap<u32, (f64, Instant)>>,
}

/// CIDs a pace is remembered for before the rested ones are forgotten.
const PACED: usize = 1024;

impl Pace {
    pub fn new(burst: u32, per_second: u32, patience: Duration) -> Self {
        Self { burst: f64::from(burst), rate: f64::from(per_second), patience, left: Mutex::default() }
    }

    /// How long to wait before the next one of `cid`, or `None` if that is
    /// longer than anyone is made to wait.
    pub fn take(&self, cid: u32, now: Instant) -> Option<Duration> {
        let mut paces = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        let filled = |(left, at): (f64, Instant)| {
            now.saturating_duration_since(at).as_secs_f64().mul_add(self.rate, left).min(self.burst)
        };
        if paces.len() >= PACED {
            paces.retain(|_, pace| filled(*pace) < self.burst);
        }
        let left = paces.get(&cid).map_or(self.burst, |pace| filled(*pace));
        let after = left - 1.0;
        let wait = Duration::from_secs_f64((-after).max(0.0) / self.rate);
        if wait > self.patience {
            return None;
        }
        paces.insert(cid, (after, now));
        Some(wait)
    }

    /// Counts one more of `cid` that was made without waiting.
    pub fn charge(&self, cid: u32) {
        let mut paces = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((left, _)) = paces.get_mut(&cid) {
            *left -= 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A burst passes at once, then each waits its turn, as long as that is
    /// soon; another sandbox is not held up.
    #[test]
    fn each_sandbox_has_its_own_pace() {
        let pace = Pace::new(3, 10, Duration::from_millis(200));
        let now = Instant::now();
        for _ in 0..3 {
            assert_eq!(pace.take(42, now), Some(Duration::ZERO));
        }
        assert_eq!(pace.take(42, now), Some(Duration::from_millis(100)));
        assert_eq!(pace.take(42, now), Some(Duration::from_millis(200)));
        assert_eq!(pace.take(42, now), None);
        assert_eq!(pace.take(42, now), None, "a refused one takes nothing");
        assert_eq!(pace.take(43, now), Some(Duration::ZERO));
        let later = now + Duration::from_millis(300);
        assert_eq!(pace.take(42, later), Some(Duration::ZERO));
        assert_eq!(pace.take(42, later), Some(Duration::from_millis(100)));
        // One made without waiting counts too.
        pace.charge(43);
        pace.charge(43);
        assert_eq!(pace.take(43, now), Some(Duration::from_millis(100)));
        // What is remembered is bounded: the rested go.
        let rested = later + Duration::from_secs(60);
        for cid in 0..2 * PACED as u32 {
            pace.take(cid, rested + Duration::from_secs(u64::from(cid)));
        }
        assert!(pace.left.lock().unwrap().len() <= PACED);
    }

    fn sandbox(cid: u32, id: &str) -> Sandbox {
        Sandbox { cid, id: id.to_owned(), keys: Keys::default(), open: Vec::new() }
    }

    #[test]
    fn the_set_replaces_what_was_there() {
        let registry = Registry::default();
        registry.set(vec![sandbox(42, "0123456789ab"), sandbox(43, "abcdefabcdef")]);
        assert_eq!(registry.get(42).unwrap().id, "0123456789ab");
        registry.set(vec![sandbox(43, "abcdefabcdef")]);
        assert!(registry.get(42).is_none());
        assert!(registry.get(43).is_some());
        assert!(registry.get(1).is_none());
    }

    #[test]
    fn each_sandbox_has_its_own_limit() {
        let limit = Limit::new(2);
        let a = limit.take(42).unwrap();
        let _b = limit.take(42).unwrap();
        assert!(limit.take(42).is_none());
        let other = limit.take(43);
        assert!(other.is_some());
        drop(a);
        assert!(limit.take(42).is_some());
        drop(other);
        assert!(!limit.open.lock().unwrap().contains_key(&43));
    }
}
