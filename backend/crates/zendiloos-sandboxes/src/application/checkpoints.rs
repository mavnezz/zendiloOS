//! A sandbox's checkpoints (docs/architecture.md, 4.17): snapshots of its
//! folder's share, taken by the agent before each start of a read-write
//! folder, by hand and before an undo, each naming the sandbox; what
//! changed in the folder since one; the folder copied back from one while
//! the sandbox is stopped (a job). Each sandbox keeps its newest few and
//! removes only older ones of its own.
//!
//! And the sandboxes defined again after a configuration was restored onto
//! a NAS installed afresh: those whose disks are there get their domains
//! back, a base image missing is built again, and one whose disks are gone
//! says so and can only be removed.

use async_trait::async_trait;
use zendiloos_jobs::Job;
use zendiloos_kernel::{Actor, AuditEntry, Outcome, RequestContext, Timestamp};

use super::life::{BOOTING, DomainAgain, STARTING, ShareRef, UNDOING, lock};
use super::{HostError, RuntimeStats, Sandboxes, SandboxesError, job_error, outcome};
use crate::domain::{
    BaseState, Changes, Checkpoint, CheckpointWhy, MAX_CHANGES, Record, Sandbox, base_name, outdated,
};

/// Where a sandbox's folder is: its checkpoints are snapshots of the share
/// `<pool>/<share>`, mounted on volume `volume`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPlace {
    pub pool: String,
    pub volume: u16,
    pub share: String,
    /// In the share.
    pub path: String,
}

/// A checkpoint as the host finds it on a share, of any sandbox's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointFound {
    pub label: String,
    pub taken_at: Timestamp,
    pub used_bytes: u64,
    /// The sandbox it names.
    pub sandbox: String,
    pub why: Option<CheckpointWhy>,
}

/// What a copy back did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Undone {
    pub written: u64,
    pub removed: u64,
    pub kept: u64,
}

/// The shares' snapshots a sandbox's checkpoints are, through the system
/// agent.
#[async_trait]
pub trait CheckpointHost: Send + Sync {
    /// Takes one, naming `sandbox` with the note `sandbox <name>`: its
    /// label.
    async fn take(
        &self,
        sandbox: &Sandbox,
        place: &FolderPlace,
        why: CheckpointWhy,
        context: &RequestContext,
    ) -> Result<String, HostError>;
    /// Every sandbox's on the share, in the order they were taken.
    async fn list(
        &self,
        place: &FolderPlace,
        context: &RequestContext,
    ) -> Result<Vec<CheckpointFound>, HostError>;
    /// Destroys one of the sandbox `id`'s; the host refuses one that names
    /// another.
    async fn release(
        &self,
        id: &str,
        place: &FolderPlace,
        label: &str,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// What changed in the folder since `label`, the first `limit`.
    async fn changes(
        &self,
        place: &FolderPlace,
        label: &str,
        limit: u32,
        context: &RequestContext,
    ) -> Result<Changes, HostError>;
    /// The folder copied back from `label` (the sandbox `id`'s, which is
    /// stopped).
    async fn undo(
        &self,
        id: &str,
        place: &FolderPlace,
        label: &str,
        context: &RequestContext,
    ) -> Result<Undone, HostError>;
}

/// A sandbox's checkpoints as its page shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointsView {
    /// Newest first.
    pub checkpoints: Vec<Checkpoint>,
    pub keep: u32,
    /// The share of its folder, and the folder in it; none without one.
    pub share: Option<ShareRef>,
    pub folder: Option<String>,
    /// Its folder is read-write: a checkpoint is taken at each start.
    pub at_start: bool,
}

/// Why libvirt has no domain for a sandbox after a configuration was
/// restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainMissing {
    /// Its disks are not on the storage (its pool was another): it can only
    /// be removed.
    Disks(Vec<String>),
    /// The sandboxes' storage is not there: its pool (as kept) is not
    /// imported, or the storage is not set up.
    Storage(Option<String>),
    /// libvirt or the agent refused, in its words.
    Failed(String),
}

/// What [`Sandboxes::define_missing`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DefinedAgain {
    /// Sandboxes defined again, by name.
    pub defined: Vec<String>,
    /// How many have no domain and wait.
    pub missing: usize,
    /// The base image whose build started, missing on the storage.
    pub building: Option<u32>,
}

impl Sandboxes {
    /// Refused where its disks are gone (it can only be removed), and while
    /// the storage is not there (it comes back with its pool): nothing is
    /// there to start, reset or change.
    pub(super) fn not_missing(&self, id: &str) -> Result<(), SandboxesError> {
        match lock(&self.life.missing).get(id) {
            Some(DomainMissing::Disks(_)) => Err(SandboxesError::DisksMissing),
            Some(DomainMissing::Storage(pool)) => Err(SandboxesError::StorageMissing(pool.clone())),
            Some(DomainMissing::Failed(_)) | None => Ok(()),
        }
    }

    /// Refused while another sandbox's folder is copied back that is
    /// `sandbox`'s, around it or in it: a read-write sandbox does not start
    /// into it. With `sandbox`'s seat taken before, one of the two always
    /// sees the other.
    pub(super) async fn not_copied_back(&self, sandbox: &Sandbox) -> Result<(), SandboxesError> {
        if sandbox.folder.as_ref().is_none_or(|folder| folder.read_only) {
            return Ok(());
        }
        for other in self.on_its_folder(sandbox).await? {
            if self.busy_with(&other.id) == Some(UNDOING) {
                return Err(SandboxesError::FolderBusy(other.name));
            }
        }
        Ok(())
    }

    /// Refused while another sandbox may write in `sandbox`'s folder, or
    /// copies it back: what one writes meanwhile would be lost, or come
    /// between. `sandbox`'s seat is taken before.
    async fn alone_in_its_folder(
        &self,
        sandbox: &Sandbox,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        // One without a record may have any folder: its own is not known.
        // The host first, so one recorded meanwhile is not taken for it.
        let stats: RuntimeStats = self.ports.runtime.stats(context).await?;
        let recorded = self.ports.sandboxes.list().await?;
        if let Some(unknown) =
            self.unrecorded(&stats, recorded.iter()).into_iter().find(|found| found.power.on())
        {
            return Err(SandboxesError::FolderBusy(unknown.called().to_owned()));
        }
        let others = self.on_its_folder(sandbox).await?;
        let writes = |other: &Sandbox| other.folder.as_ref().is_some_and(|folder| !folder.read_only);
        // What jobs do first, then what runs: a start that ends in between
        // is seen running.
        for other in &others {
            let busy = self.busy_with(&other.id);
            if busy == Some(UNDOING) || (writes(other) && matches!(busy, Some(STARTING | BOOTING))) {
                return Err(SandboxesError::FolderBusy(other.name.clone()));
            }
        }
        if others.is_empty() {
            return Ok(());
        }
        let stats: RuntimeStats = self.ports.runtime.stats(context).await?;
        match others.into_iter().find(|other| writes(other) && stats.power(&other.id).on()) {
            Some(other) => Err(SandboxesError::FolderBusy(other.name)),
            None => Ok(()),
        }
    }

    /// The other sandboxes whose folder is `sandbox`'s, around it or in it.
    async fn on_its_folder(&self, sandbox: &Sandbox) -> Result<Vec<Sandbox>, SandboxesError> {
        let Some(folder) = &sandbox.folder else { return Ok(Vec::new()) };
        let mut others = self.ports.sandboxes.list().await?;
        others.retain(|other| {
            other.id != sandbox.id && other.folder.as_ref().is_some_and(|its| its.overlaps(folder))
        });
        Ok(others)
    }

    /// Where its folder is; none without one.
    async fn place(&self, sandbox: &Sandbox) -> Result<Option<(FolderPlace, ShareRef)>, SandboxesError> {
        let Some(folder) = &sandbox.folder else { return Ok(None) };
        let share = self.ports.shares.locate(folder.share_id).await?.ok_or(SandboxesError::ShareNotFound)?;
        let place = FolderPlace {
            pool: share.pool.clone(),
            volume: share.volume,
            share: share.name.clone(),
            path: folder.path.clone(),
        };
        Ok(Some((place, share)))
    }

    /// Its folder's place, which a checkpoint needs.
    async fn place_of(&self, sandbox: &Sandbox) -> Result<FolderPlace, SandboxesError> {
        self.place(sandbox).await?.map(|(place, _)| place).ok_or(SandboxesError::NoFolder)
    }

    /// The sandbox's own checkpoints on its folder's share, newest first.
    async fn own(
        &self,
        sandbox: &Sandbox,
        place: &FolderPlace,
        context: &RequestContext,
    ) -> Result<Vec<Checkpoint>, HostError> {
        let mut own: Vec<Checkpoint> = self
            .ports
            .checkpoints
            .list(place, context)
            .await?
            .into_iter()
            .filter(|found| found.sandbox == sandbox.id)
            .map(|found| Checkpoint {
                label: found.label,
                taken_at: found.taken_at,
                why: found.why,
                used_bytes: found.used_bytes,
            })
            .collect();
        own.sort_by(|a, b| (b.taken_at, &b.label).cmp(&(a.taken_at, &a.label)));
        Ok(own)
    }

    /// The sandbox's checkpoints and how many it keeps.
    pub async fn checkpoints(
        &self,
        id: &str,
        context: &RequestContext,
    ) -> Result<CheckpointsView, SandboxesError> {
        let sandbox = self.find(id).await?;
        let Some((place, share)) = self.place(&sandbox).await? else {
            return Ok(CheckpointsView {
                checkpoints: Vec::new(),
                keep: sandbox.checkpoints_keep,
                share: None,
                folder: None,
                at_start: false,
            });
        };
        Ok(CheckpointsView {
            checkpoints: self.own(&sandbox, &place, context).await?,
            keep: sandbox.checkpoints_keep,
            at_start: sandbox.folder.as_ref().is_some_and(|folder| !folder.read_only),
            folder: Some(place.path),
            share: Some(share),
        })
    }

    /// A checkpoint taken for `sandbox`, audited: for `who`, or for the
    /// system (one the agent took at a start with the NAS).
    async fn audit_checkpoint(
        &self,
        sandbox: &Sandbox,
        label: &str,
        who: Option<&Actor>,
        at: Timestamp,
        context: &RequestContext,
    ) {
        let mut entry = AuditEntry::new(at, "sandboxes.checkpoint", Outcome::Success, context)
            .target(format!("{}@{label}", sandbox.name));
        if let Some(who) = who {
            entry = entry.by(who);
        }
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, "sandboxes: cannot write the audit log");
        }
    }

    /// A checkpoint was taken for `sandbox` (at a start `who` asked for):
    /// audited, and its older ones beyond what it keeps go.
    pub(super) async fn checkpointed(
        &self,
        sandbox: &Sandbox,
        label: &str,
        who: Option<&Actor>,
        context: &RequestContext,
    ) {
        self.audit_checkpoint(sandbox, label, who, self.ports.clock.now(), context).await;
        self.prune(sandbox, Some(label), context).await;
    }

    /// The labels of the checkpoints a start of `sandbox` takes that are
    /// there now: none where its folder is not read-write, which a start
    /// takes none of.
    pub(super) async fn start_checkpoints(
        &self,
        sandbox: &Sandbox,
        context: &RequestContext,
    ) -> Option<Vec<String>> {
        if !sandbox.folder.as_ref().is_some_and(|folder| !folder.read_only) {
            return None;
        }
        let place = self.place(sandbox).await.ok()??.0;
        let own = self.own(sandbox, &place, context).await.ok()?;
        Some(
            own.into_iter()
                .filter(|checkpoint| checkpoint.why == Some(CheckpointWhy::Start))
                .map(|checkpoint| checkpoint.label)
                .collect(),
        )
    }

    /// A start `who` asked for failed: a checkpoint the agent took for it
    /// before what failed (one not among `before`) is audited and the
    /// older ones beyond what it keeps go, as after any checkpoint.
    pub(super) async fn start_failed(
        &self,
        sandbox: &Sandbox,
        before: Option<Vec<String>>,
        who: &Actor,
        context: &RequestContext,
    ) {
        let Some(before) = before else { return };
        let Some(now) = self.start_checkpoints(sandbox, context).await else { return };
        let taken: Vec<String> = now.into_iter().filter(|label| !before.contains(label)).collect();
        for label in &taken {
            self.audit_checkpoint(sandbox, label, Some(who), self.ports.clock.now(), context).await;
        }
        if let Some(newest) = taken.first() {
            self.prune(sandbox, Some(newest), context).await;
        }
    }

    /// zendiloosd sees `sandbox` run that no job of its started: the agent
    /// started it with the NAS. The checkpoint it took at that start (its
    /// newest of a start, newer than the start its record knows of) is
    /// audited as the system's, and the record keeps that start, so a
    /// later look (zendiloosd started again) does not audit it twice; then
    /// its older ones beyond what it keeps go.
    pub(super) async fn joined(&self, sandbox: &Sandbox, context: &RequestContext) {
        self.audit_start_with_nas(sandbox, context).await;
        let taken = self.last_start(sandbox, context).await;
        self.prune(sandbox, taken.as_deref(), context).await;
    }

    /// The checkpoint taken last at a start of the sandbox's, by the order
    /// they were taken in: the clock may have been wrong as the NAS started,
    /// before it asked for the time.
    async fn last_start(&self, sandbox: &Sandbox, context: &RequestContext) -> Option<String> {
        let (place, _) = self.place(sandbox).await.ok()??;
        let listed = self.ports.checkpoints.list(&place, context).await.ok()?;
        let of_a_start =
            |found: &&CheckpointFound| found.sandbox == sandbox.id && found.why == Some(CheckpointWhy::Start);
        listed.iter().rfind(of_a_start).map(|found| found.label.clone())
    }

    async fn audit_start_with_nas(&self, sandbox: &Sandbox, context: &RequestContext) {
        if !sandbox.folder.as_ref().is_some_and(|folder| !folder.read_only) {
            return;
        }
        let Ok(Some((place, _))) = self.place(sandbox).await else { return };
        let Ok(own) = self.own(sandbox, &place, context).await else { return };
        // Newest first.
        let Some(newest) = own.into_iter().find(|checkpoint| checkpoint.why == Some(CheckpointWhy::Start))
        else {
            return;
        };
        let newer = |kept: &Sandbox| kept.started_at.is_none_or(|since| newest.taken_at > since);
        if !newer(sandbox) {
            return;
        }
        // No job changes its record meanwhile; one that runs now has it.
        let Ok(_busy) = self.take(&sandbox.id, "following") else { return };
        let Ok(Some(mut kept)) = self.ports.sandboxes.find(&sandbox.id).await else { return };
        if !newer(&kept) {
            return;
        }
        kept.started_at = Some(newest.taken_at);
        match self.ports.sandboxes.update(&kept).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                return tracing::warn!(%error, sandbox = %kept.id, "sandboxes: its start with the NAS is not kept");
            }
        }
        self.audit_checkpoint(&kept, &newest.label, None, newest.taken_at, context).await;
    }

    /// Lets go of the sandbox's checkpoints beyond the newest it keeps, as
    /// its record says now; never another's, nor the one just taken. A
    /// failure is logged: the next checkpoint tries again.
    pub(super) async fn prune(&self, sandbox: &Sandbox, just_taken: Option<&str>, context: &RequestContext) {
        let kept = match self.ports.sandboxes.find(&sandbox.id).await {
            Ok(Some(kept)) => kept,
            _ => sandbox.clone(),
        };
        let place = match self.place(&kept).await {
            Ok(Some((place, _))) => place,
            Ok(None) => return,
            Err(error) => {
                return tracing::warn!(%error, sandbox = %kept.id, "sandboxes: its checkpoints stay");
            }
        };
        let own = match self.own(&kept, &place, context).await {
            Ok(own) => own,
            Err(error) => {
                return tracing::warn!(%error, sandbox = %kept.id, "sandboxes: its checkpoints stay");
            }
        };
        for old in outdated(&own, kept.checkpoints_keep, self.ports.clock.now(), just_taken) {
            match self.ports.checkpoints.release(&kept.id, &place, &old.label, context).await {
                Ok(()) => {
                    tracing::info!(sandbox = %kept.id, label = old.label, "sandboxes: an old checkpoint went")
                }
                Err(error) => {
                    tracing::warn!(%error, sandbox = %kept.id, label = old.label, "sandboxes: an old checkpoint stays")
                }
            }
        }
    }

    /// Takes a checkpoint of the sandbox's folder now, by hand, running or
    /// stopped (`sandboxes.checkpoint`).
    pub async fn checkpoint_now(
        &self,
        id: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Checkpoint, SandboxesError> {
        let sandbox = self.ready(id).await?;
        let place = self.place_of(&sandbox).await?;
        let taken = self.ports.checkpoints.take(&sandbox, &place, CheckpointWhy::Hand, context).await;
        let label = match taken {
            Ok(label) => label,
            Err(error) => {
                let entry = AuditEntry::new(
                    self.ports.clock.now(),
                    "sandboxes.checkpoint",
                    Outcome::Failure,
                    context,
                )
                .by(actor)
                .target(sandbox.name.clone());
                if let Err(error) = self.ports.audit.record(entry).await {
                    tracing::error!(%error, "sandboxes: cannot write the audit log");
                }
                return Err(error.into());
            }
        };
        let entry =
            AuditEntry::new(self.ports.clock.now(), "sandboxes.checkpoint", Outcome::Success, context)
                .by(actor)
                .target(format!("{}@{label}", sandbox.name));
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, "sandboxes: cannot write the audit log");
        }
        self.prune(&sandbox, Some(&label), context).await;
        let own = self.own(&sandbox, &place, context).await?;
        Ok(own.into_iter().find(|checkpoint| checkpoint.label == label).unwrap_or(Checkpoint {
            label,
            taken_at: self.ports.clock.now(),
            why: Some(CheckpointWhy::Hand),
            used_bytes: 0,
        }))
    }

    /// One of the sandbox's own checkpoints, by its label.
    async fn own_checkpoint(
        &self,
        sandbox: &Sandbox,
        place: &FolderPlace,
        label: &str,
        context: &RequestContext,
    ) -> Result<Checkpoint, SandboxesError> {
        self.own(sandbox, place, context)
            .await?
            .into_iter()
            .find(|checkpoint| checkpoint.label == label)
            .ok_or(SandboxesError::NotFound)
    }

    /// What changed in the sandbox's folder since one of its checkpoints:
    /// the first `limit` (at most [`MAX_CHANGES`]), all counted.
    pub async fn changes(
        &self,
        id: &str,
        label: &str,
        limit: u32,
        context: &RequestContext,
    ) -> Result<Changes, SandboxesError> {
        let sandbox = self.find(id).await?;
        let place = self.place_of(&sandbox).await?;
        self.own_checkpoint(&sandbox, &place, label, context).await?;
        Ok(self.ports.checkpoints.changes(&place, label, limit.min(MAX_CHANGES), context).await?)
    }

    /// Copies the sandbox's folder back from one of its checkpoints, in a
    /// job (`sandboxes.undo`): only while it is stopped and no other
    /// sandbox writes there, its name typed again; a checkpoint is taken
    /// first, so the undo can be undone too. Never a rollback of the share.
    pub async fn undo(
        &self,
        id: &str,
        label: &str,
        confirm: &str,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Job, SandboxesError> {
        let (sandbox, busy) = self.take_ready(id, UNDOING).await?;
        if confirm.trim() != sandbox.name {
            return Err(SandboxesError::ConfirmationMismatch);
        }
        let place = self.place_of(&sandbox).await?;
        if self.power(id, context).await?.0.on() {
            return Err(SandboxesError::Running);
        }
        self.alone_in_its_folder(&sandbox, context).await?;
        self.own_checkpoint(&sandbox, &place, label, context).await?;
        let this = self.clone();
        let (who, context, label) = (actor.clone(), context.clone(), label.to_owned());
        let job = self
            .ports
            .jobs
            .start("sandboxes.undo", Some(sandbox.name.clone()), Some(actor), move |progress| async move {
                let _busy = busy;
                progress.step("checkpoint", Some(0.05)).await;
                let before =
                    this.ports.checkpoints.take(&sandbox, &place, CheckpointWhy::Undo, &context).await;
                let before = match before {
                    Ok(before) => before,
                    Err(error) => {
                        this.audit_sandbox("sandboxes.undo", Outcome::Failure, &sandbox, &who, &context)
                            .await;
                        return Err(job_error(error));
                    }
                };
                let taken_at = this.ports.clock.now();
                progress.step("copying", Some(0.1)).await;
                let done = this.ports.checkpoints.undo(&sandbox.id, &place, &label, &context).await;
                // Refused, the agent changed nothing (the sandbox ran after
                // all, another copy back still ran): the checkpoint taken
                // for it goes again. Any other end may have changed the
                // folder, and it stays.
                let released = match &done {
                    Err(HostError::Refused(_)) => {
                        match this.ports.checkpoints.release(&sandbox.id, &place, &before, &context).await {
                            Ok(()) => true,
                            Err(error) => {
                                tracing::warn!(%error, sandbox = %sandbox.id, label = before, "sandboxes: the checkpoint of an undo refused stays");
                                false
                            }
                        }
                    }
                    _ => false,
                };
                if !released {
                    this.audit_checkpoint(&sandbox, &before, Some(&who), taken_at, &context).await;
                }
                let entry =
                    AuditEntry::new(this.ports.clock.now(), "sandboxes.undo", outcome(&done), &context)
                        .by(&who)
                        .target(format!("{}@{label}", sandbox.name));
                if let Err(error) = this.ports.audit.record(entry).await {
                    tracing::error!(%error, "sandboxes: cannot write the audit log");
                }
                let undone = done.map_err(job_error)?;
                tracing::info!(
                    sandbox = %sandbox.id,
                    label,
                    written = undone.written,
                    removed = undone.removed,
                    kept = undone.kept,
                    "sandboxes: a folder was copied back from a checkpoint"
                );
                this.prune(&sandbox, Some(&before), &context).await;
                Ok(())
            })
            .await?;
        Ok(job)
    }

    /// Defines the domains libvirt lacks again from the records: after a
    /// configuration was restored onto a NAS installed afresh (at
    /// zendiloosd's start, once a pool's mounts came back, once the plugin
    /// is installed or its storage set up). Each sandbox whose disks are on
    /// the storage gets its domain (its QEMU account, kernel and tools disk
    /// made as at a start); one whose disks are not says so and can only be
    /// removed; one being worked on is passed by. A base image the records
    /// had and the storage lacks (its pool was another) is built again in
    /// its job, so sandboxes can be made again; not while the storage
    /// cannot be read.
    pub async fn define_missing(&self, context: &RequestContext) -> Result<DefinedAgain, SandboxesError> {
        let mut done = DefinedAgain::default();
        let facts = self.ports.host.facts(context).await?;
        if !facts.installed() {
            return Ok(done);
        }
        let sandboxes: Vec<Sandbox> = self
            .ports
            .sandboxes
            .list()
            .await?
            .into_iter()
            .filter(|sandbox| sandbox.record == Record::Ready)
            .collect();
        let Some(storage) = facts.storage.clone() else {
            let kept = self.ports.settings.storage().await?.map(|storage| storage.pool);
            let mut missing = lock(&self.life.missing);
            for sandbox in &sandboxes {
                missing.insert(sandbox.id.clone(), DomainMissing::Storage(kept.clone()));
            }
            done.missing = sandboxes.len();
            return Ok(done);
        };
        for listed in sandboxes {
            let Ok(_busy) = self.take(&listed.id, "defining") else { continue };
            // As its record is now.
            let Some(sandbox) =
                self.ports.sandboxes.find(&listed.id).await?.filter(|s| s.record == Record::Ready)
            else {
                continue;
            };
            let missing = match self.ports.runtime.define_again(&sandbox, &storage, context).await {
                Ok(DomainAgain::There) => None,
                Ok(DomainAgain::Defined) => {
                    let entry = AuditEntry::new(
                        self.ports.clock.now(),
                        "sandboxes.define_again",
                        Outcome::Success,
                        context,
                    )
                    .target(sandbox.name.clone());
                    if let Err(error) = self.ports.audit.record(entry).await {
                        tracing::error!(%error, "sandboxes: cannot write the audit log");
                    }
                    tracing::info!(
                        sandbox = sandbox.name,
                        "sandboxes: its domain was defined again from the records"
                    );
                    done.defined.push(sandbox.name.clone());
                    None
                }
                Ok(DomainAgain::DisksMissing(disks)) => Some(DomainMissing::Disks(disks)),
                Err(HostError::Refused(reason) | HostError::Failed(reason)) => {
                    tracing::warn!(
                        sandbox = sandbox.name,
                        reason,
                        "sandboxes: its domain cannot be defined again"
                    );
                    // Its pool is only not imported: it comes back with it.
                    match self.pool_here(&storage, context).await {
                        Ok(false) => Some(DomainMissing::Storage(Some(storage.pool.clone()))),
                        Ok(true) | Err(_) => Some(DomainMissing::Failed(reason)),
                    }
                }
                Err(HostError::Port(error)) => return Err(error.into()),
            };
            let mut known = lock(&self.life.missing);
            match missing {
                Some(missing) => {
                    known.insert(sandbox.id.clone(), missing);
                    done.missing += 1;
                }
                None => {
                    known.remove(&sandbox.id);
                }
            }
        }
        // A base the configuration had that the storage lacks: built again.
        let recorded = self.ports.bases.list().await?;
        let had = recorded.iter().any(|base| base.state == BaseState::Ready);
        let ready = facts.bases.iter().any(|found| found.ready);
        if facts.bases_known && had && !ready && self.building_now().is_none() {
            match self.build_base_for(None, context).await {
                Ok((number, _)) => {
                    tracing::info!(base = base_name(number), "sandboxes: the base image is built again");
                    done.building = Some(number);
                }
                Err(error) => tracing::warn!(%error, "sandboxes: the base image is not built again now"),
            }
        }
        Ok(done)
    }

    /// Follows a restore at zendiloosd's start: once, then again a few times
    /// while the agent cannot be asked yet.
    pub async fn define_missing_at_start(&self) {
        let context = RequestContext::default();
        for _ in 0..20 {
            match self.define_missing(&context).await {
                Ok(done) => {
                    if !done.defined.is_empty() {
                        tracing::info!(
                            defined = done.defined.join(", "),
                            "sandboxes: defined again from the records"
                        );
                    }
                    if done.missing > 0 {
                        tracing::warn!(missing = done.missing, "sandboxes: sandboxes without a domain wait");
                    }
                    return;
                }
                Err(error) => {
                    tracing::info!(%error, "sandboxes: the sandboxes' domains cannot be looked at yet")
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        }
        tracing::warn!("sandboxes: the sandboxes' domains were not looked at");
    }

    /// A sandbox's record went: nothing of its own is left in memory.
    pub(super) fn forget_missing(&self, id: &str) {
        lock(&self.life.missing).remove(id);
    }
}
