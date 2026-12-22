//! What is worth telling an administrator about storage: changes between
//! two looks at the pools and disks.

use std::collections::HashMap;

use zendiloos_kernel::Timestamp;

use super::overview::SlotName;
use super::pool::{Pool, ScanKind, ScanState, VdevState};
use super::smart::Health;

/// Fill levels at which a volume is reported, in percent.
pub const FILL_THRESHOLDS: [u8; 2] = [80, 90];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageEvent {
    /// The pool lost redundancy or its data became unavailable.
    PoolTrouble {
        pool: String,
        state: VdevState,
    },
    /// The pool is healthy again.
    PoolRecovered {
        pool: String,
    },
    ScanFinished {
        pool: String,
        kind: ScanKind,
        errors: u64,
    },
    /// Files with errors ZFS cannot repair: found, or many more by now.
    DataErrors {
        pool: String,
        files: u64,
    },
    VolumeFilling {
        pool: String,
        percent: u8,
    },
    DiskHealth {
        disk: String,
        model: Option<String>,
        /// Where the enclosure places it; filled in by whoever knows.
        slot: Option<SlotName>,
        health: Health,
    },
}

pub(crate) fn percent_used(pool: &Pool) -> Option<u8> {
    let space = pool.space?;
    let total = space.used_bytes + space.available_bytes;
    (total > 0).then(|| (space.used_bytes.saturating_mul(100) / total).min(100) as u8)
}

fn threshold(percent: u8) -> Option<u8> {
    FILL_THRESHOLDS.iter().rev().copied().find(|&t| percent >= t)
}

/// Events between `before` (absent on the first look) and `after`. On the
/// first look only problems are reported, so that a restart reminds of
/// them but does not repeat finished scans.
pub fn pool_events(before: Option<&[Pool]>, after: &[Pool]) -> Vec<StorageEvent> {
    let previous: HashMap<&str, &Pool> =
        before.unwrap_or_default().iter().map(|p| (p.name.as_str(), p)).collect();
    let mut events = Vec::new();
    for pool in after {
        let earlier = previous.get(pool.name.as_str()).copied();
        let was = earlier.map_or(VdevState::Online, |p| p.state);
        if pool.state != was {
            if pool.state == VdevState::Online {
                events.push(StorageEvent::PoolRecovered { pool: pool.name.clone() });
            } else {
                events.push(StorageEvent::PoolTrouble { pool: pool.name.clone(), state: pool.state });
            }
        }
        if let (Some(scan), Some(earlier)) = (&pool.scan, earlier)
            && scan.state == ScanState::Finished
        {
            let seen = earlier.scan.as_ref();
            let was_running = seen.is_some_and(|s| s.state == ScanState::Running && s.kind == scan.kind);
            // A small pool's scrub starts and ends between two looks.
            let whole_since = seen.is_none_or(|s| s.started_at < scan.started_at);
            if was_running || whole_since {
                events.push(StorageEvent::ScanFinished {
                    pool: pool.name.clone(),
                    kind: scan.kind,
                    errors: scan.errors,
                });
            }
        }
        let now = percent_used(pool).and_then(threshold);
        let then = earlier.and_then(percent_used).and_then(threshold);
        if let Some(level) = now
            && then.is_none_or(|then| level > then)
        {
            events.push(StorageEvent::VolumeFilling { pool: pool.name.clone(), percent: level });
        }
    }
    events
}

/// What was last told of a pool's damage, kept across restarts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ErrorsTold {
    /// Files with permanent errors.
    pub data_errors: u64,
    /// When the last finished scan known started.
    pub scan_started_at: Option<Timestamp>,
}

/// What of `pool`'s damage is new since it was last `told`, and what is told
/// then. Permanent data errors are told when there are any for the first
/// time and each time they doubled, not with every damaged file read; as
/// they fall (files deleted, a scrub since), so does what was told, and new
/// ones are told again. While a scan runs, ZFS counts what it finds again on
/// top of what was known, so only a pool told of nothing yet is told of
/// then; the rest waits for its end. A finished scan with errors is told on the first
/// look (`first`) too, unless it was: it may have ended while zendiloosd
/// was not running; later looks have [`pool_events`] for that.
pub fn error_events(pool: &Pool, told: ErrorsTold, first: bool) -> (Vec<StorageEvent>, ErrorsTold) {
    let mut events = Vec::new();
    let mut now = told;
    if let Some(scan) = pool.scan.as_ref().filter(|scan| scan.state == ScanState::Finished) {
        if first && scan.errors > 0 && told.scan_started_at != Some(scan.started_at) {
            events.push(StorageEvent::ScanFinished {
                pool: pool.name.clone(),
                kind: scan.kind,
                errors: scan.errors,
            });
        }
        now.scan_started_at = Some(scan.started_at);
    }
    let files = pool.data_errors;
    let scanning = pool.scan.as_ref().is_some_and(|scan| scan.state == ScanState::Running);
    if scanning && told.data_errors > 0 {
        return (events, now);
    }
    if files > 0 && files >= told.data_errors.saturating_mul(2) {
        events.push(StorageEvent::DataErrors { pool: pool.name.clone(), files });
        now.data_errors = files;
    } else if matches!(pool.state, VdevState::Online | VdevState::Degraded) {
        // A pool that does not work may count none.
        now.data_errors = told.data_errors.min(files);
    }
    (events, now)
}

/// A disk whose SMART verdict got worse than `before` (absent: good).
pub fn disk_event(
    disk: &str,
    model: Option<&str>,
    before: Option<Health>,
    after: Health,
) -> Option<StorageEvent> {
    (after > before.unwrap_or(Health::Good)).then(|| StorageEvent::DiskHealth {
        disk: disk.to_owned(),
        model: model.map(str::to_owned),
        slot: None,
        health: after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::pool::{PoolLayout, PoolSpace, Scan};

    fn pool(state: VdevState, scan: Option<ScanState>, used: u64) -> Pool {
        Pool {
            name: "tank".into(),
            guid: "1".into(),
            state,
            layout: PoolLayout::Mirror,
            devices: vec![],
            size_bytes: 100,
            allocated_bytes: used,
            scan: scan.map(|state| Scan {
                kind: ScanKind::Resilver,
                state,
                done_bytes: 0,
                total_bytes: 1,
                started_at: Timestamp::from_unix_seconds(0),
                finished_at: None,
                errors: 0,
                pass: None,
            }),
            data_errors: 0,
            volume: None,
            space: Some(PoolSpace { used_bytes: used, available_bytes: 100 - used, mounted: true }),
        }
    }

    #[test]
    fn reports_state_changes_and_finished_scans() {
        let degraded = pool(VdevState::Degraded, Some(ScanState::Running), 10);
        let healthy = pool(VdevState::Online, Some(ScanState::Finished), 10);
        assert_eq!(
            pool_events(Some(std::slice::from_ref(&degraded)), &[healthy]),
            [
                StorageEvent::PoolRecovered { pool: "tank".into() },
                StorageEvent::ScanFinished { pool: "tank".into(), kind: ScanKind::Resilver, errors: 0 },
            ]
        );
        let online = pool(VdevState::Online, None, 10);
        assert_eq!(
            pool_events(Some(&[online]), std::slice::from_ref(&degraded)),
            [StorageEvent::PoolTrouble { pool: "tank".into(), state: VdevState::Degraded }]
        );
        assert_eq!(
            pool_events(Some(std::slice::from_ref(&degraded)), std::slice::from_ref(&degraded)),
            [],
            "nothing new"
        );
    }

    #[test]
    fn a_scan_that_ran_between_two_looks_is_reported_once() {
        let started = |seconds, state| {
            let mut pool = pool(VdevState::Online, Some(state), 10);
            if let Some(scan) = &mut pool.scan {
                (scan.kind, scan.started_at) = (ScanKind::Scrub, Timestamp::from_unix_seconds(seconds));
            }
            pool
        };
        let finished = StorageEvent::ScanFinished { pool: "tank".into(), kind: ScanKind::Scrub, errors: 0 };
        let never = pool(VdevState::Online, None, 10);
        let done = started(100, ScanState::Finished);
        assert_eq!(pool_events(Some(&[never]), std::slice::from_ref(&done)), std::slice::from_ref(&finished));
        let earlier = started(0, ScanState::Finished);
        assert_eq!(pool_events(Some(&[earlier]), std::slice::from_ref(&done)), [finished]);
        assert_eq!(
            pool_events(Some(std::slice::from_ref(&done)), std::slice::from_ref(&done)),
            [],
            "seen already"
        );
    }

    #[test]
    fn the_first_look_reports_only_problems() {
        let finished = pool(VdevState::Online, Some(ScanState::Finished), 10);
        assert_eq!(pool_events(None, &[finished]), []);
        let faulted = pool(VdevState::Faulted, None, 95);
        assert_eq!(
            pool_events(None, &[faulted]),
            [
                StorageEvent::PoolTrouble { pool: "tank".into(), state: VdevState::Faulted },
                StorageEvent::VolumeFilling { pool: "tank".into(), percent: 90 },
            ]
        );
    }

    #[test]
    fn permanent_errors_are_told_once_and_as_they_double() {
        let mut told = ErrorsTold::default();
        let mut look = |files: u64, state: VdevState| {
            let (events, now) =
                error_events(&Pool { data_errors: files, ..pool(state, None, 10) }, told, false);
            told = now;
            events
        };
        let found = |files| vec![StorageEvent::DataErrors { pool: "tank".into(), files }];
        assert_eq!(look(0, VdevState::Online), []);
        assert_eq!(look(2, VdevState::Online), found(2));
        assert_eq!(look(2, VdevState::Online), []);
        assert_eq!(look(3, VdevState::Online), [], "not with every file");
        assert_eq!(look(4, VdevState::Degraded), found(4));
        assert_eq!(look(0, VdevState::Suspended), []);
        assert_eq!(look(4, VdevState::Online), [], "a pool that did not work counted none");
        assert_eq!(look(0, VdevState::Online), []);
        assert_eq!(look(1, VdevState::Online), found(1), "new ones after they were gone");
    }

    /// A scan that runs finds the same damage again, which ZFS adds to what
    /// it knew.
    #[test]
    fn a_running_scan_counts_known_damage_twice_which_is_not_told() {
        let known = ErrorsTold { data_errors: 3, scan_started_at: None };
        let look = |files: u64, state: ScanState, told: ErrorsTold| {
            error_events(
                &Pool { data_errors: files, ..pool(VdevState::Online, Some(state), 10) },
                told,
                false,
            )
        };
        let found = |files| [StorageEvent::DataErrors { pool: "tank".into(), files }];
        assert_eq!(look(6, ScanState::Running, known), (vec![], known));
        let (events, after) = look(3, ScanState::Finished, known);
        assert_eq!((events, after.data_errors), (vec![], 3));
        assert_eq!(look(6, ScanState::Finished, known).0, found(6), "more in the end");
        assert_eq!(look(1, ScanState::Running, ErrorsTold::default()).0, found(1), "the first at once");
    }

    #[test]
    fn a_scan_that_ended_with_errors_unseen_is_told_on_the_first_look_once() {
        let mut ended = pool(VdevState::Online, Some(ScanState::Finished), 10);
        let scan = ended.scan.as_mut().unwrap();
        (scan.kind, scan.errors, scan.started_at) = (ScanKind::Scrub, 3, Timestamp::from_unix_seconds(100));
        let (events, told) = error_events(&ended, ErrorsTold::default(), true);
        assert_eq!(
            events,
            [StorageEvent::ScanFinished { pool: "tank".into(), kind: ScanKind::Scrub, errors: 3 }]
        );
        assert_eq!(error_events(&ended, told, true).0, [], "after the next restart");
        assert_eq!(error_events(&ended, ErrorsTold::default(), false).0, [], "the later looks see it end");
        ended.scan.as_mut().unwrap().errors = 0;
        assert_eq!(error_events(&ended, ErrorsTold::default(), true).0, [], "nothing found is no problem");
    }

    #[test]
    fn reports_each_fill_level_once() {
        let at = |used| pool(VdevState::Online, None, used);
        assert_eq!(
            pool_events(Some(&[at(70)]), &[at(85)]),
            [StorageEvent::VolumeFilling { pool: "tank".into(), percent: 80 }]
        );
        assert_eq!(pool_events(Some(&[at(85)]), &[at(88)]), []);
        assert_eq!(
            pool_events(Some(&[at(88)]), &[at(91)]),
            [StorageEvent::VolumeFilling { pool: "tank".into(), percent: 90 }]
        );
        assert_eq!(pool_events(Some(&[at(91)]), &[at(60)]), []);
    }

    #[test]
    fn reports_disks_getting_worse() {
        assert!(disk_event("sda", None, None, Health::Good).is_none());
        assert!(disk_event("sda", None, Some(Health::Warning), Health::Warning).is_none());
        assert!(disk_event("sda", None, Some(Health::Failing), Health::Warning).is_none());
        let event = disk_event("sdd", Some("HDD"), Some(Health::Warning), Health::Failing).unwrap();
        assert_eq!(
            event,
            StorageEvent::DiskHealth {
                disk: "sdd".into(),
                model: Some("HDD".into()),
                slot: None,
                health: Health::Failing
            }
        );
    }
}
