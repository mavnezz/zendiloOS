use std::collections::HashMap;
use std::sync::Arc;

use zendiloos_kernel::RequestContext;

use crate::application::IdentityError;
use crate::application::context::Context;
use crate::domain::{AddressRange, BlockReason, Repeats};

/// Command, run every few seconds: counts the wrong passwords given over
/// SMB towards blocking the addresses they came from, as the web
/// interface's do, and has SMB refuse whoever is blocked now, for whatever
/// reason, and let in again whoever no longer is.
///
/// They count towards the block alone, not towards the lock of the account:
/// that lock holds at the web interface only, so it would stop nobody who
/// guesses over SMB, but keep the account's owner out everywhere because
/// of one computer with an old password.
#[derive(Clone)]
pub struct FollowSmb {
    context: Arc<Context>,
    seen: Arc<tokio::sync::Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    /// Up to where the failures were read, once it is known.
    position: Option<String>,
    repeats: Repeats,
}

impl FollowSmb {
    pub(crate) fn new(context: Arc<Context>) -> Self {
        Self { context, seen: Arc::default() }
    }

    pub async fn execute(&self) -> Result<(), IdentityError> {
        let counted = self.count().await;
        // Even if they could not be counted: a block may have been lifted.
        let close = counted.as_ref().map(Vec::as_slice).unwrap_or_default();
        let told = self.context.tell_smb(close).await;
        counted?;
        Ok(told?)
    }

    /// Counts what is new, and blocks whoever reached the limit. Returns
    /// the clients that go on giving wrong passwords though they are
    /// blocked, over a connection from before: it is to end.
    async fn count(&self) -> Result<Vec<AddressRange>, IdentityError> {
        let c = &self.context;
        let mut seen = self.seen.lock().await;
        if seen.position.is_none() {
            seen.position = c.ports.security.smb_position().await?;
        }
        let found = c.ports.smb.failures(seen.position.as_deref()).await?;
        // Kept before they are counted: stopped in between, a few are not
        // counted, rather than some twice.
        if seen.position.as_deref() != Some(&found.position) {
            c.ports.security.save_smb_position(&found.position).await?;
            seen.position = Some(found.position);
        }
        let mut close = Vec::new();
        let mut known = HashMap::new();
        for failure in found.failures {
            let now = c.now();
            let defences = c.defences().await?;
            if defences.settings.is_allowed(failure.address) {
                continue;
            }
            let client = c.client_range(failure.address).await;
            if defences.blocks(Some(failure.address), now) {
                if !close.contains(&client) {
                    close.push(client);
                }
                continue;
            }
            // Samba may know users zendiloOS does not.
            let exists = match known.get(&failure.account) {
                Some(exists) => *exists,
                None => {
                    let exists = c.ports.accounts.find_by_name(&failure.account).await?.is_some();
                    known.insert(failure.account.clone(), exists);
                    exists
                }
            };
            if !exists {
                continue;
            }
            // By the NAS's clock too, but one that may have been set back.
            let at = failure.at.min(now);
            let attempts = seen.repeats.add(client.network(), &failure.account, at, failure.count);
            if attempts > 0 && c.record_smb_attempts(&client, attempts, at, now) {
                let request =
                    RequestContext { client_ip: Some(failure.address), ..RequestContext::default() };
                c.block_client(failure.address, BlockReason::SmbSignIns, &request, now).await?;
            }
        }
        Ok(close)
    }
}
