use async_trait::async_trait;
use zendiloos_kernel::{PortError, Timestamp};
use zendiloos_tailscale::application::WatchStore;
use zendiloos_tailscale::domain::{Stage, Watched};

use super::Database;

/// [`WatchStore`] on the `tailscale_key` table.
#[derive(Debug, Clone)]
pub struct SqliteTailscaleKey {
    db: Database,
}

impl SqliteTailscaleKey {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("Tailscale key's expiry", error)
}

#[async_trait]
impl WatchStore for SqliteTailscaleKey {
    async fn load(&self) -> Result<Watched, PortError> {
        let row = sqlx::query!("SELECT expires_at, told FROM tailscale_key WHERE id = 1")
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(row.map_or_else(Watched::default, |row| Watched {
            expires_at: row.expires_at.map(Timestamp::from_unix_seconds),
            told: row.told.as_deref().and_then(Stage::parse),
        }))
    }

    async fn save(&self, watched: &Watched) -> Result<(), PortError> {
        let (expires_at, told) =
            (watched.expires_at.map(Timestamp::unix_seconds), watched.told.map(Stage::as_str));
        sqlx::query!(
            "INSERT INTO tailscale_key (id, expires_at, told) VALUES (1, ?, ?)
             ON CONFLICT (id) DO UPDATE SET expires_at = excluded.expires_at, told = excluded.told",
            expires_at,
            told
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_was_told_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = Database::open(&dir.path().join("z.db"), &dir.path().join("backups")).await.unwrap();
        let store = SqliteTailscaleKey::new(db);
        assert_eq!(store.load().await.unwrap(), Watched::default());
        for told in [Some(Stage::Soon), Some(Stage::VerySoon), Some(Stage::Expired), None] {
            let watched = Watched { expires_at: Some(Timestamp::from_unix_seconds(1_800_000_000)), told };
            store.save(&watched).await.unwrap();
            assert_eq!(store.load().await.unwrap(), watched);
        }
        store.save(&Watched::default()).await.unwrap();
        assert_eq!(store.load().await.unwrap(), Watched::default());
    }
}
