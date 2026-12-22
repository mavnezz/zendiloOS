//! Volumes backed up on a schedule or by hand, and restored (docs/
//! architecture.md, 4.9). A run is a job: it claims its volume, waits for
//! its turn (one backup or restore at a time on the NAS, see `work`), stops
//! the containers that use the volume if the plan says so, has the
//! privileged agent write the archive into the share, starts the
//! containers again whatever came of it once nothing else holds them, is
//! recorded, removes the oldest archives beyond the plan's number (only
//! those recorded, each by its identity) and tells a failure as a
//! notification. A restore checks the archive against its record and
//! replaces the volume's contents, the containers that use it stopped
//! meanwhile only when asked to.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use zendiloos_jobs::{Job, Progress};
use zendiloos_kernel::{Actor, AuditEntry, Outcome, RequestContext, Timestamp};
use zendiloos_notify::{Level, NewNotification};

use super::ports::{EngineError, NewBackup, SharePlace, ShareReaders, Steps};
use super::{Containers, ContainersError, job_error};
use crate::domain::{
    Backup, BackupPlan, BackupSchedule, BackupTarget, WrittenBackup, backup_stem, beyond, is_volume_name,
    stale_failures, users,
};

/// Whether the agent's answer says its work ended: any answer does, a
/// lost connection does not.
fn answered<T>(outcome: &Result<T, EngineError>) -> bool {
    !matches!(outcome, Err(EngineError::Port(_)))
}

/// A run on schedule that failed this soon after its start is tried again:
/// one that failed late got far, and would each time.
const FAILED_SOON_SECONDS: i64 = 10 * 60;

/// Whether `error` may be gone in some minutes (Docker still starting, a
/// pool still being imported): not one that someone has to put right.
fn may_pass(error: &ContainersError) -> bool {
    !matches!(
        error,
        ContainersError::NotFound
            | ContainersError::Denied
            | ContainersError::Invalid(_)
            | ContainersError::Refused(_)
            | ContainersError::PlanPaused(_)
    )
}

/// A plan and when it runs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    pub plan: BackupPlan,
    pub next_at: Timestamp,
}

/// A plan as an administrator sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanInput {
    pub target: BackupTarget,
    pub schedule: BackupSchedule,
    pub keep: u32,
    pub stop_containers: bool,
}

/// Which volume a backup is restored into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreTarget {
    /// The volume it was taken of; made again if it is gone, as the
    /// manifest says.
    OwnName,
    /// Another volume that exists.
    Existing(String),
}

/// The newest step not yet published, and whether a task publishes.
#[derive(Default)]
struct Pending {
    step: Option<(String, Option<u8>)>,
    publishing: bool,
}

/// A job's step and progress from a step reported without waiting: the
/// newest is published, one at a time.
pub(super) struct JobSteps {
    progress: Progress,
    pending: Arc<Mutex<Pending>>,
}

impl JobSteps {
    pub(super) fn new(progress: Progress) -> Self {
        Self { progress, pending: Arc::default() }
    }
}

impl Steps for JobSteps {
    fn step(&self, step: &str, percent: Option<u8>) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.step = Some((step.to_owned(), percent));
        if pending.publishing {
            return;
        }
        pending.publishing = true;
        let (progress, shared) = (self.progress.clone(), self.pending.clone());
        tokio::spawn(async move {
            loop {
                let next = {
                    let mut pending = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    match pending.step.take() {
                        Some(next) => next,
                        None => {
                            pending.publishing = false;
                            return;
                        }
                    }
                };
                progress.step(&next.0, next.1.map(|p| f32::from(p) / 100.0)).await;
            }
        });
    }

    fn note(&self, line: &str) {
        self.progress.line(line);
    }
}

impl Containers {
    pub(super) fn plan_view(&self, plan: BackupPlan) -> PlanView {
        let now = self.now();
        let next_at = plan.schedule.next(now, &|at| self.ports.clock.utc_offset(at));
        PlanView { plan, next_at }
    }

    /// Who may read share `share_id`, a share `actor` may put backups in:
    /// whoever may read a backup's folder reads all of the volume's
    /// contents, files the containers keep to themselves included.
    pub async fn backup_readers(
        &self,
        share_id: i64,
        actor: &Actor,
    ) -> Result<ShareReaders, ContainersError> {
        let places = self.ports.storage.places(actor).await?;
        if !places.iter().any(|place| place.share_id == share_id) {
            return Err(ContainersError::Denied);
        }
        self.ports.backup_shares.readers(share_id).await?.ok_or(ContainersError::NotFound)
    }

    pub async fn backup_plan(&self, volume: &str) -> Result<Option<PlanView>, ContainersError> {
        let plans = self.ports.backups.plans().await?;
        Ok(plans.into_iter().find(|p| p.volume == volume).map(|plan| self.plan_view(plan)))
    }

    /// Makes or replaces the plan of `volume`: a local volume whose data
    /// lies in Docker's folder, into a share `actor` may write.
    pub async fn set_backup_plan(
        &self,
        volume: &str,
        input: PlanInput,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<PlanView, ContainersError> {
        let found = self.find_volume(volume, context).await?;
        if !found.backed_up_here() {
            return Err(ContainersError::Refused(format!(
                "{volume} is no local volume with its data in Docker's folder: it is not backed up here"
            )));
        }
        let places = self.ports.storage.places(actor).await?;
        if !places.iter().any(|place| place.share_id == input.target.share_id) {
            return Err(ContainersError::Denied);
        }
        let plan = BackupPlan {
            volume: found.name,
            target: BackupTarget {
                share_id: input.target.share_id,
                folder: input.target.folder.trim_matches('/').to_owned(),
            },
            schedule: input.schedule,
            keep: input.keep,
            stop_containers: input.stop_containers,
            since: self.now(),
            // Set anew for a volume that is there: it runs again.
            paused: false,
        }
        .checked()?;
        let done = self.ports.backups.save_plan(&plan).await.map_err(Into::into);
        self.audited("containers.backup_plan", volume, actor, context, done).await?;
        self.again.forget(&plan.volume);
        Ok(self.plan_view(plan))
    }

    pub async fn delete_backup_plan(
        &self,
        volume: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), ContainersError> {
        let done = match self.ports.backups.delete_plan(volume).await {
            Ok(true) => {
                self.again.forget(volume);
                Ok(())
            }
            Ok(false) => return Err(ContainersError::NotFound),
            Err(error) => Err(error.into()),
        };
        self.audited("containers.backup_plan_delete", volume, actor, context, done).await
    }

    /// The runs of `volume`'s backups, the newest first.
    pub async fn backups(&self, volume: &str) -> Result<Vec<Backup>, ContainersError> {
        Ok(self.ports.backups.backups(Some(volume)).await?)
    }

    /// Backs up `volume` as its plan says, now, in a job.
    pub async fn back_up_now(
        &self,
        volume: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, ContainersError> {
        let plan = self.backup_plan(volume).await?.ok_or(ContainersError::NotFound)?.plan;
        if plan.paused {
            return Err(ContainersError::PlanPaused(plan.volume));
        }
        self.start_backup(plan, None, Some(actor), context).await
    }

    /// Starts the backups whose time has come; run every minute. A plan
    /// counts as run once it was started: the next comes at its time. One
    /// that failed soon for what may pass is tried again a few times
    /// ([`TryAgain`]) before that is told. A plan noted while the clock was ahead counts from
    /// now on, once the clock was put right. A plan whose volume is gone is
    /// paused instead of failing every time: until an administrator resumes
    /// it, as a volume of that name made again may be another one, whose
    /// backups would push the gone one's out of what the plan keeps.
    pub async fn run_due_backups(&self) -> Vec<Job> {
        // While an update of the system installs no job starts: what is
        // due stays due until it is done.
        if let Some(why) = self.ports.jobs.held().await {
            tracing::info!(why, "backups: what is due waits until the update is done");
            return Vec::new();
        }
        let now = self.now();
        let offsets = |at| self.ports.clock.utc_offset(at);
        let plans = match self.ports.backups.plans().await {
            Ok(plans) => plans,
            Err(error) => {
                tracing::warn!(%error, "backups: cannot read the plans");
                return Vec::new();
            }
        };
        let mut jobs = Vec::new();
        let mut due = Vec::new();
        for plan in plans {
            if plan.noted_ahead(now) {
                tracing::info!(
                    volume = plan.volume,
                    "backups: the plan was noted ahead of the clock; due from now"
                );
                if let Err(error) = self.ports.backups.ran(&plan.volume, now).await {
                    tracing::warn!(%error, volume = plan.volume, "backups: cannot note the plan anew");
                }
            } else if plan.is_due(now, &offsets) && !self.again.waits(&plan.volume, now) {
                due.push(plan);
            }
        }
        if !due.is_empty() {
            match self.ports.engine.volumes(&RequestContext::default()).await {
                Ok(volumes) => {
                    let (there, gone): (Vec<BackupPlan>, Vec<BackupPlan>) =
                        due.into_iter().partition(|plan| volumes.iter().any(|v| v.name == plan.volume));
                    due = there;
                    for plan in gone {
                        tracing::info!(
                            volume = plan.volume,
                            "backups: the volume is gone; its plan is paused"
                        );
                        if let Err(error) = self.ports.backups.pause_plan(&plan.volume, true, now).await {
                            tracing::warn!(%error, volume = plan.volume, "backups: cannot pause the plan");
                        }
                    }
                }
                // Docker does not answer: the runs fail and are told.
                Err(error) => tracing::info!(%error, "backups: cannot look at the volumes"),
            }
        }
        for plan in due {
            if let Err(error) = self.ports.backups.ran(&plan.volume, now).await {
                tracing::warn!(%error, volume = plan.volume, "backups: cannot note the run; not started");
                continue;
            }
            match self.start_backup(plan.clone(), Some(now), None, &RequestContext::default()).await {
                Ok(job) => jobs.push(job),
                Err(error) => {
                    tracing::warn!(%error, volume = plan.volume, "backups: not started on schedule");
                    if !self.tried_again(&plan, Some(now), now, &error).await {
                        self.told_failure(&plan.volume, &error.to_string()).await;
                    }
                }
            }
        }
        jobs
    }

    /// Whether the run of `plan`, on schedule, `noted` then and failed after
    /// it began at `started_at`, is tried again shortly: the plan is due as
    /// it was before (kept in the database, so also after a restart).
    async fn tried_again(
        &self,
        plan: &BackupPlan,
        noted: Option<Timestamp>,
        started_at: Timestamp,
        error: &ContainersError,
    ) -> bool {
        let (Some(noted), now) = (noted, self.now()) else { return false };
        let soon = now.unix_seconds() - started_at.unix_seconds() < FAILED_SOON_SECONDS;
        if soon && may_pass(error) && self.again.failed(&plan.volume, now) {
            match self.ports.backups.due_again(&plan.volume, noted, plan.since).await {
                Ok(true) => {
                    tracing::info!(%error, volume = plan.volume, "backups: failed; tried again in some minutes");
                    return true;
                }
                // Changed meanwhile: its new schedule holds.
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, volume = plan.volume, "backups: cannot note that it is due again");
                }
            }
        }
        self.again.forget(&plan.volume);
        false
    }

    pub(super) async fn told_failure(&self, volume: &str, reason: &str) {
        let told = NewNotification::new(Level::Error, "docker_backup_failed")
            .with("volume", volume)
            .with("reason", reason);
        self.ports.notifier.notify(told).await;
    }

    /// `noted` when a run on schedule was counted as run.
    async fn start_backup(
        &self,
        plan: BackupPlan,
        noted: Option<Timestamp>,
        actor: Option<&Actor>,
        context: &RequestContext,
    ) -> Result<Job, ContainersError> {
        self.claim(&plan.volume, plan.stop_containers, context).await?;
        let this = self.clone();
        let (who, context) = (actor.cloned(), context.clone());
        let volume = plan.volume.clone();
        let started = self
            .ports
            .jobs
            .start("containers.volume_backup", Some(volume.clone()), actor, move |progress| async move {
                let steps = JobSteps::new(progress);
                this.turn(&plan.volume, &steps).await;
                let done = this.run_backup(&plan, noted, who.as_ref(), &context, &steps).await;
                done.map_err(|error| job_error(&error))
            })
            .await;
        if started.is_err() {
            self.unclaim(&volume);
        }
        Ok(started?)
    }

    /// One run, once its turn came: recorded, audited and told if it
    /// failed; its claim ends with it.
    async fn run_backup(
        &self,
        plan: &BackupPlan,
        noted: Option<Timestamp>,
        actor: Option<&Actor>,
        context: &RequestContext,
        steps: &dyn Steps,
    ) -> Result<(), ContainersError> {
        let started_at = self.now();
        let new = NewBackup {
            volume: plan.volume.clone(),
            share_id: plan.target.share_id,
            started_at,
            by: actor.map(|a| a.name.clone()),
        };
        let id = match self.ports.backups.start(&new).await {
            Ok(id) => id,
            Err(error) => {
                self.unclaim(&plan.volume);
                let error = ContainersError::from(error);
                self.told_failure(&plan.volume, &error.to_string()).await;
                return Err(error);
            }
        };
        let stood = AtomicBool::new(false);
        let (written, restarted) = self.backup_steps(plan, started_at, &stood, context, steps).await;
        let outcome: Result<&WrittenBackup, String> = written.as_ref().map_err(ToString::to_string);
        let finished = outcome.as_ref().map(|written| *written).map_err(String::as_str);
        if let Err(error) = self.ports.backups.finish(id, self.now(), finished).await {
            tracing::error!(%error, volume = plan.volume, "backups: cannot record how the run ended");
        }
        let again = match &written {
            // Not once its containers stood still: they would again with
            // every try.
            Err(error) if !stood.load(Ordering::Relaxed) => {
                self.tried_again(plan, noted, started_at, error).await
            }
            Err(_) => {
                self.again.forget(&plan.volume);
                false
            }
            Ok(_) => {
                // Backed up by hand while the run on schedule was to be
                // tried again: that one is done with too.
                if self.again.forget(&plan.volume)
                    && noted.is_none()
                    && let Err(error) = self.ports.backups.ran(&plan.volume, self.now()).await
                {
                    tracing::warn!(%error, volume = plan.volume, "backups: cannot note the run");
                }
                false
            }
        };
        // Told although it is tried again: containers that stay stopped.
        let again = again && restarted.is_ok();
        let done = written.map(|_| ()).and(restarted);
        let outcome = if done.is_ok() { Outcome::Success } else { Outcome::Failure };
        let mut entry = AuditEntry::new(self.now(), "containers.volume_backup", outcome, context)
            .target(plan.volume.clone());
        if let Some(actor) = actor {
            entry = entry.by(actor);
        }
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, "containers: cannot write the audit log");
        }
        match &done {
            Ok(()) => self.retain(plan, context).await,
            Err(_) if again => {}
            Err(error) => self.told_failure(&plan.volume, &error.to_string()).await,
        }
        self.forget_stale_failures(&plan.volume).await;
        done
    }

    /// Forgets the failed runs of `volume` beyond the newest ten: after
    /// every run, also while a plan keeps failing.
    async fn forget_stale_failures(&self, volume: &str) {
        let backups = match self.ports.backups.backups(Some(volume)).await {
            Ok(backups) => backups,
            Err(error) => return tracing::warn!(%error, "backups: cannot read the runs to forget"),
        };
        for stale in stale_failures(&backups) {
            if let Err(error) = self.ports.backups.forget(stale.id).await {
                tracing::warn!(%error, "backups: cannot forget an old failure");
            }
        }
    }

    /// Stops what the plan says, backs up, starts again once nothing else
    /// holds them: what was written, and whether everything stopped runs
    /// again. `stood` says once containers were asked to stop.
    async fn backup_steps(
        &self,
        plan: &BackupPlan,
        started_at: Timestamp,
        stood: &AtomicBool,
        context: &RequestContext,
        steps: &dyn Steps,
    ) -> (Result<WrittenBackup, ContainersError>, Result<(), ContainersError>) {
        let ready = async {
            let volume = self.find_volume(&plan.volume, context).await.map_err(|error| match error {
                ContainersError::NotFound => {
                    ContainersError::Failed(format!("the volume {} is gone", plan.volume))
                }
                other => other,
            })?;
            if !volume.backed_up_here() {
                return Err(ContainersError::Refused(format!("{} is not backed up here", plan.volume)));
            }
            let place =
                self.ports.backup_shares.locate(plan.target.share_id).await?.ok_or_else(|| {
                    ContainersError::Failed("the share the backups go to is gone".to_owned())
                })?;
            Ok(place)
        }
        .await;
        let place = match ready {
            Ok(place) => place,
            Err(error) => return (Err(error), self.finish(&plan.volume, true, steps, context).await),
        };
        stood.store(plan.stop_containers, Ordering::Relaxed);
        if plan.stop_containers
            && let Err(error) = self.stop_users(&plan.volume, steps, context).await
        {
            return (Err(error), self.finish(&plan.volume, true, steps, context).await);
        }
        steps.step("backing_up", Some(0));
        let offset = self.ports.clock.utc_offset(started_at);
        let stem = backup_stem(&plan.volume, started_at, offset);
        let written = self
            .ports
            .archiver
            .back_up(&plan.volume, &place, &plan.target.folder, &stem, steps, context)
            .await;
        let ended = answered(&written);
        (written.map_err(Into::into), self.finish(&plan.volume, ended, steps, context).await)
    }

    /// Removes the archives beyond the plan's number: only those recorded,
    /// each by the identity it had when written.
    async fn retain(&self, plan: &BackupPlan, context: &RequestContext) {
        let backups = match self.ports.backups.backups(Some(&plan.volume)).await {
            Ok(backups) => backups,
            Err(error) => return tracing::warn!(%error, "backups: cannot read the runs to keep"),
        };
        for old in beyond(&backups, plan.keep) {
            let Some(written) = old.written() else { continue };
            let removed = match self.ports.backup_shares.locate(old.share_id).await {
                // The share went, and the files with it.
                Ok(None) => Ok(()),
                Ok(Some(place)) => self.remove_files(&place, written, context).await,
                Err(error) => Err(error.into()),
            };
            match removed {
                Ok(()) => {
                    if let Err(error) = self.ports.backups.forget(old.id).await {
                        tracing::warn!(%error, "backups: cannot forget a removed backup");
                    }
                    let entry = AuditEntry::new(
                        self.now(),
                        "containers.volume_backup_remove",
                        Outcome::Success,
                        context,
                    )
                    .target(written.archive.path.clone());
                    if let Err(error) = self.ports.audit.record(entry).await {
                        tracing::error!(%error, "containers: cannot write the audit log");
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, path = written.archive.path, "backups: an old archive stays")
                }
            }
        }
    }

    pub(super) async fn remove_files(
        &self,
        place: &SharePlace,
        written: &WrittenBackup,
        context: &RequestContext,
    ) -> Result<(), ContainersError> {
        for file in [&written.archive, &written.manifest] {
            // Gone, or another file now: either way not ours to remove.
            if !self.ports.archiver.remove(place, file, context).await? {
                tracing::info!(path = file.path, "backups: an old file was gone or replaced; left alone");
            }
        }
        Ok(())
    }

    /// Restores backup `id` into `target`, in a job. Running containers
    /// that use the volume are stopped meanwhile and started again after
    /// only if `stop_containers`; otherwise it is refused.
    pub async fn restore_backup(
        &self,
        id: i64,
        target: RestoreTarget,
        stop_containers: bool,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, ContainersError> {
        let backup = self.ports.backups.backup(id).await?.ok_or(ContainersError::NotFound)?;
        let Some(written) = backup.written().cloned() else {
            return Err(ContainersError::Refused("only a backup that succeeded can be restored".into()));
        };
        let name = match &target {
            RestoreTarget::OwnName => backup.volume.clone(),
            RestoreTarget::Existing(name) => name.clone(),
        };
        let existing = self.ports.engine.volumes(context).await?.into_iter().find(|v| v.name == name);
        match &existing {
            None if matches!(target, RestoreTarget::Existing(_)) => return Err(ContainersError::NotFound),
            None if backup.driver != "local" || !is_volume_name(&name) => {
                return Err(ContainersError::Refused(format!("{name} cannot be made again here")));
            }
            Some(volume) if !volume.backed_up_here() => {
                return Err(ContainersError::Refused(format!(
                    "{name} is no local volume with its data in Docker's folder"
                )));
            }
            _ => {}
        }
        let containers = self.ports.engine.containers(context).await?;
        let running: Vec<String> =
            users(&name, &containers).into_iter().filter(|u| u.running).map(|u| u.name).collect();
        if !running.is_empty() && !stop_containers {
            return Err(ContainersError::VolumeInUse(running));
        }
        let place = self
            .ports
            .backup_shares
            .locate(backup.share_id)
            .await?
            .ok_or_else(|| ContainersError::Refused("the share the backup lies in is gone".into()))?;
        self.claim(&name, true, context).await?;
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let audited = format!("{name} ← {}", written.archive.path);
        let volume = name.clone();
        let started = self
            .ports
            .jobs
            .start("containers.volume_restore", Some(name.clone()), Some(actor), move |progress| async move {
                let steps = JobSteps::new(progress);
                this.turn(&name, &steps).await;
                let mut made = false;
                let ready = async {
                    // Started meanwhile, by hand or by Docker: not stopped
                    // unless asked to.
                    if !stop_containers {
                        let containers = this.ports.engine.containers(&context).await?;
                        let running: Vec<String> = users(&name, &containers)
                            .into_iter()
                            .filter(|u| u.running)
                            .map(|u| u.name)
                            .collect();
                        if !running.is_empty() {
                            return Err(ContainersError::VolumeInUse(running));
                        }
                    }
                    if existing.is_none() {
                        steps.step("creating", None);
                        this.ports.engine.create_volume(&name, &backup.labels, &context).await?;
                        made = true;
                    }
                    this.stop_users(&name, &steps, &context).await?;
                    Ok(())
                }
                .await;
                let restored = match ready {
                    Ok(()) => {
                        steps.step("restoring", Some(0));
                        let restored =
                            this.ports.archiver.restore(&name, &place, &written, &steps, &context).await;
                        let ended = answered(&restored);
                        restored.map_err(|error| (error.into(), ended))
                    }
                    Err(error) => Err((error, true)),
                };
                let ended = restored.as_ref().err().is_none_or(|(_, ended)| *ended);
                // A volume made for it and left empty goes again, once the
                // agent's work on it surely ended.
                if made
                    && restored.is_err()
                    && ended
                    && let Err(error) = this.ports.engine.remove_volume(&name, &context).await
                {
                    tracing::warn!(%error, volume = name, "backups: the volume made to restore into stays");
                }
                if let Ok(Some(left)) = &restored {
                    tracing::warn!(volume = name, left, "backups: restored; old contents are partly left");
                    steps.note(&format!(
                        "The old contents of {name} are partly left beside its data in {left}; \
                         they are removed before its next restore, or when the agent starts again."
                    ));
                }
                let started_again = this.finish(&name, ended, &steps, &context).await;
                let done = match (restored, started_again) {
                    (Err((error, _)), _) => Err(error),
                    (Ok(_), Err(error)) => Err(ContainersError::Failed(format!("restored; {error}"))),
                    (Ok(_), Ok(())) => Ok(()),
                };
                let done = this.audited("containers.volume_restore", &audited, &who, &context, done).await;
                done.map_err(|error| job_error(&error))
            })
            .await;
        if started.is_err() {
            self.unclaim(&volume);
        }
        Ok(started?)
    }

    /// After a restart: runs that were under way failed and are told, and
    /// the containers backups and restores had stopped are started again
    /// once the agent said nothing works on their volumes any more (Docker
    /// may not be up yet: then every minute until they run). Call once at
    /// startup; how many runs were cut off.
    pub async fn recover_backups(&self) -> usize {
        let interrupted = match self.ports.backups.interrupted(self.now()).await {
            Ok(interrupted) => interrupted,
            Err(error) => {
                tracing::warn!(%error, "backups: cannot look at the runs cut off");
                Vec::new()
            }
        };
        for run in &interrupted {
            self.told_failure(&run.volume, "zendiloosd stopped while it ran").await;
        }
        let started = self.start_owed_containers().await;
        if started > 0 {
            tracing::info!(started, "backups: containers stopped before a restart run again");
        }
        interrupted.len()
    }
}
