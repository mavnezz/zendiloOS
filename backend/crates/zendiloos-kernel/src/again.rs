use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::Timestamp;

/// How often work that failed is tried again before the failure counts.
const TIMES: u8 = 3;
/// How long each of these tries waits.
const PAUSE_SECONDS: i64 = 10 * 60;

/// Work that failed for what may pass (no network yet, a pool still being
/// imported, Docker starting), by name: tried again after ten minutes,
/// three times, before its failure counts. Kept in memory: after a restart
/// it is tried afresh.
#[derive(Debug, Default)]
pub struct TryAgain(Mutex<BTreeMap<String, Failed>>);

#[derive(Debug, Clone, Copy)]
struct Failed {
    times: u8,
    last: Timestamp,
}

impl TryAgain {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Failed>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `what` failed at `now`: whether it is to be tried again. If not, its
    /// failures so far are forgotten.
    pub fn failed(&self, what: &str, now: Timestamp) -> bool {
        let mut all = self.lock();
        let times = all.get(what).map_or(0, |failed| failed.times) + 1;
        if times > TIMES {
            all.remove(what);
            return false;
        }
        all.insert(what.to_owned(), Failed { times, last: now });
        true
    }

    /// Whether `what` failed and is to be tried again.
    pub fn pending(&self, what: &str) -> bool {
        self.lock().contains_key(what)
    }

    /// Whether `what` failed and its next try is not yet due at `now`. A
    /// clock put back since does not make it wait longer.
    pub fn waits(&self, what: &str, now: Timestamp) -> bool {
        self.lock().get(what).is_some_and(|failed| {
            (0..PAUSE_SECONDS).contains(&(now.unix_seconds() - failed.last.unix_seconds()))
        })
    }

    /// `what` went well, or is not to be tried again: whether it was to be.
    pub fn forget(&self, what: &str) -> bool {
        self.lock().remove(what).is_some()
    }
}

/// Failures in a row before they are told: one alone may be a restart of
/// what was asked.
const TOLD_AT: u32 = 3;

/// Work looked at every few minutes that fails, by name: told once when it
/// failed three times in a row, then not again until it worked. Kept in
/// memory.
#[derive(Debug, Default)]
pub struct ToldOnce(Mutex<BTreeMap<String, u32>>);

impl ToldOnce {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, u32>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `what` failed: whether that is to be told now.
    pub fn failed(&self, what: &str) -> bool {
        let mut all = self.lock();
        let times = all.entry(what.to_owned()).or_default();
        *times = times.saturating_add(1);
        *times == TOLD_AT
    }

    pub fn worked(&self, what: &str) {
        self.lock().remove(what);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_tried_again_three_times_ten_minutes_apart() {
        let at = Timestamp::from_unix_seconds;
        let again = TryAgain::default();
        assert!(!again.waits("a", at(1000)) && !again.pending("a"));
        for start in [1000, 1600, 2200] {
            assert!(again.failed("a", at(start)));
            assert!(again.waits("a", at(start)) && again.waits("a", at(start + 599)));
            assert!(!again.waits("a", at(start + 600)));
        }
        assert!(!again.waits("b", at(2200)), "each for itself");
        assert!(!again.failed("a", at(2800)), "now it counts");
        assert!(!again.pending("a"));
        assert!(again.failed("a", at(9000)), "afresh the next time");
        assert!(!again.waits("a", at(8000)), "the clock was put back");
        assert!(again.forget("a") && !again.forget("a"));
        assert!(!again.pending("a"));
    }

    #[test]
    fn failures_in_a_row_are_told_once() {
        let told = ToldOnce::default();
        let failed = |what| (0..5).map(|_| told.failed(what)).collect::<Vec<_>>();
        assert_eq!(failed("a"), [false, false, true, false, false]);
        assert_eq!(failed("b"), [false, false, true, false, false], "each for itself");
        told.worked("a");
        assert!(!told.failed("a") && !told.failed("a"));
        told.worked("a");
        assert!(!told.failed("a"), "not in a row");
    }
}
