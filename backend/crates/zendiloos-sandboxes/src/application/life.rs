//! Use cases of the sandboxes themselves (docs/architecture.md, 4.17):
//! made, started and stopped in jobs, edited, reset and removed; their use;
//! their terminal's windows and their agent's installer; the relay told
//! which run, with their keys.
//!
//! The relay knows a sandbox by its vsock address (CID), which the guest
//! cannot forge (4.18). A CID is given once, kept for the sandbox's life,
//! and given again only once the relay no longer holds it; a sandbox joins
//! the relay's set once its domain runs and leaves it when it stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_jobs::{Job, JobError};
use zendiloos_kernel::{Actor, Outcome, PortError, RequestContext};

use super::checkpoints::DomainMissing;
use super::{HostError, Sandboxes, SandboxesError, job_error, outcome};
use crate::domain::{
    AgentKind, AgentStatus, Counters, DEFAULT_KEEP, Folder, GatewayKey, Key, Load, NAS_RESERVE, Opening,
    Power, Record, Resources, Sandbox, SandboxKeys, Storage, check_folder, check_keep, check_name,
    check_openings, check_run_at_start, memory_fits, next_cid,
};

/// How long a start waits for the guest tools' `Ready` on the terminal's
/// channel: a shell is there in seconds on a NAS, half a minute nested, and
/// a slow disk or a busy machine may take minutes at the first boot.
pub const READY_WAIT: Duration = Duration::from_secs(300);
/// How often the relay is told the running set again, and sandboxes that
/// stopped by themselves are tidied up after.
pub const FOLLOW_EVERY: Duration = Duration::from_secs(30);
/// Windows open at once on one sandbox: the guest takes 16.
pub const WINDOWS_PER_SANDBOX: usize = 16;
/// What a sandbox's job does that starts it.
pub(super) const STARTING: &str = "starting";
/// What a sandbox's job does that copies its folder back.
pub(super) const UNDOING: &str = "undoing";
/// What a sandbox's job is doing while its start waits for the guest's
/// `Ready`: its domain runs, and a stop may end the wait.
pub const BOOTING: &str = "booting";
/// How long a stop waits for a start that waits for its guest to let go.
const GIVE_WAY_WITHIN: Duration = Duration::from_secs(10);

/// The sandboxes as zendiloosd keeps them.
#[async_trait]
pub trait SandboxRepository: Send + Sync {
    /// By name.
    async fn list(&self) -> Result<Vec<Sandbox>, PortError>;
    async fn find(&self, id: &str) -> Result<Option<Sandbox>, PortError>;
    /// False where its name is taken.
    async fn create(&self, sandbox: &Sandbox) -> Result<bool, PortError>;
    /// False where it is gone or its new name is taken.
    async fn update(&self, sandbox: &Sandbox) -> Result<bool, PortError>;
    async fn delete(&self, id: &str) -> Result<bool, PortError>;
}

/// A sandbox as the host keeps it: what it was last defined with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptOnHost {
    pub id: String,
    pub cid: u32,
    /// None where its guest's configuration does not say.
    pub name: Option<String>,
}

/// What libvirt says of the sandboxes and the machine's memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeStats {
    /// Each sandbox's domain's state as `virsh list` says it, by id.
    pub states: BTreeMap<String, String>,
    /// Every sandbox something is kept of on the host, a record here or not.
    pub kept: Vec<KeptOnHost>,
    /// The running ones' counters, by id.
    pub counters: BTreeMap<String, Counters>,
    /// What every running domain was given (VMs' too), the machine's
    /// memory and ZFS's least cache, in bytes.
    pub given_bytes: u64,
    pub memory_bytes: u64,
    pub arc_min_bytes: u64,
}

impl RuntimeStats {
    pub fn power(&self, id: &str) -> Power {
        Power::of_virsh(self.states.get(id).map(String::as_str))
    }
}

/// A sandbox's life on the host, through the system agent.
#[async_trait]
pub trait SandboxRuntime: Send + Sync {
    /// Its account, disks, kernel and domain.
    async fn create(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Its domain defined anew; its disks grown while stopped.
    async fn define(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Its domain started, a read-write folder's checkpoint taken before:
    /// that checkpoint's label.
    async fn start(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<Option<String>, HostError>;
    /// Its domain defined again where libvirt does not know it, only while
    /// its disks are there (a configuration restored onto a NAS installed
    /// afresh): its QEMU account, kernel and the tools disk made where
    /// they are missing, as at a start.
    async fn define_again(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<DomainAgain, HostError>;
    /// ACPI, then destroyed after a minute (at once with `force`); its
    /// virtiofsd, pin and run directory go.
    async fn stop(&self, id: &str, force: bool, context: &RequestContext) -> Result<(), HostError>;
    /// [`SandboxRuntime::stop`] for one no record here knows: it does not
    /// start with the machine again either.
    async fn stop_unrecorded(&self, id: &str, context: &RequestContext) -> Result<(), HostError>;
    /// A paused one goes on; refused where it is not paused.
    async fn resume(&self, id: &str, context: &RequestContext) -> Result<(), HostError>;
    /// A new system disk from `sandbox`'s base.
    async fn reset(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// Everything of it; with its storage's pool gone for good
    /// (`pool_gone`), all but its disks, which went with the pool.
    async fn remove(
        &self,
        id: &str,
        storage: &Storage,
        pool_gone: bool,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    async fn stats(&self, context: &RequestContext) -> Result<RuntimeStats, PortError>;
    /// The end of its serial log.
    async fn serial_log(&self, id: &str, context: &RequestContext) -> Result<String, HostError>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    /// zendiloosd is not connected to the relay.
    #[error("the sandboxes' relay is not running")]
    Absent,
    #[error("the relay refused: {0}")]
    Refused(String),
}

/// Why the relay was not told the running set.
#[derive(Debug, thiserror::Error)]
pub(super) enum TellError {
    /// The sandboxes or their keys could not be read here.
    #[error("the sandboxes' keys cannot be read: {0}")]
    Keys(PortError),
    #[error(transparent)]
    Relay(#[from] RelayError),
}

/// A running sandbox as the relay is told it: its CID, its id, the keys
/// the gateway adds for it, and what is opened to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningSandbox {
    pub cid: u32,
    pub id: String,
    pub anthropic: Option<GatewayKey>,
    pub openai: Option<GatewayKey>,
    pub open: Vec<Opening>,
}

/// The relay's control socket (4.18).
#[async_trait]
pub trait RelayControl: Send + Sync {
    /// zendiloosd is connected to it.
    fn connected(&self) -> bool;
    /// The whole set of running sandboxes with their keys and openings,
    /// and the ports of the NAS's own services, answered `ok`.
    async fn set_running(&self, running: &[RunningSandbox], host_services: &[u16]) -> Result<(), RelayError>;
    /// The CIDs the relay may still hold: those of its last set, as long as
    /// it may have it.
    fn held_cids(&self) -> BTreeSet<u32>;
}

#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("the sandbox did not say it is ready")]
    NotReady,
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// What a window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowOutput {
    Data(Vec<u8>),
    /// The window closed: its program ended, or the sandbox stopped.
    Closed(String),
}

/// What goes to a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowInput {
    Data(Vec<u8>),
    Resize { columns: u16, rows: u16 },
}

/// A window of a sandbox's terminal: a tmux client in the guest. Dropping
/// `input` closes it; the tmux session goes on.
#[derive(Debug)]
pub struct Window {
    pub output: tokio::sync::mpsc::Receiver<WindowOutput>,
    pub input: tokio::sync::mpsc::Sender<WindowInput>,
}

/// The sandboxes' terminal channels: one connection each while it runs,
/// windows over it.
#[async_trait]
pub trait SandboxTerminals: Send + Sync {
    /// Connects, if it is not, and waits up to `within` for the guest's
    /// `Ready`.
    async fn wait_ready(&self, id: &str, within: Duration) -> Result<(), TerminalError>;
    /// A window attached to the tmux session `session`, `columns` × `rows`.
    async fn open_window(
        &self,
        id: &str,
        columns: u16,
        rows: u16,
        session: &str,
    ) -> Result<Window, TerminalError>;
    /// Its connection goes, and its windows close: it stopped.
    fn forget(&self, id: &str);
    /// Where its agent stands, as its guest tools said it last; none before
    /// they said anything, and for a shell only.
    fn agent(&self, id: &str) -> Option<AgentStatus>;
    /// Asks its guest tools to install its agent again, or bring it up to
    /// date.
    async fn install_agent(&self, id: &str) -> Result<(), TerminalError>;
    /// Connects to it where nothing is, so what its guest tools say (where
    /// its agent stands) arrives; waits for nothing.
    async fn follow(&self, id: &str);
}

/// What [`SandboxRuntime::define_again`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainAgain {
    /// libvirt knows it.
    There,
    /// Defined now.
    Defined,
    /// These disks are not there: nothing was defined.
    DisksMissing(Vec<String>),
}

/// A share as a sandbox's folder names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRef {
    pub name: String,
    pub volume: u16,
    /// The pool it is on: its dataset is `<pool>/<name>`.
    pub pool: String,
}

/// Shares, by id.
#[async_trait]
pub trait SandboxShares: Send + Sync {
    async fn locate(&self, share_id: i64) -> Result<Option<ShareRef>, PortError>;
}

/// The accounts zendiloOS manages, which a sandbox may work for.
#[async_trait]
pub trait SandboxAccounts: Send + Sync {
    async fn exists(&self, name: &str) -> Result<bool, PortError>;
}

/// New ids and UUIDs.
pub trait SandboxIds: Send + Sync {
    fn new_id(&self) -> String;
    fn new_uuid(&self) -> String;
}

/// What goes with a sandbox: its checkpoints (a later part), told before
/// the sandbox is forgotten.
#[async_trait]
pub trait SandboxRemoved: Send + Sync {
    async fn removed(&self, sandbox: &Sandbox, context: &RequestContext);
}

/// Nothing goes with a sandbox yet.
pub struct NothingWithIt;

#[async_trait]
impl SandboxRemoved for NothingWithIt {
    async fn removed(&self, _: &Sandbox, _: &RequestContext) {}
}

/// A new sandbox, as asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSandbox {
    pub name: String,
    pub agent: AgentKind,
    /// None: the administrator making it.
    pub account: Option<String>,
    pub folder: Option<Folder>,
    pub resources: Resources,
    pub autostart: bool,
    pub keys: SandboxKeys,
    /// As typed: empty for none.
    pub run_at_start: String,
}

/// A sandbox's settings as they are to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxChange {
    pub name: String,
    pub agent: AgentKind,
    pub account: String,
    pub folder: Option<Folder>,
    pub resources: Resources,
    pub autostart: bool,
    /// Its keys; as they are where `None`.
    pub keys: Option<SandboxKeys>,
    /// As typed: empty for none; as it is where `None`.
    pub run_at_start: Option<String>,
    /// How many of its checkpoints it keeps; as it is where `None`.
    pub checkpoints_keep: Option<u32>,
}

/// A sandbox as the app shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxView {
    pub sandbox: Sandbox,
    pub power: Power,
    /// What a job does with it now: `creating`, `starting`, `booting` (its
    /// domain runs, its start waits for the guest; it may be stopped),
    /// `stopping`, `resetting`, `removing`, `changing`.
    pub busy: Option<&'static str>,
    pub load: Option<Load>,
    /// The share its folder is in, by name.
    pub share: Option<ShareRef>,
    /// Why its last start did not come to a ready guest.
    pub problem: Option<String>,
    /// The keys it uses (each kind names its provider).
    pub keys: Vec<Key>,
    /// Where its agent stands while it runs, as its guest tools said it.
    pub agent: Option<AgentStatus>,
    /// Why libvirt has no domain for it after a configuration was
    /// restored: its disks are gone (it can only be removed), its storage's
    /// pool is not there, or libvirt refused.
    pub missing: Option<DomainMissing>,
    /// The relay goes by its openings as they are (or it does not run).
    pub openings_in_force: bool,
}

/// A sandbox the host has and no record here knows: made after the
/// configuration was backed up that was restored, or its record lost. It
/// can only be stopped and removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unrecorded {
    pub id: String,
    /// The name it was last defined with.
    pub name: Option<String>,
    pub power: Power,
    /// What a job does with it now: `stopping`, `removing`.
    pub busy: Option<&'static str>,
}

impl Unrecorded {
    /// Its name, else its id: what is typed again to remove it.
    pub fn called(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// The sandboxes and what they take of the machine.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxesOverview {
    pub sandboxes: Vec<SandboxView>,
    /// Those the host has and no record here knows.
    pub unrecorded: Vec<Unrecorded>,
    pub running: usize,
    /// What the running sandboxes were given.
    pub sandboxes_memory_bytes: u64,
    /// What every running domain was given, VMs' too.
    pub given_bytes: u64,
    pub host_memory_bytes: u64,
    /// What the NAS keeps: 2 GiB and ZFS's least cache.
    pub reserve_bytes: u64,
    /// The relay is connected: sandboxes can start.
    pub relay: bool,
}

/// What the sandboxes' use cases keep in memory.
#[derive(Default)]
pub(super) struct LifeState {
    /// What a job does with each sandbox.
    busy: Arc<Mutex<BTreeMap<String, &'static str>>>,
    /// The sandboxes the relay is told run, by id, with their CIDs.
    running: Mutex<BTreeMap<String, u32>>,
    /// The counters at the last look, for the CPU's share.
    looked: Mutex<BTreeMap<String, (tokio::time::Instant, Counters)>>,
    /// Why a start did not come to a ready guest.
    problems: Mutex<BTreeMap<String, String>>,
    /// The windows open on each sandbox.
    windows: Arc<Mutex<BTreeMap<String, usize>>>,
    /// One CID given at a time.
    cids: tokio::sync::Mutex<()>,
    /// One running set taken and told the relay at a time, so the relay
    /// never ends with an older one.
    told: tokio::sync::Mutex<()>,
    /// Sandboxes whose openings changed without the relay being told yet.
    untold: Mutex<BTreeSet<String>>,
    /// The starts waiting for their guest's `Ready`, each with what ends
    /// its wait.
    booting: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// Told whenever a job lets go of a sandbox.
    released: Arc<tokio::sync::Notify>,
    /// The connection log's intake: each sandbox's bounds, and when its
    /// oldest entries were last forgotten.
    pub(super) log: Mutex<super::network::LogIntake>,
    /// Sandboxes whose domain could not be defined again, and why.
    pub(super) missing: Mutex<BTreeMap<String, DomainMissing>>,
}

/// A sandbox a job works on: no other job meanwhile.
pub(super) struct Busy {
    busy: Arc<Mutex<BTreeMap<String, &'static str>>>,
    released: Arc<tokio::sync::Notify>,
    id: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
        self.released.notify_waiters();
    }
}

/// A window's place, given back when dropped.
pub struct WindowSeat {
    windows: Arc<Mutex<BTreeMap<String, usize>>>,
    id: String,
}

impl Drop for WindowSeat {
    fn drop(&mut self) {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = windows.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                windows.remove(&self.id);
            }
        }
    }
}

/// A window of a sandbox's terminal, open for one account.
pub struct TerminalWindow {
    pub window: Window,
    /// The sandbox's name, for the window's title.
    pub name: String,
    _seat: WindowSeat,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn internal(error: PortError) -> JobError {
    JobError::new("internal", Some(error.to_string()))
}

impl Sandboxes {
    fn life(&self) -> &LifeState {
        &self.life
    }

    pub(super) fn take(&self, id: &str, what: &'static str) -> Result<Busy, SandboxesError> {
        let mut busy = lock(&self.life().busy);
        if let Some(doing) = busy.get(id) {
            return Err(SandboxesError::Busy(doing));
        }
        busy.insert(id.to_owned(), what);
        Ok(Busy {
            busy: Arc::clone(&self.life().busy),
            released: Arc::clone(&self.life().released),
            id: id.to_owned(),
        })
    }

    pub(super) fn busy_with(&self, id: &str) -> Option<&'static str> {
        lock(&self.life().busy).get(id).copied()
    }

    pub(super) async fn find(&self, id: &str) -> Result<Sandbox, SandboxesError> {
        self.ports.sandboxes.find(id).await?.ok_or(SandboxesError::NotFound)
    }

    /// The storage, which every sandbox's disks are on.
    pub(super) async fn storage_now(&self, context: &RequestContext) -> Result<Storage, SandboxesError> {
        let facts = self.ports.host.facts(context).await?;
        if !facts.installed() {
            return Err(SandboxesError::NotInstalled);
        }
        facts.storage.ok_or(SandboxesError::NotSetUp)
    }

    /// Takes a sandbox that is made for a job doing `what`, then reads its
    /// record: what it says holds for as long as the seat is held.
    pub(super) async fn take_ready(
        &self,
        id: &str,
        what: &'static str,
    ) -> Result<(Sandbox, Busy), SandboxesError> {
        self.ready(id).await?;
        let busy = self.take(id, what)?;
        Ok((self.find(id).await?, busy))
    }

    async fn stats(&self, context: &RequestContext) -> Option<RuntimeStats> {
        match self.ports.runtime.stats(context).await {
            Ok(stats) => Some(stats),
            Err(error) => {
                tracing::warn!(%error, "sandboxes: libvirt cannot say what the sandboxes do");
                None
            }
        }
    }

    pub(super) async fn audit_sandbox(
        &self,
        action: &'static str,
        outcome: Outcome,
        sandbox: &Sandbox,
        actor: &Actor,
        context: &RequestContext,
    ) {
        self.audit(action, outcome, &sandbox.name, actor, context).await;
    }

    /// The view of `sandbox` with what libvirt says, among `keys`.
    async fn view(
        &self,
        sandbox: Sandbox,
        stats: Option<&RuntimeStats>,
        keys: &[Key],
    ) -> Result<SandboxView, SandboxesError> {
        let power = match (sandbox.record, stats) {
            (Record::Creating, _) => Power::Creating,
            (_, Some(stats)) => stats.power(&sandbox.id),
            (_, None) => Power::Unknown,
        };
        let load = match (power, stats.and_then(|stats| stats.counters.get(&sandbox.id))) {
            (Power::Running, Some(now)) => {
                let at = tokio::time::Instant::now();
                let mut looked = lock(&self.life().looked);
                let before = looked.get(&sandbox.id).copied();
                let seconds = before.map_or(0.0, |(then, _)| at.duration_since(then).as_secs_f64());
                let load = Load::of(
                    sandbox.resources.vcpus,
                    before.as_ref().map(|(_, counters)| counters),
                    now,
                    seconds,
                );
                // A look within a second of the last keeps the last one:
                // two pages open never make each other's share meaningless.
                if seconds == 0.0 || seconds >= 1.0 {
                    looked.insert(sandbox.id.clone(), (at, *now));
                }
                Some(load)
            }
            _ => None,
        };
        let share = match &sandbox.folder {
            Some(folder) => self.ports.shares.locate(folder.share_id).await?,
            None => None,
        };
        let used = keys.iter().filter(|key| sandbox.keys.uses(key.id)).cloned().collect();
        let agent = match (power, sandbox.agent) {
            (_, AgentKind::Shell) => None,
            (power, _) if power.on() => self.ports.terminals.agent(&sandbox.id),
            _ => None,
        };
        Ok(SandboxView {
            busy: self.busy_with(&sandbox.id),
            problem: lock(&self.life().problems).get(&sandbox.id).cloned(),
            missing: lock(&self.life().missing).get(&sandbox.id).cloned(),
            openings_in_force: !lock(&self.life().untold).contains(&sandbox.id),
            sandbox,
            power,
            load,
            share,
            keys: used,
            agent,
        })
    }

    /// The sandboxes, what each does and uses, and what they take of the
    /// machine.
    pub async fn list(&self, context: &RequestContext) -> Result<SandboxesOverview, SandboxesError> {
        let stats = self.stats(context).await;
        let keys = self.ports.keys.list().await?;
        let mut views = Vec::new();
        for sandbox in self.ports.sandboxes.list().await? {
            views.push(self.view(sandbox, stats.as_ref(), &keys).await?);
        }
        let running: Vec<&SandboxView> = views.iter().filter(|view| view.power.on()).collect();
        let stats = stats.unwrap_or_default();
        Ok(SandboxesOverview {
            unrecorded: self.unrecorded(&stats, views.iter().map(|view| &view.sandbox)),
            running: running.len(),
            sandboxes_memory_bytes: running.iter().map(|view| view.sandbox.resources.memory_bytes()).sum(),
            given_bytes: stats.given_bytes,
            host_memory_bytes: stats.memory_bytes,
            reserve_bytes: NAS_RESERVE + stats.arc_min_bytes,
            relay: self.ports.relay.connected(),
            sandboxes: views,
        })
    }

    /// What the host has that is none of `recorded`, by name.
    pub(super) fn unrecorded<'a>(
        &self,
        stats: &RuntimeStats,
        recorded: impl Iterator<Item = &'a Sandbox>,
    ) -> Vec<Unrecorded> {
        let mut ids: BTreeSet<&str> = stats.states.keys().map(String::as_str).collect();
        ids.extend(stats.kept.iter().map(|kept| kept.id.as_str()));
        for sandbox in recorded {
            ids.remove(sandbox.id.as_str());
        }
        let mut found: Vec<Unrecorded> = ids
            .into_iter()
            .map(|id| Unrecorded {
                id: id.to_owned(),
                name: stats.kept.iter().find(|kept| kept.id == id).and_then(|kept| kept.name.clone()),
                power: stats.power(id),
                busy: self.busy_with(id),
            })
            .collect();
        found.sort_by(|a, b| (a.called(), &a.id).cmp(&(b.called(), &b.id)));
        found
    }

    /// Takes one the host has and no record here knows, by its id.
    async fn take_unrecorded(
        &self,
        id: &str,
        what: &'static str,
        context: &RequestContext,
    ) -> Result<(Unrecorded, Busy), SandboxesError> {
        let busy = self.take(id, what)?;
        // The host first: one whose record comes or goes meanwhile is
        // never taken for one without.
        let stats = self.ports.runtime.stats(context).await?;
        let recorded = self.ports.sandboxes.list().await?;
        let found = self
            .unrecorded(&stats, recorded.iter())
            .into_iter()
            .find(|found| found.id == id)
            .ok_or(SandboxesError::NotFound)?;
        Ok((found, busy))
    }

    /// Stops a sandbox the host has and no record here knows, in a job
    /// (`sandboxes.stop`); it does not start with the NAS again.
    pub async fn stop_unrecorded(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (found, busy) = self.take_unrecorded(id, "stopping", context).await?;
        let this = self.clone();
        let (who, context, name) = (actor.clone(), context.clone(), found.called().to_owned());
        let job = self
            .ports
            .jobs
            .start("sandboxes.stop", Some(name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("stopping", Some(0.1)).await;
                let done = this.ports.runtime.stop_unrecorded(&found.id, &context).await;
                this.audit("sandboxes.stop", outcome(&done), &name, &who, &context).await;
                done.map_err(job_error)
            })
            .await?;
        Ok(job)
    }

    /// Removes a sandbox the host has and no record here knows, with its
    /// disks, in a job (`sandboxes.remove`); its name (its id where it has
    /// none) is typed again. `pool_gone`: as for [`Self::remove`].
    pub async fn remove_unrecorded(
        &self,
        id: &str,
        confirm: &str,
        pool_gone: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (found, busy) = self.take_unrecorded(id, "removing", context).await?;
        if confirm.trim() != found.called() {
            return Err(SandboxesError::ConfirmationMismatch);
        }
        let storage = self.storage_now(context).await?;
        let gone = self.pool_gone(&storage, pool_gone, context).await?;
        let this = self.clone();
        let (who, context, name) = (actor.clone(), context.clone(), found.called().to_owned());
        let job = self
            .ports
            .jobs
            .start("sandboxes.remove", Some(name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("removing", Some(0.1)).await;
                let done = this.ports.runtime.remove(&found.id, &storage, gone, &context).await;
                this.audit("sandboxes.remove", outcome(&done), &name, &who, &context).await;
                done.map_err(job_error)
            })
            .await?;
        Ok(job)
    }

    pub async fn get(&self, id: &str, context: &RequestContext) -> Result<SandboxView, SandboxesError> {
        let sandbox = self.find(id).await?;
        let stats = self.stats(context).await;
        let keys = self.ports.keys.list().await?;
        self.view(sandbox, stats.as_ref(), &keys).await
    }

    /// The share and folder are there, and the account is one zendiloOS
    /// manages.
    async fn check_places(&self, account: &str, folder: Option<&Folder>) -> Result<(), SandboxesError> {
        if !self.ports.accounts.exists(account).await? {
            return Err(SandboxesError::AccountUnknown(account.to_owned()));
        }
        if let Some(folder) = folder {
            check_folder(&folder.path).map_err(|e| SandboxesError::Invalid(e.0))?;
            if self.ports.shares.locate(folder.share_id).await?.is_none() {
                return Err(SandboxesError::ShareNotFound);
            }
        }
        Ok(())
    }

    /// The CIDs taken: the sandboxes', those the relay may still hold, and
    /// those of sandboxes the host has and no record here knows.
    async fn taken_cids(&self, context: &RequestContext) -> Result<BTreeSet<u32>, SandboxesError> {
        let mut taken: BTreeSet<u32> =
            self.ports.sandboxes.list().await?.iter().map(|sandbox| sandbox.cid).collect();
        taken.extend(self.ports.relay.held_cids());
        taken.extend(lock(&self.life().running).values().copied());
        taken.extend(self.ports.runtime.stats(context).await?.kept.iter().map(|kept| kept.cid));
        Ok(taken)
    }

    /// Makes a sandbox in a job (`sandboxes.create`): from the newest ready
    /// base, its disks, kernel and domain.
    pub async fn create(
        &self,
        request: NewSandbox,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(SandboxView, Job), SandboxesError> {
        let name = check_name(&request.name).map_err(|e| SandboxesError::Invalid(e.0))?;
        let plugin = self.plugin(context).await?;
        if !plugin.facts.installed() {
            return Err(SandboxesError::NotInstalled);
        }
        let storage = plugin.storage.clone().ok_or(SandboxesError::NotSetUp)?;
        let base = plugin
            .bases
            .iter()
            .find(|view| view.newest)
            .map(|view| view.base.number)
            .ok_or(SandboxesError::NoBase)?;
        request
            .resources
            .check(plugin.facts.cores, plugin.facts.memory_bytes)
            .map_err(|e| SandboxesError::Invalid(e.0))?;
        let account = request.account.unwrap_or_else(|| actor.name.clone());
        let mut folder = request.folder;
        if let Some(folder) = &mut folder {
            folder.path = check_folder(&folder.path).map_err(|e| SandboxesError::Invalid(e.0))?;
        }
        self.check_places(&account, folder.as_ref()).await?;
        let run_at_start =
            check_run_at_start(&request.run_at_start).map_err(|e| SandboxesError::Invalid(e.0))?;
        self.check_keys(&request.keys).await?;
        let cids = self.life().cids.lock().await;
        let sandbox = Sandbox {
            id: self.ports.ids.new_id(),
            name,
            agent: request.agent,
            account,
            folder,
            resources: request.resources,
            autostart: request.autostart,
            keys: request.keys,
            run_at_start,
            checkpoints_keep: DEFAULT_KEEP,
            openings: Vec::new(),
            cid: next_cid(&self.taken_cids(context).await?),
            uuid: self.ports.ids.new_uuid(),
            base,
            record: Record::Creating,
            created_at: self.ports.clock.now(),
            started_at: None,
            stopped_at: None,
        };
        match self.ports.sandboxes.create(&sandbox).await {
            Ok(true) => {}
            Ok(false) => return Err(SandboxesError::NameTaken),
            // A key removed since it was checked: the database refused it.
            Err(error) => {
                self.check_keys(&sandbox.keys).await?;
                return Err(error.into());
            }
        }
        drop(cids);
        let busy = self.take(&sandbox.id, "creating")?;
        let this = self.clone();
        let (who, work_context, made) = (actor.clone(), context.clone(), sandbox.clone());
        let started = self
            .ports
            .jobs
            .start("sandboxes.create", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("disks", Some(0.1)).await;
                let done = this.ports.runtime.create(&made, &storage, &work_context).await;
                this.audit_sandbox("sandboxes.create", outcome(&done), &made, &who, &work_context).await;
                if let Err(error) = done {
                    // The agent took back what it made; the record goes too.
                    if let Err(again) = this.ports.sandboxes.delete(&made.id).await {
                        tracing::warn!(%again, "sandboxes: a sandbox that could not be made stays listed");
                    }
                    return Err(job_error(error));
                }
                let ready = Sandbox { record: Record::Ready, ..made };
                this.ports.sandboxes.update(&ready).await.map(drop).map_err(internal)
            })
            .await;
        match started {
            Ok(job) => {
                let keys = self.ports.keys.list().await?;
                Ok((self.view(sandbox, None, &keys).await?, job))
            }
            Err(error) => {
                let _ = self.ports.sandboxes.delete(&sandbox.id).await;
                Err(error.into())
            }
        }
    }

    /// A sandbox made and not busy.
    pub(super) async fn ready(&self, id: &str) -> Result<Sandbox, SandboxesError> {
        let sandbox = self.find(id).await?;
        if sandbox.record == Record::Creating {
            return Err(SandboxesError::Busy("creating"));
        }
        if let Some(doing) = self.busy_with(id) {
            return Err(SandboxesError::Busy(doing));
        }
        Ok(sandbox)
    }

    /// Whether it runs, as libvirt says; refused while libvirt cannot be
    /// asked.
    pub(super) async fn power(
        &self,
        id: &str,
        context: &RequestContext,
    ) -> Result<(Power, RuntimeStats), SandboxesError> {
        let stats = self.ports.runtime.stats(context).await?;
        Ok((stats.power(id), stats))
    }

    /// Tells the relay the set of running sandboxes as it is now, each with
    /// the keys it is given and what is opened to it as they are kept now,
    /// and the ports of the NAS's own services: taken and told by one
    /// caller at a time, so a set taken later is never sent before one
    /// taken earlier.
    pub(super) async fn tell_relay(&self) -> Result<(), TellError> {
        let _told = self.life().told.lock().await;
        let running: Vec<(String, u32)> =
            lock(&self.life().running).iter().map(|(id, cid)| (id.clone(), *cid)).collect();
        let unreadable = TellError::Keys;
        let records = self.ports.sandboxes.list().await.map_err(unreadable)?;
        let mut openings: BTreeMap<String, Vec<Opening>> = BTreeMap::new();
        let chosen: BTreeMap<String, SandboxKeys> = records
            .into_iter()
            .filter(|sandbox| running.iter().any(|(id, _)| *id == sandbox.id))
            .map(|sandbox| {
                openings.insert(sandbox.id.clone(), sandbox.openings);
                (sandbox.id, sandbox.keys)
            })
            .collect();
        let mut keys = self.gateway_keys(&chosen).await.map_err(unreadable)?;
        let set: Vec<RunningSandbox> = running
            .into_iter()
            .map(|(id, cid)| {
                let (anthropic, openai) = keys.remove(&id).unwrap_or_default();
                let open = openings.remove(&id).unwrap_or_default();
                RunningSandbox { cid, id, anthropic, openai, open }
            })
            .collect();
        let services = self.ports.services.ports(&RequestContext::default()).await;
        self.ports.relay.set_running(&set, &services).await?;
        lock(&self.life().untold).clear();
        Ok(())
    }

    /// Starts a sandbox in a job (`sandboxes.start`): its domain started,
    /// the relay told, and the guest's `Ready` waited for.
    pub async fn start(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (sandbox, busy) = self.take_ready(id, STARTING).await?;
        self.not_missing(id)?;
        let storage = self.storage_now(context).await?;
        let (power, stats) = self.power(id, context).await?;
        if power.on() {
            return Err(SandboxesError::Running);
        }
        if !self.ports.relay.connected() {
            return Err(SandboxesError::RelayAbsent);
        }
        if !memory_fits(
            stats.memory_bytes,
            stats.arc_min_bytes,
            stats.given_bytes,
            sandbox.resources.memory_bytes(),
        ) {
            let free =
                stats.memory_bytes.saturating_sub(stats.given_bytes + NAS_RESERVE + stats.arc_min_bytes);
            return Err(SandboxesError::MemoryReserve(format!(
                "{} MiB asked, {} MiB free beside the NAS's {} MiB",
                sandbox.resources.memory_mib,
                free >> 20,
                (NAS_RESERVE + stats.arc_min_bytes) >> 20
            )));
        }
        self.check_places(&sandbox.account, sandbox.folder.as_ref()).await?;
        self.not_copied_back(&sandbox).await?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.start", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                let done = this.start_now(&sandbox, &storage, &progress, &who, &context).await;
                this.audit_sandbox("sandboxes.start", outcome(&done), &sandbox, &who, &context).await;
                done
            })
            .await?;
        Ok(job)
    }

    async fn start_now(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        progress: &zendiloos_jobs::Progress,
        who: &Actor,
        context: &RequestContext,
    ) -> Result<(), JobError> {
        lock(&self.life().problems).remove(&sandbox.id);
        progress.step("domain", Some(0.1)).await;
        // Its start's checkpoints before, to tell one the agent took for a
        // start that then failed.
        let before = self.start_checkpoints(sandbox, context).await;
        let checkpoint = match self.ports.runtime.start(sandbox, storage, context).await {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                self.start_failed(sandbox, before, who, context).await;
                return Err(job_error(error));
            }
        };
        if let Some(label) = checkpoint {
            self.checkpointed(sandbox, &label, Some(who), context).await;
        }
        // Its CID joins the relay's set now that its domain runs.
        lock(&self.life().running).insert(sandbox.id.clone(), sandbox.cid);
        if let Err(error) = self.tell_relay().await {
            lock(&self.life().running).remove(&sandbox.id);
            if let Err(again) = self.ports.runtime.stop(&sandbox.id, true, context).await {
                tracing::warn!(%again, sandbox = %sandbox.id, "sandboxes: a sandbox the relay does not know runs on");
            }
            let code = match error {
                TellError::Keys(_) => "sandbox_keys_unreadable",
                TellError::Relay(_) => "sandbox_relay_absent",
            };
            return Err(JobError::new(code, Some(error.to_string())));
        }
        let mut started = sandbox.clone();
        started.started_at = Some(self.ports.clock.now());
        if let Err(error) = self.ports.sandboxes.update(&started).await {
            tracing::warn!(%error, "sandboxes: when a sandbox started is not kept");
        }
        progress.step("ready", Some(0.3)).await;
        // Its domain runs: a stop may end the wait, and stops it itself.
        lock(&self.life().busy).insert(sandbox.id.clone(), BOOTING);
        let stop = Arc::new(tokio::sync::Notify::new());
        lock(&self.life().booting).insert(sandbox.id.clone(), Arc::clone(&stop));
        let waited = tokio::select! {
            waited = self.ports.terminals.wait_ready(&sandbox.id, READY_WAIT) => Some(waited),
            () = stop.notified() => None,
        };
        lock(&self.life().booting).remove(&sandbox.id);
        match waited {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => {
                lock(&self.life().problems).insert(sandbox.id.clone(), error.to_string());
                Err(JobError::new("sandbox_not_ready", Some(error.to_string())))
            }
            None => Err(JobError::new(
                "sandbox_stopped",
                Some("it was stopped before its guest was ready".into()),
            )),
        }
    }

    /// A start that waits for its guest's `Ready` ends its wait for a stop
    /// and lets go of the sandbox, within [`GIVE_WAY_WITHIN`]; the stop
    /// then takes it. Nothing to do where no start waits.
    async fn give_way(&self, id: &str) -> Result<(), SandboxesError> {
        let Some(stop) = lock(&self.life().booting).get(id).cloned() else { return Ok(()) };
        stop.notify_one();
        let until = tokio::time::Instant::now() + GIVE_WAY_WITHIN;
        loop {
            // Told of every release from here on, also before it is polled.
            let released = self.life().released.notified();
            match self.busy_with(id) {
                None => return Ok(()),
                Some(BOOTING) => {}
                Some(doing) => return Err(SandboxesError::Busy(doing)),
            }
            if tokio::time::timeout_at(until, released).await.is_err() {
                return Err(SandboxesError::Busy(BOOTING));
            }
        }
    }

    /// Stops a sandbox in a job (`sandboxes.stop`): its guest shut down (a
    /// minute at most, then its domain destroyed; at once with `force`),
    /// the relay told. A start that waits for its guest ends first (failed
    /// as `sandbox_stopped`), and the stop takes what it left.
    pub async fn stop(
        &self,
        id: &str,
        force: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        self.find(id).await?;
        self.give_way(id).await?;
        let (sandbox, busy) = self.take_ready(id, "stopping").await?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.stop", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("stopping", Some(0.1)).await;
                let done = this.stop_now(&sandbox, force, &context).await;
                this.audit_sandbox("sandboxes.stop", outcome(&done), &sandbox, &who, &context).await;
                done.map_err(job_error)
            })
            .await?;
        Ok(job)
    }

    async fn stop_now(
        &self,
        sandbox: &Sandbox,
        force: bool,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        self.ports.runtime.stop(&sandbox.id, force, context).await?;
        self.stopped(sandbox).await;
        Ok(())
    }

    /// What follows a sandbox's stop: its terminal's connection goes, the
    /// relay forgets its CID, and when it stopped is kept.
    async fn stopped(&self, sandbox: &Sandbox) {
        self.ports.terminals.forget(&sandbox.id);
        lock(&self.life().problems).remove(&sandbox.id);
        let was = lock(&self.life().running).remove(&sandbox.id);
        if was.is_some()
            && let Err(error) = self.tell_relay().await
        {
            tracing::warn!(%error, "sandboxes: the relay is told again when it is back");
        }
        if let Ok(Some(mut kept)) = self.ports.sandboxes.find(&sandbox.id).await {
            kept.stopped_at = Some(self.ports.clock.now());
            let _ = self.ports.sandboxes.update(&kept).await;
        }
    }

    /// Lets a paused sandbox go on (`sandboxes.resume`): one whose storage
    /// had no space left. Where it still has none, it is paused again at
    /// its next write.
    pub async fn resume(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let (sandbox, _busy) = self.take_ready(id, "resuming").await?;
        if self.power(id, context).await?.0 != Power::Paused {
            return Err(SandboxesError::NotPaused);
        }
        let done = self.ports.runtime.resume(id, context).await;
        self.audit_sandbox("sandboxes.resume", outcome(&done), &sandbox, actor, context).await;
        Ok(done?)
    }

    /// Stops and starts a sandbox again in one job (audited as a stop and a
    /// start).
    pub async fn restart(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (sandbox, busy) = self.take_ready(id, STARTING).await?;
        self.not_missing(id)?;
        let storage = self.storage_now(context).await?;
        if !self.ports.relay.connected() {
            return Err(SandboxesError::RelayAbsent);
        }
        self.not_copied_back(&sandbox).await?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.restart", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("stopping", Some(0.05)).await;
                let stopped = this.stop_now(&sandbox, false, &context).await;
                this.audit_sandbox("sandboxes.stop", outcome(&stopped), &sandbox, &who, &context).await;
                stopped.map_err(job_error)?;
                let done = this.start_now(&sandbox, &storage, &progress, &who, &context).await;
                this.audit_sandbox("sandboxes.start", outcome(&done), &sandbox, &who, &context).await;
                done
            })
            .await?;
        Ok(job)
    }

    /// Gives a stopped sandbox a new system disk from the newest ready base
    /// in a job (`sandboxes.reset`); its home disk and folder stay.
    pub async fn reset(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (sandbox, busy) = self.take_ready(id, "resetting").await?;
        self.not_missing(id)?;
        let plugin = self.plugin(context).await?;
        let storage = plugin.storage.clone().ok_or(SandboxesError::NotSetUp)?;
        let base = plugin
            .bases
            .iter()
            .find(|view| view.newest)
            .map(|view| view.base.number)
            .ok_or(SandboxesError::NoBase)?;
        if self.power(id, context).await?.0.on() {
            return Err(SandboxesError::Running);
        }
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.reset", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("system", Some(0.1)).await;
                let renewed = Sandbox { base, ..sandbox.clone() };
                let done = this.ports.runtime.reset(&renewed, &storage, &context).await;
                this.audit_sandbox("sandboxes.reset", outcome(&done), &sandbox, &who, &context).await;
                done.map_err(job_error)?;
                // As kept now: an edit may have come meanwhile.
                let mut kept = this
                    .find(&sandbox.id)
                    .await
                    .map_err(|e| JobError::new("internal", Some(e.to_string())))?;
                kept.base = base;
                this.ports.sandboxes.update(&kept).await.map(drop).map_err(internal)
            })
            .await?;
        Ok(job)
    }

    /// Removes a sandbox in a job (`sandboxes.remove`): powered off, its
    /// domain, disks, kernel, account and units gone, then its record; its
    /// name is typed again. A sandbox whose making was cut off goes too, and
    /// one whose storage's pool is gone for good, where `pool_gone` says it
    /// is (its disks are not looked for).
    pub async fn remove(
        &self,
        id: &str,
        confirm: &str,
        pool_gone: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let sandbox = self.find(id).await?;
        if confirm.trim() != sandbox.name {
            return Err(SandboxesError::ConfirmationMismatch);
        }
        let storage = match self.ports.settings.storage().await? {
            Some(storage) => storage,
            None => self.storage_now(context).await?,
        };
        let busy = self.take(id, "removing")?;
        let gone = self.pool_gone(&storage, pool_gone, context).await?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("sandboxes.remove", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("removing", Some(0.1)).await;
                let done = this.ports.runtime.remove(&sandbox.id, &storage, gone, &context).await;
                this.audit_sandbox("sandboxes.remove", outcome(&done), &sandbox, &who, &context).await;
                done.map_err(job_error)?;
                this.stopped(&sandbox).await;
                this.ports.removed.removed(&sandbox, &context).await;
                lock(&this.life().looked).remove(&sandbox.id);
                this.forget_missing(&sandbox.id);
                // Its CID is free once no record has it; the relay was told
                // it stopped.
                this.ports.sandboxes.delete(&sandbox.id).await.map(drop).map_err(internal)
            })
            .await?;
        Ok(job)
    }

    /// Changes a sandbox's settings (`sandboxes.edit`): its name, agent,
    /// account and whether it starts with the NAS at any time; its
    /// resources and folder only while it is stopped. Its domain is defined
    /// anew, for its next start.
    pub async fn edit(
        &self,
        id: &str,
        change: SandboxChange,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<SandboxView, SandboxesError> {
        let (before, busy) = self.take_ready(id, "changing").await?;
        self.not_missing(id)?;
        let name = check_name(&change.name).map_err(|e| SandboxesError::Invalid(e.0))?;
        let keep = match change.checkpoints_keep {
            Some(keep) => check_keep(keep).map_err(|e| SandboxesError::Invalid(e.0))?,
            None => before.checkpoints_keep,
        };
        let storage = self.storage_now(context).await?;
        let facts = self.ports.host.facts(context).await?;
        change.resources.check(facts.cores, facts.memory_bytes).map_err(|e| SandboxesError::Invalid(e.0))?;
        if change.resources.shrinks(&before.resources) {
            return Err(SandboxesError::Invalid("a sandbox's disks only grow".into()));
        }
        let mut folder = change.folder;
        if let Some(folder) = &mut folder {
            folder.path = check_folder(&folder.path).map_err(|e| SandboxesError::Invalid(e.0))?;
        }
        self.check_places(&change.account, folder.as_ref()).await?;
        let (power, _) = self.power(id, context).await?;
        if power.on() && (change.resources != before.resources || folder != before.folder) {
            return Err(SandboxesError::Running);
        }
        let run_at_start = match &change.run_at_start {
            Some(text) => check_run_at_start(text).map_err(|e| SandboxesError::Invalid(e.0))?,
            None => before.run_at_start.clone(),
        };
        let keys = change.keys.unwrap_or(before.keys);
        self.check_keys(&keys).await?;
        let after = Sandbox {
            name,
            agent: change.agent,
            account: change.account,
            folder,
            resources: change.resources,
            autostart: change.autostart,
            keys,
            run_at_start,
            checkpoints_keep: keep,
            ..before.clone()
        };
        if after.name != before.name
            && self
                .ports
                .sandboxes
                .list()
                .await?
                .iter()
                .any(|other| other.id != after.id && other.name == after.name)
        {
            return Err(SandboxesError::NameTaken);
        }
        let done = match self.ports.runtime.define(&after, &storage, context).await {
            Err(error) => Err(error.into()),
            Ok(()) => self.keep_edit(&before, &after, &storage, context).await,
        };
        self.audit_sandbox("sandboxes.edit", outcome(&done), &after, actor, context).await;
        done?;
        drop(busy);
        // Its keys reach the relay at once while it runs; the rest counts
        // from its next start.
        if after.keys != before.keys
            && lock(&self.life().running).contains_key(id)
            && let Err(error) = self.tell_relay().await
        {
            tracing::warn!(%error, "sandboxes: the relay gets the sandbox's keys when it is back");
        }
        if after.checkpoints_keep < before.checkpoints_keep {
            self.prune(&after, None, context).await;
        }
        self.get(id, context).await
    }

    /// Sets what is opened to a sandbox although the relay's rules close it
    /// (`sandboxes.openings`): hosts and networks in the LAN, the NAS itself
    /// on a port named, at any time. The relay alone decides on them (the
    /// guest passes the LAN to it): while the sandbox runs, it takes them at
    /// once. Where it did not (one taken away still counts there), the view
    /// says so ([`SandboxView::openings_in_force`]) until it did: it is told
    /// again every [`FOLLOW_EVERY`].
    pub async fn set_openings(
        &self,
        id: &str,
        texts: &[String],
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<SandboxView, SandboxesError> {
        let openings = check_openings(texts).map_err(|e| SandboxesError::Invalid(e.0))?;
        let (before, busy) = self.take_ready(id, "changing").await?;
        self.not_missing(id)?;
        let after = Sandbox { openings, ..before.clone() };
        let done = match self.ports.sandboxes.update(&after).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(SandboxesError::NotFound),
            Err(error) => Err(error.into()),
        };
        self.audit_sandbox("sandboxes.openings", outcome(&done), &after, actor, context).await;
        done?;
        drop(busy);
        // Told also where they are as they were: they may not have reached
        // the relay the last time.
        if lock(&self.life().running).contains_key(id)
            && let Err(error) = self.tell_relay().await
        {
            tracing::warn!(%error, "sandboxes: the relay gets the sandbox's openings when it is back");
            lock(&self.life().untold).insert(id.to_owned());
        }
        self.get(id, context).await
    }

    /// Keeps an edited sandbox's record, its domain already defined anew;
    /// refused (its name taken meanwhile, or a key it names removed since
    /// it was checked, which the database refuses), the domain is defined
    /// as it was and the refusal answered as the checks answer it.
    async fn keep_edit(
        &self,
        before: &Sandbox,
        after: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let kept = self.ports.sandboxes.update(after).await;
        if matches!(kept, Ok(true)) {
            return Ok(());
        }
        if let Err(again) = self.ports.runtime.define(before, storage, context).await {
            tracing::warn!(%again, sandbox = %after.id, "sandboxes: a sandbox's domain stays as it was edited");
        }
        match kept {
            Ok(_) => Err(SandboxesError::NameTaken),
            Err(error) => {
                self.check_keys(&after.keys).await?;
                Err(error.into())
            }
        }
    }

    /// Asks a running sandbox's guest tools to run its agent's installer
    /// again: after a failure, or over one that is there to repair it
    /// (`sandboxes.agent_install`).
    pub async fn install_agent(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let sandbox = self.find(id).await?;
        if sandbox.agent == AgentKind::Shell {
            return Err(SandboxesError::NoAgent);
        }
        if self.power(id, context).await?.0 != Power::Running {
            return Err(SandboxesError::NotRunning);
        }
        if let Some(doing) = self.busy_with(id) {
            return Err(SandboxesError::Busy(doing));
        }
        let asked = self.ports.terminals.install_agent(id).await;
        self.audit_sandbox("sandboxes.agent_install", outcome(&asked), &sandbox, actor, context).await;
        asked.map_err(|error| match error {
            TerminalError::Port(error) => SandboxesError::Port(error),
            other => SandboxesError::Refused(other.to_string()),
        })
    }

    /// The end of a sandbox's serial log, from its last start.
    pub async fn serial_log(&self, id: &str, context: &RequestContext) -> Result<String, SandboxesError> {
        let sandbox = self.find(id).await?;
        Ok(self.ports.runtime.serial_log(&sandbox.id, context).await?)
    }

    /// Opens a window of a running sandbox's terminal (`sandboxes.terminal`),
    /// attached to the tmux session `session`.
    pub async fn open_terminal(
        &self,
        id: &str,
        columns: u16,
        rows: u16,
        session: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<TerminalWindow, SandboxesError> {
        let sandbox = self.find(id).await?;
        if sandbox.record == Record::Creating {
            return Err(SandboxesError::Busy("creating"));
        }
        if self.power(id, context).await?.0 != Power::Running {
            return Err(SandboxesError::NotRunning);
        }
        let seat = {
            let mut windows = lock(&self.life().windows);
            let count = windows.entry(id.to_owned()).or_insert(0);
            if *count >= WINDOWS_PER_SANDBOX {
                return Err(SandboxesError::Refused(format!(
                    "{WINDOWS_PER_SANDBOX} windows are open on this sandbox already; close one first"
                )));
            }
            *count += 1;
            WindowSeat { windows: Arc::clone(&self.life().windows), id: id.to_owned() }
        };
        let opened = self.ports.terminals.open_window(id, columns, rows, session).await;
        self.audit_sandbox("sandboxes.terminal", outcome(&opened), &sandbox, actor, context).await;
        let window = opened.map_err(|error| match error {
            TerminalError::Port(error) => SandboxesError::Port(error),
            other => SandboxesError::Refused(other.to_string()),
        })?;
        Ok(TerminalWindow { window, name: sandbox.name, _seat: seat })
    }

    /// Once a round: the running set from libvirt (sandboxes the agent
    /// started with the NAS, guests that powered off by themselves), the
    /// relay told it, and what a sandbox that stopped by itself left (its
    /// virtiofsd, pin and run directory) taken away.
    pub async fn follow_once(&self, context: &RequestContext) {
        let Some(stats) = self.stats(context).await else { return };
        let Ok(sandboxes) = self.ports.sandboxes.list().await else { return };
        let mut ended = Vec::new();
        let mut joined = Vec::new();
        {
            let mut running = lock(&self.life().running);
            for sandbox in &sandboxes {
                let busy = self.busy_with(&sandbox.id).is_some();
                match stats.power(&sandbox.id) {
                    Power::Running | Power::Paused if !busy => {
                        if running.insert(sandbox.id.clone(), sandbox.cid).is_none() {
                            joined.push(sandbox.clone());
                        }
                    }
                    Power::Stopped | Power::Missing if !busy && running.contains_key(&sandbox.id) => {
                        ended.push(sandbox.clone());
                    }
                    _ => {}
                }
            }
            running.retain(|id, _| sandboxes.iter().any(|sandbox| &sandbox.id == id));
        }
        if let Err(error) = self.tell_relay().await {
            tracing::debug!(%error, "sandboxes: the relay is told the running set when it is back");
        }
        // What the guest tools of those that run say (where their agent
        // stands) arrives also after zendiloosd started again.
        let followed: Vec<String> = lock(&self.life().running).keys().cloned().collect();
        for id in followed {
            if self.busy_with(&id).is_none() {
                self.ports.terminals.follow(&id).await;
            }
        }
        // Started without a job (with the NAS, by the agent, which took its
        // checkpoint): that checkpoint is audited and its retention follows.
        for sandbox in joined {
            self.joined(&sandbox, context).await;
        }
        for sandbox in ended {
            // Started again, stopped or removed meanwhile: its job has it.
            let Ok(_busy) = self.take(&sandbox.id, "following") else { continue };
            match self.power(&sandbox.id, context).await {
                Ok((Power::Stopped | Power::Missing, _)) => {}
                _ => continue,
            }
            if !lock(&self.life().running).contains_key(&sandbox.id) {
                continue;
            }
            tracing::info!(sandbox = %sandbox.id, "sandboxes: a sandbox stopped by itself");
            if let Err(error) = self.ports.runtime.stop(&sandbox.id, true, context).await {
                tracing::warn!(%error, sandbox = %sandbox.id, "sandboxes: what a stopped sandbox left stays");
            }
            self.stopped(&sandbox).await;
        }
    }

    /// Follows the sandboxes for as long as zendiloosd runs: at once, then
    /// every [`FOLLOW_EVERY`].
    pub async fn follow(&self) {
        let context = RequestContext::default();
        let mut every = tokio::time::interval(FOLLOW_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            self.follow_once(&context).await;
        }
    }

    /// The names of the sandboxes whose folder is in the share `share_id`.
    pub async fn using_share(&self, share_id: i64) -> Result<Vec<String>, SandboxesError> {
        Ok(self
            .ports
            .sandboxes
            .list()
            .await?
            .into_iter()
            .filter(|sandbox| sandbox.folder.as_ref().is_some_and(|folder| folder.share_id == share_id))
            .map(|sandbox| sandbox.name)
            .collect())
    }
}

#[cfg(test)]
#[path = "life_tests.rs"]
mod tests;
