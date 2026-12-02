use std::sync::Arc;

use async_trait::async_trait;

/// What runs in the background now (jobs: copies, permission changes,
/// changes of pools, installs; an update of the system), each named for a
/// person to read, e.g. `sharing.migrate_permissions photos`.
///
/// Updates of zendiloOS and reboots ask it first: an agent seeing a long
/// operation through would keep a package upgrade waiting, and a reboot
/// would cut it off, an update's apt and dpkg among them.
#[async_trait]
pub trait RunningWork: Send + Sync {
    async fn running(&self) -> Vec<String>;
}

/// Nothing runs; for tests and tools without background work.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoWork;

#[async_trait]
impl RunningWork for NoWork {
    async fn running(&self) -> Vec<String> {
        Vec::new()
    }
}

/// What keeps new background work from starting: an update of the system
/// while it installs, a restore of the configuration until zendiloosd
/// starts again with it. Jobs ask it before they start, and are refused
/// with [`WorkHeld`] meanwhile; the update or restore starts only while no
/// job runs.
#[async_trait]
pub trait WorkHold: Send + Sync {
    /// What holds new work back now, named for a person to read (e.g.
    /// `system.update`), if anything.
    async fn holding(&self) -> Option<String>;
}

/// Why background work did not start: what holds it back, named.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} goes on: nothing else starts until it is done")]
pub struct WorkHeld(pub String);

/// Several kinds of background work, as one.
#[derive(Clone, Default)]
pub struct AllWork(pub Vec<Arc<dyn RunningWork>>);

#[async_trait]
impl RunningWork for AllWork {
    async fn running(&self) -> Vec<String> {
        let mut all = Vec::new();
        for work in &self.0 {
            all.extend(work.running().await);
        }
        all
    }
}

/// Several holds, as one: the first that holds new work back names it.
#[derive(Clone, Default)]
pub struct AnyHold(pub Vec<Arc<dyn WorkHold>>);

#[async_trait]
impl WorkHold for AnyHold {
    async fn holding(&self) -> Option<String> {
        for hold in &self.0 {
            if let Some(why) = hold.holding().await {
                return Some(why);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Holds(Option<&'static str>);

    #[async_trait]
    impl WorkHold for Holds {
        async fn holding(&self) -> Option<String> {
            self.0.map(str::to_owned)
        }
    }

    #[tokio::test]
    async fn any_hold_names_the_first_that_holds() {
        assert_eq!(AnyHold::default().holding().await, None);
        let holds = AnyHold(vec![Arc::new(Holds(None)), Arc::new(Holds(Some("configuration.restore")))]);
        assert_eq!(holds.holding().await.as_deref(), Some("configuration.restore"));
        let both = AnyHold(vec![Arc::new(Holds(Some("system.update"))), Arc::new(Holds(Some("other")))]);
        assert_eq!(both.holding().await.as_deref(), Some("system.update"));
    }
}
