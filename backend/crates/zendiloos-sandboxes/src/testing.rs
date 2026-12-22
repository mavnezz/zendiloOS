//! In-memory adapters for the sandboxes' ports, for tests here and in the
//! API crate.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zendiloos_jobs::testing::{FixedClock, MemoryJobs};
use zendiloos_kernel::{AuditEntry, AuditLog, PortError, RequestContext, Timestamp};

use crate::application::{
    BaseBuilt, BaseOnHost, BaseRepository, BaseUsers, CheckpointFound, CheckpointHost, ConnectionLog,
    DomainAgain, FolderPlace, HostError, HostFacts, HostServices, KeptOnHost, KeyChange, KeyRemoval,
    KeyRepository, Lines, LostPools, NothingWithIt, RelayControl, RelayError, RunningSandbox, RuntimeStats,
    SandboxAccounts, SandboxHost, SandboxIds, SandboxPool, SandboxRepository, SandboxRuntime, SandboxShares,
    SandboxTerminals, Sandboxes, SandboxesPorts, SettingsRepository, ShareRef, TerminalError, Undone, Window,
    WindowInput, WindowOutput,
};
use crate::domain::{
    AgentStatus, Base, Change, ChangeKind, Changes, CheckpointWhy, Counters, GatewayKey, Key, KeyKind,
    KeySecret, LogEntry, LogQuery, LogRetention, Logged, LostWhy, Outcome, Sandbox, Storage,
};

/// The bases kept, the highest number ever saved, and a hold the next
/// listing waits for (taken by it), if one is there.
#[derive(Default)]
pub struct MemoryBases(
    pub Mutex<BTreeMap<u32, Base>>,
    pub Mutex<u32>,
    pub Mutex<Option<Arc<tokio::sync::Notify>>>,
);

#[async_trait]
impl BaseRepository for MemoryBases {
    async fn list(&self) -> Result<Vec<Base>, PortError> {
        let hold = self.2.lock().unwrap().take();
        if let Some(hold) = hold {
            hold.notified().await;
        }
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }

    async fn save(&self, base: &Base) -> Result<(), PortError> {
        self.0.lock().unwrap().insert(base.number, base.clone());
        let mut last = self.1.lock().unwrap();
        *last = (*last).max(base.number);
        Ok(())
    }

    async fn remove(&self, number: u32) -> Result<bool, PortError> {
        Ok(self.0.lock().unwrap().remove(&number).is_some())
    }

    async fn last_number(&self) -> Result<u32, PortError> {
        Ok(*self.1.lock().unwrap())
    }
}

#[derive(Default)]
pub struct MemorySettings(pub Mutex<Option<Storage>>);

#[async_trait]
impl SettingsRepository for MemorySettings {
    async fn storage(&self) -> Result<Option<Storage>, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }

    async fn set_storage(&self, storage: &Storage) -> Result<(), PortError> {
        *self.0.lock().unwrap() = Some(storage.clone());
        Ok(())
    }

    async fn clear_storage(&self) -> Result<(), PortError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// The sandboxes using each base, by name.
#[derive(Default)]
pub struct FakeUsers(pub Mutex<BTreeMap<u32, Vec<String>>>);

#[async_trait]
impl BaseUsers for FakeUsers {
    async fn users(&self, number: u32) -> Result<Vec<String>, PortError> {
        Ok(self.0.lock().unwrap().get(&number).cloned().unwrap_or_default())
    }
}

/// An amd64 machine with KVM and 16 GiB, the pools `tank` (volume 1) and
/// `cold` (volume 2), nothing of the plugin installed. Installing, setting
/// up and building do what the agent would; a build fails while `fails`
/// holds a reason, and answers only once `hold` is notified, if one is
/// there.
pub struct FakeHost {
    pub facts: Mutex<HostFacts>,
    pub pools: Mutex<Vec<SandboxPool>>,
    pub fails: Mutex<Option<String>>,
    pub hold: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The bases removed, by number.
    pub removed: Mutex<Vec<u32>>,
    /// The storage was taken off its pool, how many times.
    pub storage_removed: Mutex<u32>,
}

/// The pools that are gone for good.
#[derive(Default)]
pub struct FakeLost(pub Mutex<BTreeSet<String>>);

#[async_trait]
impl LostPools for FakeLost {
    async fn lost(&self, pool: &str, _: &RequestContext) -> Result<bool, PortError> {
        Ok(self.0.lock().unwrap().contains(pool))
    }
}

/// The packages the plugin brings on amd64.
pub const PACKAGES: [&str; 7] = [
    "libvirt-daemon",
    "libvirt-clients",
    "qemu-system-x86",
    "virtiofsd",
    "mmdebstrap",
    "e2fsprogs",
    "qemu-system-data",
];

impl Default for FakeHost {
    fn default() -> Self {
        let pool = |name: &str, volume| SandboxPool {
            storage: Storage { pool: name.into(), volume },
            health: "online".into(),
            used_bytes: 1 << 30,
            available_bytes: 100 << 30,
        };
        Self {
            facts: Mutex::new(HostFacts {
                architecture: "amd64".into(),
                kvm: true,
                cpu_virtualization: Some("vmx".into()),
                vsock: true,
                cores: 8,
                memory_bytes: 16 << 30,
                missing: PACKAGES.iter().map(|package| (*package).to_owned()).collect(),
                relay: false,
                relay_enabled: false,
                qemu_folder_overridden: false,
                ssh_generator_masked: false,
                storage: None,
                bases: Vec::new(),
                bases_known: true,
                unused_storage: Vec::new(),
            }),
            pools: Mutex::new(vec![pool("tank", 1), pool("cold", 2)]),
            fails: Mutex::default(),
            hold: Mutex::default(),
            removed: Mutex::default(),
            storage_removed: Mutex::default(),
        }
    }
}

impl FakeHost {
    /// As after the plugin's installation and its storage on `tank`.
    pub fn set_up(&self) {
        let mut facts = self.facts.lock().unwrap();
        installed(&mut facts);
        facts.storage = Some(Storage { pool: "tank".into(), volume: 1 });
    }
}

/// The packages there and the host prepared, as the installation leaves it.
fn installed(facts: &mut HostFacts) {
    facts.missing.clear();
    facts.relay = true;
    facts.relay_enabled = true;
    facts.qemu_folder_overridden = true;
    facts.ssh_generator_masked = true;
}

#[async_trait]
impl SandboxHost for FakeHost {
    async fn facts(&self, _: &RequestContext) -> Result<HostFacts, PortError> {
        Ok(self.facts.lock().unwrap().clone())
    }

    async fn pools(&self, _: &RequestContext) -> Result<Vec<SandboxPool>, PortError> {
        Ok(self.pools.lock().unwrap().clone())
    }

    async fn install(&self, _: &RequestContext) -> Result<(), HostError> {
        installed(&mut self.facts.lock().unwrap());
        Ok(())
    }

    async fn set_up_storage(&self, storage: &Storage, _: &RequestContext) -> Result<(), HostError> {
        self.facts.lock().unwrap().storage = Some(storage.clone());
        Ok(())
    }

    async fn build_base(
        &self,
        _: &Storage,
        number: u32,
        lines: &dyn Lines,
        _: &RequestContext,
    ) -> Result<BaseBuilt, HostError> {
        lines.line("I: downloading packages with apt...");
        let hold = self.hold.lock().unwrap().clone();
        if let Some(hold) = hold {
            hold.notified().await;
        }
        if let Some(reason) = self.fails.lock().unwrap().clone() {
            return Err(HostError::Failed(reason));
        }
        lines.line("I: success in 214.3260 seconds");
        self.facts.lock().unwrap().bases.push(BaseOnHost {
            number,
            ready: true,
            bytes: 812 << 20,
            clones: 0,
        });
        Ok(BaseBuilt { debian: "13.2".into(), kernel: "6.12.57+deb13-cloud-amd64".into(), bytes: 812 << 20 })
    }

    async fn remove_base(&self, _: &Storage, number: u32, _: &RequestContext) -> Result<(), HostError> {
        self.facts.lock().unwrap().bases.retain(|base| base.number != number);
        self.removed.lock().unwrap().push(number);
        Ok(())
    }

    async fn remove_storage(&self, _: &Storage, gone: bool, _: &RequestContext) -> Result<(), HostError> {
        let mut facts = self.facts.lock().unwrap();
        if !gone && !facts.bases_known {
            return Err(HostError::Failed("the pool is not imported".into()));
        }
        if !facts.bases.is_empty() {
            return Err(HostError::Refused("a zvol is on the sandboxes' storage".into()));
        }
        facts.storage = None;
        *self.storage_removed.lock().unwrap() += 1;
        Ok(())
    }
}

#[derive(Default)]
pub struct MemoryAudit(pub Mutex<Vec<AuditEntry>>);

impl MemoryAudit {
    pub fn actions(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().iter().map(|entry| entry.action).collect()
    }
}

#[async_trait]
impl AuditLog for MemoryAudit {
    async fn record(&self, entry: AuditEntry) -> Result<(), PortError> {
        self.0.lock().unwrap().push(entry);
        Ok(())
    }
}

/// The sandboxes kept, by id; and, where set, the keys they may name: a
/// write naming one that is not there fails, as the database's foreign key
/// refuses it.
#[derive(Default)]
pub struct MemorySandboxes(pub Mutex<BTreeMap<String, Sandbox>>, pub Mutex<Option<Arc<MemoryKeys>>>);

impl MemorySandboxes {
    /// The database's refusal of a key that is not there.
    fn keys_there(&self, sandbox: &Sandbox) -> Result<(), PortError> {
        let Some(keys) = self.1.lock().unwrap().clone() else { return Ok(()) };
        let kept = keys.0.lock().unwrap();
        if sandbox.keys.chosen().all(|(_, id)| kept.contains_key(&id)) {
            Ok(())
        } else {
            Err(PortError::new("sandboxes", std::io::Error::other("FOREIGN KEY constraint failed")))
        }
    }
}

#[async_trait]
impl SandboxRepository for MemorySandboxes {
    async fn list(&self) -> Result<Vec<Sandbox>, PortError> {
        let mut all: Vec<Sandbox> = self.0.lock().unwrap().values().cloned().collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    async fn find(&self, id: &str) -> Result<Option<Sandbox>, PortError> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    async fn create(&self, sandbox: &Sandbox) -> Result<bool, PortError> {
        self.keys_there(sandbox)?;
        let mut all = self.0.lock().unwrap();
        if all.values().any(|other| other.name == sandbox.name) {
            return Ok(false);
        }
        all.insert(sandbox.id.clone(), sandbox.clone());
        Ok(true)
    }

    async fn update(&self, sandbox: &Sandbox) -> Result<bool, PortError> {
        self.keys_there(sandbox)?;
        let mut all = self.0.lock().unwrap();
        if !all.contains_key(&sandbox.id)
            || all.values().any(|other| other.id != sandbox.id && other.name == sandbox.name)
        {
            return Ok(false);
        }
        all.insert(sandbox.id.clone(), sandbox.clone());
        Ok(true)
    }

    async fn delete(&self, id: &str) -> Result<bool, PortError> {
        Ok(self.0.lock().unwrap().remove(id).is_some())
    }
}

/// libvirt and the agent: each sandbox's domain's state by id, what was
/// asked, in order (`create <id>`, `start <id>`, …), and a failure for the
/// next call of a kind where `fails` names it.
pub struct FakeRuntime {
    pub states: Mutex<BTreeMap<String, String>>,
    pub calls: Mutex<Vec<String>>,
    pub fails: Mutex<BTreeMap<&'static str, String>>,
    /// What every running domain was given besides the sandboxes, and the
    /// machine's memory: 16 GiB, 1 GiB of it ZFS's least cache.
    pub others_given: Mutex<u64>,
    pub memory: u64,
    pub arc_min: u64,
    /// The CPU time each running sandbox's counters say.
    pub cpu_time_ns: Mutex<u64>,
    pub log: String,
    /// The shares' snapshots, which a start of a read-write folder adds to.
    pub checkpoints: Arc<FakeCheckpoints>,
    /// What the host keeps of sandboxes, besides their domains.
    pub kept: Mutex<Vec<KeptOnHost>>,
    /// The domains' states the next look finds, once: what was true a
    /// moment before.
    pub stale_states: Mutex<Option<BTreeMap<String, String>>>,
    /// Sandboxes whose disks are not there to define them again.
    pub disks_gone: Mutex<BTreeSet<String>>,
    /// The sandboxes as their domains were defined, in order.
    pub defined: Mutex<Vec<Sandbox>>,
}

impl Default for FakeRuntime {
    fn default() -> Self {
        Self {
            states: Mutex::default(),
            calls: Mutex::default(),
            fails: Mutex::default(),
            others_given: Mutex::default(),
            memory: 16 << 30,
            arc_min: 1 << 30,
            cpu_time_ns: Mutex::default(),
            log: "[  OK  ] Reached target multi-user.target\n".into(),
            checkpoints: Arc::default(),
            kept: Mutex::default(),
            stale_states: Mutex::default(),
            disks_gone: Mutex::default(),
            defined: Mutex::default(),
        }
    }
}

impl FakeRuntime {
    fn called(&self, kind: &'static str, id: &str) -> Result<(), HostError> {
        self.calls.lock().unwrap().push(format!("{kind} {id}"));
        match self.fails.lock().unwrap().remove(kind) {
            Some(reason) => Err(HostError::Failed(reason)),
            None => Ok(()),
        }
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub fn state(&self, id: &str) -> Option<String> {
        self.states.lock().unwrap().get(id).cloned()
    }
}

#[async_trait]
impl SandboxRuntime for FakeRuntime {
    async fn create(&self, sandbox: &Sandbox, _: &Storage, _: &RequestContext) -> Result<(), HostError> {
        self.called("create", &sandbox.id)?;
        self.states.lock().unwrap().insert(sandbox.id.clone(), "shut off".into());
        Ok(())
    }

    async fn define(&self, sandbox: &Sandbox, _: &Storage, _: &RequestContext) -> Result<(), HostError> {
        self.called("define", &sandbox.id)?;
        self.defined.lock().unwrap().push(sandbox.clone());
        Ok(())
    }

    async fn start(
        &self,
        sandbox: &Sandbox,
        _: &Storage,
        _: &RequestContext,
    ) -> Result<Option<String>, HostError> {
        self.called("start", &sandbox.id)?;
        let checkpoint = sandbox
            .folder
            .as_ref()
            .filter(|folder| !folder.read_only)
            .map(|_| self.checkpoints.add(&sandbox.id, Some(CheckpointWhy::Start)));
        // A start that fails once its checkpoint was taken (libvirt refused).
        if let Some(reason) = self.fails.lock().unwrap().remove("after-checkpoint") {
            return Err(HostError::Failed(reason));
        }
        self.states.lock().unwrap().insert(sandbox.id.clone(), "running".into());
        Ok(checkpoint)
    }

    async fn define_again(
        &self,
        sandbox: &Sandbox,
        _: &Storage,
        _: &RequestContext,
    ) -> Result<DomainAgain, HostError> {
        self.called("define-again", &sandbox.id)?;
        if self.states.lock().unwrap().contains_key(&sandbox.id) {
            return Ok(DomainAgain::There);
        }
        if self.disks_gone.lock().unwrap().contains(&sandbox.id) {
            return Ok(DomainAgain::DisksMissing(vec![format!("{}-home", sandbox.id)]));
        }
        self.states.lock().unwrap().insert(sandbox.id.clone(), "shut off".into());
        Ok(DomainAgain::Defined)
    }

    async fn stop(&self, id: &str, force: bool, _: &RequestContext) -> Result<(), HostError> {
        self.called(if force { "force-stop" } else { "stop" }, id)?;
        if let Some(state) = self.states.lock().unwrap().get_mut(id) {
            *state = "shut off".into();
        }
        Ok(())
    }

    async fn stop_unrecorded(&self, id: &str, _: &RequestContext) -> Result<(), HostError> {
        self.called("stop-unrecorded", id)?;
        if let Some(state) = self.states.lock().unwrap().get_mut(id) {
            *state = "shut off".into();
        }
        Ok(())
    }

    async fn resume(&self, id: &str, _: &RequestContext) -> Result<(), HostError> {
        self.called("resume", id)?;
        self.states.lock().unwrap().insert(id.to_owned(), "running".into());
        Ok(())
    }

    async fn reset(&self, sandbox: &Sandbox, _: &Storage, _: &RequestContext) -> Result<(), HostError> {
        self.called("reset", &format!("{} base-{}", sandbox.id, sandbox.base))
    }

    async fn remove(&self, id: &str, _: &Storage, gone: bool, _: &RequestContext) -> Result<(), HostError> {
        self.called(if gone { "remove-gone" } else { "remove" }, id)?;
        self.states.lock().unwrap().remove(id);
        self.kept.lock().unwrap().retain(|kept| kept.id != id);
        Ok(())
    }

    async fn stats(&self, _: &RequestContext) -> Result<RuntimeStats, PortError> {
        let stale = self.stale_states.lock().unwrap().take();
        let states = stale.unwrap_or_else(|| self.states.lock().unwrap().clone());
        let cpu = *self.cpu_time_ns.lock().unwrap();
        let running: Vec<&String> =
            states.iter().filter(|(_, state)| *state == "running").map(|(id, _)| id).collect();
        Ok(RuntimeStats {
            counters: running
                .iter()
                .map(|id| {
                    let counters = Counters {
                        cpu_time_ns: Some(cpu),
                        memory_available_kib: Some(4 << 20),
                        memory_usable_kib: Some(3 << 20),
                        ..Counters::default()
                    };
                    ((*id).clone(), counters)
                })
                .collect(),
            given_bytes: running.len() as u64 * (4 << 30) + *self.others_given.lock().unwrap(),
            memory_bytes: self.memory,
            arc_min_bytes: self.arc_min,
            kept: self.kept.lock().unwrap().clone(),
            states,
        })
    }

    async fn serial_log(&self, id: &str, _: &RequestContext) -> Result<String, HostError> {
        self.called("serial-log", id)?;
        Ok(self.log.clone())
    }
}

/// The shares' snapshots that name sandboxes (on one share): labels counted
/// up by the second, what was asked in order (`take <id> <why>`,
/// `release <id> <label>`, `changes <label> <limit>`, `undo <id> <label>`),
/// and a failure for the next call of a kind where `fails` names it.
#[derive(Default)]
pub struct FakeCheckpoints {
    pub found: Mutex<Vec<CheckpointFound>>,
    pub calls: Mutex<Vec<String>>,
    pub fails: Mutex<BTreeMap<&'static str, String>>,
    /// A refusal (before anything changed) for the next call of a kind.
    pub refuses: Mutex<BTreeMap<&'static str, String>>,
    taken: Mutex<i64>,
}

impl FakeCheckpoints {
    /// One more, named for `sandbox`: its label.
    pub fn add(&self, sandbox: &str, why: Option<CheckpointWhy>) -> String {
        let mut taken = self.taken.lock().unwrap();
        *taken += 1;
        let label = format!("zdl-2026-12-07_10.{:02}.{:02}", *taken / 60, *taken % 60);
        self.found.lock().unwrap().push(CheckpointFound {
            label: label.clone(),
            taken_at: zendiloos_kernel::Timestamp::from_unix_seconds(1_796_000_000 + *taken),
            used_bytes: 4096,
            sandbox: sandbox.to_owned(),
            why,
        });
        label
    }

    /// The labels of `sandbox`'s, the oldest first.
    pub fn labels(&self, sandbox: &str) -> Vec<String> {
        self.found
            .lock()
            .unwrap()
            .iter()
            .filter(|found| found.sandbox == sandbox)
            .map(|found| found.label.clone())
            .collect()
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn called(&self, kind: &'static str, what: String) -> Result<(), HostError> {
        self.calls.lock().unwrap().push(format!("{kind} {what}"));
        if let Some(reason) = self.refuses.lock().unwrap().remove(kind) {
            return Err(HostError::Refused(reason));
        }
        match self.fails.lock().unwrap().remove(kind) {
            Some(reason) => Err(HostError::Failed(reason)),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl CheckpointHost for FakeCheckpoints {
    async fn take(
        &self,
        sandbox: &Sandbox,
        _: &FolderPlace,
        why: CheckpointWhy,
        _: &RequestContext,
    ) -> Result<String, HostError> {
        self.called("take", format!("{} {}", sandbox.id, why.as_str()))?;
        Ok(self.add(&sandbox.id, Some(why)))
    }

    async fn list(&self, _: &FolderPlace, _: &RequestContext) -> Result<Vec<CheckpointFound>, HostError> {
        Ok(self.found.lock().unwrap().clone())
    }

    async fn release(
        &self,
        id: &str,
        _: &FolderPlace,
        label: &str,
        _: &RequestContext,
    ) -> Result<(), HostError> {
        self.called("release", format!("{id} {label}"))?;
        let mut found = self.found.lock().unwrap();
        if found.iter().any(|checkpoint| checkpoint.label == label && checkpoint.sandbox != id) {
            return Err(HostError::Refused(format!("{label} is no checkpoint of sandbox {id}")));
        }
        found.retain(|checkpoint| checkpoint.label != label);
        Ok(())
    }

    async fn changes(
        &self,
        _: &FolderPlace,
        label: &str,
        limit: u32,
        _: &RequestContext,
    ) -> Result<Changes, HostError> {
        self.called("changes", format!("{label} {limit}"))?;
        let all = [
            Change { kind: ChangeKind::Changed, path: "index.html".into(), to: None, folder: false },
            Change { kind: ChangeKind::Added, path: "src".into(), to: None, folder: true },
            Change {
                kind: ChangeKind::Renamed,
                path: "a.txt".into(),
                to: Some("b.txt".into()),
                folder: false,
            },
        ];
        let changes: Vec<Change> = all.iter().take(limit as usize).cloned().collect();
        Ok(Changes { more: changes.len() < all.len(), changes, total: all.len() as u64 })
    }

    async fn undo(
        &self,
        id: &str,
        _: &FolderPlace,
        label: &str,
        _: &RequestContext,
    ) -> Result<Undone, HostError> {
        self.called("undo", format!("{id} {label}"))?;
        Ok(Undone { written: 2, removed: 1, kept: 40 })
    }
}

/// The relay: connected or not, the sets it was told (`(cid, id)`, and
/// whole with the keys in `told`), refusing them while `refuses` holds a
/// reason; the next set taken only after `slow_next` where it is set.
#[derive(Default)]
pub struct FakeRelay {
    pub absent: std::sync::atomic::AtomicBool,
    pub sets: Mutex<Vec<Vec<(u32, String)>>>,
    pub told: Mutex<Vec<Vec<RunningSandbox>>>,
    /// The ports of the NAS's services each set came with.
    pub services: Mutex<Vec<Vec<u16>>>,
    pub refuses: Mutex<Option<String>>,
    pub slow_next: Mutex<Option<std::time::Duration>>,
}

impl FakeRelay {
    pub fn last(&self) -> Vec<(u32, String)> {
        self.sets.lock().unwrap().last().cloned().unwrap_or_default()
    }

    /// The last set with its keys.
    pub fn last_told(&self) -> Vec<RunningSandbox> {
        self.told.lock().unwrap().last().cloned().unwrap_or_default()
    }
}

#[async_trait]
impl RelayControl for FakeRelay {
    fn connected(&self) -> bool {
        !self.absent.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn set_running(&self, running: &[RunningSandbox], host_services: &[u16]) -> Result<(), RelayError> {
        let slow = self.slow_next.lock().unwrap().take();
        if let Some(slow) = slow {
            tokio::time::sleep(slow).await;
        }
        if !self.connected() {
            return Err(RelayError::Absent);
        }
        if let Some(reason) = self.refuses.lock().unwrap().clone() {
            return Err(RelayError::Refused(reason));
        }
        self.sets
            .lock()
            .unwrap()
            .push(running.iter().map(|sandbox| (sandbox.cid, sandbox.id.clone())).collect());
        self.told.lock().unwrap().push(running.to_vec());
        self.services.lock().unwrap().push(host_services.to_vec());
        Ok(())
    }

    fn held_cids(&self) -> BTreeSet<u32> {
        self.last().into_iter().map(|(cid, _)| cid).collect()
    }
}

/// The NAS's services: the web interface on 80 and 443, SSH on 22.
#[derive(Debug, Default)]
pub struct FakeServices;

#[async_trait]
impl HostServices for FakeServices {
    async fn ports(&self, _: &RequestContext) -> Vec<u16> {
        vec![22, 80, 443]
    }
}

/// The terminals: ready at once unless `not_ready` (or, with `slow`, after
/// all the time waited, not); a window echoes what is typed and says its
/// size on a resize. Where each sandbox's agent stands is `agents`'; the
/// installers asked for again and the sandboxes followed are kept.
#[derive(Default)]
pub struct FakeTerminals {
    pub not_ready: std::sync::atomic::AtomicBool,
    pub slow: std::sync::atomic::AtomicBool,
    pub forgotten: Mutex<Vec<String>>,
    pub opened: Mutex<Vec<(String, u16, u16, String)>>,
    pub agents: Mutex<BTreeMap<String, AgentStatus>>,
    pub installs: Mutex<Vec<String>>,
    pub followed: Mutex<Vec<String>>,
}

#[async_trait]
impl SandboxTerminals for FakeTerminals {
    async fn wait_ready(&self, _: &str, within: std::time::Duration) -> Result<(), TerminalError> {
        if self.slow.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(within).await;
            return Err(TerminalError::NotReady);
        }
        if self.not_ready.load(std::sync::atomic::Ordering::SeqCst) {
            Err(TerminalError::NotReady)
        } else {
            Ok(())
        }
    }

    async fn open_window(
        &self,
        id: &str,
        columns: u16,
        rows: u16,
        session: &str,
    ) -> Result<Window, TerminalError> {
        self.opened.lock().unwrap().push((id.to_owned(), columns, rows, session.to_owned()));
        let (output, from_window) = tokio::sync::mpsc::channel(16);
        let (input, mut to_window) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(typed) = to_window.recv().await {
                let said = match typed {
                    WindowInput::Data(bytes) => WindowOutput::Data(bytes),
                    WindowInput::Resize { columns, rows } => {
                        WindowOutput::Data(format!("{rows} {columns}").into_bytes())
                    }
                };
                if output.send(said).await.is_err() {
                    break;
                }
            }
        });
        Ok(Window { output: from_window, input })
    }

    fn forget(&self, id: &str) {
        self.forgotten.lock().unwrap().push(id.to_owned());
    }

    fn agent(&self, id: &str) -> Option<AgentStatus> {
        self.agents.lock().unwrap().get(id).cloned()
    }

    async fn install_agent(&self, id: &str) -> Result<(), TerminalError> {
        if self.not_ready.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(TerminalError::NotReady);
        }
        self.installs.lock().unwrap().push(id.to_owned());
        Ok(())
    }

    async fn follow(&self, id: &str) {
        self.followed.lock().unwrap().push(id.to_owned());
    }
}

/// The keys kept, by id, with their secrets; ids counted up from 1. The
/// key named second is removed right after it is next looked at (as
/// another request would remove it between a check and a write), and the
/// secrets cannot be read while the third is set.
#[derive(Default)]
pub struct MemoryKeys(
    pub Mutex<BTreeMap<i64, (Key, KeySecret)>>,
    pub Mutex<Option<i64>>,
    pub std::sync::atomic::AtomicBool,
);

impl MemoryKeys {
    /// A key added as the use case would, its id.
    pub fn add_key(&self, name: &str, kind: KeyKind, secret: &str) -> i64 {
        let mut keys = self.0.lock().unwrap();
        let id = keys.keys().last().copied().unwrap_or(0) + 1;
        let at = Timestamp::from_unix_seconds(1_765_000_000);
        let key = Key { id, name: name.into(), kind, created_at: at, replaced_at: at };
        keys.insert(id, (key, KeySecret::new(secret).unwrap()));
        id
    }
}

#[async_trait]
impl KeyRepository for MemoryKeys {
    async fn list(&self) -> Result<Vec<Key>, PortError> {
        let mut all: Vec<Key> = self.0.lock().unwrap().values().map(|(key, _)| key.clone()).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    async fn find(&self, id: i64) -> Result<Option<Key>, PortError> {
        let mut keys = self.0.lock().unwrap();
        let found = keys.get(&id).map(|(key, _)| key.clone());
        let mut vanishing = self.1.lock().unwrap();
        if *vanishing == Some(id) {
            *vanishing = None;
            keys.remove(&id);
        }
        Ok(found)
    }

    async fn add(
        &self,
        name: &str,
        kind: KeyKind,
        secret: &KeySecret,
        at: Timestamp,
    ) -> Result<Option<i64>, PortError> {
        let mut keys = self.0.lock().unwrap();
        if keys.values().any(|(key, _)| key.name == name) {
            return Ok(None);
        }
        let id = keys.keys().last().copied().unwrap_or(0) + 1;
        let key = Key { id, name: name.into(), kind, created_at: at, replaced_at: at };
        keys.insert(id, (key, secret.clone()));
        Ok(Some(id))
    }

    async fn change(
        &self,
        id: i64,
        name: &str,
        secret: Option<&KeySecret>,
        at: Timestamp,
    ) -> Result<KeyChange, PortError> {
        let mut keys = self.0.lock().unwrap();
        if keys.iter().any(|(other, (key, _))| *other != id && key.name == name) {
            return Ok(KeyChange::NameTaken);
        }
        let Some((key, kept)) = keys.get_mut(&id) else { return Ok(KeyChange::Gone) };
        key.name = name.into();
        if let Some(secret) = secret {
            *kept = secret.clone();
            key.replaced_at = at;
        }
        Ok(KeyChange::Changed)
    }

    async fn remove(&self, id: i64) -> Result<KeyRemoval, PortError> {
        Ok(if self.0.lock().unwrap().remove(&id).is_some() { KeyRemoval::Removed } else { KeyRemoval::Gone })
    }

    async fn secrets(&self, ids: &[i64]) -> Result<BTreeMap<i64, GatewayKey>, PortError> {
        if self.2.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PortError::new("keys", std::io::Error::other("database is locked")));
        }
        let keys = self.0.lock().unwrap();
        Ok(ids
            .iter()
            .filter_map(|id| {
                keys.get(id).map(|(key, secret)| (*id, GatewayKey { kind: key.kind, secret: secret.clone() }))
            })
            .collect())
    }
}

/// The connection log: every entry in order (each with its id, counted
/// up), and how it was pruned, as the database prunes it.
#[derive(Default)]
pub struct MemoryConnections {
    pub entries: Mutex<Vec<(i64, LogEntry)>>,
    pub prunes: Mutex<Vec<LogRetention>>,
}

impl MemoryConnections {
    /// The entries kept, oldest first.
    pub fn kept(&self) -> Vec<LogEntry> {
        self.entries.lock().unwrap().iter().map(|(_, entry)| entry.clone()).collect()
    }
}

/// When an entry began or was said, and whose it is.
fn when_and_whose(entry: &LogEntry) -> (i64, Option<&String>) {
    match entry {
        LogEntry::Connection(connection) => (connection.started_ms, connection.sandbox.as_ref()),
        LogEntry::Lost { at_ms, sandbox, .. } => (*at_ms, sandbox.as_ref()),
    }
}

#[async_trait]
impl ConnectionLog for MemoryConnections {
    async fn append(&self, entries: &[LogEntry]) -> Result<(), PortError> {
        let mut kept = self.entries.lock().unwrap();
        let first = kept.last().map_or(1, |(id, _)| id + 1);
        kept.extend((first..).zip(entries.iter().cloned()));
        Ok(())
    }

    async fn list(&self, query: &LogQuery) -> Result<Vec<Logged>, PortError> {
        let entries = self.entries.lock().unwrap();
        Ok(entries
            .iter()
            .map(|(id, entry)| Logged { id: *id, entry: entry.clone() })
            .rev()
            .filter(|logged| query.before.is_none_or(|before| logged.id < before))
            .filter(|logged| match &logged.entry {
                LogEntry::Connection(connection) => {
                    (!query.refused || connection.outcome == Outcome::Refused)
                        && query.sandbox.as_ref().is_none_or(|id| connection.sandbox.as_ref() == Some(id))
                }
                LogEntry::Lost { sandbox, why, .. } => {
                    !query.refused
                        && query.sandbox.as_ref().is_none_or(|id| {
                            sandbox.as_ref() == Some(id) || (sandbox.is_none() && *why == LostWhy::Lagged)
                        })
                }
            })
            .take(query.limit as usize)
            .collect())
    }

    async fn prune(&self, retention: &LogRetention) -> Result<u64, PortError> {
        self.prunes.lock().unwrap().push(*retention);
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|(_, entry)| when_and_whose(entry).0 >= retention.before_ms);
        let mut newer: BTreeMap<(String, bool), usize> = BTreeMap::new();
        let mut kept: Vec<(i64, LogEntry)> = Vec::new();
        for (id, entry) in entries.iter().rev() {
            if let Some(sandbox) = when_and_whose(entry).1 {
                let carried = entry.carried();
                let seen = newer.entry((sandbox.clone(), carried)).or_default();
                *seen += 1;
                let keep = if carried { retention.keep_carried } else { retention.keep_others };
                if *seen > keep as usize {
                    continue;
                }
            }
            kept.push((*id, entry.clone()));
        }
        kept.sort_by_key(|(id, entry)| (std::cmp::Reverse(entry.carried()), std::cmp::Reverse(*id)));
        kept.truncate(retention.keep as usize);
        kept.sort_by_key(|(id, _)| *id);
        *entries = kept;
        Ok((before - entries.len()) as u64)
    }
}

/// The shares by id: `projects` (7) on volume 1 at first.
pub struct FakeShares(pub Mutex<BTreeMap<i64, ShareRef>>);

impl Default for FakeShares {
    fn default() -> Self {
        Self(Mutex::new([(7, ShareRef { name: "projects".into(), volume: 1, pool: "tank".into() })].into()))
    }
}

#[async_trait]
impl SandboxShares for FakeShares {
    async fn locate(&self, share_id: i64) -> Result<Option<ShareRef>, PortError> {
        Ok(self.0.lock().unwrap().get(&share_id).cloned())
    }
}

/// The accounts zendiloOS manages: `alice`, `bob` and `admin` at first;
/// and a hold the next question waits for (taken by it), if one is there.
pub struct FakeAccounts(pub Mutex<Vec<String>>, pub Mutex<Option<Arc<tokio::sync::Notify>>>);

impl Default for FakeAccounts {
    fn default() -> Self {
        Self(Mutex::new(["alice", "bob", "admin"].map(str::to_owned).to_vec()), Mutex::default())
    }
}

#[async_trait]
impl SandboxAccounts for FakeAccounts {
    async fn exists(&self, name: &str) -> Result<bool, PortError> {
        let hold = self.1.lock().unwrap().take();
        if let Some(hold) = hold {
            hold.notified().await;
        }
        Ok(self.0.lock().unwrap().iter().any(|account| account == name))
    }
}

/// Ids counted up: `000000000001`, …
#[derive(Default)]
pub struct CountedIds(pub Mutex<u32>);

impl SandboxIds for CountedIds {
    fn new_id(&self) -> String {
        let mut next = self.0.lock().unwrap();
        *next += 1;
        format!("{:012x}", *next)
    }

    fn new_uuid(&self) -> String {
        "8b45cec4-586f-4885-973a-9e24c63b82fe".into()
    }
}

#[derive(Default)]
pub struct Fakes {
    pub bases: Arc<MemoryBases>,
    pub settings: Arc<MemorySettings>,
    pub users: Arc<FakeUsers>,
    pub host: Arc<FakeHost>,
    pub lost: Arc<FakeLost>,
    pub sandboxes: Arc<MemorySandboxes>,
    pub runtime: Arc<FakeRuntime>,
    pub relay: Arc<FakeRelay>,
    pub terminals: Arc<FakeTerminals>,
    pub shares: Arc<FakeShares>,
    pub accounts: Arc<FakeAccounts>,
    pub ids: Arc<CountedIds>,
    pub keys: Arc<MemoryKeys>,
    pub connections: Arc<MemoryConnections>,
    pub jobs: Arc<MemoryJobs>,
    pub audit: Arc<MemoryAudit>,
}

/// The use cases on `fakes`, at a fixed time.
pub fn sandboxes(fakes: &Fakes) -> Sandboxes {
    Sandboxes::new(SandboxesPorts {
        bases: fakes.bases.clone(),
        settings: fakes.settings.clone(),
        users: fakes.users.clone(),
        host: fakes.host.clone(),
        lost: fakes.lost.clone(),
        sandboxes: fakes.sandboxes.clone(),
        runtime: fakes.runtime.clone(),
        relay: fakes.relay.clone(),
        services: Arc::new(FakeServices),
        terminals: fakes.terminals.clone(),
        shares: fakes.shares.clone(),
        accounts: fakes.accounts.clone(),
        ids: fakes.ids.clone(),
        removed: Arc::new(NothingWithIt),
        keys: fakes.keys.clone(),
        connections: fakes.connections.clone(),
        checkpoints: fakes.runtime.checkpoints.clone(),
        jobs: zendiloos_jobs::Jobs::new(fakes.jobs.clone(), Arc::new(FixedClock)),
        audit: fakes.audit.clone(),
        clock: Arc::new(FixedClock),
    })
}
