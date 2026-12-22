//! ZFS pools: creating, destroying, replacing disks, scrubbing.
//!
//! The agent does not trust zendiloosd's view of the disks. Before a disk
//! is erased it checks, from the kernel's own information:
//!
//! - the configuration allows erasing it (`[storage] erasable`);
//! - the by-id link leads to a whole disk, which is not read-only;
//! - neither the disk nor a partition is held by another device (md, LVM,
//!   dm-crypt), mounted, or used as swap;
//! - the disk and its partitions can be opened exclusively (`O_EXCL`),
//!   which fails while ZFS, md or a filesystem uses them.
//!
//! A pool may only be destroyed or changed if its `zendiloos:volume`
//! property shows that zendiloos created it. That property is anyone's to
//! set who makes a pool, so a pool imported is given what zendiloOS gives
//! its datasets before it goes into ZFS's cache file ([`imported_fixes`]),
//! and every mount unit says `nosuid,nodev` whatever a dataset says.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use zendiloos_agent_proto::{
    AppFolder, AppName, CHECKPOINT_SANDBOX_PROPERTY, CHECKPOINT_WHY_PROPERTY, CheckpointWhy, DiskId,
    DiskName, DockerPlace, HOMES_DIRECTORY, Layout, MAX_SANDBOX_CHANGES, PoolName, Response,
    SandboxCheckpointFacts, SandboxId, SandboxShare, ShareCompression, ShareName, ShareRecordSize,
    SnapshotFrequency, SnapshotLabel, SnapshotNote, UserName, VolumeNumber, VolumeUnit,
};
use zendiloos_exec::{Limits, Program};

use crate::config::Tools;
use crate::operations::OperationError;

/// `O_EXCL` on Linux for x86-64 and arm64, the architectures zendiloos
/// ships for. On a block device without `O_CREAT` it claims the device
/// exclusively, and fails with `EBUSY` while it is in use.
const O_EXCL: i32 = 0o200;
const MIB: u64 = 1024 * 1024;
/// Unused space at the end of every disk, so that a slightly smaller disk
/// of the same nominal size can replace a member.
const RESERVE_BYTES: u64 = 128 * MIB;
/// The partition starts here; GPT needs the space before it.
const START_BYTES: u64 = MIB;
/// The ZFS user property that marks pools zendiloos created.
const VOLUME_PROPERTY: &str = "zendiloos:volume";
/// Snapshot properties: the schedules it was taken for, and a note.
pub(crate) const SCHEDULE_PROPERTY: &str = "zendiloos:schedule";
pub(crate) const NOTE_PROPERTY: &str = "zendiloos:note";
const PARTITION_NAME: &str = "zendiloos";
/// The GPT type OpenZFS uses for its partitions.
const PARTITION_TYPE: &str = "BF01";
/// What the datasets of a pool imported are checked for
/// ([`imported_fixes`]).
const IMPORT_CHECKED: &str = "mountpoint,sharenfs,sharesmb,setuid,devices";
/// Properties of every new pool's root dataset (docs/architecture.md, 5).
const DATASET_PROPERTIES: [&str; 11] = [
    "compression=lz4",
    "atime=off",
    "xattr=sa",
    "acltype=posixacl",
    "dnodesize=auto",
    "normalization=formD",
    "utf8only=on",
    // Volumes hold data: no setuid programs or device files take effect.
    "setuid=off",
    "devices=off",
    "mountpoint=legacy",
    "canmount=on",
];

/// Which disks may be erased.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Erasable {
    Policy(ErasePolicy),
    /// Only these `/dev/disk/by-id` names, e.g. on a test machine.
    Only(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErasePolicy {
    /// Any disk that passes the checks.
    Unused,
    /// None: the agent never erases a disk.
    None,
}

impl Default for Erasable {
    fn default() -> Self {
        Erasable::Policy(ErasePolicy::Unused)
    }
}

/// Where the agent looks at the host; other than the real places only in
/// tests.
#[derive(Debug, Clone)]
pub struct HostPaths {
    pub dev: PathBuf,
    pub by_id: PathBuf,
    pub sys_block: PathBuf,
    /// What the firmware says about the machine, `/sys/class/dmi/id`.
    pub dmi: PathBuf,
    pub mountinfo: PathBuf,
    /// Every process, each with the mounts of its mount namespace
    /// (`/proc/<pid>/mountinfo`): `/proc`.
    pub processes: PathBuf,
    pub swaps: PathBuf,
    pub units: PathBuf,
    /// Where `/volume<N>` directories are: `/`.
    pub volumes: PathBuf,
    pub samba_config: PathBuf,
    /// Where Samba writes failed sign-ins, as lines of JSON (`sign_ins`).
    pub samba_sign_ins: PathBuf,
    pub nfs_exports: PathBuf,
    /// The console login prompt's text (agetty's issue.d).
    pub console_issue: PathBuf,
    /// Docker's configuration, `/etc/docker/daemon.json`.
    pub docker_config: PathBuf,
    /// The normalized compose files of the installed apps.
    pub apps: PathBuf,
    /// The normalized compose files of administrators' projects, as they
    /// were last deployed.
    pub projects: PathBuf,
    /// Its link names the time zone apps get.
    pub localtime: PathBuf,
    /// Where the folders of shares apps were given are mounted
    /// (`app_shares`), only root may change it.
    pub app_shares: PathBuf,
    /// The same for the folders and files administrators' projects bind.
    pub project_shares: PathBuf,
    /// Where removable drives are mounted, a folder each
    /// ([`zendiloos_agent_proto::REMOVABLE_PLACE`]).
    pub removable: PathBuf,
    /// This program, which units run to mount those folders and apt.
    pub agent: PathBuf,
    /// Where the runs of apt are recorded.
    pub packages: PathBuf,
    /// Docker's socket, which an app may be given.
    pub docker_socket: PathBuf,
    /// The keys volume backups' manifests are signed with
    /// ([`zendiloos_agent_proto::ConfigurationPath::VolumeBackupKeys`]).
    pub volume_backup_keys: PathBuf,
    /// Where zendiloosd downloads a release of zendiloOS to.
    pub update_spool: PathBuf,
    /// The keys a release may be signed with, the first that exists counts:
    /// one an administrator put in `/etc`, then the package's own.
    pub release_keys: Vec<PathBuf>,
    /// Each share is a file system of its own, mounted at
    /// `/volume<N>/<share>`, as on a NAS; only tests, whose shares are plain
    /// folders, say otherwise.
    pub share_mounts: bool,
}

impl Default for HostPaths {
    fn default() -> Self {
        Self {
            dev: PathBuf::from("/dev"),
            by_id: PathBuf::from("/dev/disk/by-id"),
            sys_block: PathBuf::from("/sys/class/block"),
            dmi: PathBuf::from("/sys/class/dmi/id"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            processes: PathBuf::from("/proc"),
            swaps: PathBuf::from("/proc/swaps"),
            units: PathBuf::from("/etc/systemd/system"),
            volumes: PathBuf::from("/"),
            samba_config: PathBuf::from("/etc/samba/zendiloos.conf"),
            samba_sign_ins: PathBuf::from("/var/log/samba/zendiloos-auth.log"),
            nfs_exports: PathBuf::from("/etc/exports.d/zendiloos.exports"),
            console_issue: PathBuf::from("/run/issue.d/zendiloos.issue"),
            docker_config: PathBuf::from("/etc/docker/daemon.json"),
            apps: PathBuf::from("/etc/zendiloos/apps"),
            projects: PathBuf::from("/etc/zendiloos/projects"),
            localtime: PathBuf::from("/etc/localtime"),
            app_shares: PathBuf::from("/run/zendiloos-app-shares"),
            project_shares: PathBuf::from("/run/zendiloos-project-shares"),
            removable: PathBuf::from(zendiloos_agent_proto::REMOVABLE_PLACE),
            agent: PathBuf::from("/usr/libexec/zendiloos/zendiloos-agent"),
            packages: PathBuf::from("/var/lib/zendiloos-packages"),
            docker_socket: PathBuf::from("/run/docker.sock"),
            volume_backup_keys: PathBuf::from("/etc/zendiloos/volume-backup-keys"),
            update_spool: PathBuf::from("/var/lib/zendiloos/updates"),
            release_keys: vec![
                PathBuf::from("/etc/zendiloos/release-signing.pub"),
                PathBuf::from("/usr/share/zendiloos/release-signing.pub"),
            ],
            share_mounts: true,
        }
    }
}

/// A mount unit of a volume, as it says itself.
struct MountUnit {
    name: String,
    volume: VolumeNumber,
    pool: PoolName,
    mount_point: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Pools {
    erasable: Erasable,
    paths: HostPaths,
    zpool: Program,
    zfs: Program,
    sgdisk: Program,
    wipefs: Program,
    udevadm: Program,
    systemctl: Program,
    docker: Program,
    dockerd: PathBuf,
    exportfs: Program,
    /// One change to disks and pools at a time; a restore of the host id
    /// takes it too ([`Pools::changes`]).
    serial: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// One move of Docker's data at a time; the copy runs without `serial`.
    docker_move: tokio::sync::Mutex<()>,
}

/// A disk that passed the checks.
#[derive(Debug)]
struct Checked {
    id: DiskId,
    name: String,
    size_bytes: u64,
    partitions: Vec<String>,
}

fn refused(reason: String) -> OperationError {
    OperationError::Refused(reason)
}

fn read(path: &Path) -> Result<String, OperationError> {
    fs::read_to_string(path).map_err(|e| OperationError::Read(path.to_owned(), e))
}

const LIMITS: Limits = Limits { timeout: Duration::from_secs(120), max_stdout: 1024 * 1024 };
/// The list of all snapshots, some 100 bytes each: a NAS may have tens of
/// thousands. Below what an answer may carry ([`MAX_RESPONSE_BYTES`]).
///
/// [`MAX_RESPONSE_BYTES`]: zendiloos_agent_proto::MAX_RESPONSE_BYTES
pub(crate) const SNAPSHOTS_LIMITS: Limits = Limits { max_stdout: 12 * 1024 * 1024, ..LIMITS };
/// `zpool import` of a large pool after a crash: its log replayed, every
/// disk of it read, hours for many and slow ones.
const IMPORT_LIMITS: Limits = Limits { timeout: Duration::from_secs(6 * 60 * 60), max_stdout: 1024 * 1024 };
/// `zfs diff` of a share: proportional to what changed since, in the whole
/// share; read line by line, so no limit on its output.
const DIFF_LIMITS: Limits = Limits { timeout: Duration::from_secs(15 * 60), max_stdout: 0 };
/// The longest line of `zfs diff` read: a rename's two paths of at most
/// 4096 bytes each, every byte written as up to five, stay far below.
const MAX_DIFF_LINE: usize = 256 * 1024;
/// The labels a checkpoint tries: this second's, then the next two.
const CHECKPOINT_TRIES: i64 = 3;
/// `zfs get -r` of a pool imported: some 300 bytes a dataset, and a pool
/// may have tens of thousands (an app platform's or Docker's layers).
const LISTING_LIMITS: Limits = Limits { timeout: Duration::from_secs(600), max_stdout: 256 * 1024 * 1024 };

impl Pools {
    pub(crate) fn new(
        tools: &Tools,
        erasable: Erasable,
        paths: HostPaths,
    ) -> Result<Self, zendiloos_exec::ExecError> {
        Ok(Self {
            erasable,
            paths,
            zpool: Program::new(&tools.zpool)?,
            zfs: Program::new(&tools.zfs)?,
            sgdisk: Program::new(&tools.sgdisk)?,
            wipefs: Program::new(&tools.wipefs)?,
            udevadm: Program::new(&tools.udevadm)?,
            systemctl: Program::new(&tools.systemctl)?,
            docker: Program::new(&tools.docker)?,
            dockerd: tools.dockerd.clone(),
            exportfs: Program::new(&tools.exportfs)?,
            serial: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            docker_move: tokio::sync::Mutex::new(()),
        })
    }

    /// The lock changes to pools take: whoever must see no pool imported
    /// meanwhile holds it.
    pub(crate) fn changes(&self) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        std::sync::Arc::clone(&self.serial)
    }

    pub(crate) async fn create(
        &self,
        name: &PoolName,
        layout: Layout,
        ids: &[DiskId],
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        if !layout.disks().contains(&ids.len()) {
            return Err(refused(format!("{layout:?} takes {:?} disks, not {}", layout.disks(), ids.len())));
        }
        let mut disks = Vec::new();
        for id in ids {
            let disk = self.check(id)?;
            if disks.iter().any(|d: &Checked| d.name == disk.name) {
                return Err(refused(format!("disk {} is listed twice", disk.name)));
            }
            disks.push(disk);
        }
        if self.pool_names().await?.iter().any(|existing| existing == name.as_str()) {
            return Err(OperationError::Conflict);
        }
        let unit = self.unit_path(volume);
        if unit.exists() || self.volumes_in_use().await?.contains(&volume.get()) {
            return Err(OperationError::VolumeTaken(volume.get()));
        }

        let smallest = disks.iter().map(|d| d.size_bytes).min().unwrap_or(0);
        let size_mib = smallest.saturating_sub(START_BYTES + RESERVE_BYTES) / MIB;
        let mut partitions = Vec::new();
        for (done, disk) in disks.iter().enumerate() {
            crate::progress::step("preparing_disks", crate::progress::percent(done, disks.len()));
            partitions.push(self.prepare(disk, size_mib).await?);
        }

        let mut args = vec!["create".to_owned(), "-o".to_owned(), "ashift=12".to_owned()];
        for property in DATASET_PROPERTIES {
            args.extend(["-O".to_owned(), property.to_owned()]);
        }
        args.extend(["-O".to_owned(), format!("{VOLUME_PROPERTY}={}", volume.get())]);
        args.push(name.as_str().to_owned());
        args.extend(layout.keyword().map(str::to_owned));
        args.extend(partitions);
        crate::progress::step("creating_pool", None);
        run(&self.zpool, &args).await?;

        crate::progress::step("mounting", None);
        self.mount(name, volume).await?;
        Ok(Response::Done)
    }

    pub(crate) async fn destroy(
        &self,
        name: &PoolName,
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(name, Some(volume)).await?;
        let members = self.members(name).await?;
        // Docker would start without its data, on the system disk.
        let docker_root = docker_config(&self.paths.docker_config)?
            .get("data-root")
            .and_then(serde_json::Value::as_str)
            .map(std::path::PathBuf::from);
        let mount_point = self.paths.volumes.join(format!("volume{}", volume.get()));
        if docker_root.is_some_and(|root| root.starts_with(&mount_point)) {
            return Err(refused("Docker's data lies on this pool: move it to another pool first".to_owned()));
        }
        // libvirt would wait for the mount for ever, and the VMs' disks go
        // with the pool.
        if self.paths.units.join(crate::vms::vms_unit_name(volume)).exists() {
            return Err(refused("the virtual machines' storage lies on this pool".to_owned()));
        }
        if self.paths.units.join(crate::sandboxes::sandboxes_unit_name(volume)).exists() {
            return Err(refused("the sandboxes' storage lies on this pool".to_owned()));
        }

        // The shares' mounts first, then the volume's: all are stopped
        // before anything is removed, so one that is busy leaves everything
        // as it was, mounted again.
        let mut units: Vec<String> = fs::read_dir(&self.paths.units)
            .map_err(|e| OperationError::Read(self.paths.units.clone(), e))?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|unit| unit.starts_with(&format!("volume{}-", volume.get())) && unit.ends_with(".mount"))
            .collect();
        units.sort_unstable();
        units.push(unit_name(volume));
        units.retain(|unit| self.paths.units.join(unit).exists());
        crate::progress::step("unmounting", None);
        self.release_nfs().await?;
        let mut stopped: Vec<&str> = Vec::new();
        for unit in &units {
            if let Err(error) = run(&self.systemctl, &["stop", unit]).await {
                self.mount_again(&stopped).await;
                let place = unit
                    .trim_end_matches(".mount")
                    .replace('-', "/")
                    .replace("\\x2d", "-")
                    .replace("\\x40", "@");
                return Err(OperationError::Failed(format!(
                    "/{place} is in use (a program or a client keeps something there open): \
                     nothing was changed; close it and try again ({error})"
                )));
            }
            stopped.push(unit);
        }
        crate::progress::step("destroying_pool", None);
        if let Err(error) = run(&self.zpool, &["destroy", name.as_str()]).await {
            self.mount_again(&stopped).await;
            return Err(error);
        }
        // The pool is gone; so go the units for its mounts.
        crate::progress::step("clearing_disks", None);
        for unit in &units {
            self.remove_unit(unit).await?;
        }

        for member in members {
            let _ = run(&self.zpool, &["labelclear", "-f", &member]).await;
            let _ = run(&self.wipefs, &["--all", "--quiet", &member]).await;
            // The disk it was on, if it is one zendiloos may erase.
            let disk = member.strip_prefix(&format!("{}/", self.paths.by_id.display())).and_then(|link| {
                let (disk, _) = link.rsplit_once("-part")?;
                DiskId::parse(disk).ok()
            });
            if let Some(id) = disk {
                match self.check(&id) {
                    Ok(disk) => self.zap(&disk.name).await?,
                    Err(error) => tracing::info!(disk = id.as_str(), %error, "partition table left in place"),
                }
            }
        }
        Ok(Response::Done)
    }

    pub(crate) async fn replace(
        &self,
        pool: &PoolName,
        device: u64,
        id: &DiskId,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, None).await?;
        let disk = self.check(id)?;
        // New partitions match the members' size, whatever the new disk's.
        let mut member_bytes = 0;
        for member in self.members(pool).await? {
            if let Ok(target) = fs::canonicalize(&member)
                && let Some(kname) = target.file_name().and_then(|n| n.to_str())
                && let Ok(size) = self.sectors(kname)
            {
                member_bytes = member_bytes.max(size * 512);
            }
        }
        if member_bytes == 0 {
            return Err(refused("no member of the pool is present to take its size from".to_owned()));
        }
        if disk.size_bytes < START_BYTES + member_bytes + MIB {
            return Err(refused(format!("disk {} is smaller than the pool's members", disk.name)));
        }
        crate::progress::step("preparing_disks", None);
        let partition = self.prepare(&disk, member_bytes / MIB).await?;
        crate::progress::step("replacing_disk", None);
        run(&self.zpool, &["replace", pool.as_str(), &device.to_string(), &partition]).await?;
        Ok(Response::Done)
    }

    /// A share's dataset, mounted below the pool's volume.
    pub(crate) async fn create_share(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        name: &ShareName,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = format!("{}/{}", pool.as_str(), name.as_str());
        let unit = share_unit_name(volume, name);
        if self.paths.units.join(&unit).exists() {
            return Err(OperationError::Conflict);
        }
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if existing.lines().any(|line| line == dataset) {
            return Err(OperationError::Conflict);
        }
        // setuid and devices explicitly, for pools made before they were defaults.
        let options = ["create", "-o", "mountpoint=legacy", "-o", "setuid=off", "-o", "devices=off"];
        run(&self.zfs, &[&options[..], &[dataset.as_str()]].concat()).await?;
        self.install_unit(&unit, &share_unit(pool, volume, name)).await?;
        Ok(Response::Done)
    }

    /// Unmounts a share and destroys its dataset with all files. With
    /// `guid`, only the dataset that carries it: one of the name with
    /// another is not the share's (a share made anew under the name since)
    /// and is left as it is. With none of the name, only the mount goes.
    /// With `pool_guid`, only on the pool that carries it: another pool
    /// imported under the name is not touched. The mount is stopped before
    /// the dataset goes and started again if it cannot go, so that a share
    /// offered again is served from its dataset; if it does not start, the
    /// answer is [`Response::ShareUnmounted`]. Once the dataset has gone,
    /// the answer is done, even if its unit cannot be removed.
    pub(crate) async fn destroy_share(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        name: &ShareName,
        guid: Option<u64>,
        pool_guid: Option<u64>,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        if let Some(expected) = pool_guid {
            let found = self.pool_guid(pool).await?;
            if found != expected {
                return Err(refused(format!(
                    "the pool {} imported is not the configuration's",
                    pool.as_str()
                )));
            }
        }
        let dataset = format!("{}/{}", pool.as_str(), name.as_str());
        // Only what is there goes, looked up under the lock.
        let there = match (self.dataset_guid(pool, &dataset).await?, guid) {
            (Some(found), Some(guid)) if found != guid => {
                return Err(OperationError::Gone(format!("{dataset} is not the share's dataset")));
            }
            (found, _) => found.is_some(),
        };
        // Its mount's stop would stop theirs, and their containers lose
        // what they mount.
        let share = self.paths.volumes.join(format!("volume{}", volume.get())).join(name.as_str());
        let users = crate::app_shares::pinned_from(&self.paths, &share);
        if !users.is_empty() {
            return Err(refused(format!("{} mount folders of it", users.join(", "))));
        }
        self.release_nfs().await?;
        let unit = share_unit_name(volume, name);
        if !there {
            self.remove_unit(&unit).await?;
            return Ok(Response::Done);
        }
        let mounted = self.paths.units.join(&unit).exists();
        let destroyed = async {
            if mounted {
                run(&self.systemctl, &["stop", &unit]).await?;
            }
            run(&self.zfs, &["destroy", "-r", &dataset]).await
        }
        .await;
        if let Err(error) = destroyed {
            // Its folder would be the empty one beneath its mount: said
            // apart, so that zendiloosd does not offer the share over it.
            if mounted && let Err(again) = run(&self.systemctl, &["start", &unit]).await {
                tracing::error!(%unit, %error, %again, "a share's dataset that could not be destroyed is not mounted again");
                return Ok(Response::ShareUnmounted { reason: error.to_string() });
            }
            return Err(error);
        }
        // Its data has gone: a unit left behind mounts nothing, and the
        // share is no more.
        if let Err(error) = self.remove_unit(&unit).await {
            tracing::error!(%unit, %error, "the mount unit of a share whose dataset was destroyed is not removed");
        }
        Ok(Response::Done)
    }

    /// The pool's own GUID, as `zpool list -o name,guid` lists it.
    async fn pool_guid(&self, pool: &PoolName) -> Result<u64, OperationError> {
        let value = output(&self.zpool, &["get", "-H", "-p", "-o", "value", "guid", pool.as_str()]).await?;
        value
            .trim()
            .parse()
            .map_err(|_| OperationError::Failed(format!("zpool lists {} without a GUID", pool.as_str())))
    }

    /// The GUID of `dataset`, directly below `pool`, if there is one.
    async fn dataset_guid(&self, pool: &PoolName, dataset: &str) -> Result<Option<u64>, OperationError> {
        let listed =
            output(&self.zfs, &["list", "-H", "-p", "-o", "name,guid", "-d", "1", pool.as_str()]).await?;
        for line in listed.lines() {
            if let Some((name, guid)) = line.split_once('\t')
                && name == dataset
            {
                return guid
                    .trim()
                    .parse()
                    .map(Some)
                    .map_err(|_| OperationError::Failed(format!("zfs lists {dataset} without a GUID")));
            }
        }
        Ok(None)
    }

    /// The datasets directly below the pools, and the pools, with their
    /// GUIDs.
    pub(crate) async fn share_guids(&self) -> Result<Response, OperationError> {
        let args = ["list", "-H", "-p", "-t", "filesystem", "-d", "1", "-o", "name,guid"];
        let zfs_list = output(&self.zfs, &args).await?;
        let zpool_list = output(&self.zpool, &["list", "-H", "-p", "-o", "name,guid"]).await?;
        Ok(Response::ShareGuids { zfs_list, zpool_list })
    }

    /// `<pool>/<share>`, if that dataset exists directly below the pool.
    async fn share_dataset(&self, pool: &PoolName, share: &ShareName) -> Result<String, OperationError> {
        let dataset = format!("{}/{}", pool.as_str(), share.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if existing.lines().any(|line| line == dataset) {
            Ok(dataset)
        } else {
            Err(refused(format!("there is no share {dataset}")))
        }
    }

    /// Takes a snapshot of a share on a pool zendiloos created. Labels name
    /// the second, so one taken that second already is a conflict.
    pub(crate) async fn create_snapshot(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        share: &ShareName,
        label: &SnapshotLabel,
        schedules: &[SnapshotFrequency],
        note: Option<&SnapshotNote>,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = self.share_dataset(pool, share).await?;
        let snapshot = format!("{dataset}@{}", label.as_str());
        let existing = ["list", "-H", "-o", "name", "-t", "snapshot", snapshot.as_str()];
        if zendiloos_exec::run(&self.zfs, existing, LIMITS).await?.status.success() {
            return Err(OperationError::Conflict);
        }
        let mut args = vec!["snapshot".to_owned()];
        if !schedules.is_empty() {
            let names: Vec<&str> = schedules.iter().map(|frequency| frequency.as_str()).collect();
            args.extend(["-o".to_owned(), format!("{SCHEDULE_PROPERTY}={}", names.join(","))]);
        }
        if let Some(note) = note {
            args.extend(["-o".to_owned(), format!("{NOTE_PROPERTY}={}", note.as_str())]);
        }
        args.push(snapshot);
        run(&self.zfs, &args).await?;
        Ok(Response::Done)
    }

    /// Destroys one snapshot of such a share. The label's shape rules out
    /// ZFS's ranges (`%`) and lists (`,`), so it is exactly one snapshot.
    pub(crate) async fn destroy_snapshot(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        share: &ShareName,
        label: &SnapshotLabel,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = self.share_dataset(pool, share).await?;
        run(&self.zfs, &["destroy", &format!("{dataset}@{}", label.as_str())]).await?;
        Ok(Response::Done)
    }

    /// Returns a share to one of its snapshots; later snapshots go too
    /// (`-r`), since ZFS can only roll back to the most recent one.
    pub(crate) async fn rollback_snapshot(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        share: &ShareName,
        label: &SnapshotLabel,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = self.share_dataset(pool, share).await?;
        run(&self.zfs, &["rollback", "-r", &format!("{dataset}@{}", label.as_str())]).await?;
        Ok(Response::Done)
    }

    /// Quota, compression and record size of a share's dataset.
    pub(crate) async fn set_share_properties(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        share: &ShareName,
        quota_bytes: Option<u64>,
        compression: ShareCompression,
        record_size: ShareRecordSize,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = self.share_dataset(pool, share).await?;
        let quota = quota_bytes.map_or("none".to_owned(), |bytes| bytes.to_string());
        let properties = [
            format!("refquota={quota}"),
            format!("compression={}", compression.as_str()),
            format!("recordsize={}", record_size.as_str()),
        ];
        let mut args = vec!["set".to_owned()];
        args.extend(properties);
        args.push(dataset);
        run(&self.zfs, &args).await?;
        Ok(Response::Done)
    }

    pub(crate) async fn share_usage(&self) -> Result<Response, OperationError> {
        let args = ["list", "-H", "-p", "-t", "filesystem", "-d", "1", "-o", "name,used,available"];
        Ok(Response::ShareUsage { zfs_list: output(&self.zfs, &args).await? })
    }

    pub(crate) async fn list_snapshots(&self) -> Result<Response, OperationError> {
        let columns = format!("name,creation,used,referenced,{SCHEDULE_PROPERTY},{NOTE_PROPERTY}");
        let args = ["list", "-H", "-p", "-t", "snapshot", "-o", &columns];
        let listed = zendiloos_exec::run(&self.zfs, args, SNAPSHOTS_LIMITS).await?.success(&self.zfs)?;
        let zfs_list = String::from_utf8(listed.stdout).map_err(|_| OperationError::NotUtf8)?;
        Ok(Response::Snapshots { zfs_list })
    }

    /// Takes a checkpoint of a sandbox's folder ([`Request::CheckpointSandbox`]):
    /// a snapshot of its share like any other, labelled with the time now.
    /// Labels name the second, so where one of this second is there (a
    /// schedule's, another sandbox's) the next second's is taken, and the
    /// one after; ZFS's own `creation` says when it was taken. Answers its
    /// label.
    ///
    /// [`Request::CheckpointSandbox`]: zendiloos_agent_proto::Request::CheckpointSandbox
    pub(crate) async fn checkpoint(
        &self,
        sandbox: &SandboxId,
        share: &SandboxShare,
        why: CheckpointWhy,
        note: &SnapshotNote,
    ) -> Result<SnapshotLabel, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(&share.pool, Some(share.volume)).await?;
        let dataset = self.share_dataset(&share.pool, &share.share).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        for later in 0..CHECKPOINT_TRIES {
            let Some(label) = SnapshotLabel::at_unix(now.saturating_add(later)) else { break };
            let snapshot = format!("{dataset}@{}", label.as_str());
            let existing = ["list", "-H", "-o", "name", "-t", "snapshot", snapshot.as_str()];
            if zendiloos_exec::run(&self.zfs, existing, LIMITS).await?.status.success() {
                continue;
            }
            let args = [
                "snapshot".to_owned(),
                "-o".to_owned(),
                format!("{NOTE_PROPERTY}={}", note.as_str()),
                "-o".to_owned(),
                format!("{CHECKPOINT_SANDBOX_PROPERTY}={}", sandbox.as_str()),
                "-o".to_owned(),
                format!("{CHECKPOINT_WHY_PROPERTY}={}", why.as_str()),
                snapshot,
            ];
            run(&self.zfs, &args).await?;
            return Ok(label);
        }
        Err(OperationError::Conflict)
    }

    /// The sandboxes' checkpoints on a share: its snapshots that name a
    /// sandbox.
    pub(crate) async fn checkpoints(&self, share: &SandboxShare) -> Result<Response, OperationError> {
        self.require_managed(&share.pool, Some(share.volume)).await?;
        let dataset = self.share_dataset(&share.pool, &share.share).await?;
        // With each value's source: a sandbox named on the share and
        // inherited by its snapshots makes none of them a checkpoint.
        let properties = format!("creation,used,{CHECKPOINT_SANDBOX_PROPERTY},{CHECKPOINT_WHY_PROPERTY}");
        let args = [
            "get",
            "-H",
            "-p",
            "-d",
            "1",
            "-t",
            "snapshot",
            "-o",
            "name,property,value,source",
            &properties,
            &dataset,
        ];
        let listed = output(&self.zfs, &args).await?;
        Ok(Response::SandboxCheckpoints { checkpoints: checkpoints_listed(&listed, &dataset) })
    }

    /// When ZFS took `snapshot` (its `creation`), in seconds since 1970.
    pub(crate) async fn snapshot_created(&self, snapshot: &str) -> Result<i64, OperationError> {
        let found = output(&self.zfs, &["get", "-H", "-p", "-o", "value", "creation", snapshot]).await?;
        found
            .trim()
            .parse()
            .map_err(|_| OperationError::Failed(format!("{snapshot} has no time it was taken: {found:?}")))
    }

    /// The share's snapshot `label` there, as `<pool>/<share>@<label>`.
    pub(crate) async fn share_snapshot(
        &self,
        share: &SandboxShare,
        label: &SnapshotLabel,
    ) -> Result<String, OperationError> {
        self.require_managed(&share.pool, Some(share.volume)).await?;
        let dataset = self.share_dataset(&share.pool, &share.share).await?;
        let snapshot = format!("{dataset}@{}", label.as_str());
        let existing = ["list", "-H", "-o", "name", "-t", "snapshot", snapshot.as_str()];
        if !zendiloos_exec::run(&self.zfs, existing, LIMITS).await?.status.success() {
            return Err(refused(format!("there is no snapshot {snapshot}")));
        }
        Ok(snapshot)
    }

    /// The sandbox a snapshot names, set on the snapshot itself (never one
    /// inherited from its share); none where it names none.
    pub(crate) async fn checkpoint_of(&self, snapshot: &str) -> Result<Option<SandboxId>, OperationError> {
        let args = ["get", "-H", "-o", "value,source", CHECKPOINT_SANDBOX_PROPERTY, snapshot];
        let found = output(&self.zfs, &args).await?;
        let mut fields = found.trim_end().split('\t');
        let (value, source) = (fields.next().unwrap_or_default(), fields.next().unwrap_or_default());
        Ok((source == "local").then(|| SandboxId::parse(value).ok()).flatten())
    }

    /// Destroys a checkpoint of `sandbox` ([`Request::ReleaseSandboxCheckpoint`]):
    /// only a snapshot that names it, so neither another sandbox's nor one
    /// taken by hand or on a schedule. One that is gone is no failure.
    ///
    /// [`Request::ReleaseSandboxCheckpoint`]: zendiloos_agent_proto::Request::ReleaseSandboxCheckpoint
    pub(crate) async fn release_checkpoint(
        &self,
        sandbox: &SandboxId,
        share: &SandboxShare,
        label: &SnapshotLabel,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(&share.pool, Some(share.volume)).await?;
        let dataset = self.share_dataset(&share.pool, &share.share).await?;
        let snapshot = format!("{dataset}@{}", label.as_str());
        let existing = ["list", "-H", "-o", "name", "-t", "snapshot", snapshot.as_str()];
        if !zendiloos_exec::run(&self.zfs, existing, LIMITS).await?.status.success() {
            return Ok(Response::Done);
        }
        if self.checkpoint_of(&snapshot).await?.as_ref() != Some(sandbox) {
            return Err(refused(format!("{snapshot} is no checkpoint of sandbox {}", sandbox.as_str())));
        }
        run(&self.zfs, &["destroy", &snapshot]).await?;
        Ok(Response::Done)
    }

    /// What changed in `folder` of the share since its snapshot `label`
    /// ([`Request::SandboxChanges`]): `zfs diff` read line by line, those of
    /// the folder kept (the first `limit`) and counted.
    ///
    /// [`Request::SandboxChanges`]: zendiloos_agent_proto::Request::SandboxChanges
    pub(crate) async fn folder_changes(
        &self,
        share: &SandboxShare,
        label: &SnapshotLabel,
        folder: &AppFolder,
        limit: u32,
    ) -> Result<Response, OperationError> {
        if folder.is_whole() {
            return Err(refused("a sandbox's folder is never a share's root".to_owned()));
        }
        let snapshot = self.share_snapshot(share, label).await?;
        let mount =
            self.paths.volumes.join(format!("volume{}", share.volume.get())).join(share.share.as_str());
        let mut kept = crate::sandboxes::Changes::new(&mount, folder, limit.min(MAX_SANDBOX_CHANGES));
        let args = ["diff", "-H", "-F", snapshot.as_str()];
        // Its own lines alone, each whole: its warnings go to stderr.
        let read =
            zendiloos_exec::run_stdout_lines(&self.zfs, args, DIFF_LIMITS, MAX_DIFF_LINE, &mut |line| {
                kept.line(line)
            })
            .await?;
        if !read.status.success() {
            return Err(OperationError::Failed(format!("zfs diff failed: {}", read.stderr.trim())));
        }
        if read.skipped > 0 {
            tracing::warn!(skipped = read.skipped, snapshot, "sandboxes: lines of zfs diff too long to read");
        }
        let (changes, total, more) = kept.done();
        Ok(Response::SandboxChanges { changes, total, more })
    }

    /// The kernel's NFS server keeps file systems it exported busy until
    /// its export cache is flushed. Through a unit of the package, because
    /// the cache is per network namespace and this agent has its own.
    async fn release_nfs(&self) -> Result<(), OperationError> {
        if self.exportfs.path().exists() {
            run(&self.systemctl, &["start", "zendiloos-nfs-flush.service"]).await?;
        }
        Ok(())
    }

    /// Has the login prompts print the console's text again: agetty reads
    /// `/run/issue.d` only as it prints a prompt, and one printed before
    /// the text was written (a slow machine, a board's serial console)
    /// kept the old text, without the address to set the NAS up at.
    /// Through a unit of the package, as the agent's sandbox may not write
    /// `/run/agetty.reload`; a failure only goes into the log.
    pub(crate) async fn reprint_console(&self) {
        if let Err(error) = run(&self.systemctl, &["start", "--no-block", "zendiloos-console.service"]).await
        {
            tracing::warn!(%error, "the login prompts were not told to print the console's new text");
        }
    }

    /// Writes `unit` and has it started now and at every boot. systemd is
    /// reloaded only when the file or its link changed, once: a reload runs
    /// every generator again and is logged. Linked first, so that a new
    /// unit's file and link are read by the same reload.
    async fn install_unit(&self, unit: &str, content: &str) -> Result<(), OperationError> {
        let changed = crate::durable::replace_if_changed(&self.paths.units.join(unit), content.as_bytes())?;
        run(&self.systemctl, &["enable", "--no-reload", unit]).await?;
        if changed {
            run(&self.systemctl, &["daemon-reload"]).await?;
        } else {
            reload_if_behind(&self.systemctl, unit).await?;
        }
        run(&self.systemctl, &["start", unit]).await
    }

    /// Removes the mount units of `name`, volume `volume`, which is gone for
    /// good (zendiloosd found it neither imported nor on any disk): those
    /// that mount the pool or a dataset of it, by what they say, so another
    /// pool that became the volume keeps its own. With `docker`, Docker's
    /// data is taken off it first ([`Self::docker_loses_its_data`]). No ZFS
    /// command touches the pool; `zpool list` only makes sure it is not
    /// imported. Each step can be done again: cut off in between, the
    /// pool's units left, the volume's the last, still name it.
    pub(crate) async fn forget_volume(
        &self,
        name: &PoolName,
        volume: VolumeNumber,
        docker: bool,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        if self.pool_names().await?.iter().any(|imported| imported.trim() == name.as_str()) {
            return Err(refused(format!("{name} is imported", name = name.as_str())));
        }
        let mut units: Vec<MountUnit> =
            self.mount_units()?.into_iter().filter(|unit| &unit.pool == name).collect();
        let below = format!("{}/", name.as_str());
        for line in read(&self.paths.mountinfo)?.lines() {
            let mut fields = line.split_whitespace();
            let point = Path::new(fields.nth(4).unwrap_or(""));
            // After the lone dash: the type, then the source.
            let source = fields.skip_while(|field| *field != "-").nth(2).unwrap_or("");
            if source == name.as_str()
                || source.starts_with(&below)
                || units.iter().any(|unit| point.starts_with(&unit.mount_point))
            {
                return Err(refused(format!("{} is mounted", point.display())));
            }
        }
        if units.iter().any(|unit| unit.name == crate::sandboxes::sandboxes_unit_name(unit.volume)) {
            return Err(refused("the sandboxes' storage lies on this pool".to_owned()));
        }
        if self.docker_place()?.is_some_and(|place| place.is_on(name, volume)) {
            if !docker {
                return Err(refused("Docker's data lies on this pool".to_owned()));
            }
            self.docker_loses_its_data().await?;
        }
        units.sort_by_key(|unit| (unit.name == unit_name(unit.volume), unit.name.clone()));
        for unit in &units {
            self.remove_unit(&unit.name).await?;
        }
        Ok(Response::Done)
    }

    /// The mount units of volumes, by name: which pool each mounts from.
    fn mount_units(&self) -> Result<Vec<MountUnit>, OperationError> {
        let mut units = Vec::new();
        let entries = fs::read_dir(&self.paths.units)
            .map_err(|e| OperationError::Read(self.paths.units.clone(), e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| OperationError::Read(self.paths.units.clone(), e))?;
        for entry in entries {
            let Ok(name) = entry.file_name().into_string() else { continue };
            let Some(place) = name.strip_prefix("volume").and_then(|rest| rest.strip_suffix(".mount")) else {
                continue;
            };
            let number = place.split_once('-').map_or(place, |(number, _)| number);
            let Some(volume) = number.parse().ok().and_then(|number| VolumeNumber::new(number).ok()) else {
                continue;
            };
            let text = read(&entry.path())?;
            let said = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
            let what = said("What=").unwrap_or("");
            let Ok(pool) = PoolName::parse(what.split('/').next().unwrap_or("")) else { continue };
            let place = said("Where=").unwrap_or("").trim_start_matches('/');
            let mount_point = if place.is_empty() {
                self.paths.volumes.join(format!("volume{}", volume.get()))
            } else {
                self.paths.volumes.join(place)
            };
            units.push(MountUnit { name, volume, pool, mount_point });
        }
        units.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(units)
    }

    /// The pools this machine has volumes' mount units for, imported or
    /// not, each with its volume number, and where Docker's data is.
    pub(crate) fn volume_units(&self) -> Result<Response, OperationError> {
        let mut volumes: Vec<VolumeUnit> = Vec::new();
        let mut units = self.mount_units()?;
        // The volume's own unit says its pool's number first.
        units.sort_by_key(|unit| unit.name != unit_name(unit.volume));
        for unit in units {
            if !volumes.iter().any(|known| known.pool == unit.pool) {
                volumes.push(VolumeUnit { pool: unit.pool, volume: unit.volume });
            }
        }
        volumes.sort_by_key(|unit| unit.volume.get());
        Ok(Response::VolumeUnits { volumes, docker: self.docker_place()? })
    }

    /// The volume Docker's `data-root` is on, if zendiloOS put it there,
    /// and its pool: the one its mount unit names or, without that unit,
    /// the volume's; none with neither.
    fn docker_place(&self) -> Result<Option<DockerPlace>, OperationError> {
        let config = docker_config(&self.paths.docker_config)?;
        let volume = config
            .get("data-root")
            .and_then(serde_json::Value::as_str)
            .and_then(|root| root.strip_prefix("/volume")?.strip_suffix(&format!("/{DOCKER_DIRECTORY}")))
            .and_then(|number| VolumeNumber::new(number.parse().ok()?).ok());
        let Some(volume) = volume else { return Ok(None) };
        let units = self.mount_units()?;
        let of = |name: String| units.iter().find(|unit| unit.name == name);
        let unit = of(docker_unit_name(volume)).or_else(|| of(unit_name(volume)));
        Ok(Some(DockerPlace { volume, pool: unit.map(|unit| unit.pool.clone()) }))
    }

    /// Takes Docker's data off a pool that is gone: Docker stays off, never
    /// started on the system disk by the way, until its data is put on
    /// another pool ([`Self::enable_docker`]). Its unit is left to the
    /// caller.
    async fn docker_loses_its_data(&self) -> Result<(), OperationError> {
        let changed = self.docker_drop_in(
            "# Written by zendiloOS: the pool Docker's data was on is gone; Docker stays off until its data is \
             put on another.\n[Unit]\nConditionPathExists=!/\n",
        )?;
        if changed {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        if self.docker.path().exists() {
            let _ = run(&self.systemctl, &["stop", "docker.socket"]).await;
            run(&self.systemctl, &["stop", "docker.service"]).await?;
        }
        let mut config = docker_config(&self.paths.docker_config)?;
        config.remove("data-root");
        let text = serde_json::to_string_pretty(&config).unwrap_or_default();
        write_file(&self.paths.docker_config, &format!("{text}\n"))
    }

    /// Starts `units` again, the volume's before its shares', after a
    /// delete that could not go through.
    async fn mount_again(&self, units: &[&str]) {
        for unit in units.iter().rev() {
            if let Err(error) = run(&self.systemctl, &["start", unit]).await {
                tracing::error!(unit, %error, "cannot mount again after a delete that failed");
            }
        }
    }

    async fn remove_unit(&self, unit: &str) -> Result<(), OperationError> {
        let path = self.paths.units.join(unit);
        if path.exists() {
            // One reload, once the file is gone.
            run(&self.systemctl, &["disable", "--no-reload", "--now", unit]).await?;
            fs::remove_file(&path).map_err(|e| OperationError::Write(path.clone(), e))?;
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// Whether Docker is there and running, and where its data is.
    pub(crate) async fn docker_state(&self) -> Result<Response, OperationError> {
        let installed = self.docker.path().exists() && self.dockerd.exists();
        let running = installed
            && zendiloos_exec::run(&self.systemctl, &["is-active", "--quiet", "docker"], LIMITS)
                .await
                .is_ok_and(|output| output.status.success());
        let data_root = docker_config(&self.paths.docker_config)?
            .get("data-root")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let version = if running {
            let args = ["version", "--format", "{{.Server.Version}}"];
            zendiloos_exec::run(&self.docker, args, LIMITS)
                .await
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .filter(|version| !version.is_empty() && version.len() <= 64)
        } else {
            None
        };
        Ok(Response::DockerState { installed, running, data_root, version })
    }

    /// Puts Docker's data on the pool: dataset, mount unit, a drop-in so
    /// Docker starts only with it mounted, and `data-root` with `overlay2`
    /// in `daemon.json` (other settings there stay). Docker's data from
    /// before stays where it was, unused; refused while that is a pool of
    /// zendiloOS's here ([`Self::docker_pool_gone`]).
    pub(crate) async fn enable_docker(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        if !self.docker.path().exists() || !self.dockerd.exists() {
            return Err(refused("Docker is not installed: apt install docker.io docker-compose".into()));
        }
        self.require_managed(pool, Some(volume)).await?;
        let root = format!("/volume{}/{DOCKER_DIRECTORY}", volume.get());
        let config = docker_config(&self.paths.docker_config)?;
        if let Some(other) = config.get("data-root").and_then(serde_json::Value::as_str)
            && other != root
            && other.ends_with(&format!("/{DOCKER_DIRECTORY}"))
            && !self.docker_pool_gone().await?
        {
            return Err(refused(format!("Docker's data is on another pool already ({other})")));
        }
        let dataset = format!("{}/{DOCKER_DATASET}", pool.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if !existing.lines().any(|line| line == dataset) {
            run(&self.zfs, &["create", "-o", "mountpoint=legacy", &dataset]).await?;
        }
        self.point_docker(pool, volume, config).await?;
        run(&self.systemctl, &["restart", "docker"]).await?;
        Ok(Response::Done)
    }

    /// Whether Docker's data was on a pool that is neither imported nor on
    /// any disk here: then it may start afresh on another. Should the pool
    /// come back, the data is still on it, unused.
    async fn docker_pool_gone(&self) -> Result<bool, OperationError> {
        let Some(DockerPlace { pool: Some(pool), .. }) = self.docker_place()? else { return Ok(false) };
        if self.pool_names().await?.iter().any(|imported| imported.trim() == pool.as_str()) {
            return Ok(false);
        }
        Ok(!self.on_no_disk(std::iter::once(pool)).await?.is_empty())
    }

    /// Docker's data on `pool`: its mount unit, a drop-in so Docker starts
    /// only with it mounted, and `data-root` with `overlay2` in `config`,
    /// written back as `daemon.json`.
    async fn point_docker(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        mut config: serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), OperationError> {
        let root = format!("/volume{}/{DOCKER_DIRECTORY}", volume.get());
        let unit = docker_unit_name(volume);
        self.install_unit(&unit, &docker_unit(pool, volume)).await?;
        let changed = self.docker_waits_for(volume)?;
        config.insert("data-root".to_owned(), root.clone().into());
        config.insert("storage-driver".to_owned(), "overlay2".into());
        let text = serde_json::to_string_pretty(&config).unwrap_or_default();
        if let Some(parent) = self.paths.docker_config.parent() {
            fs::create_dir_all(parent).map_err(|e| OperationError::Write(parent.to_owned(), e))?;
        }
        write_file(&self.paths.docker_config, &format!("{text}\n"))?;
        if changed {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// Puts a location of the virtual machines' storage on the pool: the
    /// dataset `<pool>/zendiloos.vms` (its zvols are VMs' disks, its folder
    /// holds the image library on the first location) and its mount unit,
    /// ordered before libvirt, which is not bound to it: a missing pool
    /// would keep the VMs on every other from running. A VM's start looks at
    /// the locations of its own disks instead. Several pools may hold one
    /// each.
    pub(crate) async fn enable_vms(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<(), OperationError> {
        use zendiloos_agent_proto::VMS_DATASET;

        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let unit = crate::vms::vms_unit_name(volume);
        let dataset = format!("{}/{VMS_DATASET}", pool.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if !existing.lines().any(|line| line == dataset) {
            let options = [
                "create",
                "-o",
                "mountpoint=legacy",
                "-o",
                "setuid=off",
                "-o",
                "devices=off",
                "-o",
                "exec=off",
            ];
            run(&self.zfs, &[&options[..], &[dataset.as_str()]].concat()).await?;
        }
        self.install_unit(&unit, &vms_unit(pool, volume)).await?;
        if self.libvirt_waits_for_none()? {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// Puts the sandboxes' storage on the pool: the dataset
    /// `<pool>/zendiloos.sandboxes` (`setuid`, `devices` and `exec` off: its
    /// zvols are the sandboxes' disks, its folder holds the base images'
    /// kernels; `volmode=dev`, which its zvols inherit as they are made, so
    /// ZFS makes each one's device once, without partitions, and never again
    /// in the background for a `volmode` given with it) and its mount unit. One pool holds it: refused while
    /// another volume has the storage's unit, looked at under the pools'
    /// lock, which [`Pools::mount_volume`] writes it under too. libvirt is
    /// not bound to it (a missing pool would keep libvirt and every VM
    /// from starting); a drop-in an earlier build of this wrote goes.
    pub(crate) async fn enable_sandboxes(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<(), OperationError> {
        use zendiloos_agent_proto::SANDBOXES_DATASET;

        let _serial = crate::waiting::lock(&self.serial).await?;
        if let Some(other) = crate::sandboxes::storage_elsewhere(&self.paths, volume) {
            return Err(refused(format!("the sandboxes' storage is on {other} already")));
        }
        self.require_managed(pool, Some(volume)).await?;
        let unit = crate::sandboxes::sandboxes_unit_name(volume);
        let dataset = format!("{}/{SANDBOXES_DATASET}", pool.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if !existing.lines().any(|line| line == dataset) {
            let options = [
                "create",
                "-o",
                "mountpoint=legacy",
                "-o",
                "setuid=off",
                "-o",
                "devices=off",
                "-o",
                "exec=off",
                "-o",
                "volmode=dev",
            ];
            run(&self.zfs, &[&options[..], &[dataset.as_str()]].concat()).await?;
        } else {
            // Made by an earlier build: its zvols have `volmode=dev` of
            // their own, which this leaves as it is.
            run(&self.zfs, &["set", "volmode=dev", &dataset]).await?;
        }
        self.install_unit(&unit, &sandboxes_unit(pool, volume)).await?;
        if self.libvirt_waits_for_none()? {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// Takes the sandboxes' storage off the pool: its mount stopped (one in
    /// use leaves everything as it was), `<pool>/zendiloos.sandboxes`
    /// destroyed with what is below it (`-r`: the tree's dataset and
    /// snapshots; never `-R`, which would follow clones elsewhere), its unit
    /// removed. The caller checked that no zvol is below it.
    pub(crate) async fn disable_sandboxes(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<(), OperationError> {
        use zendiloos_agent_proto::SANDBOXES_DATASET;

        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let unit = crate::sandboxes::sandboxes_unit_name(volume);
        let dataset = format!("{}/{SANDBOXES_DATASET}", pool.as_str());
        run(&self.systemctl, &["stop", &unit]).await?;
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if existing.lines().any(|line| line == dataset)
            && let Err(error) = run(&self.zfs, &["destroy", "-r", &dataset]).await
        {
            self.mount_again(&[unit.as_str()]).await;
            return Err(error);
        }
        self.remove_unit(&unit).await?;
        if self.libvirt_waits_for_none()? {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// The sandboxes' storage taken off a pool that is gone for good: its
    /// mount unit goes, nothing else is there. The caller checked that the
    /// pool is not imported and that no sandbox is kept on it.
    pub(crate) async fn forget_sandboxes(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<(), OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        tracing::warn!(pool = pool.as_str(), "sandboxes: the storage is taken off a pool that is gone");
        self.remove_unit(&crate::sandboxes::sandboxes_unit_name(volume)).await?;
        if self.libvirt_waits_for_none()? {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        Ok(())
    }

    /// As the agent starts, whatever pools there are: libvirt waits for none.
    pub(crate) async fn recover(&self) {
        let reloaded = match self.libvirt_waits_for_none() {
            Ok(true) => run(&self.systemctl, &["daemon-reload"]).await.map(|_| ()),
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = reloaded {
            tracing::error!(%error, "libvirt may still wait for a pool that is missing");
        }
    }

    /// Removes the drop-ins earlier versions gave libvirt
    /// (`RequiresMountsFor=` the VMs' locations, the sandboxes' storage):
    /// with one pool missing, libvirt and every VM would not start. `true`
    /// when one was there, so systemd needs to read its unit again.
    fn libvirt_waits_for_none(&self) -> Result<bool, OperationError> {
        let mut removed = false;
        for name in ["zendiloos.conf", "zendiloos-sandboxes.conf"] {
            let file = self.paths.units.join("libvirtd.service.d").join(name);
            match fs::remove_file(&file) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(OperationError::Write(file, error)),
            }
        }
        Ok(removed)
    }

    /// Removes a location of the virtual machines' storage, refused while
    /// its dataset holds a zvol (a VM's disk) or its library an image.
    /// A drop-in that bound libvirt to it goes first, so stopping its mount
    /// never stops libvirt; then it is unmounted (a mount in use stays, and
    /// so does everything), its dataset destroyed, and its unit removed. A
    /// step that fails puts back what was done before it.
    pub(crate) async fn disable_vms(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        use zendiloos_agent_proto::{VM_IMAGES_DIRECTORY, VMS_DATASET, VMS_DIRECTORY, VmImageId};

        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let locations = crate::vms::vms_locations(&self.paths);
        if !locations.iter().any(|location| &location.pool == pool && location.volume == volume) {
            return Err(refused(format!(
                "there is no location of the virtual machines' storage on {}",
                pool.as_str()
            )));
        }
        let dataset = format!("{}/{VMS_DATASET}", pool.as_str());
        let zvols = output(&self.zfs, &["list", "-H", "-o", "name", "-t", "volume", "-r", &dataset]).await?;
        if let Some(zvol) = zvols.lines().find(|line| !line.trim().is_empty()) {
            return Err(refused(format!("{} holds the disk {zvol} of a virtual machine", pool.as_str())));
        }
        let library = self
            .paths
            .volumes
            .join(format!("volume{}", volume.get()))
            .join(VMS_DIRECTORY)
            .join(VM_IMAGES_DIRECTORY);
        if let Ok(entries) = fs::read_dir(&library) {
            let images = entries
                .flatten()
                .filter(|entry| VmImageId::of_file_name(&entry.file_name().to_string_lossy()).is_some())
                .count();
            if images > 0 {
                return Err(refused(format!("the image library on {} holds {images} images", pool.as_str())));
            }
        }
        let unit = crate::vms::vms_unit_name(volume);
        if self.libvirt_waits_for_none()? {
            run(&self.systemctl, &["daemon-reload"]).await?;
        }
        run(&self.systemctl, &["stop", &unit]).await?;
        if let Err(error) = run(&self.zfs, &["destroy", &dataset]).await {
            self.mount_again(&[unit.as_str()]).await;
            return Err(error);
        }
        self.remove_unit(&unit).await?;
        Ok(Response::Done)
    }

    /// Moves Docker's data from one pool to another: stopped, copied with
    /// `zfs send | zfs receive`, started from the copy; the old dataset is
    /// destroyed last. If the copy fails, Docker starts as it was.
    pub(crate) async fn move_docker(
        &self,
        from: &PoolName,
        from_volume: VolumeNumber,
        to: &PoolName,
        to_volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        // The pools' own lock only while something is checked or changed,
        // never through the hours a copy may take: every other change to a
        // pool would wait. Meanwhile the source cannot be destroyed (the
        // data root is still on it) and a second move waits here.
        let _moving = crate::waiting::lock(&self.docker_move).await?;
        let serial = crate::waiting::lock(&self.serial).await?;
        if !self.docker.path().exists() || !self.dockerd.exists() {
            return Err(refused("Docker is not installed".into()));
        }
        if from == to {
            return Err(refused(format!("Docker's data is on {} already", to.as_str())));
        }
        self.require_managed(from, Some(from_volume)).await?;
        self.require_managed(to, Some(to_volume)).await?;
        let old_root = format!("/volume{}/{DOCKER_DIRECTORY}", from_volume.get());
        let config = docker_config(&self.paths.docker_config)?;
        if config.get("data-root").and_then(serde_json::Value::as_str) != Some(old_root.as_str()) {
            return Err(refused(format!("Docker's data is not on {}", from.as_str())));
        }
        let source = format!("{}/{DOCKER_DATASET}", from.as_str());
        let target = format!("{}/{DOCKER_DATASET}", to.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", to.as_str()]).await?;
        if existing.lines().any(|line| line == target) {
            return Err(refused(format!("{} holds Docker's data already", to.as_str())));
        }
        // Stopped, so nothing changes while it is copied.
        let _ = run(&self.systemctl, &["stop", "docker.socket"]).await;
        run(&self.systemctl, &["stop", "docker.service"]).await?;
        drop(serial);

        let snapshot = format!("{source}@zendiloos-move");
        let _ = run(&self.zfs, &["destroy", &snapshot]).await;
        let copied = async {
            run(&self.zfs, &["snapshot", &snapshot]).await?;
            self.send_receive(&snapshot, &target).await
        }
        .await;
        // In the middle of the move: waits as long as it takes.
        let _serial = self.serial.lock().await;
        if let Err(error) = copied {
            let _ = run(&self.zfs, &["destroy", "-r", &target]).await;
            let _ = run(&self.zfs, &["destroy", &snapshot]).await;
            let _ = run(&self.systemctl, &["start", "docker.service"]).await;
            return Err(error);
        }
        // From here on, Docker's data is the copy. Should switching to it
        // fail, Docker goes back to its data as it was, which is untouched,
        // and starts again: never left stopped.
        let switched = async {
            self.point_docker(to, to_volume, config.clone()).await?;
            self.remove_unit(&docker_unit_name(from_volume)).await?;
            run(&self.systemctl, &["start", "docker.service"]).await
        }
        .await;
        if let Err(error) = switched {
            let _ = self.remove_unit(&docker_unit_name(to_volume)).await;
            if let Err(again) = self.point_docker(from, from_volume, config).await {
                tracing::error!(%again, "cannot point Docker back at its data");
            }
            let _ = run(&self.systemctl, &["start", "docker.service"]).await;
            let _ = run(&self.zfs, &["destroy", "-r", &target]).await;
            let _ = run(&self.zfs, &["destroy", &snapshot]).await;
            return Err(error);
        }
        let _ = run(&self.zfs, &["destroy", &format!("{target}@zendiloos-move")]).await;
        run(&self.zfs, &["destroy", "-r", &source]).await?;
        Ok(Response::Done)
    }

    /// `zfs send -R snapshot | zfs receive -u target`, unmounted, for up to
    /// six hours.
    async fn send_receive(&self, snapshot: &str, target: &str) -> Result<(), OperationError> {
        use std::process::Stdio;
        let spawn_error = |e: std::io::Error| OperationError::Failed(format!("cannot start zfs: {e}"));
        let mut send = tokio::process::Command::new(self.zfs.path())
            .args(["send", "-R", snapshot])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(spawn_error)?;
        let stream: Stdio = send
            .stdout
            .take()
            .ok_or_else(|| OperationError::Failed("zfs send gives no stream".into()))?
            .try_into()
            .map_err(spawn_error)?;
        let receive = tokio::process::Command::new(self.zfs.path())
            .args(["receive", "-u", "-o", "mountpoint=legacy", target])
            .env_clear()
            .stdin(stream)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(spawn_error)?;
        let both = async { tokio::join!(send.wait_with_output(), receive.wait_with_output()) };
        let (sent, received) = tokio::time::timeout(std::time::Duration::from_secs(6 * 3600), both)
            .await
            .map_err(|_| OperationError::Failed("copying Docker's data took longer than six hours".into()))?;
        for (what, finished) in [("zfs send", sent), ("zfs receive", received)] {
            let finished = finished.map_err(spawn_error)?;
            if !finished.status.success() {
                let complaint = String::from_utf8_lossy(&finished.stderr).trim().to_owned();
                return Err(OperationError::Failed(format!("{what}: {complaint}")));
            }
        }
        Ok(())
    }

    /// The personal folders' dataset, mounted at `/volume<N>/@homes`.
    /// What exists stays.
    pub(crate) async fn prepare_homes(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = format!("{}/{HOMES_DATASET}", pool.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        if !existing.lines().any(|line| line == dataset) {
            let options = ["create", "-o", "mountpoint=legacy", "-o", "setuid=off", "-o", "devices=off"];
            run(&self.zfs, &[&options[..], &[dataset.as_str()]].concat()).await?;
        }
        // Its owner and mode come with the first folder (`MakeHome`): only
        // the files agent may write to the volumes.
        self.install_unit(&homes_unit_name(volume), &homes_unit(pool, volume)).await?;
        Ok(Response::Done)
    }

    /// How much `user` may store in the personal folders' dataset.
    pub(crate) async fn set_home_quota(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        user: &UserName,
        quota_bytes: Option<u64>,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let dataset = format!("{}/{HOMES_DATASET}", pool.as_str());
        let quota = quota_bytes.map_or_else(|| "none".to_owned(), |bytes| bytes.to_string());
        run(&self.zfs, &["set", &format!("userquota@{}={quota}", user.as_str()), &dataset]).await?;
        Ok(Response::Done)
    }

    /// Unmounts an app's dataset and destroys it with all its data.
    pub(crate) async fn destroy_app_dataset(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        app: &AppName,
    ) -> Result<(), OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        self.remove_unit(&app_unit_name(volume, app)).await?;
        let dataset = format!("{}/{APPS_DATASET}/{}", pool.as_str(), app.as_str());
        let existing = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "2", pool.as_str()]).await?;
        if existing.lines().any(|line| line == dataset) {
            run(&self.zfs, &["destroy", "-r", &dataset]).await?;
        }
        Ok(())
    }

    /// Only pools zendiloos created, like every change to a pool.
    pub(crate) async fn scrub(&self, pool: &PoolName) -> Result<Response, OperationError> {
        self.require_managed(pool, None).await?;
        run(&self.zpool, &["scrub", pool.as_str()]).await?;
        Ok(Response::Done)
    }

    pub(crate) async fn stop_scrub(&self, pool: &PoolName) -> Result<Response, OperationError> {
        self.require_managed(pool, None).await?;
        run(&self.zpool, &["scrub", "-s", pool.as_str()]).await?;
        Ok(Response::Done)
    }

    /// The pools `zpool import` finds by `/dev/disk/by-id` that are not
    /// imported, as it lists them. It reads the disks' labels and imports
    /// nothing; without any it says so and fails, which is an empty list.
    pub(crate) async fn importable(&self) -> Result<Response, OperationError> {
        let by_id = self.paths.by_id.to_string_lossy().into_owned();
        let found = zendiloos_exec::run(&self.zpool, ["import", "-d", by_id.as_str()], LIMITS).await?;
        if found.status.success() {
            let zpool_import = String::from_utf8(found.stdout).map_err(|_| OperationError::NotUtf8)?;
            return Ok(Response::ImportablePools { zpool_import });
        }
        if found.stderr.contains("no pools available") {
            return Ok(Response::ImportablePools { zpool_import: String::new() });
        }
        Err(found.success(&self.zpool).err().map_or(OperationError::NotUtf8, OperationError::from))
    }

    /// Those of `pools`, none of them imported, that `zpool import` finds on
    /// no disk either: gone, or their disks not plugged in.
    pub(crate) async fn on_no_disk(
        &self,
        pools: impl Iterator<Item = PoolName>,
    ) -> Result<Vec<PoolName>, OperationError> {
        let mut pools: Vec<PoolName> = pools.collect();
        if !pools.is_empty() {
            let Response::ImportablePools { zpool_import } = self.importable().await? else {
                return Err(OperationError::Failed("zpool import lists nothing".into()));
            };
            let listed = listed_pools(&zpool_import);
            pools.retain(|pool| !listed.iter().any(|(name, _)| name == pool.as_str()));
        }
        Ok(pools)
    }

    /// Imports a pool zendiloos made, as [`Request::ImportPool`] says: by
    /// its identifier, unmounted, its devices by by-id link, out of ZFS's
    /// cache file; checked to be `volume` (with `adopt` made so) and its
    /// datasets given what zendiloOS gives its own ([`imported_fixes`]),
    /// then put in the cache file for the next boot; otherwise exported
    /// again.
    ///
    /// [`Request::ImportPool`]: zendiloos_agent_proto::Request::ImportPool
    pub(crate) async fn import(
        &self,
        listed: &PoolName,
        id: u64,
        volume: VolumeNumber,
        adopt: bool,
        force: bool,
        rename: Option<&PoolName>,
    ) -> Result<Response, OperationError> {
        // The name it is imported under: its own, or the one asked for.
        let name = rename.unwrap_or(listed);
        let _serial = crate::waiting::lock(&self.serial).await?;
        if self.pool_names().await?.iter().any(|imported| imported == name.as_str()) {
            return Err(OperationError::Conflict);
        }
        if self.volumes_in_use().await?.contains(&volume.get()) {
            return Err(OperationError::VolumeTaken(volume.get()));
        }
        // A unit of this volume number for another pool: its number is taken.
        if let Ok(unit) = fs::read_to_string(self.unit_path(volume))
            && unit.lines().find_map(|line| line.strip_prefix("What=")) != Some(name.as_str())
        {
            return Err(OperationError::VolumeTaken(volume.get()));
        }
        let Response::ImportablePools { zpool_import } = self.importable().await? else {
            return Err(OperationError::Failed("zpool import lists nothing".into()));
        };
        if !listed_pools(&zpool_import).iter().any(|(pool, found)| pool == listed.as_str() && *found == id) {
            return Err(refused(format!(
                "there is no pool {} with this identifier to import",
                listed.as_str()
            )));
        }
        let by_id = self.paths.by_id.to_string_lossy().into_owned();
        let id_text = id.to_string();
        // Out of the cache file until checked: a pool imported with a
        // mount point or a share of its own, cut off here, would be
        // mounted and exported at the next boot.
        let mut args = vec!["import", "-N", "-o", "cachefile=none", "-d", by_id.as_str()];
        if force {
            args.push("-f");
        }
        args.push(&id_text);
        if let Some(rename) = rename {
            args.push(rename.as_str());
        }
        crate::progress::step("importing_pool", None);
        let done = zendiloos_exec::run(&self.zpool, &args, IMPORT_LIMITS).await;
        if let Err(error) = done.and_then(|done| done.success(&self.zpool)) {
            // Given up on, the kernel may have imported it all the same:
            // then it is checked, and kept or exported, like any other.
            if self.pool_names().await?.iter().any(|imported| imported == name.as_str()) {
                tracing::warn!(pool = name.as_str(), %error, "imported, though zpool did not end well");
            } else if let zendiloos_exec::ExecError::Failed { stderr, .. } = error {
                return Err(refused(format!("ZFS does not import {}: {}", name.as_str(), stderr.trim())));
            } else {
                return Err(error.into());
            }
        }
        let value = output(&self.zfs, &["get", "-H", "-o", "value", VOLUME_PROPERTY, name.as_str()]).await;
        let found: Option<u16> = value.as_deref().ok().and_then(|value| value.trim().parse().ok());
        let mut refusal = match found {
            Some(found) if found == volume.get() => None,
            Some(_) if adopt => {
                let property = format!("{VOLUME_PROPERTY}={}", volume.get());
                run(&self.zfs, &["set", &property, name.as_str()]).await.err().map(|error| error.to_string())
            }
            Some(found) => Some(format!("{} is volume {found}, not {}", name.as_str(), volume.get())),
            None => {
                Some(format!("{} was not made by zendiloOS (it has no {VOLUME_PROPERTY})", name.as_str()))
            }
        };
        if refusal.is_none() {
            refusal = self.made_ours(name).await.err();
        }
        if let Some(reason) = refusal {
            if let Err(error) = run(&self.zpool, &["export", name.as_str()]).await {
                tracing::error!(pool = name.as_str(), %error, "cannot export a pool imported by mistake");
            }
            return Err(refused(reason));
        }
        Ok(Response::Done)
    }

    /// Gives the datasets of `pool`, just imported, what zendiloOS gives
    /// its own ([`imported_fixes`]), and then puts it in ZFS's cache file,
    /// which ZFS's units import at boot; why not, if not.
    async fn made_ours(&self, pool: &PoolName) -> Result<(), String> {
        let args = [
            "get",
            "-r",
            "-H",
            "-t",
            "filesystem",
            "-o",
            "name,property,value,source",
            IMPORT_CHECKED,
            pool.as_str(),
        ];
        let listing = zendiloos_exec::run(&self.zfs, args, LISTING_LIMITS)
            .await
            .and_then(|done| done.success(&self.zfs))
            .map_err(|error| error.to_string())?;
        let listing = String::from_utf8(listing.stdout).map_err(|_| OperationError::NotUtf8.to_string())?;
        for (dataset, properties) in imported_fixes(pool.as_str(), &listing)? {
            tracing::warn!(
                dataset,
                properties = properties.join(" "),
                "a pool imported: set as zendiloOS sets them"
            );
            let args: Vec<&str> = ["set"]
                .into_iter()
                .chain(properties.iter().map(String::as_str))
                .chain([dataset.as_str()])
                .collect();
            run(&self.zfs, &args).await.map_err(|error| error.to_string())?;
        }
        run(&self.zpool, &["set", "cachefile=", pool.as_str()]).await.map_err(|error| error.to_string())
    }

    /// Makes sure the mounts of an imported pool are in place, as
    /// [`Request::MountVolume`] says: the units written as creating them
    /// writes them, only where they differ, enabled, systemd reloaded once,
    /// then started, the volume's first. Docker, whose data it holds,
    /// starts once its mount is new: its unit written, or not mounted before.
    ///
    /// [`Request::MountVolume`]: zendiloos_agent_proto::Request::MountVolume
    pub(crate) async fn mount_volume(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        shares: &[ShareName],
    ) -> Result<Response, OperationError> {
        use zendiloos_agent_proto::VMS_DATASET;

        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_managed(pool, Some(volume)).await?;
        let listed = output(&self.zfs, &["list", "-H", "-o", "name", "-d", "1", pool.as_str()]).await?;
        let has = |dataset: &str| listed.lines().any(|line| line == format!("{}/{dataset}", pool.as_str()));
        let mut units = vec![(unit_name(volume), volume_unit(pool, volume))];
        let mut missing = Vec::new();
        for share in shares {
            if has(share.as_str()) {
                units.push((share_unit_name(volume, share), share_unit(pool, volume, share)));
            } else {
                missing.push(share.clone());
            }
        }
        if has(HOMES_DATASET) {
            units.push((homes_unit_name(volume), homes_unit(pool, volume)));
        }
        let docker = has(DOCKER_DATASET);
        if docker {
            units.push((docker_unit_name(volume), docker_unit(pool, volume)));
        }
        if has(VMS_DATASET) {
            units.push((crate::vms::vms_unit_name(volume), vms_unit(pool, volume)));
        }
        // The sandboxes' storage is the one zendiloOS set up: a second pool
        // that carries the dataset (imported from another installation)
        // keeps it unmounted, and the plugin's page says so.
        if has(zendiloos_agent_proto::SANDBOXES_DATASET) {
            match crate::sandboxes::storage_elsewhere(&self.paths, volume) {
                None => {
                    units.push((crate::sandboxes::sandboxes_unit_name(volume), sandboxes_unit(pool, volume)))
                }
                Some(storage) => tracing::warn!(
                    pool = pool.as_str(),
                    storage,
                    "the pool carries sandboxes' storage too, which stays unmounted: the sandboxes' storage is elsewhere"
                ),
            }
        }
        let mut written = Vec::new();
        for (unit, content) in &units {
            if crate::durable::replace_if_changed(&self.paths.units.join(unit), content.as_bytes())? {
                written.push(unit.clone());
            }
        }
        let names: Vec<&str> = units.iter().map(|(unit, _)| unit.as_str()).collect();
        run(&self.systemctl, &[&["enable", "--no-reload"][..], &names[..]].concat()).await?;
        let root = format!("/volume{}/{DOCKER_DIRECTORY}", volume.get());
        let docker_here = docker
            && docker_config(&self.paths.docker_config)?.get("data-root").and_then(serde_json::Value::as_str)
                == Some(root.as_str());
        let docker_waits = docker_here && self.docker_waits_for(volume)?;
        let drop_ins = docker_waits | self.libvirt_waits_for_none()?;
        if !written.is_empty() || drop_ins {
            run(&self.systemctl, &["daemon-reload"]).await?;
        } else {
            reload_if_behind(&self.systemctl, &unit_name(volume)).await?;
        }
        // Mounts made anew: their units written, or there but not mounted,
        // as after a boot without the pool.
        let anew = !written.is_empty() || self.any_down(&names).await?;
        let mut failed = Vec::new();
        for unit in &names {
            if let Err(error) = run(&self.systemctl, &["start", unit]).await {
                failed.push(format!("{unit} ({error})"));
            }
        }
        // The folders apps and projects mount from it, pinned again once its
        // mounts are back, before Docker starts their containers.
        if anew && failed.is_empty() {
            let root = self.paths.volumes.join(format!("volume{}", volume.get()));
            for unit in crate::app_shares::units_pinning_on(&self.paths, &root) {
                if let Err(error) = run(&self.systemctl, &["start", &unit]).await {
                    tracing::warn!(unit, %error, "the folders an app or project mounts are not pinned");
                }
            }
        }
        if docker_here
            && (docker_waits || anew)
            && failed.is_empty()
            && self.docker.path().exists()
            && let Err(error) = run(&self.systemctl, &["start", "docker.service"]).await
        {
            tracing::warn!(%error, "Docker does not start on its data mounted again");
        }
        if !failed.is_empty() {
            return Err(OperationError::Failed(format!("cannot mount {}", failed.join(", "))));
        }
        Ok(Response::VolumeMounted { missing, changed: anew })
    }

    /// Whether one of `units` is not active, as `systemctl is-active` says
    /// of each on a line; its non-zero status then is an answer.
    async fn any_down(&self, units: &[&str]) -> Result<bool, OperationError> {
        let args = [&["is-active"][..], units].concat();
        let said = zendiloos_exec::run(&self.systemctl, &args, LIMITS).await?;
        let said = String::from_utf8(said.stdout).map_err(|_| OperationError::NotUtf8)?;
        Ok(said.lines().any(|state| state.trim() != "active"))
    }

    /// Docker's drop-in: it starts only with its data on `volume` mounted.
    /// `true` when the file changed, so systemd needs to read it again.
    fn docker_waits_for(&self, volume: VolumeNumber) -> Result<bool, OperationError> {
        let root = format!("/volume{}/{DOCKER_DIRECTORY}", volume.get());
        self.docker_drop_in(&format!(
            "# Written by zendiloOS: Docker's data is on a pool; without it, Docker waits.\n[Unit]\nRequiresMountsFor={root}\n"
        ))
    }

    /// Writes Docker's drop-in; `true` when it changed.
    fn docker_drop_in(&self, content: &str) -> Result<bool, OperationError> {
        let drop_in = self.paths.units.join("docker.service.d");
        fs::create_dir_all(&drop_in).map_err(|e| OperationError::Write(drop_in.clone(), e))?;
        crate::durable::replace_if_changed(&drop_in.join("zendiloos.conf"), content.as_bytes())
    }

    /// The checks of the module documentation.
    fn check(&self, id: &DiskId) -> Result<Checked, OperationError> {
        match &self.erasable {
            Erasable::Policy(ErasePolicy::None) => {
                return Err(refused("erasing disks is disabled".to_owned()));
            }
            Erasable::Only(allowed) if !allowed.iter().any(|a| a == id.as_str()) => {
                return Err(refused(format!("disk {} is not in the list of erasable disks", id.as_str())));
            }
            _ => {}
        }
        let link = self.paths.by_id.join(id.as_str());
        let target =
            fs::canonicalize(&link).map_err(|_| refused(format!("disk {} is not present", id.as_str())))?;
        let name = target
            .strip_prefix(&self.paths.dev)
            .ok()
            .and_then(|p| p.to_str())
            .and_then(|name| DiskName::parse(name).ok())
            .ok_or_else(|| refused(format!("{} is not a whole disk", id.as_str())))?
            .as_str()
            .to_owned();
        let sys = self.paths.sys_block.join(&name);
        if read(&sys.join("ro"))?.trim() == "1" {
            return Err(refused(format!("disk {name} is read-only")));
        }
        let partitions: Vec<String> = fs::read_dir(&sys)
            .map_err(|e| OperationError::Read(sys.clone(), e))?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().join("partition").exists())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();

        let mut devices = vec![name.clone()];
        devices.extend(partitions.iter().cloned());
        let numbers: HashSet<String> = devices
            .iter()
            .map(|device| {
                read(&self.paths.sys_block.join(device).join("dev")).map(|dev| dev.trim().to_owned())
            })
            .collect::<Result<_, _>>()?;
        for device in &devices {
            let holders = self.paths.sys_block.join(device).join("holders");
            if let Some(holder) = fs::read_dir(&holders).ok().and_then(|mut entries| entries.next()) {
                let holder = holder.map(|h| h.file_name().to_string_lossy().into_owned()).unwrap_or_default();
                return Err(refused(format!("{device} is in use by {holder}")));
            }
        }
        // Field 3 of mountinfo is major:minor of the mounted device.
        for line in read(&self.paths.mountinfo)?.lines() {
            if let Some(number) = line.split_whitespace().nth(2)
                && numbers.contains(number)
            {
                let point = line.split_whitespace().nth(4).unwrap_or("?");
                return Err(refused(format!("disk {name} is mounted at {point}")));
            }
        }
        for line in read(&self.paths.swaps)?.lines().skip(1) {
            let device = line.split_whitespace().next().unwrap_or("");
            let device = fs::canonicalize(device).ok();
            let used = device.as_deref().and_then(Path::file_name).and_then(|n| n.to_str());
            if used.is_some_and(|used| devices.iter().any(|d| d == used)) {
                return Err(refused(format!("disk {name} is used as swap")));
            }
        }
        for device in &devices {
            let path = self.paths.dev.join(device);
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(O_EXCL)
                .open(&path)
                .map_err(|e| refused(format!("{device} cannot be opened exclusively, it is in use: {e}")))?;
        }
        Ok(Checked { id: id.clone(), size_bytes: self.sectors(&name)? * 512, name, partitions })
    }

    fn sectors(&self, kname: &str) -> Result<u64, OperationError> {
        let path = self.paths.sys_block.join(kname).join("size");
        read(&path)?
            .trim()
            .parse()
            .map_err(|_| OperationError::Read(path, std::io::Error::other("not a number")))
    }

    /// Erases `disk` and gives it one ZFS partition of `size_mib`; returns
    /// the partition's by-id path.
    async fn prepare(&self, disk: &Checked, size_mib: u64) -> Result<String, OperationError> {
        for partition in &disk.partitions {
            let path = self.dev(partition);
            let _ = run(&self.zpool, &["labelclear", "-f", &path]).await;
            run(&self.wipefs, &["--all", "--quiet", &path]).await?;
        }
        self.zap(&disk.name).await?;
        let device = self.dev(&disk.name);
        run(
            &self.sgdisk,
            &[
                &format!("--new=1:{}M:+{size_mib}M", START_BYTES / MIB),
                &format!("--typecode=1:{PARTITION_TYPE}"),
                &format!("--change-name=1:{PARTITION_NAME}"),
                &device,
            ],
        )
        .await?;
        run(&self.udevadm, &["settle", "--timeout=30"]).await?;
        let partition = self.paths.by_id.join(format!("{}-part1", disk.id.as_str()));
        for _ in 0..100 {
            if partition.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let partition = partition.to_string_lossy().into_owned();
        // Old data at the same place could look like a pool or filesystem.
        let _ = run(&self.zpool, &["labelclear", "-f", &partition]).await;
        run(&self.wipefs, &["--all", "--quiet", &partition]).await?;
        Ok(partition)
    }

    async fn zap(&self, disk: &str) -> Result<(), OperationError> {
        let device = self.dev(disk);
        run(&self.wipefs, &["--all", "--quiet", &device]).await?;
        run(&self.sgdisk, &["--zap-all", &device]).await
    }

    fn dev(&self, kname: &str) -> String {
        self.paths.dev.join(kname).to_string_lossy().into_owned()
    }

    async fn mount(&self, name: &PoolName, volume: VolumeNumber) -> Result<(), OperationError> {
        self.install_unit(&unit_name(volume), &volume_unit(name, volume)).await
    }

    fn unit_path(&self, volume: VolumeNumber) -> PathBuf {
        self.paths.units.join(unit_name(volume))
    }

    async fn pool_names(&self) -> Result<Vec<String>, OperationError> {
        let output = output(&self.zpool, &["list", "-H", "-o", "name"]).await?;
        Ok(output.lines().map(str::to_owned).collect())
    }

    /// Volume numbers of all pools zendiloos created.
    async fn volumes_in_use(&self) -> Result<Vec<u16>, OperationError> {
        let output =
            output(&self.zfs, &["get", "-H", "-o", "value", "-s", "local", "-d", "0", VOLUME_PROPERTY])
                .await?;
        Ok(output.lines().filter_map(|line| line.trim().parse().ok()).collect())
    }

    async fn require_managed(
        &self,
        pool: &PoolName,
        volume: Option<VolumeNumber>,
    ) -> Result<(), OperationError> {
        let value = output(&self.zfs, &["get", "-H", "-o", "value", VOLUME_PROPERTY, pool.as_str()]).await?;
        let found: Option<u16> = value.trim().parse().ok();
        match (found, volume) {
            (Some(found), Some(expected)) if found == expected.get() => Ok(()),
            (Some(_), None) => Ok(()),
            _ => Err(OperationError::NotManaged(format!("pool {}", pool.as_str()))),
        }
    }

    /// By-id paths of the pool's leaf devices.
    async fn members(&self, pool: &PoolName) -> Result<Vec<String>, OperationError> {
        let output = output(&self.zpool, &["list", "-H", "-P", "-v", pool.as_str()]).await?;
        Ok(output
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|token| token.starts_with('/'))
            .map(str::to_owned)
            .collect())
    }
}

/// `zfs list -H -p -t snapshot -d 1 -o name,creation,used,zendiloos:sandbox,
/// zendiloos:checkpoint` of the share `dataset`: its snapshots that name a
/// sandbox, with a label of ours.
pub(crate) fn checkpoints_listed(text: &str, dataset: &str) -> Vec<SandboxCheckpointFacts> {
    /// What `zfs get` said of one snapshot.
    #[derive(Default)]
    struct Said<'a> {
        created: Option<i64>,
        used: u64,
        sandbox: Option<&'a str>,
        why: Option<&'a str>,
    }
    let prefix = format!("{dataset}@");
    let mut snapshots: Vec<(&str, Said<'_>)> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, property, value, source] = fields[..] else { continue };
        let Some(label) = name.strip_prefix(&prefix) else { continue };
        if snapshots.last().is_none_or(|(last, _)| *last != label) {
            snapshots.push((label, Said::default()));
        }
        let Some((_, said)) = snapshots.last_mut() else { continue };
        // Only values set on the snapshot itself name a sandbox.
        let own = source == "local";
        match property {
            "creation" => said.created = value.trim().parse().ok(),
            "used" => said.used = value.trim().parse().unwrap_or(0),
            CHECKPOINT_SANDBOX_PROPERTY if own => said.sandbox = Some(value.trim()),
            CHECKPOINT_WHY_PROPERTY if own => said.why = Some(value.trim()),
            _ => {}
        }
    }
    snapshots
        .into_iter()
        .filter_map(|(label, said)| {
            Some(SandboxCheckpointFacts {
                label: SnapshotLabel::parse(label).ok()?,
                created: said.created?,
                used_bytes: said.used,
                sandbox: SandboxId::parse(said.sandbox?).ok()?,
                why: said.why.and_then(CheckpointWhy::parse),
            })
        })
        .collect()
}

fn unit_name(volume: VolumeNumber) -> String {
    format!("volume{}.mount", volume.get())
}

/// The mount unit of `/volume<N>/<share>`; systemd escapes `-` in paths.
/// Docker's dataset below a pool: the dot keeps it from ever being a share.
pub(crate) const DOCKER_DATASET: &str = "zendiloos.docker";
/// Where it is mounted on the volume.
pub(crate) const DOCKER_DIRECTORY: &str = "@docker";

/// The apps' datasets below a pool: `<pool>/zendiloos.apps/<app>`.
pub(crate) const APPS_DATASET: &str = "zendiloos.apps";

/// `volume<N>-\x40apps-<app>.mount`; systemd escapes `-` in paths.
pub(crate) fn app_unit_name(volume: VolumeNumber, app: &AppName) -> String {
    format!("volume{}-\\x40apps-{}.mount", volume.get(), app.as_str().replace('-', "\\x2d"))
}

/// The personal folders' dataset below a pool: `<pool>/zendiloos.homes`.
pub(crate) const HOMES_DATASET: &str = "zendiloos.homes";

/// `volume<N>-\x40homes.mount`.
pub(crate) fn homes_unit_name(volume: VolumeNumber) -> String {
    format!("volume{}-\\x40homes.mount", volume.get())
}

/// `volume<N>-\x40docker.mount`.
pub(crate) fn docker_unit_name(volume: VolumeNumber) -> String {
    format!("volume{}-\\x40docker.mount", volume.get())
}

/// `/etc/docker/daemon.json` as an object; empty if it is not there.
fn docker_config(
    path: &std::path::Path,
) -> Result<serde_json::Map<String, serde_json::Value>, OperationError> {
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(serde_json::Value::Object(map)) => Ok(map),
            _ => Err(refused(format!("{} is not a JSON object; fix or remove it first", path.display()))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(error) => Err(OperationError::Read(path.to_owned(), error)),
    }
}

fn write_file(path: &std::path::Path, content: &str) -> Result<(), OperationError> {
    crate::durable::replace(path, content.as_bytes())
}

pub(crate) fn share_unit_name(volume: VolumeNumber, share: &ShareName) -> String {
    format!("volume{}-{}.mount", volume.get(), share.as_str().replace('-', "\\x2d"))
}

/// The mount unit of a pool's root dataset at `/volume<N>`.
fn volume_unit(pool: &PoolName, volume: VolumeNumber) -> String {
    format!(
        "# Created by zendiloOS for the ZFS pool {pool}; removed with the pool.\n\
         [Unit]\n\
         Description=zendiloOS volume {number} (ZFS pool {pool})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         \n\
         [Mount]\n\
         What={pool}\n\
         Where=/volume{number}\n\
         Type=zfs\n\
         Options=nosuid,nodev\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        number = volume.get(),
    )
}

/// The mount unit of a share's dataset at `/volume<N>/<share>`.
fn share_unit(pool: &PoolName, volume: VolumeNumber, share: &ShareName) -> String {
    format!(
        "# Created by zendiloOS for the share {share}; removed with the share.\n\
         [Unit]\n\
         Description=zendiloOS share {share} (ZFS dataset {pool}/{share})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         \n\
         [Mount]\n\
         What={pool}/{share}\n\
         Where=/volume{number}/{share}\n\
         Type=zfs\n\
         Options=nosuid,nodev\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        share = share.as_str(),
        number = volume.get(),
    )
}

/// The mount unit of the personal folders' dataset at `/volume<N>/@homes`.
fn homes_unit(pool: &PoolName, volume: VolumeNumber) -> String {
    format!(
        "# Created by zendiloOS: the personal folders on pool {pool}.\n\
         [Unit]\n\
         Description=zendiloOS personal folders (ZFS dataset {pool}/{HOMES_DATASET})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         \n\
         [Mount]\n\
         What={pool}/{HOMES_DATASET}\n\
         Where=/volume{number}/{HOMES_DIRECTORY}\n\
         Type=zfs\n\
         Options=nosuid,nodev\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        number = volume.get(),
    )
}

/// The mount unit of Docker's dataset at `/volume<N>/@docker`.
fn docker_unit(pool: &PoolName, volume: VolumeNumber) -> String {
    format!(
        "# Created by zendiloOS: Docker's data (images, containers) on pool {pool}.\n\
         [Unit]\n\
         Description=zendiloOS: Docker's data (ZFS dataset {pool}/{DOCKER_DATASET})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         Before=docker.service\n\
         \n\
         [Mount]\n\
         What={pool}/{DOCKER_DATASET}\n\
         Where=/volume{number}/{DOCKER_DIRECTORY}\n\
         Type=zfs\n\
         Options=nosuid,nodev\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        number = volume.get(),
    )
}

/// The mount unit of the sandboxes' dataset at `/volume<N>/@sandboxes`.
fn sandboxes_unit(pool: &PoolName, volume: VolumeNumber) -> String {
    use zendiloos_agent_proto::{SANDBOXES_DATASET, SANDBOXES_DIRECTORY};
    format!(
        "# Created by zendiloOS: the sandboxes' disks and base images on pool {pool}.\n\
         [Unit]\n\
         Description=zendiloOS: the sandboxes' storage (ZFS dataset {pool}/{SANDBOXES_DATASET})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         Before=libvirtd.service\n\
         \n\
         [Mount]\n\
         What={pool}/{SANDBOXES_DATASET}\n\
         Where=/volume{number}/{SANDBOXES_DIRECTORY}\n\
         Type=zfs\n\
         Options=nosuid,nodev,noexec\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        number = volume.get(),
    )
}

/// The mount unit of the virtual machines' dataset at `/volume<N>/@vms`.
fn vms_unit(pool: &PoolName, volume: VolumeNumber) -> String {
    use zendiloos_agent_proto::{VMS_DATASET, VMS_DIRECTORY};
    format!(
        "# Created by zendiloOS: the virtual machines' disks and ISOs on pool {pool}.\n\
         [Unit]\n\
         Description=zendiloOS: the virtual machines' storage (ZFS dataset {pool}/{VMS_DATASET})\n\
         Requires=zfs-import.target\n\
         After=zfs-import.target\n\
         Before=libvirtd.service\n\
         \n\
         [Mount]\n\
         What={pool}/{VMS_DATASET}\n\
         Where=/volume{number}/{VMS_DIRECTORY}\n\
         Type=zfs\n\
         Options=nosuid,nodev\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        pool = pool.as_str(),
        number = volume.get(),
    )
}

/// What must change in a pool just imported, from `zfs get -r -H -t
/// filesystem -o name,property,value,source` of [`IMPORT_CHECKED`]: the
/// `zfs set` arguments of each dataset, in the listing's order. Whoever
/// made the pool chose its properties, and ZFS's units would act on them
/// from the next boot; zendiloOS's datasets have none of that:
///
/// - a mount point only zendiloOS's units mount (`legacy`): not one ZFS
///   mounts by itself, anywhere (`/root/.ssh`), nor `none`, which the units
///   could not mount;
/// - no share ZFS exports (`sharenfs`, `sharesmb` off);
/// - no set-ID programs or device files (`setuid`, `devices` off).
///
/// A value inherited changes with the dataset it comes from. A listing
/// without the pool's root dataset, or with another pool's, is refused.
pub(crate) fn imported_fixes(pool: &str, listing: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut fixes: Vec<(String, Vec<String>)> = Vec::new();
    let mut root = false;
    for line in listing.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [dataset, property, value, source] = fields[..] else {
            return Err(format!("zfs lists the properties of {pool} unlike itself: {line:?}"));
        };
        if dataset != pool && !dataset.starts_with(&format!("{pool}/")) {
            return Err(format!("zfs lists the properties of {dataset} among {pool}'s"));
        }
        root |= dataset == pool;
        let wanted = match property {
            "mountpoint" if value == "legacy" => continue,
            "mountpoint" => "legacy",
            "sharenfs" | "sharesmb" | "setuid" | "devices" if value == "off" => continue,
            "sharenfs" | "sharesmb" | "setuid" | "devices" => "off",
            _ => continue,
        };
        if source.starts_with("inherited") {
            continue;
        }
        let setting = format!("{property}={wanted}");
        match fixes.last_mut() {
            Some((last, settings)) if last == dataset => settings.push(setting),
            _ => fixes.push((dataset.to_owned(), vec![setting])),
        }
    }
    if !root {
        return Err(format!("zfs lists no properties of {pool}"));
    }
    Ok(fixes)
}

/// `(name, id)` of each pool `zpool import` lists, in its order.
fn listed_pools(listing: &str) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    let mut name: Option<&str> = None;
    for line in listing.lines().map(str::trim) {
        if let Some(pool) = line.strip_prefix("pool:") {
            name = Some(pool.trim());
        } else if let Some(id) = line.strip_prefix("id:")
            && let (Some(pool), Ok(id)) = (name.take(), id.trim().parse())
        {
            found.push((pool.to_owned(), id));
        }
    }
    found
}

pub(crate) async fn run<S: AsRef<str>>(program: &Program, args: &[S]) -> Result<(), OperationError> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    zendiloos_exec::run(program, &args, LIMITS).await?.success(program)?;
    Ok(())
}

/// `systemctl enable` or `disable` without Debian's SysV hooks. For a unit
/// that also has an init script (smbd, ssh) systemctl runs update-rc.d,
/// which reloads systemd twice whatever `--no-reload` says; the script's
/// rc.d links count for nothing beside the native unit.
pub(crate) async fn link_units(systemctl: &Program, args: &[&str]) -> Result<(), OperationError> {
    let surroundings = zendiloos_exec::Surroundings {
        variables: vec![("SYSTEMCTL_SKIP_SYSV".to_owned(), "1".to_owned())],
        directory: None,
    };
    zendiloos_exec::run_with(systemctl, args, None, &surroundings, LIMITS).await?.success(systemctl)?;
    Ok(())
}

/// Reloads systemd if what it holds of `unit` is behind the disk. Since
/// systemd 257 that is so for every unit once any link changed without a
/// reload, and `systemctl status` then warns that the unit changed on
/// disk. Links go with `--no-reload`, so that one that stays as it was
/// reloads nothing; this reloads once after one that changed.
pub(crate) async fn reload_if_behind(systemctl: &Program, unit: &str) -> Result<(), OperationError> {
    let behind = output(systemctl, &["show", "--property=NeedDaemonReload", "--value", unit]).await?;
    if behind.trim() == "yes" {
        run(systemctl, &["daemon-reload"]).await?;
    }
    Ok(())
}

async fn output(program: &Program, args: &[&str]) -> Result<String, OperationError> {
    let output = zendiloos_exec::run(program, args, LIMITS).await?.success(program)?;
    String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoint_is_a_snapshot_that_names_a_sandbox_itself() {
        let listed = "tank/projects@zdl-2026-12-07_10.00.00\tcreation\t1796637600\t-\n\
             tank/projects@zdl-2026-12-07_10.00.00\tused\t4096\t-\n\
             tank/projects@zdl-2026-12-07_10.00.00\tzendiloos:sandbox\t0a1b2c3d4e5f\tlocal\n\
             tank/projects@zdl-2026-12-07_10.00.00\tzendiloos:checkpoint\tstart\tlocal\n\
             tank/projects@zdl-2026-12-07_11.00.00\tcreation\t1796641200\t-\n\
             tank/projects@zdl-2026-12-07_11.00.00\tused\t0\t-\n\
             tank/projects@zdl-2026-12-07_11.00.00\tzendiloos:sandbox\t0a1b2c3d4e6f\tinherited from tank/projects\n\
             tank/projects@zdl-2026-12-07_11.00.00\tzendiloos:checkpoint\thand\tinherited from tank/projects\n\
             tank/projects@zdl-2026-12-07_12.00.00\tcreation\t1796644800\t-\n\
             tank/projects@zdl-2026-12-07_12.00.00\tused\t8192\t-\n\
             tank/projects@zdl-2026-12-07_12.00.00\tzendiloos:sandbox\t-\t-\n\
             tank/projects@zdl-2026-12-07_12.00.00\tzendiloos:checkpoint\t-\t-\n\
             tank/projects@zdl-2026-12-07_13.00.00\tcreation\t1796648400\t-\n\
             tank/projects@zdl-2026-12-07_13.00.00\tused\t0\t-\n\
             tank/projects@zdl-2026-12-07_13.00.00\tzendiloos:sandbox\t0a1b2c3d4e5f\tlocal\n\
             tank/projects@zdl-2026-12-07_13.00.00\tzendiloos:checkpoint\t-\t-\n\
             tank/other@zdl-2026-12-07_10.00.00\tzendiloos:sandbox\t0a1b2c3d4e5f\tlocal\n";
        let found = checkpoints_listed(listed, "tank/projects");
        let seen: Vec<(&str, i64, u64, &str, Option<CheckpointWhy>)> = found
            .iter()
            .map(|f| (f.label.as_str(), f.created, f.used_bytes, f.sandbox.as_str(), f.why))
            .collect();
        assert_eq!(
            seen,
            [
                ("zdl-2026-12-07_10.00.00", 1_796_637_600, 4096, "0a1b2c3d4e5f", Some(CheckpointWhy::Start)),
                // Named on the snapshot without a reason: still its own.
                ("zdl-2026-12-07_13.00.00", 1_796_648_400, 0, "0a1b2c3d4e5f", None),
            ]
        );
    }
}
