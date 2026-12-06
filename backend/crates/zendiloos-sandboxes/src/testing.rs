//! In-memory adapters for the sandboxes' ports, for tests here and in the
//! API crate.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zendiloos_jobs::testing::{FixedClock, MemoryJobs};
use zendiloos_kernel::{AuditEntry, AuditLog, PortError, RequestContext};

use crate::application::{
    BaseBuilt, BaseOnHost, BaseRepository, BaseUsers, HostError, HostFacts, Lines, SandboxHost, SandboxPool,
    Sandboxes, SandboxesPorts, SettingsRepository,
};
use crate::domain::{Base, Storage};

#[derive(Default)]
pub struct MemoryBases(pub Mutex<BTreeMap<u32, Base>>);

#[async_trait]
impl BaseRepository for MemoryBases {
    async fn list(&self) -> Result<Vec<Base>, PortError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }

    async fn save(&self, base: &Base) -> Result<(), PortError> {
        self.0.lock().unwrap().insert(base.number, base.clone());
        Ok(())
    }

    async fn remove(&self, number: u32) -> Result<bool, PortError> {
        Ok(self.0.lock().unwrap().remove(&number).is_some())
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
                storage: None,
                bases: Vec::new(),
            }),
            pools: Mutex::new(vec![pool("tank", 1), pool("cold", 2)]),
            fails: Mutex::default(),
            hold: Mutex::default(),
            removed: Mutex::default(),
        }
    }
}

impl FakeHost {
    /// As after the plugin's installation and its storage on `tank`.
    pub fn set_up(&self) {
        let mut facts = self.facts.lock().unwrap();
        facts.missing.clear();
        facts.relay = true;
        facts.storage = Some(Storage { pool: "tank".into(), volume: 1 });
    }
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
        let mut facts = self.facts.lock().unwrap();
        facts.missing.clear();
        facts.relay = true;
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

#[derive(Default)]
pub struct Fakes {
    pub bases: Arc<MemoryBases>,
    pub settings: Arc<MemorySettings>,
    pub users: Arc<FakeUsers>,
    pub host: Arc<FakeHost>,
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
        jobs: zendiloos_jobs::Jobs::new(fakes.jobs.clone(), Arc::new(FixedClock)),
        audit: fakes.audit.clone(),
        clock: Arc::new(FixedClock),
    })
}
