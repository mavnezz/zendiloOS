use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_identity::application::ports::BlockObserver;
use zendiloos_identity::domain::{BlockReason, BlockedAddress};
use zendiloos_kernel::{Clock, Timestamp};
use zendiloos_notify::{Level, NewNotification, Notifier};

/// Most notifications within [`WITHIN`]: whoever guesses from many
/// addresses must not fill the mailbox of the administrators, nor push
/// everything else out of the notification center. The list of blocked
/// addresses and the audit log have them all.
const AT_MOST: usize = 10;
const WITHIN: Duration = Duration::from_secs(60 * 60);

/// [`BlockObserver`] that notifies the administrators.
pub struct BlocksNotified {
    notifier: Notifier,
    clock: Arc<dyn Clock>,
    recent: Mutex<VecDeque<Timestamp>>,
}

impl BlocksNotified {
    pub fn new(notifier: Notifier, clock: Arc<dyn Clock>) -> Self {
        Self { notifier, clock, recent: Mutex::default() }
    }

    /// Whether one more may go out now.
    fn takes_one(&self) -> bool {
        let now = self.clock.now();
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.retain(|at| now.duration_since(*at) < WITHIN);
        let takes = recent.len() < AT_MOST;
        if takes {
            recent.push_back(now);
        }
        takes
    }
}

#[async_trait]
impl BlockObserver for BlocksNotified {
    async fn blocked(&self, block: &BlockedAddress) {
        let service = match block.reason {
            // Whoever did it knows.
            BlockReason::ByHand => return,
            BlockReason::WebSignIns => "web",
            BlockReason::SmbSignIns => "smb",
        };
        if !self.takes_one() {
            tracing::info!(range = %block.range, "blocked without a notification: there were many already");
            return;
        }
        let notification = NewNotification::new(Level::Warning, "address_blocked")
            .with("address", block.range.to_string())
            .with("service", service);
        self.notifier.notify(notification).await;
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_identity::domain::AddressRange;
    use zendiloos_identity::testing::ManualClock;
    use zendiloos_notify::testing::MemoryNotifications;

    use super::*;

    fn block(address: &str, reason: BlockReason) -> BlockedAddress {
        BlockedAddress {
            range: AddressRange::parse(address).unwrap(),
            blocked_at: Timestamp::from_unix_seconds(0),
            until: None,
            reason,
        }
    }

    #[tokio::test]
    async fn a_block_is_told_with_where_it_came_from_and_a_flood_of_them_is_not() {
        let kept = Arc::new(MemoryNotifications::default());
        let clock = Arc::new(ManualClock::default());
        let blocks = BlocksNotified::new(Notifier::new(kept.clone(), clock.clone()), clock.clone());

        blocks.blocked(&block("192.0.2.1", BlockReason::ByHand)).await;
        assert!(kept.all().is_empty());
        blocks.blocked(&block("192.0.2.7", BlockReason::SmbSignIns)).await;
        blocks.blocked(&block("192.0.2.8", BlockReason::WebSignIns)).await;
        let said: Vec<(String, String)> =
            kept.all().iter().map(|n| (n.params["address"].clone(), n.params["service"].clone())).collect();
        let pair = |address: &str, service: &str| (address.to_owned(), service.to_owned());
        assert_eq!(said, [pair("192.0.2.7", "smb"), pair("192.0.2.8", "web")]);

        for _ in 0..50 {
            blocks.blocked(&block("192.0.2.9", BlockReason::SmbSignIns)).await;
        }
        assert_eq!(kept.all().len(), AT_MOST);
        clock.advance(WITHIN);
        blocks.blocked(&block("192.0.2.9", BlockReason::SmbSignIns)).await;
        assert_eq!(kept.all().len(), AT_MOST + 1);
    }
}
