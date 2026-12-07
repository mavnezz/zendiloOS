use async_trait::async_trait;
use zendiloos_kernel::{PortError, Timestamp};
use zendiloos_sandboxes::application::{BaseRepository, BaseUsers, SettingsRepository};
use zendiloos_sandboxes::domain::{Base, BaseState, Storage};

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

/// [`BaseUsers`]: the sandboxes whose system disks are clones of a base.
/// There are none yet: sandboxes themselves come with a later part of the
/// context, which answers from their records. The agent checks again by
/// the zvol's clones before a base goes.
#[derive(Debug, Clone, Default)]
pub struct NoSandboxesYet;

#[async_trait]
impl BaseUsers for NoSandboxesYet {
    async fn users(&self, _number: u32) -> Result<Vec<String>, PortError> {
        Ok(Vec::new())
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
        assert!(NoSandboxesYet.users(1).await.unwrap().is_empty());
    }
}
