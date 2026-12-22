//! What this context needs from the outside world.

use std::collections::HashMap;

use async_trait::async_trait;
use zendiloos_kernel::{PortError, RequestContext, Timestamp};

use crate::domain::{
    Access, AppAccess, EntryFacts, Favourite, FileLocation, FilePath, FileServices, Found, Frequency, Home,
    HomesLocation, Listing, NewShare, Share, ShareId, ShareName, ShareSettings, ShareUsage, SharingConfig,
    Snapshot, SnapshotSchedule,
};

#[async_trait]
pub trait ShareRepository: Send + Sync {
    /// All shares, ordered by name.
    async fn list(&self) -> Result<Vec<Share>, PortError>;

    async fn find(&self, id: ShareId) -> Result<Option<Share>, PortError>;

    /// `None` if the name is taken. A new share's files have share-level
    /// access from the start: no walk is owed (see
    /// [`Self::migrations_owed`]).
    async fn create(&self, share: NewShare) -> Result<Option<Share>, PortError>;

    /// Stores description, recycle bin, access, NFS clients and
    /// `updated_at`.
    async fn update(&self, share: &Share) -> Result<(), PortError>;

    async fn delete(&self, id: ShareId) -> Result<(), PortError>;

    /// Deletes the records of every share on `pool`, those being deleted
    /// too: all of them or none.
    async fn delete_on_pool(&self, pool: &str) -> Result<(), PortError>;

    /// Hides a share while its data goes (`true`), or shows it again. A
    /// hidden share is left out of `list` and `find`; its name stays taken.
    async fn set_deleting(&self, id: ShareId, deleting: bool) -> Result<(), PortError>;

    /// Shares hidden for deletion whose data has not gone yet.
    async fn deleting(&self) -> Result<Vec<Share>, PortError>;

    /// The GUID of each share's dataset that is noted, also of those
    /// being deleted: their deletion destroys only that dataset.
    async fn dataset_guids(&self) -> Result<HashMap<ShareId, u64>, PortError>;

    /// Notes the GUID of the share's dataset, or forgets it (`None`), to be
    /// noted anew.
    async fn set_dataset_guid(&self, id: ShareId, guid: Option<u64>) -> Result<(), PortError>;

    /// Forgets the GUIDs noted of the datasets of the shares on `pool` that
    /// are not being deleted, to be noted anew from the pool of that name.
    async fn forget_dataset_guids(&self, pool: &str) -> Result<(), PortError>;

    /// The GUID of each pool as the configuration records it (Storage keeps
    /// them, for the pools made or imported), by the pool's name: the pool
    /// a share's dataset is the configuration's on.
    async fn pool_guids(&self) -> Result<HashMap<String, u64>, PortError>;

    /// Remembers an upload under way, its hidden file at `at` written as
    /// `user`, so that what one left when zendiloosd stopped in the middle
    /// is removed when it starts again. Returns the record's id.
    async fn add_upload(&self, user: &str, at: &FileLocation, started: Timestamp) -> Result<i64, PortError>;

    async fn remove_upload(&self, id: i64) -> Result<(), PortError>;

    /// The uploads remembered that began before `before`.
    async fn uploads_before(&self, before: Timestamp) -> Result<Vec<PendingUpload>, PortError>;

    /// The share's snapshot schedules, ordered by frequency.
    async fn snapshot_schedules(&self, id: ShareId) -> Result<Vec<SnapshotSchedule>, PortError>;

    /// Replaces the share's snapshot schedules.
    async fn set_snapshot_schedules(
        &self,
        id: ShareId,
        schedules: &[SnapshotSchedule],
    ) -> Result<(), PortError>;

    /// What the accounts of apps installed the earlier way were given, on
    /// all shares.
    async fn app_access(&self) -> Result<Vec<AppAccess>, PortError>;

    /// Replaces what `account` (an app's) may do: exactly `access`.
    async fn set_app_access(&self, account: &str, access: &[(ShareId, Access)]) -> Result<(), PortError>;

    /// The account's favourite folders, in its order.
    async fn favourites(&self, account: i64) -> Result<Vec<Favourite>, PortError>;

    /// The file services as set; the defaults until someone sets them.
    async fn file_services(&self) -> Result<FileServices, PortError>;

    async fn set_file_services(&self, services: &FileServices) -> Result<(), PortError>;

    /// Where the personal folders are; `None` while they are off.
    async fn homes_location(&self) -> Result<Option<HomesLocation>, PortError>;

    async fn set_homes_location(&self, location: Option<&HomesLocation>) -> Result<(), PortError>;

    /// The accounts with a personal folder.
    async fn homes(&self) -> Result<Vec<Home>, PortError>;

    /// Gives `home.account` a personal folder, or changes its quota.
    async fn set_home(&self, home: &Home) -> Result<(), PortError>;

    /// The account keeps its folder on disk but no longer reaches it.
    async fn remove_home(&self, account: i64) -> Result<(), PortError>;

    /// Replaces the account's favourites.
    async fn set_favourites(&self, account: i64, favourites: &[Favourite]) -> Result<(), PortError>;

    /// The shares, not being deleted, whose files still wait for the walk
    /// that gives them share-level access (docs/architecture.md, 4.4): made
    /// before it came, or rolled back to a snapshot from before it, by name.
    async fn migrations_owed(&self) -> Result<Vec<ShareId>, PortError>;

    /// When the share's files were given share-level access; `None` while
    /// the walk is owed.
    async fn migrated_at(&self, share: ShareId) -> Result<Option<Timestamp>, PortError>;

    /// Records the share's files as given share-level access `at`, or as
    /// owing the walk again (`None`).
    async fn set_migrated(&self, share: ShareId, at: Option<Timestamp>) -> Result<(), PortError>;
}

/// Names of accounts and groups by ID, from the Identity context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    pub accounts: HashMap<i64, String>,
    pub groups: HashMap<i64, String>,
    /// The accounts in each group, by ID.
    pub members: HashMap<i64, Vec<i64>>,
    /// Disabled accounts: on the shares they may do nothing, as if denied.
    pub disabled: std::collections::HashSet<i64>,
    /// Accounts whose role only reads: whatever the rules grant them or
    /// their groups, they read at most.
    pub readers: std::collections::HashSet<i64>,
    /// Administrators, who alone use the removable drives.
    pub administrators: std::collections::HashSet<i64>,
}

/// An upload remembered by [`ShareRepository::add_upload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpload {
    pub id: i64,
    pub user: String,
    pub at: FileLocation,
}

#[async_trait]
pub trait Directory: Send + Sync {
    async fn names(&self) -> Result<Names, PortError>;

    /// IDs of the groups `account` belongs to.
    async fn memberships(&self, account: i64) -> Result<Vec<i64>, PortError>;
}

/// A volume shares can live on: a pool zendiloos created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub pool: String,
    pub number: u16,
    pub mounted: bool,
}

/// The volumes, from the Storage context.
#[async_trait]
pub trait Volumes: Send + Sync {
    async fn volumes(&self, context: &RequestContext) -> Result<Vec<Volume>, PortError>;
}

/// A removable drive mounted at its place (the Storage context's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovableRoot {
    pub id: String,
    pub label: Option<String>,
    /// Write-protected, or mounted read only.
    pub read_only: bool,
}

/// The removable drives the file manager may work on: those mounted now.
#[async_trait]
pub trait RemovableRoots: Send + Sync {
    /// The drive `id` if it is mounted now.
    async fn mounted(&self, id: &str, context: &RequestContext) -> Result<Option<RemovableRoot>, PortError>;
}

/// Sandboxes (the Sandboxes context's) that work on a folder of a share.
#[async_trait]
pub trait ShareSandboxes: Send + Sync {
    /// Their names, for the share `share`.
    async fn using(&self, share: ShareId) -> Result<Vec<String>, PortError>;
}

/// Administrators' Compose projects (the Containers context's) that live in
/// a share or mount something of it.
#[async_trait]
pub trait ShareProjects: Send + Sync {
    /// Their names, for the share `share` at `path` (`/volume<N>/<name>`).
    async fn using(&self, share: ShareId, path: &str) -> Result<Vec<String>, PortError>;
}

/// The pools imported and the datasets directly below them, as ZFS lists
/// them now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostDatasets {
    /// Each pool (`tank`) with the pool's own GUID, as the configuration
    /// records it ([`ShareRepository::pool_guids`]).
    pub pools: Vec<(String, u64)>,
    /// Each dataset directly below a pool (`tank/photos`) with its GUID.
    pub datasets: Vec<(String, u64)>,
}

/// What a share's dataset to destroy is known by; what is `None` is not
/// checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DatasetGuids {
    /// The GUID of the dataset, as noted with the share.
    pub dataset: Option<u64>,
    /// The GUID of its pool, as the configuration records it
    /// ([`ShareRepository::pool_guids`]).
    pub pool: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// A safety check on the host refused.
    #[error("refused: {0}")]
    Refused(String),
    #[error("it exists already")]
    Conflict,
    /// What was asked for is not there (any more); nothing was done.
    #[error("not there: {0}")]
    Gone(String),
    /// What was asked for reached the host, but no answer came (the agent
    /// stopped, or the time ran out): what of it was done cannot be told.
    #[error("no answer; what was asked may have been done in part")]
    NoAnswer(#[source] PortError),
    /// A share's dataset that could not be destroyed stays, but its mount
    /// did not start again: its folder is the one beneath it.
    #[error("not mounted again after {0}")]
    Unmounted(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// Datasets, server configuration and the shares' folders; needs the
/// privileged agents.
#[async_trait]
pub trait ShareHost: Send + Sync {
    async fn create_dataset(
        &self,
        pool: &str,
        volume: u16,
        name: &ShareName,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// Unmounts the share and destroys its dataset, looked at as it is
    /// then: with `guids.dataset`, only the dataset that carries it (one of
    /// the name that does not is not touched: [`HostError::Gone`]); with
    /// `guids.pool`, only on the pool that carries it (another pool
    /// imported under the name is not touched: [`HostError::Refused`]).
    /// With no dataset of the name, only the mount goes. A dataset that
    /// cannot go is mounted again; if that fails too,
    /// [`HostError::Unmounted`]. Fails while the pool is not imported;
    /// [`HostError::NoAnswer`] when what was done cannot be told.
    async fn destroy_dataset(
        &self,
        pool: &str,
        volume: u16,
        name: &ShareName,
        guids: DatasetGuids,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// The pools imported and the datasets directly below them, each with
    /// its GUID.
    async fn dataset_guids(&self, context: &RequestContext) -> Result<HostDatasets, HostError>;

    /// Replaces what the SMB and NFS servers offer; then the open SMB
    /// connections of `close` end, so that clients connect again under the
    /// new rules.
    async fn apply(
        &self,
        config: &SharingConfig,
        close: &[ShareName],
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// The personal folders' dataset on `pool`, mounted at
    /// `/volume<volume>/@homes`.
    async fn prepare_homes(&self, pool: &str, volume: u16, context: &RequestContext)
    -> Result<(), HostError>;

    /// `user`'s personal folder, made if missing, and how much it may hold.
    async fn set_home(
        &self,
        pool: &str,
        volume: u16,
        user: &str,
        quota_bytes: Option<u64>,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// Quota, compression and record size of the share's dataset.
    async fn set_properties(
        &self,
        pool: &str,
        volume: u16,
        name: &ShareName,
        settings: &ShareSettings,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// What the share datasets hold and may still take, on every pool.
    async fn usage(&self, context: &RequestContext) -> Result<Vec<ShareUsage>, HostError>;

    /// The snapshots of share datasets, on every pool.
    async fn snapshots(&self, context: &RequestContext) -> Result<Vec<Snapshot>, HostError>;

    /// Takes snapshot `<pool>/<share>@<label>` for `schedules` (none: by
    /// hand), with an optional note.
    #[allow(clippy::too_many_arguments)]
    async fn create_snapshot(
        &self,
        pool: &str,
        volume: u16,
        share: &ShareName,
        label: &str,
        schedules: &[Frequency],
        note: Option<&str>,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    async fn destroy_snapshot(
        &self,
        pool: &str,
        volume: u16,
        share: &ShareName,
        label: &str,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// Returns the share to the snapshot; later snapshots are destroyed.
    async fn rollback_snapshot(
        &self,
        pool: &str,
        volume: u16,
        share: &ShareName,
        label: &str,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// The share's folder as every share has it: owner root, group
    /// `zendiloos-files`, mode 2770 and that group's one ACL, inherited by
    /// what is made in it; and the recycle bins' folder.
    async fn prepare_share(
        &self,
        volume: u16,
        name: &ShareName,
        context: &RequestContext,
    ) -> Result<(), HostError>;

    /// The walk to share-level access, once per share: the folder as
    /// [`Self::prepare_share`] makes it, then every entry given the group's
    /// ACL entries and rid of the named entries of people and their groups;
    /// apps' entries and owners stay. Tells `lines` how far it got.
    async fn migrate_share(
        &self,
        volume: u16,
        name: &ShareName,
        lines: &(dyn for<'line> Fn(&'line str) + Send + Sync),
        context: &RequestContext,
    ) -> Result<(), HostError>;
}

#[derive(Debug, thiserror::Error)]
pub enum FileHostError {
    #[error("no such file or folder")]
    NotFound,
    /// The file system refused the user.
    #[error("permission denied")]
    Denied,
    #[error("the name is taken")]
    Exists,
    /// Not possible, e.g. moving a folder into itself.
    #[error("{0}")]
    Invalid(String),
    /// A move across file systems removed only part of its source: `kept`
    /// entries stayed where they were, such as `example`, because they
    /// changed or came since they were copied, were never copied, or could
    /// not be removed; what of them was copied is in the target too. With
    /// `too_many`, the copy is complete and the source stayed whole: more
    /// entries than a move checks one by one.
    #[error("moved in part: {kept} entries stayed where they were")]
    PartlyMoved { kept: u64, example: Option<FilePath>, too_many: bool },
    #[error(transparent)]
    Port(#[from] PortError),
}

/// Contents of shares, personal folders and removable drives, handled on
/// the host for `user`, the Linux name of an account. In a personal folder
/// as that user, so the file system decides; on a share with root's access
/// to files, confined beneath the share's root, after the use cases
/// checked the share's rules; what is made in a share takes the folder's
/// owner and the group `zendiloos-files`. `user` names the recycle bin.
#[async_trait]
pub trait FileHost: Send + Sync {
    async fn list(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<Listing, FileHostError>;

    /// Names containing `text`, whatever the case, in the folder `at` and
    /// below it, as the user may see them; names starting with `.` only
    /// with `hidden`. Within a few seconds, a few hundred at most.
    async fn search(
        &self,
        user: &str,
        at: &FileLocation,
        text: &str,
        hidden: bool,
        context: &RequestContext,
    ) -> Result<Found, FileHostError>;

    /// What `at` is; for a folder, what is in it, counted as the user may
    /// see it, within half a minute.
    async fn facts(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<EntryFacts, FileHostError>;

    /// A regular file, opened for reading, and its size.
    async fn open(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<(tokio::fs::File, u64), FileHostError>;

    /// A new hidden file in the folder `at`, opened for writing, and its name.
    async fn create_upload(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<(tokio::fs::File, String), FileHostError>;

    /// A new folder; with `own`, on a share it is `user`'s instead of its
    /// parent folder's owner's.
    async fn make_directory(
        &self,
        user: &str,
        at: &FileLocation,
        own: bool,
        context: &RequestContext,
    ) -> Result<(), FileHostError>;

    /// Renames or moves, also into another share. With `replace`, a file
    /// replaces a file. Into another place it may remove only part of its
    /// source ([`FileHostError::PartlyMoved`]).
    async fn move_entry(
        &self,
        user: &str,
        from: &FileLocation,
        to: &FileLocation,
        replace: bool,
        context: &RequestContext,
    ) -> Result<(), FileHostError>;

    /// Copies; next to `to` under a free name if `to` exists. Returns where
    /// the copy went.
    async fn copy_entry(
        &self,
        user: &str,
        from: &FileLocation,
        to: &FileLocation,
        context: &RequestContext,
    ) -> Result<FilePath, FileHostError>;

    /// Into the user's recycle bin, or for good if not `recycle`.
    async fn remove(
        &self,
        user: &str,
        at: &FileLocation,
        recycle: bool,
        context: &RequestContext,
    ) -> Result<(), FileHostError>;

    /// Removes an upload's hidden file that was given up; never a folder.
    async fn discard_upload(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<(), FileHostError>;

    /// The folder `at` as a tar archive being written, and the archive's
    /// exact length; it ends short only if writing fails midway.
    async fn archive(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<(tokio::fs::File, u64), FileHostError>;

    /// Out of the user's recycle bin, back to where it was deleted from or
    /// beside it. Returns where it went.
    async fn restore(
        &self,
        user: &str,
        at: &FileLocation,
        context: &RequestContext,
    ) -> Result<FilePath, FileHostError>;
}
