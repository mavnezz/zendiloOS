//! A restore under way, as background work: from the moment it is decided
//! until zendiloosd stops to start again with the restored database,
//! nothing else is to start that the restart would cut off.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use zendiloos_kernel::{RunningWork, WorkHold};

/// How a restore is named where it holds work back.
pub const RESTORE_WORK: &str = "configuration.restore";

/// Whether a restore of the configuration is under way. New jobs are
/// refused and schedules wait meanwhile ([`WorkHold`], the jobs ask it);
/// reboots, updates and another restore are refused ([`RunningWork`]).
/// Cheap to clone: zendiloosd has one, which all of them are given.
#[derive(Clone, Default)]
pub struct Restoring(Arc<Mutex<bool>>);

impl Restoring {
    fn holds(&self) -> bool {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the hold, unless a restore holds it already: looked at and
    /// taken under one lock, so two restores never both go on.
    pub(super) fn take(&self) -> Option<Held> {
        let mut holds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *holds {
            return None;
        }
        *holds = true;
        Some(Held { restoring: self.clone(), kept: false })
    }
}

/// The hold of one restore: let go of when it ends, unless kept for the
/// restart that follows.
pub(super) struct Held {
    restoring: Restoring,
    kept: bool,
}

impl Held {
    /// Holds until zendiloosd stops.
    pub(super) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.kept {
            *self.restoring.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
        }
    }
}

#[async_trait]
impl WorkHold for Restoring {
    async fn holding(&self) -> Option<String> {
        self.holds().then(|| RESTORE_WORK.to_owned())
    }
}

#[async_trait]
impl RunningWork for Restoring {
    async fn running(&self) -> Vec<String> {
        if self.holds() { vec![RESTORE_WORK.to_owned()] } else { Vec::new() }
    }
}
