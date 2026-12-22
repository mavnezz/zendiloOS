//! Adapters of the Virtual machines context besides the agent's: the ISOs
//! administrators pick in shares, read as they may read them; for the
//! Network context, the VMs on a device it would remove or take into a
//! bridge or bond; and, for the Storage context, the VMs' domains defined
//! again once a volume's mounts came back.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use zendiloos_kernel::{Actor, PortError, RequestContext};
use zendiloos_network::application::DeviceUsers;
use zendiloos_sharing::application::SharingUseCases;
use zendiloos_sharing::application::{FilesError, FilesUseCases};
use zendiloos_sharing::domain::{FilePath, ShareId};
use zendiloos_storage::application::ports::{AdminError, VolumeObserver};
use zendiloos_storage::domain::VolumeNumber;
use zendiloos_vms::application::{
    BackupShare, BackupShares, IsoError, IsoFiles, IsoSource, VmRepository, Vms, VmsError,
};
use zendiloos_vms::domain::IsoChoice;

/// [`VolumeObserver`] for the Vms context: once a volume's mounts came back
/// (a pool of the old installation imported, its mounts made at the
/// start), the VMs libvirt has no domain for are defined again where their
/// disks are there now (docs/architecture.md, 4.15). Vms is made after
/// Storage, so it is handed over once it is there
/// ([`VmsFollowVolumes::follow`]); before, nothing follows, and the start
/// looks at them itself.
#[derive(Clone, Default)]
pub struct VmsFollowVolumes {
    vms: Arc<OnceLock<Vms>>,
}

impl VmsFollowVolumes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn follow(&self, vms: Vms) {
        let _ = self.vms.set(vms);
    }
}

#[async_trait]
impl VolumeObserver for VmsFollowVolumes {
    async fn volume_back(&self, volume: VolumeNumber, context: &RequestContext) {
        let Some(vms) = self.vms.get() else { return };
        match vms.define_missing(context).await {
            Ok(done) if !done.defined.is_empty() => tracing::info!(
                volume = volume.get(),
                defined = done.defined.join(", "),
                "vms: defined again once the volume was back"
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!(volume = volume.get(), %error, "vms: cannot follow a volume back"),
        }
    }

    /// The VMs wait for the volume's mounts: their disks are zvols of the
    /// pool, which [`Self::volume_back`] looks at.
    async fn pool_imported(&self, _: &str, _: &RequestContext) {}

    async fn pool_forgettable(&self, pool: &str, _: &RequestContext) -> Result<(), AdminError> {
        let Some(vms) = self.vms.get() else { return Err(not_yet()) };
        vms.pool_forgettable(pool).await.map_err(refusal)
    }

    async fn pool_forgotten(&self, pool: &str, _: &RequestContext) -> Result<(), AdminError> {
        let Some(vms) = self.vms.get() else { return Err(not_yet()) };
        if vms.pool_forgotten(pool).await.map_err(refusal)? {
            tracing::info!(pool, "vms: the location on a pool gone for good forgotten");
        }
        Ok(())
    }
}

fn not_yet() -> AdminError {
    AdminError::Refused("the virtual machines cannot be told yet; try again".into())
}

fn refusal(error: VmsError) -> AdminError {
    match error {
        VmsError::Port(error) => AdminError::Port(error),
        VmsError::LocationInUse(users) => AdminError::Refused(format!(
            "it holds disks of virtual machines or images of their library; delete them first: {}",
            users.join(", ")
        )),
        error => AdminError::Refused(error.to_string()),
    }
}

pub mod settings;

/// [`BackupShares`] through the Sharing context: where a share is, by its id.
#[derive(Clone)]
pub struct SharesForVmBackups {
    sharing: SharingUseCases,
}

impl SharesForVmBackups {
    pub fn new(sharing: SharingUseCases) -> Self {
        Self { sharing }
    }
}

#[async_trait]
impl BackupShares for SharesForVmBackups {
    async fn locate(&self, share_id: i64) -> Result<Option<BackupShare>, PortError> {
        let shares = self.sharing.list().await.map_err(|e| PortError::new("shares", e.to_string()))?;
        Ok(shares
            .into_iter()
            .find(|share| share.id.get() == share_id)
            .map(|share| BackupShare { name: share.name.to_string(), volume: share.volume }))
    }
}

/// [`DeviceUsers`] from the VMs' records: a bridge, an internal network or
/// a card is in use while a VM, running or not, has a card on it (directly,
/// for a card), also one still being made.
pub struct VmsOnBridges {
    vms: Arc<dyn VmRepository>,
}

impl VmsOnBridges {
    pub fn new(vms: Arc<dyn VmRepository>) -> Self {
        Self { vms }
    }
}

#[async_trait]
impl DeviceUsers for VmsOnBridges {
    async fn users(&self, device: &str) -> Result<Vec<String>, PortError> {
        let vms = self.vms.list().await?;
        Ok(vms
            .into_iter()
            .filter(|vm| vm.settings.devices().any(|used| used == device))
            .map(|vm| vm.settings.name)
            .collect())
    }
}

/// ISOs in shares, through the file manager's use cases: the file is
/// opened with the acting administrator's permissions, as SMB would, so a
/// share or a file they may not read is never copied for a VM.
#[derive(Clone)]
pub struct SharesForVms {
    files: FilesUseCases,
}

impl SharesForVms {
    pub fn new(files: FilesUseCases) -> Self {
        Self { files }
    }
}

fn iso_error(error: FilesError) -> IsoError {
    match error {
        FilesError::ShareNotFound | FilesError::Denied => IsoError::Denied,
        FilesError::NotFound => IsoError::NotFound,
        FilesError::Port(error) => IsoError::Port(error),
        other => IsoError::Invalid(other.to_string()),
    }
}

#[async_trait]
impl IsoFiles for SharesForVms {
    async fn locate(
        &self,
        actor: &Actor,
        iso: &IsoChoice,
        context: &RequestContext,
    ) -> Result<IsoSource, IsoError> {
        let shares = self.files.shares(actor).await.map_err(iso_error)?;
        let share = shares
            .into_iter()
            .find(|usable| usable.share.id.get() == iso.share_id)
            .ok_or(IsoError::Denied)?
            .share;
        let path =
            FilePath::parse(iso.path.trim_matches('/')).map_err(|e| IsoError::Invalid(e.to_string()))?;
        // Opened as the administrator, and closed again: the copy reads it
        // in a unit of its own.
        let (_file, _size) = self
            .files
            .open(actor, ShareId::new(iso.share_id), path.clone(), None, context)
            .await
            .map_err(iso_error)?;
        Ok(IsoSource { share: share.name.to_string(), volume: share.volume, path: path.as_str().to_owned() })
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_vms::domain::{Network, OsPreset, Vm, VmSettings};
    use zendiloos_vms::testing::MemoryVms;

    use super::*;

    #[tokio::test]
    async fn the_vms_follow_a_volume_back_once_they_are_there() {
        let test = zendiloos_vms::testing::TestVms::new(zendiloos_vms::testing::FakeVmHost::ready());
        let made = test
            .repository
            .create(&Vm {
                id: "0a1b2c3d4e5f".into(),
                settings: VmSettings::preset("web", OsPreset::Linux),
                created_at: zendiloos_kernel::Timestamp::from_unix_seconds(0),
                ready: true,
                uuid: None,
                defined_again_at: None,
            })
            .await
            .unwrap();
        assert!(made);
        let followed = VmsFollowVolumes::new();
        let volume = VolumeNumber::new(1).unwrap();
        followed.volume_back(volume, &RequestContext::default()).await;
        assert!(test.host.calls().is_empty(), "nothing follows before Vms is there");

        followed.follow(test.vms.clone());
        followed.volume_back(volume, &RequestContext::default()).await;

        assert_eq!(test.host.calls(), ["define again 0a1b2c3d4e5f 1"]);
    }

    #[tokio::test]
    async fn a_bridge_is_used_by_the_vms_on_it() {
        let vms = Arc::new(MemoryVms::default());
        let vm = |id: &str, name: &str, network: Network| Vm {
            id: id.into(),
            settings: {
                let mut settings = VmSettings::preset(name, OsPreset::Linux);
                settings.nics[0].network = network;
                settings
            },
            created_at: zendiloos_kernel::Timestamp::from_unix_seconds(0),
            ready: true,
            uuid: None,
            defined_again_at: None,
        };
        vms.create(&vm("0a1b2c3d4e5f", "web", Network::Bridge("br0".into()))).await.unwrap();
        vms.create(&vm("0a1b2c3d4e60", "mail", Network::User)).await.unwrap();
        vms.create(&vm("0a1b2c3d4e61", "lab", Network::Bridge("br1".into()))).await.unwrap();
        vms.create(&vm("0a1b2c3d4e62", "db", Network::Direct("enp2s0".into()))).await.unwrap();
        vms.create(&vm("0a1b2c3d4e63", "test", Network::Internal("vmnet0".into()))).await.unwrap();
        let users = VmsOnBridges::new(vms);
        assert_eq!(users.users("br0").await.unwrap(), ["web"]);
        assert_eq!(users.users("enp2s0").await.unwrap(), ["db"]);
        assert_eq!(users.users("vmnet0").await.unwrap(), ["test"]);
        assert!(users.users("br9").await.unwrap().is_empty());
    }
}
