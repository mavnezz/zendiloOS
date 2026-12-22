//! Use cases on shares. Every change keeps the database and the SMB and
//! NFS servers' configuration in step; the configuration is always written
//! as a whole from the database. Access is the share's as a whole
//! (docs/architecture.md, 4.4): a change of rules changes no file, only
//! what Samba and the file manager allow, and a change that takes access
//! away from anyone also ends the share's open SMB connections.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use zendiloos_jobs::{Job, JobError};
use zendiloos_kernel::{Actor, AuditEntry, Outcome, PortError, RequestContext, ToldOnce, WorkHeld};

use super::SharingPorts;
use super::migrations::Migrations;
use super::ports::{DatasetGuids, HostDatasets, HostError, Names};
use crate::domain::{
    Access, AccessRule, FileServices, HomesSpec, InvalidFileServices, InvalidNfsHost, InvalidShareName,
    NewShare, NfsClient, NfsSpec, Permission, Principal, Share, ShareId, ShareName, ShareSettings,
    ShareUsage, SharingConfig, SmbSpec, Subject, effective, nfs_host,
};

pub const MAX_DESCRIPTION_CHARS: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum SharingError {
    #[error(transparent)]
    InvalidName(#[from] InvalidShareName),
    #[error(transparent)]
    InvalidNetwork(#[from] InvalidNfsHost),
    #[error(transparent)]
    InvalidServices(#[from] InvalidFileServices),
    #[error("the description must be at most {MAX_DESCRIPTION_CHARS} characters, without line breaks")]
    InvalidDescription,
    #[error("a share with this name exists")]
    NameTaken,
    #[error("there is no such volume")]
    VolumeNotFound,
    #[error("there is no such share")]
    ShareNotFound,
    #[error("an account or group in the rules does not exist")]
    UnknownSubject,
    #[error("an account, group or network is listed twice")]
    Duplicate,
    #[error("the confirmation does not match the share's name")]
    ConfirmationMismatch,
    /// Apps mount the share; they are named.
    #[error("apps use this share: {0}")]
    UsedByApps(String),
    /// Administrators' projects live in the share or mount something of
    /// it; they are named.
    #[error("projects use this share: {0}")]
    UsedByProjects(String),
    /// Sandboxes work on a folder of the share; they are named.
    #[error("sandboxes use this share: {0}")]
    UsedBySandboxes(String),
    #[error("refused by the host: {0}")]
    Refused(String),
    /// The pool imported under the share's pool name, named, is another
    /// than the one the configuration records: its dataset of the share's
    /// name is not the share's.
    #[error("the pool {0} imported is not the configuration's")]
    NotTheConfigurationsPool(String),
    /// No pool of the share's pool name, named, is imported: what of the
    /// share is there cannot be told.
    #[error("the pool {0} is not imported")]
    PoolNotImported(String),
    /// The dataset of the share's name is not the one noted as the share's
    /// (said by the host): nothing was destroyed.
    #[error("nothing was deleted: {0}")]
    NotTheSharesDataset(String),
    #[error(transparent)]
    InvalidSettings(#[from] crate::domain::InvalidSettings),
    #[error(transparent)]
    InvalidSchedule(#[from] crate::domain::InvalidSchedule),
    #[error(transparent)]
    InvalidNote(#[from] crate::domain::InvalidNote),
    #[error("there is no such snapshot")]
    SnapshotNotFound,
    /// Snapshots are named after the second they are taken in.
    #[error("a snapshot was taken this second; try again")]
    SnapshotTaken,
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<HostError> for SharingError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Refused(reason) => SharingError::Refused(reason),
            HostError::Gone(reason) => SharingError::NotTheSharesDataset(reason),
            HostError::Conflict => SharingError::NameTaken,
            HostError::NoAnswer(error) | HostError::Port(error) => SharingError::Port(error),
            HostError::Unmounted(reason) => SharingError::Port(PortError::new("share's mount", reason)),
        }
    }
}

/// What the pools say of a share's dataset (`<pool>/<name>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dataset {
    /// It is there, on the configuration's pool, with this GUID.
    Carries(u64),
    /// The configuration's pool is there, a dataset of the share's name not.
    Missing,
    /// No pool of its name is imported: nothing can be said.
    Unknown,
    /// The pool imported under its name is another than the one the
    /// configuration records (as after a restore onto a machine whose new
    /// pool took the name): its datasets are not the shares'.
    OtherPool,
}

/// What `found` says of the dataset of share `name` on `pool`, the pool's
/// GUIDs as the configuration records them being `recorded`. Where it
/// records none for the pool (a configuration from before they were kept),
/// the pool of the name is the configuration's, as Storage takes it then:
/// it mounts that pool's volume and records its GUID at the start.
fn dataset_of(
    found: &HostDatasets,
    recorded: &HashMap<String, u64>,
    pool: &str,
    name: &ShareName,
) -> Dataset {
    let Some((_, guid)) = found.pools.iter().find(|(listed, _)| listed == pool) else {
        return Dataset::Unknown;
    };
    if recorded.get(pool).is_some_and(|recorded| recorded != guid) {
        return Dataset::OtherPool;
    }
    let dataset = format!("{pool}/{name}");
    match found.datasets.iter().find(|(listed, _)| *listed == dataset) {
        Some((_, guid)) => Dataset::Carries(*guid),
        None => Dataset::Missing,
    }
}

pub struct NewShareInput {
    pub name: String,
    pub description: Option<String>,
    /// Name of the pool (volume) to create it on.
    pub pool: String,
    /// Offered on the network at once.
    pub shared: bool,
    pub recycle_bin: bool,
    pub access: Vec<AccessRule>,
    /// As given: each client is checked and normalized ([`nfs_host`]).
    pub nfs: Vec<NfsClient>,
    pub settings: ShareSettings,
}

/// Changes to a share; `None` leaves a field as it is.
#[derive(Default)]
pub struct ShareChanges {
    pub description: Option<Option<String>>,
    /// On or off the network; folder, data and rules stay.
    pub shared: Option<bool>,
    pub recycle_bin: Option<bool>,
    pub access: Option<Vec<AccessRule>>,
    pub nfs: Option<Vec<NfsClient>>,
    pub settings: Option<ShareSettings>,
}

fn description(value: Option<&str>) -> Result<Option<String>, SharingError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(None) };
    if value.chars().count() > MAX_DESCRIPTION_CHARS || value.chars().any(char::is_control) {
        return Err(SharingError::InvalidDescription);
    }
    Ok(Some(value.to_owned()))
}

fn clients(input: Vec<NfsClient>) -> Result<Vec<NfsClient>, SharingError> {
    let mut clients: Vec<NfsClient> = Vec::new();
    for client in input {
        let normalized = nfs_host(&client.network)?;
        if clients.iter().any(|c| c.network == normalized) {
            return Err(SharingError::Duplicate);
        }
        clients.push(NfsClient { network: normalized, ..client });
    }
    Ok(clients)
}

fn check_rules(rules: &[AccessRule], names: &Names) -> Result<(), SharingError> {
    let mut seen = HashSet::new();
    for rule in rules {
        if !seen.insert(rule.subject) {
            return Err(SharingError::Duplicate);
        }
        let known = match rule.subject {
            Subject::Account(id) => names.accounts.contains_key(&id),
            Subject::Group(id) => names.groups.contains_key(&id),
        };
        if !known {
            return Err(SharingError::UnknownSubject);
        }
    }
    Ok(())
}

/// The groups `account` is in, as `names` say.
pub(super) fn groups_of(names: &Names, account: i64) -> Vec<i64> {
    let mut groups: Vec<i64> = names
        .members
        .iter()
        .filter(|(_, members)| members.contains(&account))
        .map(|(group, _)| *group)
        .collect();
    groups.sort_unstable();
    groups
}

/// What `account` may do where `rules` apply, with its groups and its role
/// as `names` say: as [`effective`], but reading at most for an account
/// whose role only reads.
pub(super) fn allowed(rules: &[AccessRule], names: &Names, account: i64) -> Option<Access> {
    let access = effective(rules, account, &groups_of(names, account))?;
    Some(if names.readers.contains(&account) { Access::Read } else { access })
}

/// The rules as Samba enforces them, by name, groups as groups: Samba
/// follows their members itself. A disabled account may do nothing: its
/// own rule becomes a denial, and where a group's rule would let it in, it
/// is denied by name (`invalid users` wins over the group in `valid
/// users`). Rules of accounts or groups deleted since are left out.
///
/// Where a group may write but one of its members only reads (its role, or
/// its own rule, says so), the group is given reading alone and the
/// members who write are named one by one: Samba lets whoever is in `write
/// list` write, by name or through a group, and `read list` does not take
/// that away. Members who come or go are followed too, as this is written
/// again whenever a group's members change.
pub(super) fn smb_access(rules: &[AccessRule], names: &Names) -> Vec<(Principal, Permission)> {
    let enabled_members = |group: i64| {
        let members = names.members.get(&group).map(Vec::as_slice).unwrap_or_default();
        members.iter().copied().filter(|id| !names.disabled.contains(id))
    };
    let only_reads = |id: i64| allowed(rules, names, id) == Some(Access::Read);
    let mut writers: BTreeSet<i64> = BTreeSet::new();
    let mut access: Vec<(Principal, Permission)> = rules
        .iter()
        .filter_map(|rule| match rule.subject {
            Subject::Account(id) => {
                let permission = match rule.permission {
                    _ if names.disabled.contains(&id) => Permission::Deny,
                    Permission::ReadWrite if names.readers.contains(&id) => Permission::Read,
                    permission => permission,
                };
                Some((Principal::User(names.accounts.get(&id)?.clone()), permission))
            }
            Subject::Group(id) => {
                let mut permission = rule.permission;
                if permission == Permission::ReadWrite && enabled_members(id).any(only_reads) {
                    permission = Permission::Read;
                    writers.extend(
                        enabled_members(id)
                            .filter(|id| allowed(rules, names, *id) == Some(Access::ReadWrite))
                            // Named by its own rule already.
                            .filter(|id| !rules.iter().any(|r| r.subject == Subject::Account(*id))),
                    );
                }
                Some((Principal::Group(names.groups.get(&id)?.clone()), permission))
            }
        })
        .collect();
    access.extend(
        writers
            .iter()
            .filter_map(|id| Some((Principal::User(names.accounts.get(id)?.clone()), Permission::ReadWrite))),
    );
    let mut disabled: Vec<i64> = names.disabled.iter().copied().collect();
    disabled.sort_unstable();
    for id in disabled {
        let Some(name) = names.accounts.get(&id) else { continue };
        if rules.iter().any(|rule| rule.subject == Subject::Account(id)) {
            continue;
        }
        let groups = groups_of(names, id);
        let let_in = rules.iter().any(|rule| {
            matches!(rule.subject, Subject::Group(group) if groups.contains(&group))
                && rule.permission != Permission::Deny
        });
        if let_in {
            access.push((Principal::User(name.clone()), Permission::Deny));
        }
    }
    access
}

/// What each account may do on `share` over SMB, by ID: nothing for a
/// disabled one, nothing at all while the share is not on the network.
pub(super) fn reach(share: &Share, names: &Names) -> BTreeMap<i64, Access> {
    if !share.shared {
        return BTreeMap::new();
    }
    names
        .accounts
        .keys()
        .filter(|id| !names.disabled.contains(id))
        .filter_map(|id| Some((*id, allowed(&share.access, names, *id)?)))
        .collect()
}

/// Whether going from `before` to `after` takes anything away from
/// anyone: access altogether, or writing.
pub(super) fn narrowed(before: &BTreeMap<i64, Access>, after: &BTreeMap<i64, Access>) -> bool {
    before.iter().any(|(id, was)| match after.get(id) {
        None => true,
        Some(now) => *was == Access::ReadWrite && *now == Access::Read,
    })
}

/// What the servers should offer for `shares`: those shared on the
/// network; the others are not offered at all.
pub fn config(
    shares: &[Share],
    names: &Names,
    services: FileServices,
    homes: Option<HomesSpec>,
) -> SharingConfig {
    SharingConfig {
        services: services.clone(),
        homes,
        smb: shares
            .iter()
            .filter(|share| share.shared)
            .map(|share| SmbSpec {
                name: share.name.clone(),
                volume: share.volume,
                access: smb_access(&share.access, names),
                comment: share.description.clone(),
                time_machine: services
                    .time_machine
                    .filter(|machine| machine.share == share.id)
                    .map(|machine| machine.max_bytes),
            })
            .collect(),
        nfs: shares
            .iter()
            .filter(|share| share.shared && !share.nfs.is_empty())
            .map(|share| NfsSpec {
                name: share.name.clone(),
                volume: share.volume,
                clients: share.nfs.clone(),
            })
            .collect(),
    }
}

/// All use cases of this context. Cheap to clone.
#[derive(Clone)]
pub struct SharingUseCases {
    pub(super) ports: SharingPorts,
    /// Changes and server configuration, one at a time.
    pub(super) changes: Arc<tokio::sync::Mutex<()>>,
    /// Set while the servers may not have what the database says: the
    /// shares whose connections are still to end ([`Self::apply_again`]).
    unapplied: Arc<std::sync::Mutex<Option<BTreeSet<ShareName>>>>,
    /// Shares whose scheduled snapshot failed; reported once until one works.
    pub(super) snapshot_failures: Arc<std::sync::Mutex<std::collections::HashSet<ShareId>>>,
    /// The snapshots could not be listed; told once until they can.
    pub(super) unlisted: Arc<ToldOnce>,
    pub(super) migrations: Arc<Migrations>,
}

/// Who may read a share, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShareReaders {
    pub accounts: Vec<String>,
    pub groups: Vec<String>,
    /// Hosts and networks it is exported to over NFS.
    pub nfs: Vec<String>,
}

impl SharingUseCases {
    pub fn new(ports: SharingPorts) -> Self {
        Self {
            ports,
            changes: Arc::new(tokio::sync::Mutex::new(())),
            unapplied: Arc::default(),
            snapshot_failures: Arc::default(),
            unlisted: Arc::default(),
            migrations: Arc::default(),
        }
    }

    pub async fn list(&self) -> Result<Vec<Share>, SharingError> {
        Ok(self.ports.shares.list().await?)
    }

    /// Who may read share `id`, by name: the accounts and groups its rules
    /// let read (a disabled account may not), and the NFS clients it is
    /// exported to while it is shared. `None` if there is no such share.
    pub async fn readers(&self, id: i64) -> Result<Option<ShareReaders>, SharingError> {
        let Some(share) = self.ports.shares.list().await?.into_iter().find(|share| share.id.get() == id)
        else {
            return Ok(None);
        };
        let names = self.ports.directory.names().await?;
        let mut readers = ShareReaders::default();
        for rule in share.access.iter().filter(|rule| rule.permission.grant().is_some()) {
            match rule.subject {
                Subject::Account(account) if !names.disabled.contains(&account) => {
                    readers.accounts.extend(names.accounts.get(&account).cloned());
                }
                Subject::Group(group) => readers.groups.extend(names.groups.get(&group).cloned()),
                Subject::Account(_) => {}
            }
        }
        if share.shared {
            readers.nfs = share.nfs.iter().map(|client| client.network.clone()).collect();
        }
        readers.accounts.sort();
        readers.groups.sort();
        Ok(Some(readers))
    }

    /// Writes the servers' configuration from the database, e.g. at startup.
    pub async fn apply(&self, request: &RequestContext) -> Result<(), SharingError> {
        let _changes = self.changes.lock().await;
        self.apply_locked(&[], request).await?;
        // The datasets get what the database says, whatever changed them.
        for share in self.ports.shares.list().await? {
            if let Err(error) = self
                .ports
                .host
                .set_properties(&share.pool, share.volume, &share.name, &share.settings, request)
                .await
            {
                tracing::warn!(%error, share = share.name.as_str(), "cannot set the share's properties");
            }
        }
        Ok(())
    }

    /// Writes the servers' configuration again where that failed or was cut
    /// off, and ends the connections that should have ended with it: who
    /// may do less since goes on as before until then. Whether there was
    /// something to do.
    pub async fn apply_again(&self, request: &RequestContext) -> Result<bool, SharingError> {
        let _changes = self.changes.lock().await;
        if self.unapplied().is_none() {
            return Ok(false);
        }
        self.apply_locked(&[], request).await?;
        Ok(true)
    }

    fn unapplied(&self) -> std::sync::MutexGuard<'_, Option<BTreeSet<ShareName>>> {
        self.unapplied.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What each share holds and may still take; shares whose volume is
    /// not there are left out.
    pub async fn usage(&self, request: &RequestContext) -> Result<Vec<(ShareId, ShareUsage)>, SharingError> {
        let shares = self.ports.shares.list().await?;
        let usage = self.ports.host.usage(request).await?;
        Ok(shares
            .iter()
            .filter_map(|share| {
                let found = usage.iter().find(|u| u.pool == share.pool && u.name == share.name)?;
                Some((share.id, found.clone()))
            })
            .collect())
    }

    /// Writes the servers' configuration from the database; then the open
    /// SMB connections of `close` end, and those an earlier try left open.
    /// Called with `changes` held. Until it is through, it counts as not
    /// done: a request given up on ends it anywhere.
    pub(super) async fn apply_locked(
        &self,
        close: &[ShareName],
        request: &RequestContext,
    ) -> Result<(), SharingError> {
        self.apply_without(None, close, request).await
    }

    /// [`Self::apply_locked`], as if the shares on the pool `gone` were not
    /// recorded any more.
    async fn apply_without(
        &self,
        gone: Option<&str>,
        close: &[ShareName],
        request: &RequestContext,
    ) -> Result<(), SharingError> {
        self.unapplied().get_or_insert_default().extend(close.iter().cloned());
        let mut shares = self.ports.shares.list().await?;
        shares.retain(|share| gone != Some(share.pool.as_str()));
        let names = self.ports.directory.names().await?;
        let services = self.ports.shares.file_services().await?;
        let homes = match self.ports.shares.homes_location().await? {
            Some(location) => {
                let homes = self.ports.shares.homes().await?;
                let named = |only_reading: bool| {
                    let mut users: Vec<String> = homes
                        .iter()
                        .filter(|home| !only_reading || names.readers.contains(&home.account))
                        .filter_map(|home| names.accounts.get(&home.account).cloned())
                        .collect();
                    users.sort();
                    users
                };
                Some(HomesSpec { volume: location.volume, users: named(false), read_only: named(true) })
            }
            None => None,
        };
        // One deleted since has no connections, nor a name Samba knows.
        let mut close: Vec<ShareName> = close.to_vec();
        for share in self.unapplied().iter().flatten() {
            let there = shares.iter().any(|known| known.name == *share)
                || (homes.is_some() && *share == ShareName::personal_folders());
            if there && !close.contains(share) {
                close.push(share.clone());
            }
        }
        let config = config(&shares, &names, services, homes);
        self.ports.host.apply(&config, &close, request).await?;
        *self.unapplied() = None;
        Ok(())
    }

    /// The file services; a Time Machine share deleted since is gone.
    pub async fn file_services(&self) -> Result<FileServices, SharingError> {
        let mut services = self.ports.shares.file_services().await?;
        if let Some(machine) = services.time_machine
            && self.ports.shares.find(machine.share).await?.is_none()
        {
            services.time_machine = None;
        }
        Ok(services)
    }

    /// Stores the file services and applies them with the shares. If the
    /// host refuses, the previous ones return.
    pub async fn set_file_services(
        &self,
        services: FileServices,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<FileServices, SharingError> {
        let services = services.checked()?;
        let _changes = self.changes.lock().await;
        if let Some(machine) = services.time_machine {
            let share = self.ports.shares.find(machine.share).await?.ok_or(SharingError::ShareNotFound)?;
            if !share.shared {
                return Err(SharingError::Refused(format!(
                    "{} is not shared on the network; Macs cannot back up to it",
                    share.name.as_str()
                )));
            }
        }
        let previous = self.ports.shares.file_services().await?;
        self.ports.shares.set_file_services(&services).await?;
        let applied = self.apply_locked(&[], request).await;
        if applied.is_err() {
            self.ports.shares.set_file_services(&previous).await?;
            if let Err(error) = self.apply_locked(&[], request).await {
                tracing::error!(%error, "cannot apply the previous file services again");
            }
        }
        let outcome = if applied.is_ok() { Outcome::Success } else { Outcome::Failure };
        let target = format!(
            "smb={} nfs={} workgroup={} min={}",
            services.smb,
            services.nfs,
            services.workgroup,
            services.smb_min_protocol.as_str()
        );
        self.audit("sharing.services_update", outcome, &target, actor, request).await;
        applied?;
        Ok(services)
    }

    pub(super) async fn audit(
        &self,
        action: &'static str,
        outcome: Outcome,
        target: &str,
        actor: &Actor,
        request: &RequestContext,
    ) {
        let entry =
            AuditEntry::new(self.ports.clock.now(), action, outcome, request).by(actor).target(target);
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, action, "cannot write the audit log");
        }
    }

    /// Creates the dataset, gives its folder what every share's has, stores
    /// the share and offers it. A failure after the dataset exists removes
    /// it again.
    pub async fn create(
        &self,
        input: NewShareInput,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<Share, SharingError> {
        let name = ShareName::parse(input.name.trim())?;
        let description = description(input.description.as_deref())?;
        let nfs = clients(input.nfs)?;
        input.settings.check()?;

        let _changes = self.changes.lock().await;
        let names = self.ports.directory.names().await?;
        check_rules(&input.access, &names)?;
        // A share still being deleted keeps its name until its data is gone.
        let deleting = self.ports.shares.deleting().await?;
        if self.ports.shares.list().await?.iter().chain(&deleting).any(|share| share.name == name) {
            return Err(SharingError::NameTaken);
        }
        let volumes = self.ports.volumes.volumes(request).await?;
        let volume = volumes
            .iter()
            .find(|v| v.pool == input.pool && v.mounted)
            .ok_or(SharingError::VolumeNotFound)?
            .number;

        self.ports.host.create_dataset(&input.pool, volume, &name, request).await?;
        let mut recorded = None;
        let stored = async {
            self.ports.host.set_properties(&input.pool, volume, &name, &input.settings, request).await?;
            // Root's and the group zendiloos-files', whatever the rules: they
            // are enforced where the share is used, never in its files.
            self.ports.host.prepare_share(volume, &name, request).await?;
            let new = NewShare {
                name: name.clone(),
                description,
                pool: input.pool.clone(),
                volume,
                shared: input.shared,
                recycle_bin: input.recycle_bin,
                settings: input.settings,
                access: input.access,
                nfs,
                created_at: self.ports.clock.now(),
            };
            let share = self.ports.shares.create(new).await?.ok_or(SharingError::NameTaken)?;
            recorded = Some(share.id);
            self.apply_locked(&[], request).await?;
            Ok::<_, SharingError>(share)
        }
        .await;
        match stored {
            Ok(share) => {
                self.audit("sharing.share_create", Outcome::Success, name.as_str(), actor, request).await;
                self.note_made(&share, request).await;
                Ok(share)
            }
            Err(error) => {
                // Neither the share nor its dataset stays: offered with no
                // dataset behind it, Samba would serve the volume's own folder.
                if let Some(id) = recorded {
                    if let Err(cleanup) = self.ports.shares.delete(id).await {
                        tracing::error!(share = name.as_str(), error = %cleanup, "cannot forget a failed share");
                    }
                    if let Err(cleanup) = self.apply_locked(&[], request).await {
                        tracing::warn!(share = name.as_str(), error = %cleanup, "file services not applied after a failed share");
                    }
                }
                if let Err(cleanup) = self
                    .ports
                    .host
                    .destroy_dataset(&input.pool, volume, &name, DatasetGuids::default(), request)
                    .await
                {
                    tracing::error!(share = name.as_str(), error = %cleanup, "cannot remove the dataset of a failed share");
                }
                Err(error)
            }
        }
    }

    /// Changes a share. New rules hold at once: Samba reads them again, and
    /// where they take access away from anyone (or the share goes off the
    /// network), the share's open SMB connections end, so that nobody keeps
    /// what they may no longer do. Its files stay as they are.
    pub async fn update(
        &self,
        id: ShareId,
        changes: ShareChanges,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<Share, SharingError> {
        let description = changes.description.map(|d| description(d.as_deref())).transpose()?;
        let nfs = changes.nfs.map(clients).transpose()?;

        let _changes = self.changes.lock().await;
        let mut share = self.ports.shares.find(id).await?.ok_or(SharingError::ShareNotFound)?;
        let names = self.ports.directory.names().await?;
        let before = reach(&share, &names);
        // Everything is checked before anything changes.
        if let Some(access) = &changes.access {
            check_rules(access, &names)?;
        }
        if changes.shared == Some(false) && share.shared {
            let services = self.ports.shares.file_services().await?;
            if services.time_machine.is_some_and(|machine| machine.share == share.id) {
                return Err(SharingError::Refused(format!(
                    "Macs back up to {}; choose another share for Time Machine first",
                    share.name.as_str()
                )));
            }
        }
        let mut settings_change = None;
        if let Some(settings) = changes.settings
            && settings != share.settings
        {
            let used = self
                .ports
                .host
                .usage(request)
                .await?
                .into_iter()
                .find(|u| u.pool == share.pool && u.name == share.name)
                .map_or(0, |u| u.used_bytes);
            settings.check_against(used)?;
            settings_change = Some(settings);
        }
        // The host first, then the records.
        if let Some(settings) = settings_change {
            self.ports
                .host
                .set_properties(&share.pool, share.volume, &share.name, &settings, request)
                .await?;
            share.settings = settings;
        }
        if let Some(access) = changes.access {
            share.access = access;
        }
        if let Some(description) = description {
            share.description = description;
        }
        if let Some(recycle_bin) = changes.recycle_bin {
            share.recycle_bin = recycle_bin;
        }
        if let Some(shared) = changes.shared {
            share.shared = shared;
        }
        if let Some(nfs) = nfs {
            share.nfs = nfs;
        }
        share.updated_at = self.ports.clock.now();
        self.ports.shares.update(&share).await?;
        let close =
            if narrowed(&before, &reach(&share, &names)) { vec![share.name.clone()] } else { Vec::new() };
        self.apply_locked(&close, request).await?;
        self.audit("sharing.share_update", Outcome::Success, share.name.as_str(), actor, request).await;
        Ok(share)
    }

    /// Records what an app installed the earlier way, by its `account`, may
    /// do: exactly `grants` (share by name). Its entries on the shares'
    /// files stay as they are; the record keeps a share it uses from being
    /// deleted. The App Center gives an app nothing more any more, only
    /// takes it all when the app goes.
    pub async fn set_app_access(
        &self,
        account: &str,
        grants: &[(ShareName, Access)],
        _request: &RequestContext,
    ) -> Result<(), SharingError> {
        let _changes = self.changes.lock().await;
        let shares = self.ports.shares.list().await?;
        let mut wanted = Vec::new();
        for (name, access) in grants {
            let share = shares.iter().find(|s| &s.name == name).ok_or(SharingError::ShareNotFound)?;
            wanted.push((share.id, *access));
        }
        self.ports.shares.set_app_access(account, &wanted).await?;
        Ok(())
    }

    /// Stops offering a share and destroys its dataset with all files, as
    /// a job. `confirm` must repeat the share's name. Refused before the
    /// share is hidden while an update or a restore holds work back, while
    /// no pool of its pool's name is imported, and while the one imported
    /// is another than the configuration's. If the job does not start, or
    /// its data does not go, the share is offered again; it stays hidden,
    /// for the next start to finish its deletion, only while what of it
    /// went cannot be told (no answer) or its dataset stays unmounted.
    pub async fn delete(
        &self,
        id: ShareId,
        confirm: &str,
        actor: &Actor,
        request: &RequestContext,
    ) -> Result<Job, SharingError> {
        let _changes = self.changes.lock().await;
        let share = self.ports.shares.find(id).await?.ok_or(SharingError::ShareNotFound)?;
        if confirm.trim() != share.name.as_str() {
            return Err(SharingError::ConfirmationMismatch);
        }
        self.not_migrating(&share)?;
        let users: Vec<String> = self
            .ports
            .shares
            .app_access()
            .await?
            .into_iter()
            .filter(|app| app.share == share.id)
            .map(|app| app.account.strip_prefix("app-").unwrap_or(&app.account).to_owned())
            .collect();
        if !users.is_empty() {
            return Err(SharingError::UsedByApps(users.join(", ")));
        }
        let path = format!("/volume{}/{}", share.volume, share.name.as_str());
        let projects = self.ports.projects.using(share.id, &path).await?;
        if !projects.is_empty() {
            return Err(SharingError::UsedByProjects(projects.join(", ")));
        }
        let sandboxes = self.ports.sandboxes.using(share.id).await?;
        if !sandboxes.is_empty() {
            return Err(SharingError::UsedBySandboxes(sandboxes.join(", ")));
        }
        // An update or a restore holds work back: refused before the share
        // is hidden, not hidden and left for the next start to destroy.
        if let Some(why) = self.ports.jobs.held().await {
            return Err(PortError::new("background work", WorkHeld(why)).into());
        }
        // Only on the configuration's pool, whatever was noted: another of
        // its name has none of the share's data, and while none is
        // imported nothing can be told.
        let recorded = self.ports.shares.pool_guids().await?;
        let found = self.ports.host.dataset_guids(request).await?;
        let now = match dataset_of(&found, &recorded, &share.pool, &share.name) {
            Dataset::OtherPool => return Err(SharingError::NotTheConfigurationsPool(share.pool.clone())),
            Dataset::Unknown => return Err(SharingError::PoolNotImported(share.pool.clone())),
            Dataset::Carries(guid) => Some(guid),
            Dataset::Missing => None,
        };
        // The dataset it is served from now is the one that goes, then or
        // later: noted if it was not. With none of its name, only its mount
        // goes.
        let guid = match (self.ports.shares.dataset_guids().await?.get(&id), now) {
            (Some(noted), _) => Some(*noted),
            (None, Some(guid)) => {
                self.ports.shares.set_dataset_guid(id, Some(guid)).await?;
                Some(guid)
            }
            (None, None) => None,
        };
        let guids = DatasetGuids { dataset: guid, pool: recorded.get(&share.pool).copied() };
        // Offered no more before its data goes, but recorded until it has
        // gone: if applying fails, the job does not start, or its data does
        // not go, the share is back as it was. Its open connections end.
        self.ports.shares.set_deleting(id, true).await?;
        if let Err(error) = self.apply_locked(std::slice::from_ref(&share.name), request).await {
            self.ports.shares.set_deleting(id, false).await?;
            return Err(error);
        }

        let (this, share_name) = (self.clone(), share.name.clone());
        let (actor_owned, request_owned) = (actor.clone(), request.clone());
        let started = self
            .ports
            .jobs
            .start(
                "sharing.delete_share",
                Some(share.name.to_string()),
                Some(actor),
                move |progress| async move {
                    progress.step("destroying", None).await;
                    let destroyed = this
                        .ports
                        .host
                        .destroy_dataset(&share.pool, share.volume, &share.name, guids, &request_owned)
                        .await;
                    let outcome = match destroyed {
                        // Once its data has gone, a record that cannot be
                        // removed now is removed at the next start
                        // (finish_deletions).
                        Ok(()) => this
                            .ports
                            .shares
                            .delete(share.id)
                            .await
                            .map_err(|error| JobError::new("agent_failed", Some(error.to_string()))),
                        // What of it went cannot be told, or its dataset
                        // stays unmounted: offered again, it would be served
                        // from the folder beneath its mount, or from nothing.
                        // It stays hidden, and its deletion is finished at
                        // the next start (finish_deletions), from what is
                        // there then.
                        Err(error @ (HostError::NoAnswer(_) | HostError::Unmounted(_))) => {
                            tracing::error!(share = share.name.as_str(), %error, "a share whose deletion did not finish stays hidden until zendiloosd starts again");
                            let code = match error {
                                HostError::NoAnswer(_) => "no_answer",
                                _ => "not_mounted_again",
                            };
                            Err(JobError::new(code, Some(error.to_string())))
                        }
                        // Whatever else kept its data (refused before
                        // anything went, as something still uses it or the
                        // pool imported under its pool's name is another
                        // since; the dataset of its name not the one noted;
                        // or a failure, after which the agent mounted it
                        // again), the share is offered again, never left
                        // hidden. For another dataset, its GUID is
                        // forgotten, to be noted anew from the
                        // configuration's pool when it is deleted again.
                        Err(error) => {
                            let forget = matches!(error, HostError::Gone(_));
                            let _changes = this.changes.lock().await;
                            if let Err(back) = this.offer_again(share.id, forget, &request_owned).await {
                                tracing::error!(share = share.name.as_str(), error = %back, why = %error, "a share whose deletion did nothing is not offered again");
                            }
                            Err(match SharingError::from(error) {
                                SharingError::NotTheSharesDataset(reason) => {
                                    JobError::new("not_the_shares_dataset", Some(reason))
                                }
                                error => JobError::new("agent_failed", Some(error.to_string())),
                            })
                        }
                    };
                    let audit = if outcome.is_ok() { Outcome::Success } else { Outcome::Failure };
                    this.audit(
                        "sharing.share_delete",
                        audit,
                        share.name.as_str(),
                        &actor_owned,
                        &request_owned,
                    )
                    .await;
                    outcome
                },
            )
            .await;
        match started {
            Ok(job) => Ok(job),
            Err(error) => {
                // Not started (held back since, or not recorded): offered
                // again, not left hidden for the next start to destroy.
                if let Err(back) = self.offer_again(id, false, request).await {
                    tracing::error!(share = share_name.as_str(), error = %back, "a share whose deletion did not start is not offered again");
                }
                Err(error.into())
            }
        }
    }

    /// Shows a share hidden for deletion again and applies the servers'
    /// configuration; with `forget_guid`, the GUID noted of its dataset is
    /// forgotten. Under the lock of changes.
    async fn offer_again(
        &self,
        id: ShareId,
        forget_guid: bool,
        request: &RequestContext,
    ) -> Result<(), SharingError> {
        self.ports.shares.set_deleting(id, false).await?;
        if forget_guid {
            self.ports.shares.set_dataset_guid(id, None).await?;
        }
        self.apply_locked(&[], request).await
    }

    /// Destroys the data of shares whose deletion did not finish
    /// (zendiloosd stopped in between) and forgets them; zendiloosd calls
    /// it when it starts. Says how many are still left.
    ///
    /// Only on the configuration's pool: while no pool of a share's pool
    /// name is imported, or the one imported is another, the share waits
    /// for a later start. Only the dataset each was served from goes, as its
    /// GUID says: a dataset of its name there that does not carry it (a
    /// share made anew under the name) is never touched, and the share is
    /// forgotten. One deleted before GUIDs were noted is noted from the
    /// dataset of its name on the configuration's pool now, which no other
    /// share can have taken while it keeps the name. With none of its name,
    /// only its mount goes.
    pub async fn finish_deletions(&self, request: &RequestContext) -> Result<usize, SharingError> {
        let _changes = self.changes.lock().await;
        let deleting = self.ports.shares.deleting().await?;
        if deleting.is_empty() {
            return Ok(0);
        }
        let noted = self.ports.shares.dataset_guids().await?;
        let recorded = self.ports.shares.pool_guids().await?;
        let found = match self.ports.host.dataset_guids(request).await {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(%error, "cannot tell the datasets of deleted shares");
                return Ok(deleting.len());
            }
        };
        let mut left = 0;
        for share in deleting {
            let guid = match (dataset_of(&found, &recorded, &share.pool, &share.name), noted.get(&share.id)) {
                (Dataset::Unknown | Dataset::OtherPool, _) => {
                    left += 1;
                    continue;
                }
                (_, Some(guid)) => Some(*guid),
                (Dataset::Carries(guid), None) => {
                    self.ports.shares.set_dataset_guid(share.id, Some(guid)).await?;
                    Some(guid)
                }
                (Dataset::Missing, None) => None,
            };
            let guids = DatasetGuids { dataset: guid, pool: recorded.get(&share.pool).copied() };
            match self
                .ports
                .host
                .destroy_dataset(&share.pool, share.volume, &share.name, guids, request)
                .await
            {
                Ok(()) => self.ports.shares.delete(share.id).await?,
                Err(HostError::Gone(reason)) => {
                    tracing::warn!(
                        share = share.name.as_str(),
                        reason,
                        "a deleted share's dataset is gone; the dataset of its name is another's and stays"
                    );
                    self.ports.shares.delete(share.id).await?;
                }
                Err(error) => {
                    left += 1;
                    tracing::warn!(share = share.name.as_str(), %error, "the data of a deleted share is still there");
                }
            }
        }
        Ok(left)
    }

    /// Whether the shares on `pool`, gone for good, may be forgotten: refused
    /// while an app, a project or a sandbox uses one of them, or work is
    /// held back. Changes nothing.
    pub async fn pool_forgettable(&self, pool: &str) -> Result<(), SharingError> {
        let _changes = self.changes.lock().await;
        self.forgettable_on(pool).await.map(|_| ())
    }

    /// The shares on `pool`, those being deleted too, none of them in use.
    async fn forgettable_on(&self, pool: &str) -> Result<Vec<Share>, SharingError> {
        let mut shares: Vec<Share> = self.ports.shares.list().await?;
        shares.extend(self.ports.shares.deleting().await?);
        shares.retain(|share| share.pool == pool);
        if shares.is_empty() {
            return Ok(shares);
        }
        let apps = self.ports.shares.app_access().await?;
        for share in &shares {
            self.not_migrating(share)?;
            let users: Vec<String> = apps
                .iter()
                .filter(|app| app.share == share.id)
                .map(|app| app.account.strip_prefix("app-").unwrap_or(&app.account).to_owned())
                .collect();
            if !users.is_empty() {
                return Err(SharingError::UsedByApps(users.join(", ")));
            }
            let path = format!("/volume{}/{}", share.volume, share.name.as_str());
            let projects = self.ports.projects.using(share.id, &path).await?;
            if !projects.is_empty() {
                return Err(SharingError::UsedByProjects(projects.join(", ")));
            }
            let sandboxes = self.ports.sandboxes.using(share.id).await?;
            if !sandboxes.is_empty() {
                return Err(SharingError::UsedBySandboxes(sandboxes.join(", ")));
            }
        }
        if let Some(why) = self.ports.jobs.held().await {
            return Err(PortError::new("background work", WorkHeld(why)).into());
        }
        Ok(shares)
    }

    /// The pool `pool` is gone for good and forgotten (Storage made sure it
    /// is neither imported nor on any disk): the records of its shares go,
    /// those being deleted too, and Samba and NFS no longer offer them. No
    /// dataset is touched, now or later: the shares are never marked as
    /// being deleted, which a start would finish by destroying their data,
    /// should the disks be back then ([`Self::finish_deletions`]). Refused as
    /// [`Self::pool_forgettable`] says. Says the shares forgotten, by name.
    pub async fn pool_forgotten(
        &self,
        pool: &str,
        request: &RequestContext,
    ) -> Result<Vec<String>, SharingError> {
        let _changes = self.changes.lock().await;
        let shares = self.forgettable_on(pool).await?;
        if shares.is_empty() {
            return Ok(Vec::new());
        }
        // Offered no more first, then all records at once: cut off or failing
        // in between, every share is still recorded, and offered again.
        let names: Vec<ShareName> = shares.iter().map(|share| share.name.clone()).collect();
        self.apply_without(Some(pool), &names, request).await?;
        if let Err(error) = self.ports.shares.delete_on_pool(pool).await {
            if let Err(again) = self.apply_locked(&[], request).await {
                tracing::error!(pool, error = %again, "sharing: the shares of a pool not forgotten are not offered again");
            }
            return Err(error.into());
        }
        Ok(shares.iter().map(|share| share.name.as_str().to_owned()).collect())
    }

    /// Notes the GUID of every share's dataset not noted yet, from the
    /// dataset of its name on the configuration's pool: those made before
    /// GUIDs were noted, and all after a restore of the configuration;
    /// zendiloosd calls it when it starts. A share whose pool is not
    /// imported, or is another than the configuration's, is noted later
    /// (at a start, once its pool is imported or taken as the
    /// configuration's, or when it is deleted). Says how many were noted.
    pub async fn note_datasets(&self, request: &RequestContext) -> Result<usize, SharingError> {
        let _changes = self.changes.lock().await;
        self.note_locked(request).await
    }

    /// A pool was imported, or taken as the configuration's, under the name
    /// `pool`: it may be another than the one the GUIDs of its shares'
    /// datasets were noted from. They are noted anew from it, where it is
    /// the configuration's. Shares being deleted keep theirs: their
    /// deletion destroys only the dataset they had. Says how many were
    /// noted.
    pub async fn pool_imported(&self, pool: &str, request: &RequestContext) -> Result<usize, SharingError> {
        let _changes = self.changes.lock().await;
        self.ports.shares.forget_dataset_guids(pool).await?;
        self.note_locked(request).await
    }

    async fn note_locked(&self, request: &RequestContext) -> Result<usize, SharingError> {
        let noted = self.ports.shares.dataset_guids().await?;
        let shares: Vec<Share> =
            self.ports.shares.list().await?.into_iter().filter(|s| !noted.contains_key(&s.id)).collect();
        if shares.is_empty() {
            return Ok(0);
        }
        let found = self.ports.host.dataset_guids(request).await?;
        let recorded = self.ports.shares.pool_guids().await?;
        let mut count = 0;
        for share in shares {
            if let Dataset::Carries(guid) = dataset_of(&found, &recorded, &share.pool, &share.name) {
                self.ports.shares.set_dataset_guid(share.id, Some(guid)).await?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Notes the GUID of the dataset just made for `share`, whatever pool
    /// it is on: it is the share's. One not found now is noted later
    /// ([`Self::note_datasets`]).
    async fn note_made(&self, share: &Share, request: &RequestContext) {
        let dataset = format!("{}/{}", share.pool, share.name);
        let guid = match self.ports.host.dataset_guids(request).await {
            Ok(found) => {
                found.datasets.into_iter().find(|(listed, _)| *listed == dataset).map(|(_, guid)| guid)
            }
            Err(error) => {
                tracing::warn!(share = share.name.as_str(), %error, "cannot note the share's dataset now");
                return;
            }
        };
        let Some(guid) = guid else { return };
        if let Err(error) = self.ports.shares.set_dataset_guid(share.id, Some(guid)).await {
            tracing::warn!(share = share.name.as_str(), %error, "cannot note the share's dataset");
        }
    }
}
