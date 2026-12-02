//! The Storage context's view of what other contexts do on removable
//! drives: the backup plugin's runs and restores, and the VMs' backups and
//! restores, which keep a drive from being ejected.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use zendiloos_backup::application::Backups;
use zendiloos_kernel::PortError;
use zendiloos_storage::application::ports::DriveUsers;
use zendiloos_vms::application::Vms;

/// [`DriveUsers`] through the Backup and VMs contexts. Both are made after
/// Storage, so they are handed over once they are there
/// ([`DriveUsersElsewhere::follow_backups`], [`DriveUsersElsewhere::follow_vms`]);
/// before, neither has started any work.
#[derive(Clone, Default)]
pub struct DriveUsersElsewhere {
    backups: Arc<OnceLock<Backups>>,
    vms: Arc<OnceLock<Vms>>,
}

impl DriveUsersElsewhere {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn follow_backups(&self, backups: Backups) {
        let _ = self.backups.set(backups);
    }

    pub fn follow_vms(&self, vms: Vms) {
        let _ = self.vms.set(vms);
    }
}

#[async_trait]
impl DriveUsers for DriveUsersElsewhere {
    async fn users(&self, id: &str) -> Result<Vec<String>, PortError> {
        let mut users = Vec::new();
        if let Some(backups) = self.backups.get() {
            users.extend(backups.drive_users(id));
        }
        if let Some(vms) = self.vms.get() {
            users.extend(vms.drive_users(id));
        }
        Ok(users)
    }
}
