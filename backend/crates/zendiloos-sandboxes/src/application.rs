//! Use cases: the plugin installed in a job, its storage set up on a pool
//! in a job and taken off it once empty, base images built in a job with
//! their log, listed and removed once no sandbox uses them; the sandboxes
//! themselves; the keys the gateway adds; the connection log. All for
//! administrators (`sandboxes.manage`); the caller checks that.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use zendiloos_jobs::{Job, JobError, Jobs};
use zendiloos_kernel::{Actor, AuditEntry, AuditLog, Clock, Outcome, PortError, RequestContext};

use crate::domain::{ARCHITECTURES, Base, BaseState, MEMORY_RECOMMENDED, Storage, base_name, next_number};

mod checkpoints;
mod keys;
mod life;
mod network;

pub use checkpoints::*;
pub use keys::*;
pub use life::*;
pub use network::*;

/// The base images as zendiloosd keeps them.
#[async_trait]
pub trait BaseRepository: Send + Sync {
    /// The oldest first.
    async fn list(&self) -> Result<Vec<Base>, PortError>;
    /// Added, or changed where its number is there; its number is kept as
    /// given ([`BaseRepository::last_number`]) from then on.
    async fn save(&self, base: &Base) -> Result<(), PortError>;
    async fn remove(&self, number: u32) -> Result<bool, PortError>;
    /// The highest number a base was ever saved with, those removed and
    /// those whose build failed too; 0 before the first.
    async fn last_number(&self) -> Result<u32, PortError>;
}

/// The plugin's settings: where its storage was set up, so a configuration
/// restored onto a NAS installed afresh knows it (and imports its pool).
#[async_trait]
pub trait SettingsRepository: Send + Sync {
    async fn storage(&self) -> Result<Option<Storage>, PortError>;
    async fn set_storage(&self, storage: &Storage) -> Result<(), PortError>;
    /// The storage taken off its pool: none kept.
    async fn clear_storage(&self) -> Result<(), PortError>;
}

/// Which sandboxes use a base image, by name: their system disks are
/// clones of it.
#[async_trait]
pub trait BaseUsers: Send + Sync {
    async fn users(&self, number: u32) -> Result<Vec<String>, PortError>;
}

/// A base image as the host has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseOnHost {
    pub number: u32,
    /// Its snapshot `@ready`, kernel and initramfs are there.
    pub ready: bool,
    pub bytes: u64,
    /// Disks cloned from it: sandboxes' system disks.
    pub clones: u32,
}

/// What the machine offers sandboxes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostFacts {
    /// Debian's name of the machine's architecture: `amd64`, `arm64`.
    pub architecture: String,
    /// `/dev/kvm` is there.
    pub kvm: bool,
    /// `vmx` (Intel VT-x) or `svm` (AMD-V) on amd64.
    pub cpu_virtualization: Option<String>,
    /// `vhost_vsock` is there, over which a sandbox reaches its relay.
    pub vsock: bool,
    pub cores: u32,
    pub memory_bytes: u64,
    /// The plugin's packages that are missing, by Debian's name.
    pub missing: Vec<String>,
    /// The relay's unit came with the package.
    pub relay: bool,
    /// What the installation does to the host besides the packages, each
    /// as it is now: the relay's unit enabled, QEMU's folder of libvirt's
    /// given its mode by a statoverride, systemd's SSH generator masked.
    pub relay_enabled: bool,
    pub qemu_folder_overridden: bool,
    pub ssh_generator_masked: bool,
    pub storage: Option<Storage>,
    pub bases: Vec<BaseOnHost>,
    /// Whether `bases` says what the storage has: false while it cannot be
    /// read, its pool not imported.
    pub bases_known: bool,
    /// Other pools that carry a dataset of the sandboxes' (imported from
    /// another installation): not mounted, not used.
    pub unused_storage: Vec<String>,
}

impl HostFacts {
    /// Every package of the plugin is there.
    pub fn installed(&self) -> bool {
        self.missing.is_empty()
    }

    /// What the installation does to the host besides the packages is all
    /// there: QEMU's folder given its mode, the SSH generator masked, the
    /// relay enabled where this release brings it. Installing again
    /// brings what is missing.
    pub fn host_prepared(&self) -> bool {
        self.qemu_folder_overridden && self.ssh_generator_masked && (!self.relay || self.relay_enabled)
    }

    /// zendiloOS offers sandboxes on the machine's architecture.
    pub fn architecture_supported(&self) -> bool {
        ARCHITECTURES.contains(&self.architecture.as_str())
    }

    /// Less memory than one sandbox beside the NAS needs: said, not refused.
    pub fn memory_low(&self) -> bool {
        self.memory_bytes < MEMORY_RECOMMENDED
    }
}

/// A pool zendiloOS made, where the storage can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPool {
    pub storage: Storage,
    /// ZFS's word: `online`, `degraded`, …
    pub health: String,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

/// What a base's build found, once done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseBuilt {
    pub debian: String,
    pub kernel: String,
    pub bytes: u64,
}

/// Where the lines a build writes go.
pub trait Lines: Send + Sync {
    fn line(&self, line: &str);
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

/// libvirt, QEMU, the storage and the base images on the host, through the
/// system agent.
#[async_trait]
pub trait SandboxHost: Send + Sync {
    async fn facts(&self, context: &RequestContext) -> Result<HostFacts, PortError>;
    /// The pools zendiloOS made, where the storage can go.
    async fn pools(&self, context: &RequestContext) -> Result<Vec<SandboxPool>, PortError>;
    /// Installs the plugin's packages from Debian, waiting until apt is
    /// done.
    async fn install(&self, context: &RequestContext) -> Result<(), HostError>;
    /// Puts the storage on the pool; libvirt follows it.
    async fn set_up_storage(&self, storage: &Storage, context: &RequestContext) -> Result<(), HostError>;
    /// Builds base image `number`, its lines going to `lines`.
    async fn build_base(
        &self,
        storage: &Storage,
        number: u32,
        lines: &dyn Lines,
        context: &RequestContext,
    ) -> Result<BaseBuilt, HostError>;
    /// Removes base image `number`; one that is gone is no failure.
    async fn remove_base(
        &self,
        storage: &Storage,
        number: u32,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Takes the storage off its pool: its dataset and mount unit go;
    /// refused while anything is on it. Off one that is gone for good
    /// (`pool_gone`), only its mount unit is there to go.
    async fn remove_storage(
        &self,
        storage: &Storage,
        pool_gone: bool,
        context: &RequestContext,
    ) -> Result<(), HostError>;
}

/// Pools that are gone, as the storage knows them.
#[async_trait]
pub trait LostPools: Send + Sync {
    /// Whether `pool` is neither imported nor on any disk here.
    async fn lost(&self, pool: &str, context: &RequestContext) -> Result<bool, PortError>;
}

pub struct SandboxesPorts {
    pub bases: Arc<dyn BaseRepository>,
    pub settings: Arc<dyn SettingsRepository>,
    pub users: Arc<dyn BaseUsers>,
    pub host: Arc<dyn SandboxHost>,
    pub lost: Arc<dyn LostPools>,
    pub sandboxes: Arc<dyn SandboxRepository>,
    pub runtime: Arc<dyn SandboxRuntime>,
    pub relay: Arc<dyn RelayControl>,
    /// The ports of the NAS's own services, which the relay keeps closed.
    pub services: Arc<dyn HostServices>,
    pub terminals: Arc<dyn SandboxTerminals>,
    pub shares: Arc<dyn SandboxShares>,
    pub accounts: Arc<dyn SandboxAccounts>,
    pub ids: Arc<dyn SandboxIds>,
    pub removed: Arc<dyn SandboxRemoved>,
    pub keys: Arc<dyn KeyRepository>,
    pub connections: Arc<dyn ConnectionLog>,
    pub checkpoints: Arc<dyn CheckpointHost>,
    pub jobs: Jobs,
    pub audit: Arc<dyn AuditLog>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxesError {
    #[error("not found")]
    NotFound,
    /// The machine's architecture is not one sandboxes are offered on.
    #[error("sandboxes are not offered on {0}, only on amd64 and arm64")]
    Architecture(String),
    /// No `/dev/kvm`: the CPU cannot virtualise, or it is off in the firmware.
    #[error("this machine cannot run sandboxes: there is no /dev/kvm")]
    NoKvm,
    #[error("the sandboxes' packages are not installed")]
    NotInstalled,
    #[error("the sandboxes' packages are installed already")]
    Installed,
    #[error("the sandboxes' storage is not set up")]
    NotSetUp,
    /// The storage is on this pool already; one pool holds it.
    #[error("the sandboxes' storage is on {0}")]
    StorageElsewhere(String),
    #[error("there is no such pool")]
    PoolNotFound,
    #[error("a base image is being built")]
    Building,
    /// The sandboxes whose system disks are clones of the base.
    #[error("the base image is in use by {}", .0.join(", "))]
    BaseInUse(Vec<String>),
    /// What is still on the storage: base images and sandboxes, by name.
    #[error("the sandboxes' storage still holds {}", .0.join(", "))]
    StorageInUse(Vec<String>),
    #[error("a sandbox of that name is there already")]
    NameTaken,
    #[error("{0}")]
    Invalid(String),
    /// Its resources and folder change, and it resets, only while stopped.
    #[error("the sandbox runs")]
    Running,
    #[error("the sandbox is not running")]
    NotRunning,
    /// A job works on it: `creating`, `starting`, …
    #[error("the sandbox is {0}")]
    Busy(&'static str),
    /// zendiloosd is not connected to the relay, the sandboxes' only way
    /// out: none starts.
    #[error("the sandboxes' relay is not running")]
    RelayAbsent,
    /// The memory a start would leave the NAS is too little.
    #[error("not enough memory: {0}")]
    MemoryReserve(String),
    #[error("no base image is ready")]
    NoBase,
    #[error("the name typed is not the sandbox's")]
    ConfirmationMismatch,
    #[error("{0} is no account zendiloOS manages")]
    AccountUnknown(String),
    #[error("there is no such share")]
    ShareNotFound,
    #[error("a key of that name is there already")]
    KeyNameTaken,
    /// The sandboxes that use the key, by name.
    #[error("the key is used by {}", .0.join(", "))]
    KeyInUse(Vec<String>),
    /// A sandbox was given a key that is not there.
    #[error("there is no key {0}")]
    KeyUnknown(i64),
    /// The agent's installer can be asked for only for an agent.
    #[error("the sandbox has no agent to install")]
    NoAgent,
    /// It works on no folder: it has no checkpoints.
    #[error("the sandbox works on no folder")]
    NoFolder,
    /// Its disks are not on the storage (a configuration restored onto a
    /// NAS installed afresh): it can only be removed.
    #[error("the sandbox's disks are not there; it can only be removed")]
    DisksMissing,
    /// The storage is not there: its pool (as kept) is not imported, or the
    /// storage is not set up. The sandbox comes back with it.
    #[error("the sandboxes' storage is not there{}", .0.as_ref().map(|pool| format!(": {pool} is not imported")).unwrap_or_default())]
    StorageMissing(Option<String>),
    /// Another sandbox, by name, works on the same folder, one around it or
    /// one in it: a copy back and a sandbox writing there exclude each
    /// other.
    #[error("the sandbox {0} works on the same folder")]
    FolderBusy(String),
    /// Only a paused sandbox goes on.
    #[error("the sandbox is not paused")]
    NotPaused,
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    HostFailed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<HostError> for SandboxesError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Refused(reason) => Self::Refused(reason),
            HostError::Failed(reason) => Self::HostFailed(reason),
            HostError::Port(error) => Self::Port(error),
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

/// A base image as the plugin's page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseView {
    pub base: Base,
    /// The newest ready one: new sandboxes are made from it.
    pub newest: bool,
    /// The sandboxes that use it, by name.
    pub users: Vec<String>,
}

/// The plugin as its page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPlugin {
    pub facts: HostFacts,
    /// Where the storage is; none before it is set up.
    pub storage: Option<Storage>,
    /// Where it can go.
    pub pools: Vec<SandboxPool>,
    /// The base images, the oldest first.
    pub bases: Vec<BaseView>,
    /// A base is being built now.
    pub building: Option<u32>,
}

impl SandboxPlugin {
    /// Sandboxes can be made: installed, the storage set up and a base
    /// image ready.
    pub fn ready(&self) -> bool {
        self.facts.installed() && self.storage.is_some() && self.bases.iter().any(|view| view.newest)
    }
}

/// The base being built, given back when dropped.
struct BuildSeat(Arc<Mutex<Option<u32>>>);

impl Drop for BuildSeat {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Lines of a build, on their way to its job.
struct JobLines(zendiloos_jobs::Progress);

impl Lines for JobLines {
    fn line(&self, line: &str) {
        self.0.line(line);
    }
}

#[derive(Clone)]
pub struct Sandboxes {
    ports: Arc<SandboxesPorts>,
    /// What the sandboxes' use cases keep in memory.
    life: Arc<LifeState>,
    /// The base being built: one at a time.
    building: Arc<Mutex<Option<u32>>>,
    /// Held while the bases' records are matched with the host's, and while
    /// a build changes its record and `building` together: a build that
    /// starts or ends meanwhile is never taken for one a restart cut off.
    records: Arc<tokio::sync::Mutex<()>>,
    /// The storage set up or taken off once at a time.
    setting_up: Arc<tokio::sync::Mutex<()>>,
}

impl Sandboxes {
    pub fn new(ports: SandboxesPorts) -> Self {
        Self {
            ports: Arc::new(ports),
            life: Arc::default(),
            building: Arc::default(),
            records: Arc::default(),
            setting_up: Arc::default(),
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
            tracing::error!(%error, action, "sandboxes: cannot write the audit log");
        }
    }

    fn building_now(&self) -> Option<u32> {
        *self.building.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The storage: the host's, which counts, kept in the settings where it
    /// changed (for a configuration restored onto a NAS installed afresh,
    /// whose pool import brings the storage's unit back). None where the
    /// host has none; the settings are not taken for it.
    async fn storage(&self, facts: &HostFacts) -> Result<Option<Storage>, SandboxesError> {
        match &facts.storage {
            Some(storage) => {
                if self.ports.settings.storage().await?.as_ref() != Some(storage) {
                    self.ports.settings.set_storage(storage).await?;
                }
                Ok(Some(storage.clone()))
            }
            None => Ok(None),
        }
    }

    /// The bases recorded, those the host has ready and the records not
    /// taken in; a build no job carries on any more (cut off by a restart)
    /// forgotten, as the host keeps nothing of it.
    async fn bases(&self, facts: &HostFacts) -> Result<Vec<Base>, SandboxesError> {
        let records = self.records.lock().await;
        self.reconcile(facts, &records).await
    }

    /// [`Sandboxes::bases`], with the records' lock held: `building` and
    /// the rows are read as one build left them.
    async fn reconcile(
        &self,
        facts: &HostFacts,
        _records: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<Vec<Base>, SandboxesError> {
        let building = self.building_now();
        let mut recorded = self.ports.bases.list().await?;
        for base in recorded.clone() {
            let on_host = facts.bases.iter().find(|found| found.number == base.number);
            let cut_off = base.state == BaseState::Building && building != Some(base.number);
            if cut_off && !on_host.is_some_and(|found| found.ready) {
                self.ports.bases.remove(base.number).await?;
                recorded.retain(|kept| kept.number != base.number);
            } else if cut_off {
                let mut done = base.clone();
                done.state = BaseState::Ready;
                self.ports.bases.save(&done).await?;
            }
        }
        recorded = self.ports.bases.list().await?;
        for found in facts.bases.iter().filter(|found| found.ready) {
            if !recorded.iter().any(|base| base.number == found.number) {
                let base = Base {
                    number: found.number,
                    state: BaseState::Ready,
                    debian: None,
                    kernel: None,
                    bytes: Some(found.bytes),
                    started_at: self.ports.clock.now(),
                    built_at: None,
                };
                self.ports.bases.save(&base).await?;
                recorded.push(base);
            }
        }
        recorded.sort_by_key(|base| base.number);
        Ok(recorded)
    }

    /// The plugin: the hardware check, its packages, the storage and the
    /// base images. A base the host does not have (its pool gone) is not
    /// shown.
    pub async fn plugin(&self, context: &RequestContext) -> Result<SandboxPlugin, SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        let storage = self.storage(&facts).await?;
        let pools = self.ports.host.pools(context).await?;
        let bases = self.bases(&facts).await?;
        let mut views = Vec::new();
        for base in bases {
            let on_host = facts.bases.iter().find(|found| found.number == base.number);
            if base.state == BaseState::Ready && !on_host.is_some_and(|found| found.ready) {
                continue;
            }
            let mut base = base;
            if let Some(found) = on_host.filter(|found| found.ready) {
                base.bytes = Some(found.bytes);
            }
            let users = self.ports.users.users(base.number).await?;
            views.push(BaseView { base, newest: false, users });
        }
        if let Some(newest) = views.iter_mut().rev().find(|view| view.base.state == BaseState::Ready) {
            newest.newest = true;
        }
        Ok(SandboxPlugin { facts, storage, pools, bases: views, building: self.building_now() })
    }

    /// Installs the plugin's packages from Debian, in a job; refused on an
    /// architecture sandboxes are not offered on, and on a machine without
    /// KVM, which could install them but never run a sandbox. Installing
    /// again brings what is missing: a package, or a step of the host's
    /// ([`HostFacts::host_prepared`]).
    pub async fn install(&self, actor: &Actor, context: &RequestContext) -> Result<Job, SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        if !facts.architecture_supported() {
            return Err(SandboxesError::Architecture(facts.architecture));
        }
        if !facts.kvm {
            return Err(SandboxesError::NoKvm);
        }
        if facts.installed() && facts.host_prepared() {
            return Err(SandboxesError::Installed);
        }
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.install", Some("sandboxes".into()), Some(actor), move |progress| async move {
                progress.step("packages", Some(0.05)).await;
                let done = this.ports.host.install(&context).await;
                this.audit("sandboxes.install", outcome(&done), "sandboxes", &who, &context).await;
                // Sandboxes of a restored configuration waited for it.
                if done.is_ok()
                    && let Err(error) = this.define_missing(&context).await
                {
                    tracing::warn!(%error, "sandboxes: the sandboxes without a domain were not looked at");
                }
                done.map_err(job_error)
            })
            .await?;
        Ok(job)
    }

    /// Puts the storage on a pool zendiloOS made, in a job: the dataset,
    /// its mount unit, libvirt waiting for it and enabled. One pool holds
    /// it; setting it up again on that pool repairs what is missing.
    pub async fn set_up(
        &self,
        pool: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        if !facts.installed() {
            return Err(SandboxesError::NotInstalled);
        }
        if let Some(storage) = facts.storage.as_ref().filter(|storage| storage.pool != pool) {
            return Err(SandboxesError::StorageElsewhere(storage.pool.clone()));
        }
        let found = self
            .ports
            .host
            .pools(context)
            .await?
            .into_iter()
            .find(|found| found.storage.pool == pool)
            .ok_or(SandboxesError::PoolNotFound)?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let storage = found.storage;
        let job = self
            .ports
            .jobs
            .start("sandboxes.storage", Some(pool.to_owned()), Some(actor), move |progress| async move {
                let _once = this.setting_up.lock().await;
                progress.step("storage", Some(0.2)).await;
                let done = this.ports.host.set_up_storage(&storage, &context).await;
                this.audit("sandboxes.storage", outcome(&done), &storage.pool, &who, &context).await;
                done.map_err(job_error)?;
                this.ports
                    .settings
                    .set_storage(&storage)
                    .await
                    .map_err(|error| JobError::new("internal", Some(error.to_string())))?;
                // A restored configuration's sandboxes and base follow the
                // storage.
                if let Err(error) = this.define_missing(&context).await {
                    tracing::warn!(%error, "sandboxes: the sandboxes without a domain were not looked at");
                }
                Ok(())
            })
            .await?;
        Ok(job)
    }

    /// Builds the next base image in a job (`sandboxes.image`), with its
    /// log: Debian's newest packages, from Debian's archives. Sandboxes keep
    /// the base they were made from until they are reset; one build at a
    /// time.
    pub async fn build_base(&self, actor: &Actor, context: &RequestContext) -> Result<Job, SandboxesError> {
        Ok(self.build_base_for(Some(actor), context).await?.1)
    }

    /// [`Sandboxes::build_base`] for `actor`, or for the system (a base a
    /// restored configuration had, built again): the base's number and its
    /// job.
    pub(crate) async fn build_base_for(
        &self,
        actor: Option<&Actor>,
        context: &RequestContext,
    ) -> Result<(u32, Job), SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        if !facts.installed() {
            return Err(SandboxesError::NotInstalled);
        }
        let storage = facts.storage.clone().ok_or(SandboxesError::NotSetUp)?;
        let records = self.records.lock().await;
        let recorded = self.reconcile(&facts, &records).await?;
        let last = self.ports.bases.last_number().await?;
        let number = {
            let mut building = self.building.lock().unwrap_or_else(PoisonError::into_inner);
            if building.is_some() {
                return Err(SandboxesError::Building);
            }
            let recorded: Vec<u32> = recorded.iter().map(|base| base.number).collect();
            let on_host: Vec<u32> = facts.bases.iter().map(|found| found.number).collect();
            let number = next_number(&recorded, &on_host, last);
            *building = Some(number);
            number
        };
        let seat = BuildSeat(Arc::clone(&self.building));
        let base = Base {
            number,
            state: BaseState::Building,
            debian: None,
            kernel: None,
            bytes: None,
            started_at: self.ports.clock.now(),
            built_at: None,
        };
        self.ports.bases.save(&base).await?;
        drop(records);
        let this = self.clone();
        let (who, context) = (actor.cloned(), context.clone());
        let started = self
            .ports
            .jobs
            .start("sandboxes.image", Some(base_name(number)), actor, move |progress| async move {
                progress.step("building", None).await;
                let lines = JobLines(progress.clone());
                let built = this.ports.host.build_base(&storage, number, &lines, &context).await;
                let mut entry =
                    AuditEntry::new(this.ports.clock.now(), "sandboxes.image", outcome(&built), &context)
                        .target(base_name(number));
                if let Some(who) = &who {
                    entry = entry.by(who);
                }
                if let Err(error) = this.ports.audit.record(entry).await {
                    tracing::error!(%error, "sandboxes: cannot write the audit log");
                }
                // Its record and its seat change together.
                let _records = this.records.lock().await;
                let _seat = seat;
                let kept = match built {
                    Ok(built) => {
                        let done = Base {
                            state: BaseState::Ready,
                            debian: Some(built.debian),
                            kernel: Some(built.kernel),
                            bytes: Some(built.bytes),
                            built_at: Some(this.ports.clock.now()),
                            ..base
                        };
                        this.ports.bases.save(&done).await
                    }
                    Err(error) => {
                        if let Err(again) = this.ports.bases.remove(number).await {
                            tracing::warn!(%again, "sandboxes: a failed build stays recorded");
                        }
                        return Err(job_error(error));
                    }
                };
                kept.map_err(|error| JobError::new("internal", Some(error.to_string())))
            })
            .await;
        match started {
            Ok(job) => Ok((number, job)),
            Err(error) => {
                // Never started: nothing of it is kept.
                let _ = self.ports.bases.remove(number).await;
                Err(error.into())
            }
        }
    }

    /// Removes a base image no sandbox uses: its zvol, kernel and initramfs.
    pub async fn remove_base(
        &self,
        number: u32,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        let recorded = self.bases(&facts).await?;
        let base = recorded.into_iter().find(|base| base.number == number).ok_or(SandboxesError::NotFound)?;
        if base.state == BaseState::Building {
            return Err(SandboxesError::Building);
        }
        let users = self.ports.users.users(number).await?;
        if !users.is_empty() {
            return Err(SandboxesError::BaseInUse(users));
        }
        let storage = facts.storage.clone().ok_or(SandboxesError::NotSetUp)?;
        let done = self.ports.host.remove_base(&storage, number, context).await;
        self.audit("sandboxes.image_remove", outcome(&done), &base.name(), actor, context).await;
        done?;
        self.ports.bases.remove(number).await?;
        Ok(())
    }

    /// Whether the storage's pool is gone for good, so that what was on it
    /// need not be looked for: not imported, on no disk here, and `said` so
    /// by who asks, as disks that are only unplugged look the same. Not
    /// imported otherwise, what is asked is refused.
    pub(crate) async fn pool_gone(
        &self,
        storage: &Storage,
        said: bool,
        context: &RequestContext,
    ) -> Result<bool, SandboxesError> {
        if self.pool_here(storage, context).await? {
            return Ok(false);
        }
        if said && self.ports.lost.lost(&storage.pool, context).await? {
            return Ok(true);
        }
        Err(SandboxesError::StorageMissing(Some(storage.pool.clone())))
    }

    /// Whether the storage's pool is imported.
    pub(crate) async fn pool_here(
        &self,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<bool, SandboxesError> {
        Ok(self.ports.host.pools(context).await?.iter().any(|found| found.storage.pool == storage.pool))
    }

    /// Takes the storage off its pool, so that pool can be deleted or the
    /// storage go on another: refused while a sandbox is there, a base
    /// image is on the host, or one is being built. Its dataset and mount
    /// unit go, and the setting with them, and what is still recorded of
    /// base images; the numbers given stay taken. Off a pool that is gone
    /// for good too (`pool_gone`, [`Self::pool_gone`]): what the setting
    /// names, where the host knows of no storage. Audited as `sandboxes.storage_remove`.
    pub async fn remove_storage(
        &self,
        pool_gone: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        let _once = self.setting_up.lock().await;
        let storage = match &facts.storage {
            Some(storage) => storage.clone(),
            None => self.ports.settings.storage().await?.ok_or(SandboxesError::NotSetUp)?,
        };
        let gone = self.pool_gone(&storage, pool_gone, context).await?;
        if facts.storage.is_none() && !gone {
            return Err(SandboxesError::NotSetUp);
        }
        let records = self.records.lock().await;
        if self.building_now().is_some() {
            return Err(SandboxesError::Building);
        }
        let recorded = self.reconcile(&facts, &records).await?;
        // A base recorded that the host lacks holds nothing: it is on no
        // list to be removed from. Where the host cannot say, it may.
        let mut held: Vec<u32> = if gone {
            Vec::new()
        } else if facts.bases_known {
            facts.bases.iter().filter(|found| found.ready).map(|found| found.number).collect()
        } else {
            recorded.iter().map(|base| base.number).collect()
        };
        held.sort_unstable();
        let mut names: Vec<String> =
            self.ports.sandboxes.list().await?.into_iter().map(|sandbox| sandbox.name).collect();
        names.extend(held.into_iter().map(base_name));
        if !names.is_empty() {
            return Err(SandboxesError::StorageInUse(names));
        }
        let done = match facts.storage {
            Some(_) => self.ports.host.remove_storage(&storage, gone, context).await,
            None => Ok(()),
        };
        self.audit("sandboxes.storage_remove", outcome(&done), &storage.pool, actor, context).await;
        done?;
        for base in recorded {
            self.ports.bases.remove(base.number).await?;
        }
        self.ports.settings.clear_storage().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
