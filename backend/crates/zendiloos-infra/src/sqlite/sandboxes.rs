use async_trait::async_trait;
use zendiloos_identity::application::ports::AccountSandboxes;
use zendiloos_kernel::{PortError, Timestamp};
use zendiloos_sandboxes::application::{
    BaseRepository, BaseUsers, SandboxAccounts, SandboxRepository, SandboxShares, SettingsRepository,
    ShareRef,
};
use zendiloos_sandboxes::domain::{
    AgentKind, Base, BaseState, Folder, Opening, Record, Resources, Sandbox, SandboxKeys, Storage,
};
use zendiloos_sharing::application::ports::ShareSandboxes;
use zendiloos_sharing::domain::ShareId;

use super::Database;

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("sandboxes", error)
}

fn stored(what: String) -> PortError {
    PortError::new("stored sandboxes", what)
}

/// [`BaseRepository`] on the `sandbox_bases` table.
#[derive(Debug, Clone)]
pub struct SqliteSandboxBases {
    db: Database,
}

impl SqliteSandboxBases {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

#[async_trait]
impl BaseRepository for SqliteSandboxBases {
    async fn list(&self) -> Result<Vec<Base>, PortError> {
        let rows = sqlx::query!(
            r#"SELECT number, state, debian, kernel, bytes, started_at, built_at
               FROM sandbox_bases ORDER BY number"#
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                let number =
                    u32::try_from(row.number).map_err(|_| stored(format!("base number {}", row.number)))?;
                Ok(Base {
                    number,
                    state: BaseState::parse(&row.state)
                        .ok_or_else(|| stored(format!("state {:?} of base {number}", row.state)))?,
                    debian: row.debian,
                    kernel: row.kernel,
                    bytes: row.bytes.and_then(|bytes| u64::try_from(bytes).ok()),
                    started_at: Timestamp::from_unix_seconds(row.started_at),
                    built_at: row.built_at.map(Timestamp::from_unix_seconds),
                })
            })
            .collect()
    }

    async fn save(&self, base: &Base) -> Result<(), PortError> {
        let number = i64::from(base.number);
        let state = base.state.as_str();
        let bytes = base.bytes.and_then(|bytes| i64::try_from(bytes).ok());
        let started_at = base.started_at.unix_seconds();
        let built_at = base.built_at.map(Timestamp::unix_seconds);
        let mut transaction = self.db.pool().begin().await.map_err(db_error)?;
        sqlx::query!(
            "INSERT INTO sandbox_bases (number, state, debian, kernel, bytes, started_at, built_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (number) DO UPDATE SET state = excluded.state, debian = excluded.debian,
                 kernel = excluded.kernel, bytes = excluded.bytes, started_at = excluded.started_at,
                 built_at = excluded.built_at",
            number,
            state,
            base.debian,
            base.kernel,
            bytes,
            started_at,
            built_at
        )
        .execute(&mut *transaction)
        .await
        .map_err(db_error)?;
        // Its number is given from now on, whatever becomes of the base.
        sqlx::query!(
            "INSERT INTO sandbox_base_numbers (id, last) VALUES (1, ?)
             ON CONFLICT (id) DO UPDATE SET last = max(last, excluded.last)",
            number
        )
        .execute(&mut *transaction)
        .await
        .map_err(db_error)?;
        transaction.commit().await.map_err(db_error)
    }

    async fn remove(&self, number: u32) -> Result<bool, PortError> {
        let number = i64::from(number);
        let done = sqlx::query!("DELETE FROM sandbox_bases WHERE number = ?", number)
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(done.rows_affected() == 1)
    }

    async fn last_number(&self) -> Result<u32, PortError> {
        let last = sqlx::query_scalar!("SELECT last FROM sandbox_base_numbers WHERE id = 1")
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?
            .unwrap_or(0);
        u32::try_from(last).map_err(|_| stored(format!("last base number {last}")))
    }
}

/// [`SettingsRepository`] on the `sandbox_settings` table.
#[derive(Debug, Clone)]
pub struct SqliteSandboxSettings {
    db: Database,
}

impl SqliteSandboxSettings {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SettingsRepository for SqliteSandboxSettings {
    async fn storage(&self) -> Result<Option<Storage>, PortError> {
        let row = sqlx::query!("SELECT pool, volume FROM sandbox_settings WHERE id = 1")
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?;
        row.map(|row| {
            let volume = u16::try_from(row.volume).map_err(|_| stored(format!("volume {}", row.volume)))?;
            Ok(Storage { pool: row.pool, volume })
        })
        .transpose()
    }

    async fn set_storage(&self, storage: &Storage) -> Result<(), PortError> {
        let volume = i64::from(storage.volume);
        sqlx::query!(
            "INSERT INTO sandbox_settings (id, pool, volume) VALUES (1, ?, ?)
             ON CONFLICT (id) DO UPDATE SET pool = excluded.pool, volume = excluded.volume",
            storage.pool,
            volume
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn clear_storage(&self) -> Result<(), PortError> {
        sqlx::query!("DELETE FROM sandbox_settings WHERE id = 1")
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

/// [`SandboxRepository`] on the `sandboxes` table, and [`BaseUsers`] from
/// it: the sandboxes whose system disks are clones of a base. The agent
/// checks again by the zvol's clones before a base goes.
#[derive(Debug, Clone)]
pub struct SqliteSandboxes {
    db: Database,
}

impl SqliteSandboxes {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// The names of the sandboxes whose folder is in the share `share`.
    pub async fn using_share(&self, share: i64) -> Result<Vec<String>, PortError> {
        sqlx::query_scalar!("SELECT name FROM sandboxes WHERE folder_share = ? ORDER BY name", share)
            .fetch_all(self.db.pool())
            .await
            .map_err(db_error)
    }
}

struct SandboxRow {
    id: String,
    name: String,
    agent: String,
    account: String,
    folder_share: Option<i64>,
    folder_path: Option<String>,
    folder_read_only: i64,
    vcpus: i64,
    memory_mib: i64,
    system_gib: i64,
    home_gib: i64,
    autostart: i64,
    checkpoints_keep: i64,
    cid: i64,
    uuid: String,
    base: i64,
    record: String,
    created_at: i64,
    started_at: Option<i64>,
    stopped_at: Option<i64>,
    anthropic_key: Option<i64>,
    openai_key: Option<i64>,
    run_at_start: Option<String>,
    openings: String,
}

impl SandboxRow {
    fn sandbox(self) -> Result<Sandbox, PortError> {
        let number = |value: i64, what: &str| {
            u32::try_from(value).map_err(|_| stored(format!("{what} {value} of sandbox {}", self.id)))
        };
        let folder = match (self.folder_share, self.folder_path.clone()) {
            (Some(share_id), Some(path)) => {
                Some(Folder { share_id, path, read_only: self.folder_read_only != 0 })
            }
            _ => None,
        };
        let openings = self
            .openings
            .split_whitespace()
            .map(|text| {
                Opening::parse(text).map_err(|_| stored(format!("opening {text:?} of sandbox {}", self.id)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Sandbox {
            agent: AgentKind::parse(&self.agent)
                .ok_or_else(|| stored(format!("agent {:?} of sandbox {}", self.agent, self.id)))?,
            record: Record::parse(&self.record)
                .ok_or_else(|| stored(format!("record {:?} of sandbox {}", self.record, self.id)))?,
            resources: Resources {
                vcpus: u16::try_from(self.vcpus)
                    .map_err(|_| stored(format!("vcpus of sandbox {}", self.id)))?,
                memory_mib: number(self.memory_mib, "memory")?,
                system_gib: number(self.system_gib, "system disk")?,
                home_gib: number(self.home_gib, "home disk")?,
            },
            cid: number(self.cid, "cid")?,
            base: number(self.base, "base")?,
            folder,
            autostart: self.autostart != 0,
            keys: SandboxKeys { anthropic: self.anthropic_key, openai: self.openai_key },
            run_at_start: self.run_at_start,
            checkpoints_keep: number(self.checkpoints_keep, "checkpoints kept")?,
            openings,
            created_at: Timestamp::from_unix_seconds(self.created_at),
            started_at: self.started_at.map(Timestamp::from_unix_seconds),
            stopped_at: self.stopped_at.map(Timestamp::from_unix_seconds),
            id: self.id,
            name: self.name,
            account: self.account,
            uuid: self.uuid,
        })
    }
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.is_unique_violation())
}

#[async_trait]
impl SandboxRepository for SqliteSandboxes {
    async fn list(&self) -> Result<Vec<Sandbox>, PortError> {
        let rows = sqlx::query_as!(
            SandboxRow,
            "SELECT id, name, agent, account, folder_share, folder_path, folder_read_only, vcpus, memory_mib,
                    system_gib, home_gib, autostart, checkpoints_keep, cid, uuid, base, record, created_at,
                    started_at, stopped_at, anthropic_key, openai_key, run_at_start, openings
             FROM sandboxes ORDER BY name"
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(db_error)?;
        rows.into_iter().map(SandboxRow::sandbox).collect()
    }

    async fn find(&self, id: &str) -> Result<Option<Sandbox>, PortError> {
        let row = sqlx::query_as!(
            SandboxRow,
            "SELECT id, name, agent, account, folder_share, folder_path, folder_read_only, vcpus, memory_mib,
                    system_gib, home_gib, autostart, checkpoints_keep, cid, uuid, base, record, created_at,
                    started_at, stopped_at, anthropic_key, openai_key, run_at_start, openings
             FROM sandboxes WHERE id = ?",
            id
        )
        .fetch_optional(self.db.pool())
        .await
        .map_err(db_error)?;
        row.map(SandboxRow::sandbox).transpose()
    }

    async fn create(&self, sandbox: &Sandbox) -> Result<bool, PortError> {
        let row = Values::of(sandbox);
        let done = sqlx::query!(
            "INSERT INTO sandboxes (id, name, agent, account, folder_share, folder_path, folder_read_only, vcpus,
                 memory_mib, system_gib, home_gib, autostart, checkpoints_keep, cid, uuid, base, record, created_at,
                 started_at, stopped_at, anthropic_key, openai_key, run_at_start, openings)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            sandbox.id,
            sandbox.name,
            row.agent,
            sandbox.account,
            row.folder_share,
            row.folder_path,
            row.folder_read_only,
            row.vcpus,
            row.memory_mib,
            row.system_gib,
            row.home_gib,
            row.autostart,
            row.checkpoints_keep,
            row.cid,
            sandbox.uuid,
            row.base,
            row.record,
            row.created_at,
            row.started_at,
            row.stopped_at,
            sandbox.keys.anthropic,
            sandbox.keys.openai,
            sandbox.run_at_start,
            row.openings
        )
        .execute(self.db.pool())
        .await;
        match done {
            Ok(_) => Ok(true),
            Err(error) if is_unique_violation(&error) => Ok(false),
            Err(error) => Err(db_error(error)),
        }
    }

    async fn update(&self, sandbox: &Sandbox) -> Result<bool, PortError> {
        let row = Values::of(sandbox);
        let done = sqlx::query!(
            "UPDATE sandboxes SET name = ?, agent = ?, account = ?, folder_share = ?, folder_path = ?,
                 folder_read_only = ?, vcpus = ?, memory_mib = ?, system_gib = ?, home_gib = ?, autostart = ?,
                 checkpoints_keep = ?, base = ?, record = ?, started_at = ?, stopped_at = ?, anthropic_key = ?,
                 openai_key = ?, run_at_start = ?, openings = ?
             WHERE id = ?",
            sandbox.name,
            row.agent,
            sandbox.account,
            row.folder_share,
            row.folder_path,
            row.folder_read_only,
            row.vcpus,
            row.memory_mib,
            row.system_gib,
            row.home_gib,
            row.autostart,
            row.checkpoints_keep,
            row.base,
            row.record,
            row.started_at,
            row.stopped_at,
            sandbox.keys.anthropic,
            sandbox.keys.openai,
            sandbox.run_at_start,
            row.openings,
            sandbox.id
        )
        .execute(self.db.pool())
        .await;
        match done {
            Ok(done) => Ok(done.rows_affected() == 1),
            Err(error) if is_unique_violation(&error) => Ok(false),
            Err(error) => Err(db_error(error)),
        }
    }

    async fn delete(&self, id: &str) -> Result<bool, PortError> {
        let done = sqlx::query!("DELETE FROM sandboxes WHERE id = ?", id)
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(done.rows_affected() == 1)
    }
}

/// A sandbox's values as the table keeps them.
struct Values<'a> {
    agent: &'static str,
    folder_share: Option<i64>,
    folder_path: Option<&'a str>,
    folder_read_only: i64,
    vcpus: i64,
    memory_mib: i64,
    system_gib: i64,
    home_gib: i64,
    autostart: i64,
    checkpoints_keep: i64,
    cid: i64,
    base: i64,
    record: &'static str,
    created_at: i64,
    started_at: Option<i64>,
    stopped_at: Option<i64>,
    /// Written as the domain writes them, one space between two.
    openings: String,
}

impl<'a> Values<'a> {
    fn of(sandbox: &'a Sandbox) -> Self {
        Self {
            agent: sandbox.agent.as_str(),
            folder_share: sandbox.folder.as_ref().map(|folder| folder.share_id),
            folder_path: sandbox.folder.as_ref().map(|folder| folder.path.as_str()),
            folder_read_only: i64::from(sandbox.folder.as_ref().is_some_and(|folder| folder.read_only)),
            vcpus: i64::from(sandbox.resources.vcpus),
            memory_mib: i64::from(sandbox.resources.memory_mib),
            system_gib: i64::from(sandbox.resources.system_gib),
            home_gib: i64::from(sandbox.resources.home_gib),
            autostart: i64::from(sandbox.autostart),
            checkpoints_keep: i64::from(sandbox.checkpoints_keep),
            cid: i64::from(sandbox.cid),
            base: i64::from(sandbox.base),
            record: sandbox.record.as_str(),
            created_at: sandbox.created_at.unix_seconds(),
            started_at: sandbox.started_at.map(Timestamp::unix_seconds),
            stopped_at: sandbox.stopped_at.map(Timestamp::unix_seconds),
            openings: sandbox.openings.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "),
        }
    }
}

#[async_trait]
impl ShareSandboxes for SqliteSandboxes {
    async fn using(&self, share: ShareId) -> Result<Vec<String>, PortError> {
        self.using_share(share.get()).await
    }
}

#[async_trait]
impl AccountSandboxes for SqliteSandboxes {
    async fn working_for(&self, account: &str) -> Result<Vec<String>, PortError> {
        sqlx::query_scalar!("SELECT name FROM sandboxes WHERE account = ? ORDER BY name", account)
            .fetch_all(self.db.pool())
            .await
            .map_err(db_error)
    }
}

#[async_trait]
impl BaseUsers for SqliteSandboxes {
    async fn users(&self, number: u32) -> Result<Vec<String>, PortError> {
        let number = i64::from(number);
        sqlx::query_scalar!("SELECT name FROM sandboxes WHERE base = ? ORDER BY name", number)
            .fetch_all(self.db.pool())
            .await
            .map_err(db_error)
    }
}

/// Where a sandbox's folder and account are, from the tables of the
/// Sharing and Identity contexts: a share by its id, and whether an account
/// zendiloOS manages is there (the agent checks its Linux account at the
/// start).
#[derive(Debug, Clone)]
pub struct SqliteSandboxPlaces {
    db: Database,
}

impl SqliteSandboxPlaces {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SandboxShares for SqliteSandboxPlaces {
    async fn locate(&self, share_id: i64) -> Result<Option<ShareRef>, PortError> {
        let row = sqlx::query!("SELECT name, volume, pool FROM shares WHERE id = ?", share_id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?;
        row.map(|row| {
            Ok(ShareRef {
                name: row.name,
                volume: u16::try_from(row.volume)
                    .map_err(|_| stored(format!("volume of share {share_id}")))?,
                pool: row.pool,
            })
        })
        .transpose()
    }
}

#[async_trait]
impl SandboxAccounts for SqliteSandboxPlaces {
    async fn exists(&self, name: &str) -> Result<bool, PortError> {
        let found = sqlx::query_scalar!("SELECT id FROM accounts WHERE name = ?", name)
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(found.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::tests::temporary_database;

    #[tokio::test]
    async fn bases_are_kept_by_number_and_changed_in_place() {
        let (_dir, db) = temporary_database().await;
        let bases = SqliteSandboxBases::new(db);
        let building = Base {
            number: 2,
            state: BaseState::Building,
            debian: None,
            kernel: None,
            bytes: None,
            started_at: Timestamp::from_unix_seconds(100),
            built_at: None,
        };
        bases.save(&building).await.unwrap();
        let first = Base { number: 1, ..building.clone() };
        bases.save(&first).await.unwrap();
        let ready = Base {
            state: BaseState::Ready,
            debian: Some("13.2".into()),
            kernel: Some("6.12.57+deb13-cloud-amd64".into()),
            bytes: Some(812 << 20),
            built_at: Some(Timestamp::from_unix_seconds(400)),
            ..building
        };
        bases.save(&ready).await.unwrap();
        assert_eq!(bases.list().await.unwrap(), [first, ready]);
        assert!(bases.remove(1).await.unwrap());
        assert!(!bases.remove(1).await.unwrap());
        assert_eq!(bases.list().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_number_once_given_stays_given() {
        let (_dir, db) = temporary_database().await;
        let bases = SqliteSandboxBases::new(db);
        assert_eq!(bases.last_number().await.unwrap(), 0);
        let base = |number| Base {
            number,
            state: BaseState::Building,
            debian: None,
            kernel: None,
            bytes: None,
            started_at: Timestamp::from_unix_seconds(100),
            built_at: None,
        };
        bases.save(&base(3)).await.unwrap();
        bases.save(&base(2)).await.unwrap();
        assert_eq!(bases.last_number().await.unwrap(), 3, "never lower");
        // Removed, as after a failed build or by hand: still given.
        bases.remove(3).await.unwrap();
        bases.remove(2).await.unwrap();
        assert!(bases.list().await.unwrap().is_empty());
        assert_eq!(bases.last_number().await.unwrap(), 3);
    }

    #[tokio::test]
    async fn the_storage_is_one_place() {
        let (_dir, db) = temporary_database().await;
        let settings = SqliteSandboxSettings::new(db);
        assert_eq!(settings.storage().await.unwrap(), None);
        settings.set_storage(&Storage { pool: "tank".into(), volume: 1 }).await.unwrap();
        settings.set_storage(&Storage { pool: "cold".into(), volume: 2 }).await.unwrap();
        assert_eq!(settings.storage().await.unwrap(), Some(Storage { pool: "cold".into(), volume: 2 }));
        settings.clear_storage().await.unwrap();
        assert_eq!(settings.storage().await.unwrap(), None, "taken off its pool");
        settings.clear_storage().await.unwrap();
    }

    fn sandbox(id: &str, name: &str, cid: u32) -> Sandbox {
        Sandbox {
            id: id.into(),
            name: name.into(),
            agent: AgentKind::ClaudeCode,
            account: "alice".into(),
            folder: Some(Folder { share_id: 7, path: "projects/website".into(), read_only: true }),
            resources: Resources::default(),
            autostart: false,
            keys: SandboxKeys::default(),
            run_at_start: None,
            checkpoints_keep: 10,
            openings: Vec::new(),
            cid,
            uuid: "8b45cec4-586f-4885-973a-9e24c63b82fe".into(),
            base: 1,
            record: Record::Creating,
            created_at: Timestamp::from_unix_seconds(100),
            started_at: None,
            stopped_at: None,
        }
    }

    #[tokio::test]
    async fn sandboxes_are_kept_whole_and_named_once() {
        let (_dir, db) = temporary_database().await;
        let sandboxes = SqliteSandboxes::new(db);
        let website = sandbox("0a1b2c3d4e5f", "website", 1000);
        assert!(sandboxes.create(&website).await.unwrap());
        assert!(!sandboxes.create(&sandbox("0a1b2c3d4e60", "website", 1001)).await.unwrap(), "name taken");
        assert!(!sandboxes.create(&sandbox("0a1b2c3d4e61", "other", 1000)).await.unwrap(), "CID taken");
        assert_eq!(sandboxes.find("0a1b2c3d4e5f").await.unwrap(), Some(website.clone()));
        let mut changed = website.clone();
        changed.record = Record::Ready;
        changed.folder = None;
        changed.agent = AgentKind::Opencode;
        changed.autostart = true;
        changed.run_at_start = Some("opencode run 'tidy up'".into());
        changed.base = 2;
        changed.checkpoints_keep = 25;
        changed.openings =
            vec![Opening::parse("192.168.1.20").unwrap(), Opening::parse("10.20.30.0/24:5432").unwrap()];
        changed.started_at = Some(Timestamp::from_unix_seconds(200));
        assert!(sandboxes.update(&changed).await.unwrap());
        assert_eq!(sandboxes.list().await.unwrap(), [changed.clone()]);
        assert!(sandboxes.create(&sandbox("0a1b2c3d4e62", "abc", 1002)).await.unwrap());
        let names: Vec<String> = sandboxes.list().await.unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["abc", "website"]);
        let mut clash = changed.clone();
        clash.name = "abc".into();
        assert!(!sandboxes.update(&clash).await.unwrap());
        // Who uses a base, a share.
        assert_eq!(sandboxes.users(2).await.unwrap(), ["website"]);
        assert_eq!(sandboxes.users(1).await.unwrap(), ["abc"]);
        assert_eq!(sandboxes.using_share(7).await.unwrap(), ["abc"]);
        // Who works for an account.
        assert_eq!(sandboxes.working_for("alice").await.unwrap(), ["abc", "website"]);
        assert!(sandboxes.working_for("bob").await.unwrap().is_empty());
        assert!(sandboxes.delete("0a1b2c3d4e5f").await.unwrap());
        assert!(!sandboxes.delete("0a1b2c3d4e5f").await.unwrap());
        assert_eq!(sandboxes.find("0a1b2c3d4e5f").await.unwrap(), None);
    }

    #[tokio::test]
    async fn shares_and_accounts_are_found_where_their_contexts_keep_them() {
        let (_dir, db) = temporary_database().await;
        sqlx::query(
            "INSERT INTO accounts (name, role, password_hash, created_at, updated_at)
             VALUES ('alice', 'admin', 'x', 1, 1)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let share: i64 = sqlx::query_scalar(
            "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at)
             VALUES ('projects', 'tank', 2, 1, 1, 1) RETURNING id",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let places = SqliteSandboxPlaces::new(db);
        assert!(places.exists("alice").await.unwrap());
        assert!(!places.exists("mallory").await.unwrap());
        assert_eq!(
            places.locate(share).await.unwrap(),
            Some(ShareRef { name: "projects".into(), volume: 2, pool: "tank".into() })
        );
        assert_eq!(places.locate(share + 1).await.unwrap(), None);
    }
}
