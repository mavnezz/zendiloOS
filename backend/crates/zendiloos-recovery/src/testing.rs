//! In-memory adapters for this context's ports, for tests here and in the
//! API crate.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use zendiloos_kernel::{AuditEntry, PortError, RequestContext, Timestamp};

use crate::application::{
    Archive, BackupFolders, Operators, PlanRepository, Restart, RestoreError, Restored, Restorer, Restoring,
    Snapshots,
};
use crate::domain::{
    FORMAT, FolderFile, LastRun, Manifest, Passphrase, Plan, Target, WrittenBackup, archive_name,
};

/// The schema the fakes call this release's.
pub const SUPPORTED_SCHEMA: i64 = 55;

fn manifest(host: &str, at: i64) -> Manifest {
    Manifest {
        format: FORMAT,
        version: "0.1.0".into(),
        schema: SUPPORTED_SCHEMA,
        host_name: host.into(),
        created_at: Timestamp::from_unix_seconds(at),
    }
}

/// Makes `backup:<passphrase>` as the archive, named after `nas` and a
/// time that goes up by an hour each time, from `first` (seconds since
/// 1970) if set.
#[derive(Default)]
pub struct FakeSnapshots {
    made: AtomicUsize,
    pub fail: Mutex<Option<String>>,
    pub first: Mutex<Option<i64>>,
}

#[async_trait]
impl Snapshots for FakeSnapshots {
    async fn create(&self, passphrase: &Passphrase, _: &RequestContext) -> Result<Archive, PortError> {
        if let Some(reason) = self.fail.lock().unwrap().clone() {
            return Err(PortError::new("database", reason));
        }
        let first = self.first.lock().unwrap().unwrap_or(1_800_000_000);
        let at = first + 3600 * self.made.fetch_add(1, Ordering::SeqCst) as i64;
        Ok(Archive {
            name: archive_name("nas", Timestamp::from_unix_seconds(at)),
            manifest: manifest("nas", at),
            bytes: format!("backup:{}", passphrase.expose()).into_bytes(),
        })
    }
}

/// Opens what [`FakeSnapshots`] makes, with the passphrase it was made
/// with; `too-new:…` is a backup of a newer schema, anything else is no
/// backup. Keeps the audit entries written into the restored database.
#[derive(Default)]
pub struct FakeRestorer {
    pub restored: Mutex<Vec<Vec<u8>>>,
    pub audit: Mutex<Vec<AuditEntry>>,
    /// If set, a restore is told it began and then waits until `go`.
    pub pause: Mutex<Option<std::sync::Arc<Pause>>>,
}

/// Where a restore waits, as it would while it puts the host's part back.
#[derive(Default)]
pub struct Pause {
    pub began: tokio::sync::Notify,
    pub go: tokio::sync::Notify,
}

#[async_trait]
impl Restorer for FakeRestorer {
    async fn restore(
        &self,
        archive: Vec<u8>,
        passphrase: &Passphrase,
        audit: AuditEntry,
        _: &RequestContext,
    ) -> Result<Restored, RestoreError> {
        let pause = self.pause.lock().unwrap().clone();
        if let Some(pause) = pause {
            pause.began.notify_one();
            pause.go.notified().await;
        }
        let text = String::from_utf8_lossy(&archive).into_owned();
        let (kind, with) = text.split_once(':').ok_or_else(|| RestoreError::NotABackup("not age".into()))?;
        if with != passphrase.expose() {
            return Err(RestoreError::WrongPassphrase);
        }
        match kind {
            "backup" => {}
            "too-new" => {
                return Err(RestoreError::TooNew {
                    found: SUPPORTED_SCHEMA + 1,
                    supported: SUPPORTED_SCHEMA,
                });
            }
            "format" => return Err(RestoreError::UnsupportedFormat(FORMAT + 1)),
            "taken" => return Err(RestoreError::Refused("UID 2001 of anna is eve's here".into())),
            _ => return Err(RestoreError::NotABackup("no manifest".into())),
        }
        self.restored.lock().unwrap().push(archive);
        self.audit.lock().unwrap().push(audit);
        Ok(Restored {
            manifest: manifest("nas", 1_800_000_000),
            warnings: vec![],
            https_port: Some(443),
            network: vec!["05-zendiloos-enp1s0.network".into()],
        })
    }
}

/// The plan, and the backups it wrote by target (`share3:folder`), in the
/// order written.
#[derive(Default)]
pub struct MemoryPlans(
    pub Mutex<Plan>,
    pub Mutex<Vec<(String, WrittenBackup)>>,
    /// The run under way, and whether it was scheduled.
    pub Mutex<Option<bool>>,
);

#[async_trait]
impl PlanRepository for MemoryPlans {
    async fn get(&self) -> Result<Plan, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }

    async fn save(&self, plan: &Plan) -> Result<(), PortError> {
        let mut kept = self.0.lock().unwrap();
        let last = kept.last.clone();
        *kept = Plan { last, ..plan.clone() };
        Ok(())
    }

    async fn begin(&self, at: Timestamp, scheduled: bool) -> Result<(), PortError> {
        self.0.lock().unwrap().since = at;
        *self.2.lock().unwrap() = Some(scheduled);
        Ok(())
    }

    async fn record(&self, run: &LastRun) -> Result<(), PortError> {
        self.0.lock().unwrap().last = Some(run.clone());
        *self.2.lock().unwrap() = None;
        Ok(())
    }

    async fn under_way(&self) -> Result<Option<bool>, PortError> {
        Ok(*self.2.lock().unwrap())
    }

    async fn due_again(&self, noted: Timestamp, since: Timestamp) -> Result<bool, PortError> {
        let mut plan = self.0.lock().unwrap();
        let unchanged = plan.since == noted;
        if unchanged {
            plan.since = since;
        }
        Ok(unchanged)
    }

    async fn written(&self, target: &Target) -> Result<Vec<WrittenBackup>, PortError> {
        let written = self.1.lock().unwrap();
        Ok(written.iter().filter(|(at, _)| *at == key(target)).map(|(_, backup)| backup.clone()).collect())
    }

    async fn add_written(&self, target: &Target, file: &FolderFile) -> Result<(), PortError> {
        let mut written = self.1.lock().unwrap();
        let id = written.iter().map(|(_, backup)| backup.id).max().unwrap_or(0) + 1;
        written.push((key(target), WrittenBackup { id, name: file.name.clone(), bytes: file.bytes }));
        Ok(())
    }

    async fn forget_written(&self, id: i64) -> Result<(), PortError> {
        self.1.lock().unwrap().retain(|(_, backup)| backup.id != id);
        Ok(())
    }
}

/// Folders by their target; `fail` refuses writing.
#[derive(Default)]
pub struct MemoryFolders {
    pub files: Mutex<BTreeMap<String, Vec<u8>>>,
    pub writers: Mutex<Vec<String>>,
    pub fail: Mutex<bool>,
}

fn key(target: &Target) -> String {
    match target {
        Target::Share { share_id, folder } => format!("share{share_id}:{folder}"),
        Target::Drive { drive, folder } => format!("{drive}:{folder}"),
    }
}

#[async_trait]
impl BackupFolders for MemoryFolders {
    async fn write(
        &self,
        target: &Target,
        user: &str,
        name: &str,
        bytes: Vec<u8>,
        _: &RequestContext,
    ) -> Result<(), PortError> {
        if *self.fail.lock().unwrap() {
            return Err(PortError::new("files agent", "No space left on device"));
        }
        self.writers.lock().unwrap().push(user.to_owned());
        self.files.lock().unwrap().insert(format!("{}/{name}", key(target)), bytes);
        Ok(())
    }

    async fn files(
        &self,
        target: &Target,
        _: &str,
        _: &RequestContext,
    ) -> Result<Vec<FolderFile>, PortError> {
        let prefix = format!("{}/", key(target));
        let files = self.files.lock().unwrap();
        Ok(files
            .iter()
            .filter_map(|(path, bytes)| {
                let name = path.strip_prefix(&prefix)?.to_owned();
                Some(FolderFile { name, bytes: bytes.len() as u64 })
            })
            .collect())
    }

    async fn remove(
        &self,
        target: &Target,
        _: &str,
        name: &str,
        _: &RequestContext,
    ) -> Result<(), PortError> {
        self.files.lock().unwrap().remove(&format!("{}/{name}", key(target)));
        Ok(())
    }
}

/// Accounts by ID, with whether they may manage the system.
#[derive(Default)]
pub struct FixedOperators(pub Mutex<BTreeMap<i64, (String, bool)>>);

#[async_trait]
impl Operators for FixedOperators {
    async fn name(&self, account_id: i64) -> Result<Option<String>, PortError> {
        Ok(self.0.lock().unwrap().get(&account_id).map(|(name, _)| name.clone()))
    }

    async fn administrator(&self, account_id: i64) -> Result<Option<String>, PortError> {
        Ok(self.0.lock().unwrap().get(&account_id).filter(|(_, admin)| *admin).map(|(name, _)| name.clone()))
    }
}

/// Counts the restarts asked for.
#[derive(Default)]
pub struct RecordingRestart(pub AtomicUsize);

impl Restart for RecordingRestart {
    fn restart(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A clock a test sets.
pub struct SetClock(pub std::sync::atomic::AtomicI64);

impl zendiloos_kernel::Clock for SetClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_seconds(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
pub struct MemoryAudit(pub Mutex<Vec<AuditEntry>>);

#[async_trait]
impl zendiloos_kernel::AuditLog for MemoryAudit {
    async fn record(&self, entry: AuditEntry) -> Result<(), PortError> {
        self.0.lock().unwrap().push(entry);
        Ok(())
    }
}

impl MemoryAudit {
    pub fn actions(&self) -> Vec<(&'static str, zendiloos_kernel::Outcome)> {
        self.0.lock().unwrap().iter().map(|entry| (entry.action, entry.outcome)).collect()
    }
}

/// Background work a test says runs.
#[derive(Default)]
pub struct SomeWork(pub Mutex<Vec<String>>);

#[async_trait]
impl zendiloos_kernel::RunningWork for SomeWork {
    async fn running(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Every fake, for a test to look at.
pub struct Fakes {
    pub snapshots: std::sync::Arc<FakeSnapshots>,
    pub restorer: std::sync::Arc<FakeRestorer>,
    pub plans: std::sync::Arc<MemoryPlans>,
    pub folders: std::sync::Arc<MemoryFolders>,
    pub operators: std::sync::Arc<FixedOperators>,
    pub restart: std::sync::Arc<RecordingRestart>,
    pub work: std::sync::Arc<SomeWork>,
    /// Given to the jobs as their hold, as zendiloosd does.
    pub restoring: Restoring,
    pub jobs: std::sync::Arc<zendiloos_jobs::testing::MemoryJobs>,
    pub notifications: std::sync::Arc<zendiloos_notify::testing::MemoryNotifications>,
    pub audit: std::sync::Arc<MemoryAudit>,
    pub clock: std::sync::Arc<SetClock>,
}

/// 2027-01-15 08:00 UTC.
pub const NOW: i64 = 1_800_000_000;

/// The use cases on fakes; account 1 is the administrator alice, 2 the
/// user bob.
pub fn recovery() -> (crate::application::Recovery, Fakes) {
    use std::sync::Arc;
    let clock = Arc::new(SetClock(std::sync::atomic::AtomicI64::new(NOW)));
    let jobs = Arc::new(zendiloos_jobs::testing::MemoryJobs::default());
    let notifications = Arc::new(zendiloos_notify::testing::MemoryNotifications::default());
    let operators = Arc::new(FixedOperators::default());
    operators.0.lock().unwrap().extend([(1, ("alice".to_owned(), true)), (2, ("bob".to_owned(), false))]);
    let fakes = Fakes {
        snapshots: Arc::default(),
        restorer: Arc::default(),
        plans: Arc::default(),
        folders: Arc::default(),
        operators,
        restart: Arc::default(),
        work: Arc::default(),
        restoring: Restoring::default(),
        jobs: jobs.clone(),
        notifications: notifications.clone(),
        audit: Arc::default(),
        clock: clock.clone(),
    };
    let ports = crate::application::RecoveryPorts {
        snapshots: fakes.snapshots.clone(),
        restorer: fakes.restorer.clone(),
        plans: fakes.plans.clone(),
        folders: fakes.folders.clone(),
        operators: fakes.operators.clone(),
        restart: fakes.restart.clone(),
        work: fakes.work.clone(),
        restoring: fakes.restoring.clone(),
        jobs: {
            let jobs = zendiloos_jobs::Jobs::new(jobs, clock.clone());
            jobs.hold_while(Arc::new(fakes.restoring.clone()));
            jobs
        },
        notifier: zendiloos_notify::Notifier::new(notifications, clock.clone()),
        audit: fakes.audit.clone(),
        clock,
    };
    (crate::application::Recovery::new(ports), fakes)
}
