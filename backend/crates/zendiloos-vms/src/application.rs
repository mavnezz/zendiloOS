//! Use cases: the plugin installed and its storage set up in one or more
//! locations, VMs made (in a job), run, changed and removed, the image
//! library filled from shares and browsers, the VMs' load watched, and
//! their consoles opened. All for administrators (`vms.manage`); the
//! caller checks that.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use zendiloos_jobs::{Job, JobError, Jobs, Progress};
use zendiloos_kernel::{Actor, AuditEntry, AuditLog, Clock, Outcome, PortError, RequestContext, ToldOnce};
use zendiloos_notify::Notifier;

use crate::domain::{
    BackupFile, BackupPlace, BootDevice, Consistency, Disk, DomainMissing, Drive, Firmware, Frequency,
    HostDevices, HostLimits, Invalid, IsoChoice, Location, NewVmBackup, Nic, PowerState, SnapshotSchedule,
    UsbDevice, Vm, VmAction, VmBackup, VmCounters, VmImage, VmSettings, VmSnapshot, check_name, is_vm_id,
    is_vm_uuid,
};
use zendiloos_kernel::Timestamp;

mod backups;
mod images;
mod locations;
mod snapshots;
mod stats;

pub use backups::VmBackupView;
pub use images::{ImageUpload, UploadTicket, VmImageView};
pub use locations::{DatasetUsage, LocationView, VmOnLocation, ZvolUsage};
pub use snapshots::{SNAPSHOTS_EVERY, VmSnapshots};
pub use stats::{STATS_EVERY, VmStatsSubscription};

/// The VMs as zendiloOS keeps them.
#[async_trait]
pub trait VmRepository: Send + Sync {
    /// Oldest first.
    async fn list(&self) -> Result<Vec<Vm>, PortError>;
    async fn find(&self, id: &str) -> Result<Option<Vm>, PortError>;
    /// `false`: its name or id is taken.
    async fn create(&self, vm: &Vm) -> Result<bool, PortError>;
    async fn set_ready(&self, id: &str) -> Result<(), PortError>;
    async fn set_autostart(&self, id: &str, autostart: bool) -> Result<bool, PortError>;
    /// Replaces its settings, devices and all. `false`: its name is taken.
    async fn update(&self, vm: &Vm) -> Result<bool, PortError>;
    async fn delete(&self, id: &str) -> Result<bool, PortError>;
    /// The UUID libvirt has for its domain.
    async fn set_uuid(&self, id: &str, uuid: &str) -> Result<(), PortError>;
    /// When its domain was defined again from its settings; none, the note
    /// of it gone.
    async fn set_defined_again(&self, id: &str, at: Option<Timestamp>) -> Result<(), PortError>;
}

/// The image library as zendiloOS keeps it.
#[async_trait]
pub trait VmImageRepository: Send + Sync {
    /// Oldest first.
    async fn list(&self) -> Result<Vec<VmImage>, PortError>;
    async fn find(&self, id: &str) -> Result<Option<VmImage>, PortError>;
    /// `false`: its name or id is taken.
    async fn create(&self, image: &VmImage) -> Result<bool, PortError>;
    /// In the library, of `bytes`.
    async fn set_ready(&self, id: &str, bytes: u64) -> Result<(), PortError>;
    async fn set_bytes(&self, id: &str, bytes: u64) -> Result<(), PortError>;
    /// `false`: another image has that name.
    async fn rename(&self, id: &str, name: &str) -> Result<bool, PortError>;
    async fn delete(&self, id: &str) -> Result<bool, PortError>;
}

/// How often each VM is snapshotted, and how many snapshots each schedule
/// keeps.
#[async_trait]
pub trait VmScheduleRepository: Send + Sync {
    /// Ordered by frequency.
    async fn list(&self, vm: &str) -> Result<Vec<SnapshotSchedule>, PortError>;
    /// Every VM's that has any.
    async fn all(&self) -> Result<BTreeMap<String, Vec<SnapshotSchedule>>, PortError>;
    async fn set(&self, vm: &str, schedules: &[SnapshotSchedule]) -> Result<(), PortError>;
}

/// The VMs' backups as zendiloOS records them; a backup stays recorded when
/// its VM goes.
#[async_trait]
pub trait VmBackupRepository: Send + Sync {
    /// Newest first.
    async fn list(&self) -> Result<Vec<VmBackup>, PortError>;
    async fn find(&self, id: i64) -> Result<Option<VmBackup>, PortError>;
    /// Its id.
    async fn create(&self, backup: &NewVmBackup) -> Result<i64, PortError>;
    async fn delete(&self, id: i64) -> Result<bool, PortError>;
}

/// A share backups go to, found by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupShare {
    pub name: String,
    pub volume: u16,
}

/// The shares VMs' backups go to.
#[async_trait]
pub trait BackupShares: Send + Sync {
    /// `None` if there is no such share.
    async fn locate(&self, share_id: i64) -> Result<Option<BackupShare>, PortError>;
}

/// What a backup wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupWritten {
    /// Its folder beneath the share's or drive's root.
    pub folder: String,
    pub files: Vec<BackupFile>,
    pub consistency: Consistency,
}

/// The locations of the VMs' storage, in the order they were added: the
/// first holds the image library.
#[async_trait]
pub trait VmLocationRepository: Send + Sync {
    /// The first first.
    async fn list(&self) -> Result<Vec<Location>, PortError>;
    /// Last; one there already stays where it is.
    async fn add(&self, location: &Location) -> Result<(), PortError>;
    async fn remove(&self, pool: &str) -> Result<bool, PortError>;
}

/// A pool zendiloOS made, where a location can go: its health and space as
/// files see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmPool {
    pub location: Location,
    /// ZFS's word: `online`, `degraded`, `faulted`, …
    pub health: String,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

/// What the machine offers VMs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostFacts {
    /// Debian's name of the machine's architecture: `amd64`, `arm64`.
    pub architecture: String,
    /// `/dev/kvm` is there.
    pub kvm: bool,
    /// `vmx` (Intel VT-x) or `svm` (AMD-V).
    pub cpu_virtualization: Option<String>,
    pub iommu: bool,
    /// libvirt and QEMU are installed.
    pub installed: bool,
    /// swtpm is installed, for VMs with a TPM; also in `limits`.
    pub swtpm: bool,
    /// OVMF with Microsoft's keys is there, for Secure Boot; also in
    /// `limits`.
    pub secure_boot: bool,
    /// virt-firmware is there too: a VM with Secure Boot made now gets
    /// Microsoft's certificates of 2023 as well as 2011's, for boot loaders
    /// signed only with the newer ones.
    pub secure_boot_2023: bool,
    pub limits: HostLimits,
    /// The locations of the VMs' storage the host has, by volume.
    pub locations: Vec<Location>,
}

/// The architectures zendiloOS runs VMs on. The domains it writes are a PC's
/// (`q35`, OVMF, `x86_64`); an arm64 NAS would need QEMU's `virt` machine and
/// AAVMF, which it does not offer yet.
pub const VM_ARCHITECTURES: [&str; 1] = ["amd64"];

impl HostFacts {
    /// Installed before VMs had a TPM, or before Secure Boot had
    /// Microsoft's certificates of 2023: installing again brings what is
    /// missing.
    pub fn lacks_packages(&self) -> bool {
        !self.swtpm || !self.secure_boot_2023
    }

    /// zendiloOS offers VMs on the machine's architecture.
    pub fn architecture_supported(&self) -> bool {
        VM_ARCHITECTURES.contains(&self.architecture.as_str())
    }
}

/// An ISO the administrator may read, where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoSource {
    pub share: String,
    pub volume: u16,
    /// In the share.
    pub path: String,
}

/// A VM's console, connected: what its VNC server sends comes on `output`,
/// which closes when the console does; what goes to `input` reaches it.
/// Dropping `input` closes the connection.
#[derive(Debug)]
pub struct ConsoleSession {
    pub output: tokio::sync::mpsc::Receiver<Vec<u8>>,
    pub input: tokio::sync::mpsc::Sender<Vec<u8>>,
}

/// What the host found of a VM's domain asked to be defined again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainAgain {
    /// libvirt knows it already, by this UUID.
    There { uuid: Option<String> },
    /// Defined now from its settings, with this UUID.
    Defined { uuid: Option<String> },
    /// Not defined: the disks in these slots have no zvol.
    DisksMissing { slots: Vec<u8> },
}

/// Where the steps of a long piece of work go.
pub trait Steps: Send + Sync {
    fn step(&self, step: &str, percent: Option<u8>);
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The host would not, in its words.
    #[error("{0}")]
    Refused(String),
    /// It tried and failed, in its words.
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// libvirt, QEMU, the VMs' storage and the image library on the host,
/// through the system agent.
#[async_trait]
pub trait VmHost: Send + Sync {
    async fn facts(&self, context: &RequestContext) -> Result<HostFacts, PortError>;
    /// The pools zendiloOS made, where a location can go.
    async fn pools(&self, context: &RequestContext) -> Result<Vec<VmPool>, PortError>;
    /// Installs libvirt and QEMU from Debian, waiting until apt is done.
    async fn install(&self, context: &RequestContext) -> Result<(), HostError>;
    /// Puts a location of the VMs' storage on the pool; libvirt follows it.
    async fn add_location(&self, place: &Location, context: &RequestContext) -> Result<(), HostError>;
    /// Removes an empty location: its dataset destroyed.
    async fn remove_location(&self, place: &Location, context: &RequestContext) -> Result<(), HostError>;
    /// What each location's dataset and its zvols hold.
    async fn storage_usage(&self, context: &RequestContext) -> Result<Vec<DatasetUsage>, PortError>;
    /// Copies the ISO into the library as `image`; the bytes copied.
    async fn copy_image(
        &self,
        image: &str,
        place: &Location,
        iso: &IsoSource,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<u64, HostError>;
    /// The library's files: their size by image.
    async fn image_files(
        &self,
        place: &Location,
        context: &RequestContext,
    ) -> Result<BTreeMap<String, u64>, PortError>;
    /// Removes an image's file; one that is gone is no failure.
    async fn delete_image(&self, image: &str, volume: u16, context: &RequestContext)
    -> Result<(), HostError>;
    /// Where an upload of `bytes` as `image` is written: closed once all is
    /// written, then [`VmHost::finish_upload`] says what came of it.
    async fn open_upload(
        &self,
        image: &str,
        volume: u16,
        bytes: u64,
        context: &RequestContext,
    ) -> Result<tokio::fs::File, HostError>;
    /// The bytes an upload stored, once its writer is closed.
    async fn finish_upload(&self, image: &str, context: &RequestContext) -> Result<u64, HostError>;
    /// Makes a new VM's disks and defines it; the images in its drives are
    /// in the library on `library`'s volume.
    async fn define(&self, vm: &Vm, library: u16, context: &RequestContext) -> Result<(), HostError>;
    /// Defines a VM's domain again from its settings and UUID where libvirt
    /// does not know it, only if its disks' zvols are there.
    async fn define_again(
        &self,
        vm: &Vm,
        library: u16,
        context: &RequestContext,
    ) -> Result<DomainAgain, HostError>;
    /// Changes a VM that is off: disks made or grown, the domain defined
    /// anew, the disks in `removed` destroyed.
    async fn update(
        &self,
        vm: &Vm,
        library: u16,
        removed: &[u8],
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Puts the image the VM's drive `drive` has into it, or ejects it:
    /// at once while it runs.
    async fn change_media(
        &self,
        vm: &Vm,
        library: u16,
        drive: u8,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    async fn set_autostart(
        &self,
        id: &str,
        autostart: bool,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    async fn control(&self, id: &str, action: VmAction, context: &RequestContext) -> Result<(), HostError>;
    /// Removes the VM and its disks; what is gone already is no failure.
    async fn remove(&self, vm: &Vm, context: &RequestContext) -> Result<(), HostError>;
    /// What libvirt says each VM zendiloOS made does, by id.
    async fn states(&self, context: &RequestContext) -> Result<BTreeMap<String, PowerState>, PortError>;
    /// What libvirt counts of each running VM zendiloOS made, by id: one
    /// look for all.
    async fn counters(&self, context: &RequestContext) -> Result<BTreeMap<String, VmCounters>, PortError>;
    /// The VMs, by id, that start with the machine but stayed off after the
    /// host tried for some minutes; each said once.
    async fn take_start_failures(&self, context: &RequestContext) -> Result<Vec<String>, PortError>;
    async fn open_console(&self, id: &str, context: &RequestContext) -> Result<ConsoleSession, HostError>;
    /// The host's USB and PCI devices, and the IOMMU.
    async fn host_devices(&self, context: &RequestContext) -> Result<HostDevices, PortError>;
    /// Gives the VM the USB devices its settings name: defined anew, and
    /// while it runs `attach` plugged in and `detach` pulled out at once.
    async fn change_usb(
        &self,
        vm: &Vm,
        library: u16,
        attach: &[UsbDevice],
        detach: &[UsbDevice],
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Snapshots every disk of the VM as `label`; how consistent it is.
    async fn snapshot(
        &self,
        id: &str,
        label: &str,
        schedules: &[Frequency],
        name: Option<&str>,
        context: &RequestContext,
    ) -> Result<Consistency, HostError>;
    /// The snapshots of every VM zendiloOS made, its disks' together.
    async fn snapshots(&self, context: &RequestContext) -> Result<Vec<VmSnapshot>, PortError>;
    async fn destroy_snapshot(
        &self,
        id: &str,
        label: &str,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Returns a shut off VM's disks to `label`; with `newer`, the
    /// snapshots after it go.
    async fn rollback_snapshot(
        &self,
        id: &str,
        label: &str,
        newer: bool,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Backs the VM up into `<folder>/<id>/<stem>` of `place`, from a
    /// snapshot `label` taken for it. Dropping the future stops the work.
    #[allow(clippy::too_many_arguments)]
    async fn back_up(
        &self,
        vm: &Vm,
        place: &BackupPlace,
        folder: &str,
        stem: &str,
        label: &str,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<BackupWritten, HostError>;
    /// Restores `backup` into `vm`: a new VM defined first, or (`over`) the
    /// one it came from, shut off, returned to a snapshot `label` should
    /// it fail; the disks in `remove` go. Dropping the future stops it.
    #[allow(clippy::too_many_arguments)]
    async fn restore(
        &self,
        vm: &Vm,
        library: u16,
        backup: &VmBackup,
        over: bool,
        remove: &[u8],
        label: &str,
        steps: &dyn Steps,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Stops what still works on the VM's backup or restore; whether
    /// anything did.
    async fn end_work(&self, id: &str, context: &RequestContext) -> Result<bool, HostError>;
    /// Removes a backup's files.
    async fn remove_backup(&self, backup: &VmBackup, context: &RequestContext) -> Result<(), HostError>;
}

#[derive(Debug, thiserror::Error)]
pub enum IsoError {
    /// No share of that id, or the administrator may not read the file.
    #[error("the ISO cannot be read")]
    Denied,
    #[error("there is no such ISO")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// Files in shares, as the signed-in administrator may read them.
#[async_trait]
pub trait IsoFiles: Send + Sync {
    async fn locate(
        &self,
        actor: &Actor,
        iso: &IsoChoice,
        context: &RequestContext,
    ) -> Result<IsoSource, IsoError>;
}

/// New ids for VMs and images: twelve lowercase hexadecimal digits, at
/// random; MAC addresses for their network cards; UUIDs for their domains.
pub trait VmIds: Send + Sync {
    fn new_id(&self) -> String;
    /// `52:54:00:xx:xx:xx`, QEMU's prefix, the rest at random.
    fn new_mac(&self) -> String;
    /// A random UUID (version 4), as libvirt writes one.
    fn new_uuid(&self) -> String;
}

pub struct VmsPorts {
    pub repository: Arc<dyn VmRepository>,
    pub images: Arc<dyn VmImageRepository>,
    pub locations: Arc<dyn VmLocationRepository>,
    pub schedules: Arc<dyn VmScheduleRepository>,
    pub backups: Arc<dyn VmBackupRepository>,
    pub shares: Arc<dyn BackupShares>,
    pub host: Arc<dyn VmHost>,
    pub isos: Arc<dyn IsoFiles>,
    pub ids: Arc<dyn VmIds>,
    pub jobs: Jobs,
    pub notifier: Notifier,
    pub audit: Arc<dyn AuditLog>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, thiserror::Error)]
pub enum VmsError {
    #[error("not found")]
    NotFound,
    #[error(transparent)]
    Invalid(#[from] Invalid),
    /// The machine's architecture is not one VMs are offered on
    /// ([`VM_ARCHITECTURES`]).
    #[error("virtual machines are not offered on {0} yet, only on amd64")]
    Architecture(String),
    /// No `/dev/kvm`: the CPU cannot virtualise, or it is off in the firmware.
    #[error("this machine cannot run virtual machines: there is no /dev/kvm")]
    NoKvm,
    #[error("libvirt and QEMU are not installed")]
    NotInstalled,
    #[error("libvirt and QEMU are installed already")]
    Installed,
    #[error("the virtual machines' storage is not set up")]
    NotSetUp,
    #[error("there is no such pool")]
    PoolNotFound,
    /// What is on a location that would go: VMs by name, the library.
    #[error("the location holds {}", .0.join(", "))]
    LocationInUse(Vec<String>),
    #[error("another virtual machine or image has that name")]
    NameTaken,
    #[error("the virtual machine is still being created")]
    Creating,
    #[error("the name typed is not the virtual machine's")]
    ConfirmMismatch,
    #[error("the ISO cannot be read")]
    IsoDenied,
    #[error("the virtual machine is not running")]
    NotRunning,
    /// Its hardware changes only while it is off.
    #[error("the virtual machine is not shut off: shut it down before its hardware changes")]
    Running,
    /// The image is in the drives of these VMs.
    #[error("the image is in use by {}", .0.join(", "))]
    ImageInUse(Vec<String>),
    /// A rollback would destroy these snapshots, taken after it.
    #[error("snapshots after it go with it: {}", .0.join(", "))]
    NewerSnapshots(Vec<String>),
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    HostFailed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<HostError> for VmsError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Refused(reason) => Self::Refused(reason),
            HostError::Failed(reason) => Self::HostFailed(reason),
            HostError::Port(error) => Self::Port(error),
        }
    }
}

impl From<IsoError> for VmsError {
    fn from(error: IsoError) -> Self {
        match error {
            IsoError::Denied => Self::IsoDenied,
            IsoError::NotFound => Self::NotFound,
            IsoError::Invalid(reason) => Self::Invalid(Invalid(reason)),
            IsoError::Port(error) => Self::Port(error),
        }
    }
}

fn job_error(error: HostError) -> JobError {
    match error {
        HostError::Refused(reason) => JobError::new("refused", Some(reason)),
        HostError::Failed(reason) => JobError::new("agent_failed", Some(reason)),
        HostError::Port(error) => JobError::new("agent_failed", Some(error.to_string())),
    }
}

fn outcome<T, E>(done: &Result<T, E>) -> Outcome {
    if done.is_ok() { Outcome::Success } else { Outcome::Failure }
}

/// Consoles open at once per account.
pub const CONSOLES_PER_ACCOUNT: usize = 4;

/// The plugin as its page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmPlugin {
    pub facts: HostFacts,
    /// The locations of the VMs' storage, the first (the library's) first.
    pub locations: Vec<Location>,
    /// Where a location can go.
    pub pools: Vec<VmPool>,
    /// The VMs recorded here: those of a restored configuration wait for
    /// the plugin and their storage.
    pub recorded: usize,
}

/// What [`Vms::define_missing`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DefinedAgain {
    /// The VMs whose domains were defined again, by name.
    pub defined: Vec<String>,
    /// Those still without one.
    pub missing: usize,
}

impl VmPlugin {
    /// The location of the library, once set up.
    pub fn library(&self) -> Option<&Location> {
        self.locations.first()
    }
}

/// A VM and what it does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmView {
    pub vm: Vm,
    pub state: PowerState,
    /// Why libvirt has no domain for it, as the last look found.
    pub missing: Option<DomainMissing>,
}

/// What an administrator asks for: the settings of a VM to make. Its
/// cards' MAC addresses are given here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVm {
    pub settings: VmSettings,
}

/// What an administrator changes of a VM: all but what it runs. A card in
/// a slot it had keeps its MAC address, a new one gets one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmChange {
    pub name: String,
    pub cpus: u16,
    pub memory_mib: u32,
    pub firmware: Firmware,
    pub disks: Vec<Disk>,
    pub nics: Vec<Nic>,
    pub drives: Vec<Drive>,
    pub boot: Vec<BootDevice>,
    pub autostart: bool,
    pub usb: Vec<UsbDevice>,
    pub pci: Vec<String>,
    pub tpm: bool,
    pub secure_boot: bool,
}

/// The consoles each account has open.
#[derive(Debug, Default)]
struct OpenConsoles(Mutex<BTreeMap<i64, usize>>);

/// A place among an account's consoles, given back when dropped.
#[derive(Debug)]
struct Seat {
    open: Arc<OpenConsoles>,
    account: i64,
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut open = self.open.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = open.get_mut(&self.account) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                open.remove(&self.account);
            }
        }
    }
}

/// A VM's console, open for one account.
#[derive(Debug)]
pub struct Console {
    pub session: ConsoleSession,
    /// The VM's name, for the window.
    pub name: String,
    _seat: Seat,
}

/// The steps of a job's work, on their way to the job.
struct JobSteps(tokio::sync::mpsc::UnboundedSender<(String, Option<u8>)>);

impl Steps for JobSteps {
    fn step(&self, step: &str, percent: Option<u8>) {
        let _ = self.0.send((step.to_owned(), percent));
    }
}

/// A VM being made, deleted, changed, backed up or restored: no second
/// such work on it meanwhile, and no start.
struct Busy {
    busy: Arc<Mutex<BTreeMap<String, &'static str>>>,
    id: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
    }
}

/// The backups and restores under way, by VM.
type Work = Arc<Mutex<BTreeMap<String, Working>>>;

/// A VM's backup or restore under way: what cancels it, and where it
/// writes or reads.
struct Working {
    cancel: Arc<tokio::sync::Notify>,
    /// The VM's name, and whether it is backed up or restored.
    name: String,
    what: &'static str,
    place: BackupPlace,
}

#[derive(Clone)]
pub struct Vms {
    ports: Arc<VmsPorts>,
    consoles: Arc<OpenConsoles>,
    /// VMs being made, deleted, changed, backed up or restored, and which.
    busy: Arc<Mutex<BTreeMap<String, &'static str>>>,
    /// Backups and restores under way.
    work: Work,
    /// The library and the drives that hold its images change one at a
    /// time: an image is never deleted while a VM is given it.
    library: Arc<tokio::sync::Mutex<()>>,
    stats: Arc<stats::Hub>,
    /// The VMs libvirt had no domain for at the last look, and why.
    missing: Arc<Mutex<BTreeMap<String, DomainMissing>>>,
    /// Scheduled snapshots that fail, by VM, and the list of all.
    snapshot_failures: Arc<ToldOnce>,
}

impl Vms {
    pub fn new(ports: VmsPorts) -> Self {
        Self {
            ports: Arc::new(ports),
            consoles: Arc::default(),
            busy: Arc::default(),
            work: Arc::default(),
            library: Arc::default(),
            stats: Arc::default(),
            missing: Arc::default(),
            snapshot_failures: Arc::default(),
        }
    }

    async fn audit(
        &self,
        action: &'static str,
        outcome: Outcome,
        target: &str,
        actor: &Actor,
        context: &RequestContext,
    ) {
        let entry = AuditEntry::new(self.ports.clock.now(), action, outcome, context)
            .by(actor)
            .target(target.to_owned());
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, action, "vms: cannot write the audit log");
        }
    }

    /// A new id no VM and no image has.
    async fn new_id(&self) -> Result<String, VmsError> {
        let id = self.ports.ids.new_id();
        let taken =
            self.ports.repository.find(&id).await?.is_some() || self.ports.images.find(&id).await?.is_some();
        if !is_vm_id(&id) || taken {
            return Err(VmsError::Port(PortError::new(
                "virtual machine ids",
                format!("{id:?} is no new id"),
            )));
        }
        Ok(id)
    }

    /// Refused while the VM is backed up, restored, rolled back, changed,
    /// made or deleted: a start would have QEMU open disks that work is on.
    /// A snapshot on schedule is short, and the host lets the start wait
    /// for it.
    fn not_working(&self, id: &str) -> Result<(), VmsError> {
        match self.busy.lock().unwrap_or_else(PoisonError::into_inner).get(id) {
            Some(doing) if *doing != "snapshotted" => {
                Err(VmsError::Refused(format!("the virtual machine is being {doing}")))
            }
            _ => Ok(()),
        }
    }

    fn take_busy(&self, id: &str, what: &'static str) -> Result<Busy, VmsError> {
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(doing) = busy.get(id) {
            return Err(VmsError::Refused(format!("the virtual machine is being {doing}")));
        }
        busy.insert(id.to_owned(), what);
        Ok(Busy { busy: Arc::clone(&self.busy), id: id.to_owned() })
    }

    // The plugin.

    pub async fn plugin(&self, context: &RequestContext) -> Result<VmPlugin, VmsError> {
        let facts = self.ports.host.facts(context).await?;
        let locations = self.ordered_locations(&facts).await?;
        let pools = self.ports.host.pools(context).await?;
        let recorded = self.ports.repository.list().await?.len();
        Ok(VmPlugin { facts, locations, pools, recorded })
    }

    /// The locations in the order they were added, those the host has; one
    /// the host has and the records not (set up before they kept them, or
    /// by an earlier zendiloOS) is taken in, after those known. Of several
    /// taken in at once, the one the library's images are on goes first:
    /// with none known, it is the library's.
    async fn ordered_locations(&self, facts: &HostFacts) -> Result<Vec<Location>, VmsError> {
        let mut known = self.ports.locations.list().await?;
        let mut unknown: Vec<&Location> = facts
            .locations
            .iter()
            .filter(|location| !known.iter().any(|other| other.pool == location.pool))
            .collect();
        if !unknown.is_empty() {
            let images: BTreeSet<u16> =
                self.ports.images.list().await?.into_iter().map(|image| image.volume).collect();
            unknown.sort_by_key(|location| (!images.contains(&location.volume), location.volume));
            for location in unknown {
                self.ports.locations.add(location).await?;
                known.push(location.clone());
            }
        }
        Ok(known.into_iter().filter(|location| facts.locations.contains(location)).collect())
    }

    /// Installs libvirt and QEMU from Debian, in a job; refused on an
    /// architecture VMs are not offered on, and on a machine without KVM,
    /// which could install them but never run a VM.
    pub async fn install(&self, actor: &Actor, context: &RequestContext) -> Result<Job, VmsError> {
        let facts = self.ports.host.facts(context).await?;
        if !facts.architecture_supported() {
            return Err(VmsError::Architecture(facts.architecture));
        }
        if !facts.kvm {
            return Err(VmsError::NoKvm);
        }
        // Installed before VMs had a TPM, or before virt-firmware was
        // among the packages: the run brings what is missing along.
        if facts.installed && !facts.lacks_packages() {
            return Err(VmsError::Installed);
        }
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("vms.install", Some("libvirt".into()), Some(actor), move |progress| async move {
                progress.step("packages", Some(0.05)).await;
                let done = this.ports.host.install(&context).await;
                this.audit("vms.install", outcome(&done), "libvirt", &who, &context).await;
                // VMs of a restored configuration waited for it.
                if done.is_ok()
                    && let Err(error) = this.define_missing(&context).await
                {
                    tracing::warn!(%error, "vms: the VMs without a domain were not looked at");
                }
                done.map_err(job_error)
            })
            .await?;
        Ok(job)
    }

    /// Puts the VMs' storage on a pool zendiloOS made: its first location,
    /// which holds the image library, or one more.
    pub async fn set_up(
        &self,
        pool: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<VmPlugin, VmsError> {
        self.place_location(pool, "vms.storage", actor, context).await
    }

    /// The VMs' storage, which VMs and images need: the facts with the
    /// locations there are in their order, and the library's location.
    async fn storage(&self, context: &RequestContext) -> Result<(HostFacts, Location), VmsError> {
        let mut facts = self.ports.host.facts(context).await?;
        if !facts.installed {
            return Err(VmsError::NotInstalled);
        }
        let locations = self.ordered_locations(&facts).await?;
        let library = locations.first().cloned().ok_or(VmsError::NotSetUp)?;
        facts.limits.locations = locations;
        facts.limits.swtpm = facts.swtpm;
        facts.limits.secure_boot = facts.secure_boot;
        Ok((facts, library))
    }

    // The VMs.

    pub async fn list(&self, context: &RequestContext) -> Result<Vec<VmView>, VmsError> {
        let vms = self.ports.repository.list().await?;
        let states = self.states(&vms, context).await;
        Ok(vms.into_iter().map(|vm| self.view(vm, &states)).collect())
    }

    pub async fn get(&self, id: &str, context: &RequestContext) -> Result<VmView, VmsError> {
        let vm = self.find(id).await?;
        let states = self.states(std::slice::from_ref(&vm), context).await;
        Ok(self.view(vm, &states))
    }

    /// The VM with its state and, while libvirt knows no domain of it, why.
    fn view(&self, vm: Vm, states: &BTreeMap<String, PowerState>) -> VmView {
        let state = Self::state_of(&vm, states);
        let known = states.contains_key(&vm.id);
        let missing = if known {
            None
        } else {
            self.missing.lock().unwrap_or_else(PoisonError::into_inner).get(&vm.id).cloned()
        };
        VmView { vm, state, missing }
    }

    /// Defines the domains libvirt lacks again from the records: after a
    /// restore onto a system disk installed afresh, or a domain removed by
    /// hand (docs/architecture.md, 4.15). At zendiloosd's start, after a
    /// pool was imported and once the plugin is installed. Each with its
    /// UUID, only while its disks' zvols are there; one whose disks are
    /// not is noted as such (its pool not imported), as is one libvirt
    /// refuses, and each is looked at again next time. A VM being made,
    /// changed, deleted, backed up or restored is passed by, and none of
    /// that nor a start begins on one while it is defined again. Once one
    /// was, libvirt is set up for the VMs as when their storage is chosen.
    pub async fn define_missing(&self, context: &RequestContext) -> Result<DefinedAgain, VmsError> {
        let vms: Vec<Vm> = self.ports.repository.list().await?.into_iter().filter(|vm| vm.ready).collect();
        let mut done = DefinedAgain::default();
        if vms.is_empty() {
            return Ok(done);
        }
        let facts = self.ports.host.facts(context).await?;
        if !facts.installed {
            let mut missing = self.missing.lock().unwrap_or_else(PoisonError::into_inner);
            for vm in &vms {
                missing.insert(vm.id.clone(), DomainMissing::NotInstalled);
            }
            done.missing = vms.len();
            return Ok(done);
        }
        let _library = self.library.lock().await;
        let locations = self.ordered_locations(&facts).await?;
        let library = locations.first().map(|location| location.volume);
        for listed in vms {
            // Neither started nor changed meanwhile; defined as its record is
            // now.
            let Ok(_busy) = self.take_busy(&listed.id, "defined again") else { continue };
            let Some(vm) = self.ports.repository.find(&listed.id).await?.filter(|vm| vm.ready) else {
                continue;
            };
            let pools_of = |slots: Option<&[u8]>| {
                let mut pools: Vec<String> = vm
                    .settings
                    .disks
                    .iter()
                    .filter(|disk| slots.is_none_or(|slots| slots.contains(&disk.slot)))
                    .map(|disk| disk.location.pool.clone())
                    .collect();
                pools.sort();
                pools.dedup();
                pools
            };
            // No location at all: the pools of its storage are not imported.
            let found = match library {
                Some(library) => self.ports.host.define_again(&vm, library, context).await,
                None => Ok(DomainAgain::DisksMissing {
                    slots: vm.settings.disks.iter().map(|d| d.slot).collect(),
                }),
            };
            let missing = match found {
                Ok(DomainAgain::There { uuid }) => {
                    self.learn_uuid(&vm, uuid.as_deref()).await;
                    None
                }
                Ok(DomainAgain::Defined { uuid }) => {
                    self.learn_uuid(&vm, uuid.as_deref()).await;
                    if let Err(error) =
                        self.ports.repository.set_defined_again(&vm.id, Some(self.ports.clock.now())).await
                    {
                        tracing::warn!(%error, vm = vm.settings.name, "vms: defined again, but cannot note it");
                    }
                    let entry = AuditEntry::new(
                        self.ports.clock.now(),
                        "vms.define_again",
                        Outcome::Success,
                        context,
                    )
                    .target(vm.settings.name.clone());
                    if let Err(error) = self.ports.audit.record(entry).await {
                        tracing::error!(%error, "vms: cannot write the audit log");
                    }
                    tracing::info!(
                        vm = vm.settings.name,
                        "vms: its domain was defined again from the records"
                    );
                    done.defined.push(vm.settings.name.clone());
                    None
                }
                Ok(DomainAgain::DisksMissing { slots }) => {
                    Some(DomainMissing::Disks { pools: pools_of(Some(&slots)) })
                }
                Err(HostError::Refused(reason) | HostError::Failed(reason)) => {
                    tracing::warn!(vm = vm.settings.name, reason, "vms: its domain cannot be defined again");
                    Some(DomainMissing::Failed(reason))
                }
                Err(HostError::Port(error)) => return Err(error.into()),
            };
            let mut known = self.missing.lock().unwrap_or_else(PoisonError::into_inner);
            match missing {
                Some(missing) => {
                    known.insert(vm.id.clone(), missing);
                    done.missing += 1;
                }
                None => {
                    known.remove(&vm.id);
                }
            }
        }
        // A VM defined again starts as one made here: libvirt is set up for
        // the VMs (the consoles' folder, what cards through passt reach, its
        // daemons) as when their storage is chosen, which a machine
        // installed afresh has not been through.
        if !done.defined.is_empty()
            && let Some(location) = locations.first()
            && let Err(error) = self.ports.host.add_location(location, context).await
        {
            tracing::warn!(%error, "vms: libvirt is not set up for the VMs defined again; they start after a restart");
        }
        Ok(done)
    }

    /// Keeps the UUID libvirt has for the VM's domain, if it is new here.
    async fn learn_uuid(&self, vm: &Vm, uuid: Option<&str>) {
        let Some(uuid) = uuid.filter(|uuid| is_vm_uuid(uuid)) else { return };
        if vm.uuid.as_deref() == Some(uuid) {
            return;
        }
        if let Err(error) = self.ports.repository.set_uuid(&vm.id, uuid).await {
            tracing::warn!(%error, vm = vm.settings.name, "vms: cannot keep its domain's UUID");
        }
    }

    /// Forgets that the VM's domain was defined again: its note is gone.
    pub async fn dismiss_defined_again(
        &self,
        id: &str,
        context: &RequestContext,
    ) -> Result<VmView, VmsError> {
        let vm = self.ready(id).await?;
        self.ports.repository.set_defined_again(&vm.id, None).await?;
        self.get(&vm.id, context).await
    }

    async fn find(&self, id: &str) -> Result<Vm, VmsError> {
        if !is_vm_id(id) {
            return Err(VmsError::NotFound);
        }
        self.ports.repository.find(id).await?.ok_or(VmsError::NotFound)
    }

    /// libvirt's states; none while it cannot be asked, when every VM shows
    /// as unknown rather than the list failing.
    async fn states(&self, vms: &[Vm], context: &RequestContext) -> BTreeMap<String, PowerState> {
        if !vms.iter().any(|vm| vm.ready) {
            return BTreeMap::new();
        }
        self.ports.host.states(context).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "vms: libvirt cannot say what the virtual machines do");
            BTreeMap::new()
        })
    }

    fn state_of(vm: &Vm, states: &BTreeMap<String, PowerState>) -> PowerState {
        if !vm.ready {
            return PowerState::Creating;
        }
        states.get(&vm.id).copied().unwrap_or(PowerState::Unknown)
    }

    /// The ids of the library's images a VM may be given.
    async fn ready_images(&self) -> Result<Vec<String>, VmsError> {
        Ok(self
            .ports
            .images
            .list()
            .await?
            .into_iter()
            .filter(|image| image.ready)
            .map(|image| image.id)
            .collect())
    }

    /// Records the VM and makes it in a job: its disks made and the domain
    /// defined. Should that fail, what was made goes again, the record too.
    pub async fn create(
        &self,
        new: NewVm,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(VmView, Job), VmsError> {
        let (facts, library) = self.storage(context).await?;
        let _library = self.library.lock().await;
        let existing = self.ports.repository.list().await?;
        let taken: Vec<&str> = existing.iter().map(|vm| vm.settings.name.as_str()).collect();
        let macs: BTreeSet<String> =
            existing.iter().flat_map(|vm| vm.settings.nics.iter().map(|nic| nic.mac.clone())).collect();
        let mut settings = new.settings;
        for nic in &mut settings.nics {
            nic.mac.clear();
        }
        settings.sort_devices();
        settings.place_disks(None, &facts.limits.locations)?;
        settings.give_macs(&[], &macs, || self.ports.ids.new_mac());
        let images = self.ready_images().await?;
        let images: Vec<&str> = images.iter().map(String::as_str).collect();
        let name = settings.check(&facts.limits, &taken, &images, None)?;
        self.check_host_devices(&settings, None, context).await?;
        let vm = Vm {
            id: self.new_id().await?,
            settings: VmSettings { name, ..settings },
            created_at: self.ports.clock.now(),
            ready: false,
            uuid: Some(self.ports.ids.new_uuid()),
            defined_again_at: None,
        };
        if !self.ports.repository.create(&vm).await? {
            return Err(VmsError::NameTaken);
        }
        tracing::info!(id = vm.id, cards = %cards(&vm.settings.nics), "vms: recorded");
        // Its job holds it: a VM not made yet that nothing holds is one whose
        // making was cut off, and may be deleted.
        let busy = self.take_busy(&vm.id, "created")?;
        let this = self.clone();
        let (who, context_owned, made) = (actor.clone(), context.clone(), vm.clone());
        let started = self
            .ports
            .jobs
            .start("vms.create", Some(vm.settings.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                let done = this.make(&made, library.volume, &progress, &context_owned).await;
                match &done {
                    Ok(()) => {
                        if let Err(error) = this.ports.repository.set_ready(&made.id).await {
                            tracing::error!(%error, id = made.id, "vms: made, but cannot record it");
                        }
                    }
                    Err(_) => this.undo(&made, &context_owned).await,
                }
                this.audit("vms.create", outcome(&done), &made.settings.name, &who, &context_owned).await;
                done.map_err(job_error)
            })
            .await;
        match started {
            Ok(job) => Ok((VmView { vm, state: PowerState::Creating, missing: None }, job)),
            Err(error) => {
                let _ = self.ports.repository.delete(&vm.id).await;
                Err(error.into())
            }
        }
    }

    async fn make(
        &self,
        vm: &Vm,
        library: u16,
        progress: &Progress,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        progress.step("defining", Some(0.1)).await;
        self.ports.host.define(vm, library, context).await
    }

    /// What a failed creation left goes: on the host and in the records.
    /// Should the host not let go of it, its record stays (not made), so
    /// that it is not left on the host unseen: it can be deleted by hand,
    /// and goes at zendiloosd's next start.
    async fn undo(&self, vm: &Vm, context: &RequestContext) {
        if let Err(error) = self.ports.host.remove(vm, context).await {
            tracing::warn!(%error, id = vm.id, "vms: what a failed creation left stays; delete it by hand");
            return;
        }
        if let Err(error) = self.ports.repository.delete(&vm.id).await {
            tracing::error!(%error, id = vm.id, "vms: cannot forget a virtual machine that was not made");
        }
    }

    /// VMs whose making, or restore as a new VM, was cut off when zendiloosd
    /// stopped go, with what of them is on the host: no job makes them any
    /// more. What still works on one on the host (a restore's unit) is
    /// ended first. One the host does not let go of stays, to be deleted by
    /// hand or at the next start. Says how many went.
    pub async fn discard_unfinished_vms(&self, context: &RequestContext) -> Result<usize, VmsError> {
        let mut removed = 0;
        for vm in self.ports.repository.list().await?.into_iter().filter(|vm| !vm.ready) {
            let Ok(_busy) = self.take_busy(&vm.id, "deleted") else { continue };
            if let Err(error) = self.ports.host.end_work(&vm.id, context).await {
                tracing::warn!(%error, id = vm.id, "vms: what works on an unfinished virtual machine may still run");
            }
            match self.ports.host.remove(&vm, context).await {
                Ok(()) => {
                    self.ports.repository.delete(&vm.id).await?;
                    removed += 1;
                }
                Err(error) => {
                    tracing::warn!(%error, id = vm.id, "vms: what an unfinished VM left stays; delete it by hand");
                }
            }
        }
        Ok(removed)
    }

    async fn ready(&self, id: &str) -> Result<Vm, VmsError> {
        let vm = self.find(id).await?;
        if vm.ready { Ok(vm) } else { Err(VmsError::Creating) }
    }

    /// The host's USB and PCI devices, the IOMMU, and why the host keeps
    /// the PCI devices it needs.
    pub async fn host_devices(&self, context: &RequestContext) -> Result<HostDevices, VmsError> {
        Ok(self.ports.host.host_devices(context).await?)
    }

    /// The host's devices a VM is to be given are there, and may go to it;
    /// looked at only when it is given one it did not have `before`.
    async fn check_host_devices(
        &self,
        settings: &VmSettings,
        before: Option<&VmSettings>,
        context: &RequestContext,
    ) -> Result<(), VmsError> {
        let (before_usb, before_pci) = before.map_or((&[][..], &[][..]), |b| (&b.usb[..], &b.pci[..]));
        let new = settings.usb.iter().any(|device| !before_usb.contains(device))
            || settings.pci.iter().any(|address| !before_pci.contains(address));
        if !new {
            return Ok(());
        }
        let devices = self.ports.host.host_devices(context).await?;
        devices.check(&settings.usb, &settings.pci, before_usb, before_pci)?;
        Ok(())
    }

    /// Changes a VM. Its name, autostart and the images in its drives
    /// change whenever; everything else, its hardware, only while it is
    /// shut off. Removing a disk destroys it: `confirm` must then be its
    /// name, typed again. Its domain is defined anew from the settings.
    pub async fn update(
        &self,
        id: &str,
        change: VmChange,
        confirm: Option<&str>,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<VmView, VmsError> {
        let id = self.ready(id).await?.id;
        let _busy = self.take_busy(&id, "changed")?;
        let (facts, library) = self.storage(context).await?;
        let _library = self.library.lock().await;
        // Read again now that nothing else changes it: its cards keep the
        // addresses its record has at this moment, not those of a look
        // taken before the host was asked (issue #71).
        let vm = self.ready(&id).await?;
        let others: Vec<Vm> =
            self.ports.repository.list().await?.into_iter().filter(|other| other.id != vm.id).collect();
        let taken: Vec<&str> = others.iter().map(|other| other.settings.name.as_str()).collect();
        let macs: BTreeSet<String> =
            others.iter().flat_map(|other| other.settings.nics.iter().map(|nic| nic.mac.clone())).collect();
        let VmChange {
            name,
            cpus,
            memory_mib,
            firmware,
            disks,
            mut nics,
            drives,
            boot,
            autostart,
            usb,
            pci,
            tpm,
            secure_boot,
        } = change;
        for nic in &mut nics {
            nic.mac.clear();
        }
        let mut settings = VmSettings {
            name,
            os: vm.settings.os,
            cpus,
            memory_mib,
            firmware,
            disks,
            nics,
            drives,
            boot,
            autostart,
            usb,
            pci,
            tpm,
            secure_boot,
        };
        settings.sort_devices();
        settings.place_disks(Some(&vm.settings), &facts.limits.locations)?;
        settings.give_macs(&vm.settings.nics, &macs, || self.ports.ids.new_mac());
        let images = self.ready_images().await?;
        let images: Vec<&str> = images.iter().map(String::as_str).collect();
        settings.name = settings.check(&facts.limits, &taken, &images, Some(&vm.settings))?;
        self.check_host_devices(&settings, Some(&vm.settings), context).await?;

        let hardware = settings.hardware_differs(&vm.settings);
        let (attach, detach) = settings.usb_changes(&vm.settings);
        let removed = settings.removed_disks(&vm.settings);
        let media = settings.changed_media(&vm.settings);
        let state = match self.ports.host.states(context).await {
            Ok(states) => states.get(&vm.id).copied(),
            Err(error) if hardware => return Err(error.into()),
            // Its name or autostart changes all the same.
            Err(_) => None,
        };
        if hardware && state != Some(PowerState::ShutOff) {
            return Err(VmsError::Running);
        }
        // Saved while it is off, its domain is defined anew from its
        // settings even if they did not change, so that it holds what they
        // say (a domain that came apart from them is put right this way).
        let redefine = hardware || state == Some(PowerState::ShutOff);
        if !removed.is_empty()
            && check_name(confirm.unwrap_or_default()).ok().as_deref() != Some(vm.settings.name.as_str())
        {
            return Err(VmsError::ConfirmMismatch);
        }
        let changed = Vm { settings, ..vm.clone() };
        let done = async {
            if redefine {
                self.ports.host.update(&changed, library.volume, &removed, context).await?;
            } else {
                for drive in &media {
                    self.ports.host.change_media(&changed, library.volume, *drive, context).await?;
                }
                if !attach.is_empty() || !detach.is_empty() {
                    self.ports.host.change_usb(&changed, library.volume, &attach, &detach, context).await?;
                }
                if changed.settings.autostart != vm.settings.autostart {
                    self.ports.host.set_autostart(&vm.id, changed.settings.autostart, context).await?;
                }
            }
            Ok::<_, HostError>(())
        }
        .await;
        self.audit("vms.change", outcome(&done), &changed.settings.name, actor, context).await;
        done?;
        if !self.ports.repository.update(&changed).await? {
            return Err(VmsError::NameTaken);
        }
        tracing::info!(
            id = vm.id,
            before = %cards(&vm.settings.nics),
            after = %cards(&changed.settings.nics),
            "vms: changed"
        );
        drop(_library);
        self.get(&vm.id, context).await
    }

    pub async fn control(
        &self,
        id: &str,
        action: VmAction,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<VmView, VmsError> {
        let vm = self.ready(id).await?;
        if action == VmAction::Start {
            self.not_working(&vm.id)?;
        }
        let done = self.ports.host.control(&vm.id, action, context).await;
        self.audit(action.audit(), outcome(&done), &vm.settings.name, actor, context).await;
        done?;
        self.get(id, context).await
    }

    pub async fn set_autostart(
        &self,
        id: &str,
        autostart: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<VmView, VmsError> {
        let vm = self.ready(id).await?;
        let done = self.ports.host.set_autostart(&vm.id, autostart, context).await;
        let action = if autostart { "vms.autostart_on" } else { "vms.autostart_off" };
        self.audit(action, outcome(&done), &vm.settings.name, actor, context).await;
        done?;
        self.ports.repository.set_autostart(&vm.id, autostart).await?;
        self.get(id, context).await
    }

    /// Removes the VM with its disks; `confirm` must be its name, typed
    /// again. The images it had stay in the library. A VM not made yet goes
    /// too once no job makes it any more (its making was cut off, or what
    /// a failed one left would not go).
    pub async fn delete(
        &self,
        id: &str,
        confirm: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), VmsError> {
        let vm = self.find(id).await?;
        if check_name(confirm).ok().as_deref() != Some(vm.settings.name.as_str()) {
            return Err(VmsError::ConfirmMismatch);
        }
        let _busy = self.take_busy(&vm.id, "deleted")?;
        let removed = self.ports.host.remove(&vm, context).await;
        self.audit("vms.delete", outcome(&removed), &vm.settings.name, actor, context).await;
        removed?;
        self.ports.repository.delete(&vm.id).await?;
        Ok(())
    }

    /// The names of the VMs that start with the machine but stayed off, for
    /// a notification; each is said once. The host is asked only while a VM
    /// starts with the machine.
    pub async fn start_failures(&self, context: &RequestContext) -> Result<Vec<String>, VmsError> {
        let vms = self.ports.repository.list().await?;
        if !vms.iter().any(|vm| vm.settings.autostart) {
            return Ok(Vec::new());
        }
        let failed = self.ports.host.take_start_failures(context).await?;
        Ok(vms.into_iter().filter(|vm| failed.contains(&vm.id)).map(|vm| vm.settings.name).collect())
    }

    /// Opens a running VM's console: at most [`CONSOLES_PER_ACCOUNT`] per
    /// account, each recorded in the audit log.
    pub async fn open_console(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Console, VmsError> {
        let view = self.get(id, context).await?;
        if view.state == PowerState::Creating {
            return Err(VmsError::Creating);
        }
        if !view.state.is_on() {
            return Err(VmsError::NotRunning);
        }
        let seat = self.take_seat(actor.account_id)?;
        let opened = self.ports.host.open_console(&view.vm.id, context).await;
        self.audit("vms.console", outcome(&opened), &view.vm.settings.name, actor, context).await;
        Ok(Console { session: opened?, name: view.vm.settings.name, _seat: seat })
    }

    fn take_seat(&self, account: i64) -> Result<Seat, VmsError> {
        let mut open = self.consoles.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = open.entry(account).or_insert(0);
        if *count >= CONSOLES_PER_ACCOUNT {
            return Err(VmsError::Refused(format!(
                "{CONSOLES_PER_ACCOUNT} consoles are open already; close one first"
            )));
        }
        *count += 1;
        Ok(Seat { open: Arc::clone(&self.consoles), account })
    }
}

/// A VM's cards as the journal shows them: `0=52:54:00:12:34:56 1=…`.
fn cards(nics: &[Nic]) -> String {
    nics.iter().map(|nic| format!("{}={}", nic.slot, nic.mac)).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod backup_tests;

#[cfg(test)]
mod define_again_tests;
