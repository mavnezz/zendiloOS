//! What this context needs from the outside world. Nearly all of it comes
//! from the privileged agent (or its simulation), so those calls carry the
//! request context for correlation; the self-test plans are in the
//! database.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use zendiloos_kernel::{PortError, RequestContext, Timestamp};

use crate::domain::{
    Array, BlockDevice, EnclosureChoice, EnclosureModel, ErrorsTold, ImportablePool, InventoryDetails,
    InventoryRecord, KnownPool, Machine, Occupant, Pool, PoolLayout, PoolName, RemovableDrive,
    ScheduledSelfTest, SelfTestKind, SelfTestPlan, SmartReport, VolumeNumber,
};

/// The host's block device tree.
#[async_trait]
pub trait BlockDeviceSource: Send + Sync {
    async fn block_devices(&self, context: &RequestContext) -> Result<Vec<BlockDevice>, PortError>;
}

/// SMART data of one disk. Callers pass only names of existing disks.
#[async_trait]
pub trait SmartSource: Send + Sync {
    async fn smart_report(&self, disk: &str, context: &RequestContext) -> Result<SmartReport, PortError>;

    /// Has the drive start a self-test; it runs alongside its work.
    async fn start_self_test(
        &self,
        disk: &str,
        kind: SelfTestKind,
        context: &RequestContext,
    ) -> Result<(), PortError>;

    /// Stops the drive's running self-test.
    async fn abort_self_test(&self, disk: &str, context: &RequestContext) -> Result<(), PortError>;
}

/// The software RAID arrays the kernel knows.
#[async_trait]
pub trait ArraySource: Send + Sync {
    async fn arrays(&self, context: &RequestContext) -> Result<Vec<Array>, PortError>;
}

/// The ZFS pools the kernel has imported, with the space of their root
/// datasets. Disks are not resolved yet ([`crate::domain::resolve_pool_disks`]).
#[async_trait]
pub trait ZfsSource: Send + Sync {
    async fn pools(&self, context: &RequestContext) -> Result<Vec<Pool>, PortError>;
}

/// A pool to create: disks by `/dev/disk/by-id` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPool {
    pub name: PoolName,
    pub layout: PoolLayout,
    pub disks: Vec<String>,
    pub volume: VolumeNumber,
}

#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    /// A safety check on the host refused, e.g. a disk turned out to be in
    /// use.
    #[error("refused: {0}")]
    Refused(String),
    /// The pool name is taken on the host.
    #[error("the name is taken")]
    Conflict,
    /// A removable drive is in use, in the agent's words: files on it are
    /// open, or a unit or a container has it mounted, named.
    #[error("in use: {0}")]
    Busy(String),
    /// The volume number is another pool's on the host.
    #[error("the volume number is taken")]
    VolumeTaken,
    #[error(transparent)]
    Port(#[from] PortError),
}

/// What other contexts keep on a volume: shares, apps, the personal
/// folders, Docker's data. Storage knows none of them itself.
#[async_trait]
pub trait VolumeOccupants: Send + Sync {
    async fn on_volume(
        &self,
        volume: VolumeNumber,
        context: &RequestContext,
    ) -> Result<Vec<Occupant>, PortError>;

    /// What is recorded on the pool `pool`, volume `volume`, imported or
    /// not: by its name, for another pool may be that volume by now.
    async fn of_pool(
        &self,
        pool: &str,
        volume: VolumeNumber,
        context: &RequestContext,
    ) -> Result<Vec<Occupant>, PortError>;
}

/// The pools the configuration names: those the shares, apps, the
/// personal folders and the virtual machines' storage are on, and those
/// this machine has mount units for, each with its volume number and its
/// shares. Storage knows none of them itself.
#[async_trait]
pub trait KnownPools: Send + Sync {
    /// By name.
    async fn known(&self) -> Result<Vec<KnownPool>, PortError>;

    /// Keeps `guid` as the GUID of the pool `name`: made or imported here,
    /// or seen imported. It goes into the configuration backup, so that a
    /// restore takes back this pool and no other of the name.
    async fn remember_guid(&self, name: &str, guid: u64) -> Result<(), PortError>;

    /// The pool `name` was destroyed: a new one of the name is another.
    async fn forget_guid(&self, name: &str) -> Result<(), PortError>;
}

/// Told when a volume's mounts came back (a pool imported, or its units
/// made again at the start), so what serves its folders follows: Samba's
/// and NFS's configuration written again, the VMs on it defined again.
#[async_trait]
pub trait VolumeObserver: Send + Sync {
    async fn volume_back(&self, volume: VolumeNumber, context: &RequestContext);

    /// A pool was imported, or taken as the configuration's, under the name
    /// `pool`, before its volume's mounts are made: it may be another pool
    /// than the one of that name before, so what was noted of that one (the
    /// GUIDs of the shares' datasets) is noted anew.
    async fn pool_imported(&self, pool: &str, context: &RequestContext);

    /// Whether what is kept of the pool `pool`, gone for good, may go:
    /// [`AdminError::Refused`] if something still needs it. Asked of every
    /// observer before anything is done; changes nothing.
    async fn pool_forgettable(&self, pool: &str, context: &RequestContext) -> Result<(), AdminError> {
        let _ = (pool, context);
        Ok(())
    }

    /// The pool `pool`, gone for good, is being forgotten, its mount units
    /// are gone: what is kept of it goes (the shares' records, the VMs'
    /// location). [`AdminError::Refused`] as [`Self::pool_forgettable`]
    /// says; done again after a failure, it goes on with what is left.
    async fn pool_forgotten(&self, pool: &str, context: &RequestContext) -> Result<(), AdminError> {
        let _ = (pool, context);
        Ok(())
    }
}

/// Several observers, told one after another in their order.
pub struct VolumeObservers(pub Vec<std::sync::Arc<dyn VolumeObserver>>);

#[async_trait]
impl VolumeObserver for VolumeObservers {
    async fn volume_back(&self, volume: VolumeNumber, context: &RequestContext) {
        for observer in &self.0 {
            observer.volume_back(volume, context).await;
        }
    }

    async fn pool_imported(&self, pool: &str, context: &RequestContext) {
        for observer in &self.0 {
            observer.pool_imported(pool, context).await;
        }
    }

    async fn pool_forgettable(&self, pool: &str, context: &RequestContext) -> Result<(), AdminError> {
        for observer in &self.0 {
            observer.pool_forgettable(pool, context).await?;
        }
        Ok(())
    }

    async fn pool_forgotten(&self, pool: &str, context: &RequestContext) -> Result<(), AdminError> {
        for observer in &self.0 {
            observer.pool_forgotten(pool, context).await?;
        }
        Ok(())
    }
}

/// A pool to import: by its identifier, named `name`, as volume `volume`;
/// `adopt`: one the configuration does not name, whose volume number
/// becomes `volume`; `force`: though another machine used it last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolImport {
    pub name: PoolName,
    pub id: u64,
    pub volume: VolumeNumber,
    pub adopt: bool,
    pub force: bool,
    /// The name it is imported under, if not its own.
    pub rename: Option<PoolName>,
}

/// What making sure of a volume's mounts did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mounted {
    /// Shares named whose datasets the pool lacks.
    pub missing: Vec<String>,
    /// A unit was written anew.
    pub changed: bool,
}

/// Changes to pools; needs the privileged agent, which checks every disk
/// again before erasing it.
/// Where a change that takes minutes reports the step it is at (a word the
/// interface names, such as `creating_pool`), and how far in percent where
/// that can be told.
pub trait Steps: Send + Sync {
    fn step(&self, step: &str, percent: Option<u8>);
}

#[async_trait]
pub trait PoolAdmin: Send + Sync {
    async fn create_pool(
        &self,
        pool: &NewPool,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    async fn destroy_pool(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    /// Replaces the device with GUID `device` by the disk with by-id link
    /// `disk`.
    async fn replace_disk(
        &self,
        pool: &PoolName,
        device: &str,
        disk: &str,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    async fn scrub(&self, pool: &PoolName, context: &RequestContext) -> Result<(), AdminError>;

    /// Stops the pool's scrub; what it checked so far stays checked.
    async fn stop_scrub(&self, pool: &PoolName, context: &RequestContext) -> Result<(), AdminError>;

    /// The pools `zpool import` finds on the disks; imports nothing.
    async fn importable(&self, context: &RequestContext) -> Result<Vec<ImportablePool>, PortError>;

    /// Imports a pool zendiloos made, without mounting it.
    async fn import_pool(
        &self,
        pool: &PoolImport,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    /// Removes the mount units of `pool`, volume `volume`, which is gone for
    /// good; with `docker`, Docker's data is taken off it too. Runs no ZFS
    /// command on it, and can be done again.
    async fn forget_volume(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        docker: bool,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    /// Makes sure the mounts of an imported pool are there and mounted: its
    /// volume's, those of `shares`, and those of the datasets zendiloos
    /// keeps on it.
    async fn mount_volume(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        shares: &[String],
        context: &RequestContext,
    ) -> Result<Mounted, AdminError>;
}

/// Mounting and ejecting removable drives; needs the privileged agent,
/// which checks every drive again before it mounts it or powers its disk
/// off. [`AdminError::Busy`] means the drive is in use.
#[async_trait]
pub trait RemovableHost: Send + Sync {
    /// Mounts `drive` at its place; whether it is read-only there (it may
    /// be when it cannot be written).
    async fn mount(&self, drive: &RemovableDrive, context: &RequestContext) -> Result<bool, AdminError>;

    /// Unmounts `drive` and, with `power_off`, takes its disk off the bus.
    async fn eject(
        &self,
        drive: &RemovableDrive,
        power_off: bool,
        context: &RequestContext,
    ) -> Result<(), AdminError>;

    /// Lets go of drives pulled out without being ejected and of empty
    /// places; the ids let go of.
    async fn clean(&self, context: &RequestContext) -> Result<Vec<String>, AdminError>;
}

/// What other contexts do on removable drives now: a backup task's run or
/// restore, a VM's backup or restore. A drive in use is not ejected; the
/// agent checks too, but cannot name what uses it.
#[async_trait]
pub trait DriveUsers: Send + Sync {
    /// What works on the drive `id` (its file system's UUID) now, each named
    /// for a person to read; none: nothing does.
    async fn users(&self, id: &str) -> Result<Vec<String>, PortError>;
}

/// Unguessable tokens for confirming plans.
pub trait PlanTokens: Send + Sync {
    fn token(&self) -> String;
}

/// The self-test plans and when each last started its tests.
#[async_trait]
pub trait SelfTestPlanStore: Send + Sync {
    /// Ordered by kind.
    async fn plans(&self) -> Result<Vec<ScheduledSelfTest>, PortError>;

    /// Replaces the plans; a kind that stays keeps when it last ran, so
    /// changing its hour does not run it again tonight.
    async fn save(&self, plans: &[SelfTestPlan]) -> Result<(), PortError>;

    async fn ran(&self, kind: SelfTestKind, at: Timestamp) -> Result<(), PortError>;
}

/// The NAS models zendiloOS knows, checked; built in.
pub trait EnclosureCatalog: Send + Sync {
    fn models(&self) -> Vec<EnclosureModel>;
}

/// What the firmware calls the machine (DMI). Through the agent, like all
/// of the storage's state, so the simulation can be a model of the
/// catalog.
#[async_trait]
pub trait MachineSource: Send + Sync {
    async fn machine(&self, context: &RequestContext) -> Result<Machine, PortError>;
}

/// The enclosure the administrator chose, in the database.
#[async_trait]
pub trait EnclosureStore: Send + Sync {
    async fn chosen(&self) -> Result<Option<EnclosureChoice>, PortError>;

    /// Replaces the choice; `None`: not set up.
    async fn save(&self, choice: Option<&EnclosureChoice>) -> Result<(), PortError>;
}

/// Reading from a disk for a moment, which keeps its activity light on;
/// needs the privileged agent, which reads only from whole disks it knows
/// and never writes.
#[async_trait]
pub trait DiskLocator: Send + Sync {
    /// Reads from `disk` for about `duration`, two seconds at most.
    async fn read_burst(
        &self,
        disk: &str,
        duration: std::time::Duration,
        context: &RequestContext,
    ) -> Result<(), PortError>;
}

/// Removable drives an administrator ejected without powering them off, in
/// the database: they stay unmounted across restarts of zendiloosd and the
/// agent until they are plugged in again.
#[async_trait]
pub trait EjectedDrives: Send + Sync {
    /// The drives ejected, by id, each with the plugging in of its disk it
    /// was ejected in ([`crate::domain::RemovableDrive::plugged_in`]).
    async fn ejected(&self) -> Result<BTreeMap<String, Option<String>>, PortError>;

    async fn eject(&self, id: &str, plugged_in: Option<&str>) -> Result<(), PortError>;

    /// The drive is mounted again, pulled out or plugged in anew.
    async fn forget(&self, id: &str) -> Result<(), PortError>;
}

/// What administrators were last told of the pools' damage, in the
/// database, so that a restart neither repeats nor misses any.
#[async_trait]
pub trait PoolErrorsTold: Send + Sync {
    /// By the pool's GUID, as [`crate::domain::Pool::guid`] has it.
    async fn told(&self) -> Result<BTreeMap<String, ErrorsTold>, PortError>;

    async fn tell(&self, guid: &str, told: ErrorsTold) -> Result<(), PortError>;
}

/// A disk present now, as the inventory notes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenDisk {
    pub serial: String,
    pub model: Option<String>,
    pub size_bytes: u64,
}

/// The disks the NAS has seen, by serial number, in the database.
#[async_trait]
pub trait DiskInventoryStore: Send + Sync {
    async fn records(&self) -> Result<Vec<InventoryRecord>, PortError>;

    /// Notes that `disks` are present at `at`: new ones are added, the
    /// others get their model, size and when they were last seen. The last
    /// time seen may lag by up to an hour, so a look every minute does not
    /// write every minute.
    async fn seen(&self, disks: &[SeenDisk], at: Timestamp) -> Result<(), PortError>;

    /// Whether there was a record of this serial number.
    async fn set_details(&self, serial: &str, details: &InventoryDetails) -> Result<bool, PortError>;

    /// Whether there was a record of this serial number.
    async fn remove(&self, serial: &str) -> Result<bool, PortError>;

    /// The serial numbers two disks were seen reporting at once, as the
    /// disks of some USB docks report their bridge's: their disks are kept
    /// by serial number and port ([`crate::domain::serial_key`]).
    async fn shared_serials(&self) -> Result<BTreeSet<String>, PortError>;

    /// Notes `serials` as shared, for good: forgetting a disk does not
    /// forget that its serial number is not its own.
    async fn note_shared(&self, serials: &BTreeSet<String>) -> Result<(), PortError>;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct Told(&'static str, Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl VolumeObserver for Told {
        async fn volume_back(&self, volume: VolumeNumber, _: &RequestContext) {
            self.1.lock().unwrap().push(format!("{} {}", self.0, volume.get()));
        }

        async fn pool_imported(&self, pool: &str, _: &RequestContext) {
            self.1.lock().unwrap().push(format!("{} {pool}", self.0));
        }

        async fn pool_forgettable(&self, pool: &str, _: &RequestContext) -> Result<(), AdminError> {
            self.1.lock().unwrap().push(format!("{} asked {pool}", self.0));
            match (self.0, pool) {
                ("vms", "held") => Err(AdminError::Refused("a VM is on it".into())),
                _ => Ok(()),
            }
        }
    }

    #[tokio::test]
    async fn every_observer_is_told_in_its_turn() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let observers = VolumeObservers(vec![
            Arc::new(Told("sharing", told.clone())),
            Arc::new(Told("vms", told.clone())),
        ]);
        observers.pool_imported("tank", &RequestContext::default()).await;
        observers.volume_back(VolumeNumber::new(2).unwrap(), &RequestContext::default()).await;
        assert_eq!(*told.lock().unwrap(), ["sharing tank", "vms tank", "sharing 2", "vms 2"]);

        told.lock().unwrap().clear();
        let context = RequestContext::default();
        observers.pool_forgettable("tank", &context).await.unwrap();
        let held = observers.pool_forgettable("held", &context).await;
        assert!(matches!(held, Err(AdminError::Refused(_))), "one of them is enough: {held:?}");
        assert_eq!(
            *told.lock().unwrap(),
            ["sharing asked tank", "vms asked tank", "sharing asked held", "vms asked held"]
        );
    }
}
