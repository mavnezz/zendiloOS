//! Use cases of the Recovery context and the ports they need.

mod hold;
mod ports;

use std::sync::Arc;

use zendiloos_jobs::{Job, JobError, Jobs};
use zendiloos_kernel::{
    Actor, AuditEntry, AuditLog, Clock, Outcome, PortError, RequestContext, RunningWork, Secret, Timestamp,
    TryAgain,
};
use zendiloos_notify::{Level, NewNotification, Notifier};

pub use hold::{RESTORE_WORK, Restoring};
pub use ports::{
    Archive, BackupFolders, Operators, PlanRepository, Restart, RestoreError, Restored, Restorer, Snapshots,
};

use crate::domain::{
    FolderFile, InvalidPassphrase, InvalidPlan, LastRun, Passphrase, Plan, Schedule, Target, adoptable,
    retention,
};

/// An error with what caused it, for the administrator: a port's error
/// names only what failed, its source why.
fn reason(error: &RecoveryError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// How a run that zendiloosd's end cut off is recorded and told.
const CUT_OFF: &str = "zendiloosd stopped while it ran";
/// What the backup is called among what is tried again.
const BACKUP: &str = "backup";

/// Whether `error` may be gone in some minutes (a pool still being
/// imported): not one that someone has to put right.
fn may_pass(error: &RecoveryError) -> bool {
    matches!(error, RecoveryError::Port(_))
}

/// What the use cases need.
#[derive(Clone)]
pub struct RecoveryPorts {
    pub snapshots: Arc<dyn Snapshots>,
    pub restorer: Arc<dyn Restorer>,
    pub plans: Arc<dyn PlanRepository>,
    pub folders: Arc<dyn BackupFolders>,
    pub operators: Arc<dyn Operators>,
    pub restart: Arc<dyn Restart>,
    /// What runs in the background, which a restore would cut off.
    pub work: Arc<dyn RunningWork>,
    /// A restore under way, which holds new work back until zendiloosd
    /// starts again; the jobs, reboots and updates are told of it too.
    pub restoring: Restoring,
    pub jobs: Jobs,
    pub notifier: Notifier,
    pub audit: Arc<dyn AuditLog>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    #[error(transparent)]
    Passphrase(#[from] InvalidPassphrase),
    #[error(transparent)]
    Plan(#[from] InvalidPlan),
    /// The passphrase does not open the backup.
    #[error("the passphrase does not open this backup")]
    WrongPassphrase,
    #[error("not a configuration backup of zendiloOS: {0}")]
    NotABackup(String),
    #[error("a backup of another layout ({0}) than this release reads")]
    UnsupportedFormat(u32),
    #[error(
        "the backup's database (schema {found}) is newer than this release knows (schema {supported}): \
         update zendiloOS first"
    )]
    TooNew { found: i64, supported: i64 },
    /// The host would not take the backup back: a name or ID taken.
    #[error("{0}")]
    Refused(String),
    /// Background jobs would be cut off by the restart a restore needs.
    #[error("{}", .0.join(", "))]
    JobsRunning(Vec<String>),
    #[error("no backup is planned: choose a folder and a passphrase first")]
    NotPlanned,
    #[error("a configuration backup is being written")]
    Running,
    #[error("the administrator who set it up is gone or no longer one: set it up again")]
    AdministratorGone,
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<RestoreError> for RecoveryError {
    fn from(error: RestoreError) -> Self {
        match error {
            RestoreError::WrongPassphrase => Self::WrongPassphrase,
            RestoreError::NotABackup(why) => Self::NotABackup(why),
            RestoreError::UnsupportedFormat(format) => Self::UnsupportedFormat(format),
            RestoreError::TooNew { found, supported } => Self::TooNew { found, supported },
            RestoreError::Refused(why) => Self::Refused(why),
            RestoreError::Port(error) => Self::Port(error),
        }
    }
}

/// The plan as administrators see it: no passphrase, whether one is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    pub enabled: bool,
    pub schedule: Schedule,
    pub target: Option<Target>,
    pub keep: u8,
    pub passphrase_set: bool,
    /// Who set it up; the backups are written as that account.
    pub account: Option<String>,
    pub next_at: Option<Timestamp>,
    pub last: Option<LastRun>,
}

/// A change of the plan; `passphrase` none keeps the one kept.
#[derive(Debug, Clone)]
pub struct PlanChange {
    pub enabled: bool,
    pub schedule: Schedule,
    pub target: Option<Target>,
    pub keep: u8,
    pub passphrase: Option<String>,
}

/// Backing the configuration up and restoring it.
#[derive(Clone)]
pub struct Recovery {
    ports: RecoveryPorts,
    /// The scheduled backup, if it failed and is tried again shortly.
    again: Arc<TryAgain>,
    /// Held by the backup being written: one at a time.
    writing: Arc<tokio::sync::Mutex<()>>,
}

impl Recovery {
    pub fn new(ports: RecoveryPorts) -> Self {
        Self { ports, again: Arc::default(), writing: Arc::default() }
    }

    async fn audit(&self, entry: AuditEntry) {
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, "cannot write the audit log");
        }
    }

    fn entry(&self, action: &'static str, outcome: Outcome, request: &RequestContext) -> AuditEntry {
        AuditEntry::new(self.ports.clock.now(), action, outcome, request)
    }

    /// A backup of the configuration as it is now, for the browser to
    /// download.
    pub async fn download(
        &self,
        passphrase: &str,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<Archive, RecoveryError> {
        let passphrase = Passphrase::new(passphrase)?;
        let made = self.ports.snapshots.create(&passphrase, request).await;
        let outcome = if made.is_ok() { Outcome::Success } else { Outcome::Failure };
        let mut entry = self.entry("configuration.download", outcome, request).by(actor);
        if let Ok(archive) = &made {
            entry = entry.target(archive.name.clone());
        }
        self.audit(entry).await;
        Ok(made?)
    }

    pub async fn plan(&self) -> Result<PlanView, RecoveryError> {
        let plan = self.ports.plans.get().await?;
        let account = match plan.account_id {
            Some(id) => self.ports.operators.name(id).await?,
            None => None,
        };
        let offsets = |at| self.ports.clock.utc_offset(at);
        let next_at = plan.enabled.then(|| plan.schedule.next(self.ports.clock.now(), &offsets));
        Ok(PlanView {
            enabled: plan.enabled,
            schedule: plan.schedule,
            target: plan.target,
            keep: plan.keep,
            passphrase_set: plan.passphrase.is_some(),
            account,
            next_at,
            last: plan.last,
        })
    }

    /// Sets the plan; the backups are written as `actor` from now on.
    pub async fn set_plan(
        &self,
        change: PlanChange,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<PlanView, RecoveryError> {
        let before = self.ports.plans.get().await?;
        let passphrase = match change.passphrase.as_deref().filter(|p| !p.is_empty()) {
            Some(given) => Some(Secret::new(Passphrase::new(given)?.expose())),
            None => before.passphrase,
        };
        let plan = Plan {
            enabled: change.enabled,
            schedule: change.schedule,
            target: change.target,
            keep: change.keep,
            account_id: Some(actor.account_id),
            passphrase,
            since: self.ports.clock.now(),
            last: before.last,
        };
        plan.check()?;
        let saved = self.ports.plans.save(&plan).await;
        let outcome = if saved.is_ok() { Outcome::Success } else { Outcome::Failure };
        let target = if plan.enabled { "on" } else { "off" };
        self.audit(self.entry("configuration.backup_settings", outcome, request).by(actor).target(target))
            .await;
        saved?;
        self.again.forget(BACKUP);
        self.plan().await
    }

    /// Backs up into the plan's folder now, in a job.
    pub async fn run_now(&self, actor: &Actor, request: &RequestContext) -> Result<Job, RecoveryError> {
        let plan = self.ports.plans.get().await?;
        if plan.target.is_none() || plan.passphrase.is_none() || plan.account_id.is_none() {
            return Err(RecoveryError::NotPlanned);
        }
        self.audit(self.entry("configuration.backup", Outcome::Success, request).by(actor)).await;
        self.start(plan, Some(actor)).await
    }

    /// A backup whose time came (a missed one, the NAS was off, at once);
    /// zendiloosd looks every minute. One that failed for what may pass is
    /// tried again a few times ([`TryAgain`]) before that is told.
    pub async fn run_due(&self) -> Option<Job> {
        let plan = match self.ports.plans.get().await {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(%error, "configuration backup: cannot read the plan");
                return None;
            }
        };
        let (now, offsets) = (self.ports.clock.now(), |at| self.ports.clock.utc_offset(at));
        if !plan.enabled {
            return None;
        }
        // Noted while the clock was ahead (one an hour ahead at boot, put
        // right by NTP): it ran then, so it is noted anew at the time that
        // holds and runs at its next time, rather than a second time now,
        // which would leave one backup kept fewer.
        if Schedule::noted_ahead(plan.since, now) {
            tracing::info!("configuration backup: the plan was noted while the clock was ahead; noted anew");
            if let Err(error) = self.ports.plans.save(&Plan { since: now, ..plan }).await {
                tracing::warn!(%error, "configuration backup: cannot note the plan anew");
            }
            return None;
        }
        if !plan.schedule.is_due(plan.since, now, &offsets) || self.again.waits(BACKUP, now) {
            return None;
        }
        // One by hand is being written: looked at again once it ended.
        if self.writing.try_lock().is_err() {
            return None;
        }
        // An update installing or a restore: due once it is done.
        if let Some(why) = self.ports.jobs.held().await {
            tracing::info!(why, "configuration backup: what is due waits until it is done");
            return None;
        }
        match self.start(plan, None).await {
            Ok(job) => Some(job),
            Err(error) => {
                tracing::warn!(%error, "configuration backup: cannot start");
                None
            }
        }
    }

    /// The backup that was under way when zendiloosd stopped is recorded as
    /// failed and told, and one on schedule made up, unless the one before
    /// was cut off as well; once, at the start. Whether there was one.
    pub async fn recover(&self) -> Result<bool, RecoveryError> {
        let Some(scheduled) = self.ports.plans.under_way().await? else { return Ok(false) };
        let plan = self.ports.plans.get().await?;
        let twice = plan.last.as_ref().is_some_and(|last| last.error.as_deref() == Some(CUT_OFF));
        if scheduled && !twice {
            let offsets = |at| self.ports.clock.utc_offset(at);
            let time = plan.schedule.latest(plan.since, &offsets);
            let before = Timestamp::from_unix_seconds(time.unix_seconds() - 1);
            self.ports.plans.due_again(plan.since, before).await?;
        }
        self.failed(CUT_OFF).await;
        self.tell(CUT_OFF).await;
        Ok(true)
    }

    /// Records a run that failed.
    async fn failed(&self, reason: &str) {
        let last = LastRun {
            at: self.ports.clock.now(),
            succeeded: false,
            file: None,
            error: Some(reason.to_owned()),
        };
        self.record(&last).await;
    }

    async fn record(&self, last: &LastRun) {
        if let Err(error) = self.ports.plans.record(last).await {
            tracing::warn!(%error, "configuration backup: cannot note the run");
        }
    }

    async fn tell(&self, reason: &str) {
        let told = NewNotification::new(Level::Error, "configuration_backup_failed").with("reason", reason);
        self.ports.notifier.notify(told).await;
    }

    /// Whether the scheduled run noted at `noted` that failed is tried again
    /// shortly: the plan is due as it was before, from `since` (kept in the
    /// database, so also after a restart).
    async fn tried_again(&self, noted: Timestamp, since: Timestamp, error: &RecoveryError) -> bool {
        if may_pass(error) && self.again.failed(BACKUP, self.ports.clock.now()) {
            match self.ports.plans.due_again(noted, since).await {
                Ok(true) => {
                    tracing::info!(%error, "configuration backup: failed; tried again in some minutes");
                    return true;
                }
                // Changed meanwhile: its new schedule holds.
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "configuration backup: cannot note that it is due again");
                }
            }
        }
        self.again.forget(BACKUP);
        false
    }

    /// The plan is due from `since` again, if it still is from `noted`.
    async fn still_due(&self, noted: Timestamp, since: Timestamp) {
        if let Err(error) = self.ports.plans.due_again(noted, since).await {
            tracing::warn!(%error, "configuration backup: cannot note that it is due still");
        }
    }

    async fn start(&self, plan: Plan, actor: Option<&Actor>) -> Result<Job, RecoveryError> {
        let writing = Arc::clone(&self.writing).try_lock_owned().map_err(|_| RecoveryError::Running)?;
        // Started: not due again before its next time, unless it is tried
        // again.
        let (noted, since, scheduled) = (self.ports.clock.now(), plan.since, actor.is_none());
        self.ports.plans.begin(noted, scheduled).await?;
        let this = self.clone();
        let target = plan.target.as_ref().map(|target| target.folder().to_owned());
        let last = plan.last.clone();
        let started = self
            .ports
            .jobs
            .start("configuration.backup", target, actor, move |progress| async move {
                progress.step("backing_up", Some(0.1)).await;
                let done = this.back_up(&plan).await;
                let last = LastRun {
                    at: this.ports.clock.now(),
                    succeeded: done.is_ok(),
                    file: done.as_ref().ok().cloned(),
                    error: done.as_ref().err().map(reason),
                };
                let again = match &done {
                    Err(error) if scheduled => this.tried_again(noted, since, error).await,
                    // By hand: what was due on schedule stays so.
                    Err(_) => {
                        this.still_due(noted, since).await;
                        false
                    }
                    Ok(_) => {
                        this.again.forget(BACKUP);
                        false
                    }
                };
                this.record(&last).await;
                drop(writing);
                let Err(error) = done else { return Ok(()) };
                let reason = reason(&error);
                if !again {
                    this.tell(&reason).await;
                }
                Err(JobError::new("backup_failed", Some(reason)))
            })
            .await;
        let error = match started {
            Ok(job) => return Ok(job),
            Err(error) => RecoveryError::from(error),
        };
        if scheduled {
            let again = self.tried_again(noted, since, &error).await;
            self.failed(&reason(&error)).await;
            if !again {
                self.tell(&reason(&error)).await;
            }
        } else {
            // Nothing ran: what was due stays due, and what is known of the
            // run before stays too.
            self.still_due(noted, since).await;
            match last {
                Some(last) => self.record(&last).await,
                None => self.failed(&reason(&error)).await,
            }
        }
        Err(error)
    }

    /// Writes a backup into the plan's folder and records it, then removes
    /// those written before beyond those kept, in the order they were
    /// written ([`retention`]). The file written.
    async fn back_up(&self, plan: &Plan) -> Result<String, RecoveryError> {
        let (Some(target), Some(secret), Some(account)) = (&plan.target, &plan.passphrase, plan.account_id)
        else {
            return Err(RecoveryError::NotPlanned);
        };
        let Some(user) = self.ports.operators.administrator(account).await? else {
            return Err(RecoveryError::AdministratorGone);
        };
        let context = RequestContext::default();
        let passphrase = Passphrase::new(secret.expose())?;
        let archive = self.ports.snapshots.create(&passphrase, &context).await?;
        let written = FolderFile { name: archive.name.clone(), bytes: archive.bytes.len() as u64 };
        self.ports.folders.write(target, &user, &archive.name, archive.bytes, &context).await?;
        tracing::info!(file = archive.name, "configuration backup: written");
        let files = self.ports.folders.files(target, &user, &context).await;
        if let Ok(files) = &files {
            self.adopt(target, files, &written.name).await;
        }
        if let Err(error) = self.ports.plans.add_written(target, &written).await {
            tracing::warn!(%error, file = written.name, "configuration backup: cannot record it; it is kept");
        }
        let files = files?;
        let recorded = self.ports.plans.written(target).await?;
        let retention = retention(&recorded, &files, usize::from(plan.keep), &written.name);
        for old in retention.remove {
            match self.ports.folders.remove(target, &user, &old.name, &context).await {
                Ok(()) => self.forget(&old).await,
                Err(error) => {
                    tracing::warn!(%error, file = old.name, "configuration backup: cannot remove an old one");
                }
            }
        }
        for gone in retention.forget {
            tracing::info!(
                file = gone.name,
                "configuration backup: no longer in the folder as written; forgotten"
            );
            self.forget(&gone).await;
        }
        Ok(archive.name)
    }

    /// Takes on this machine's backups in a folder nothing was recorded
    /// for yet: those written before records were kept, or before it was
    /// set up anew or restored ([`adoptable`]); before the one just
    /// written, in the order of their times.
    async fn adopt(&self, target: &Target, files: &[FolderFile], just_written: &str) {
        match self.ports.plans.written(target).await {
            Ok(recorded) if recorded.is_empty() => {}
            Ok(_) => return,
            Err(error) => return tracing::warn!(%error, "configuration backup: cannot read what it wrote"),
        }
        for file in adoptable(files, just_written) {
            if let Err(error) = self.ports.plans.add_written(target, &file).await {
                return tracing::warn!(%error, file = file.name, "configuration backup: cannot take on an older one");
            }
            tracing::info!(file = file.name, "configuration backup: an older one taken on");
        }
    }

    async fn forget(&self, backup: &crate::domain::WrittenBackup) {
        if let Err(error) = self.ports.plans.forget_written(backup.id).await {
            tracing::warn!(%error, file = backup.name, "configuration backup: cannot forget an old one");
        }
    }

    /// Restores a backup on this installation: checked whole first (the
    /// passphrase, the layout, a database not newer than this release
    /// knows), then the host's part put back and the database staged for
    /// zendiloosd's next start, which follows at once. `actor` is none
    /// during the first setup, which the caller has allowed.
    pub async fn restore(
        &self,
        archive: Vec<u8>,
        passphrase: &str,
        actor: Option<&Actor>,
        request: &RequestContext,
    ) -> Result<Restored, RecoveryError> {
        let passphrase = Passphrase::new(passphrase)?;
        // Held before looking at what runs, as an update is: a job asked to
        // start meanwhile is seen here or sees the hold. Another restore is
        // refused at once; this one holds until zendiloosd starts again.
        let Some(held) = self.ports.restoring.take() else {
            return Err(RecoveryError::JobsRunning(vec![RESTORE_WORK.to_owned()]));
        };
        let running = self.ports.work.running().await;
        if !running.is_empty() {
            return Err(RecoveryError::JobsRunning(running));
        }
        let entry = |outcome| {
            let entry = self.entry("configuration.restore", outcome, request);
            match actor {
                Some(actor) => entry.by(actor),
                None => entry,
            }
        };
        // Into the restored database too: it replaces the one written here.
        let restored =
            self.ports.restorer.restore(archive, &passphrase, entry(Outcome::Success), request).await;
        let mut written = entry(if restored.is_ok() { Outcome::Success } else { Outcome::Failure });
        if let Ok(restored) = &restored {
            written = written.target(restored.manifest.host_name.clone());
        }
        self.audit(written).await;
        let restored = restored?;
        tracing::warn!(
            host = restored.manifest.host_name,
            version = restored.manifest.version,
            "configuration restored: zendiloosd restarts with it"
        );
        self.ports.restart.restart();
        held.keep();
        Ok(restored)
    }
}

#[cfg(test)]
mod tests;
