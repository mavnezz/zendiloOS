//! The keys the sandboxes' gateway adds: each secret a column of its key's
//! row, as the Backup plugin keeps its tokens (only zendiloosd reads the
//! database; the encrypted configuration backup carries it). Nothing
//! returns a secret but [`KeyRepository::secrets`], for the relay.

use std::collections::BTreeMap;

use async_trait::async_trait;
use zendiloos_kernel::{PortError, Timestamp};
use zendiloos_sandboxes::application::{KeyChange, KeyRemoval, KeyRepository};
use zendiloos_sandboxes::domain::{GatewayKey, Key, KeyKind, KeySecret};

use super::Database;

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("sandbox keys", error)
}

fn stored(what: String) -> PortError {
    PortError::new("stored sandbox keys", what)
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.is_unique_violation())
}

/// A key a row still names: SQLite says so of `ON DELETE RESTRICT` as a
/// trigger's constraint (1811), not the foreign key's own code.
fn is_foreign_key_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e)
        if e.is_foreign_key_violation() || e.message().contains("FOREIGN KEY constraint failed"))
}

/// [`KeyRepository`] on the `sandbox_keys` table.
#[derive(Debug, Clone)]
pub struct SqliteSandboxKeys {
    db: Database,
}

impl SqliteSandboxKeys {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

struct KeyRow {
    id: i64,
    name: String,
    kind: String,
    created_at: i64,
    replaced_at: i64,
}

impl KeyRow {
    fn key(self) -> Result<Key, PortError> {
        Ok(Key {
            kind: KeyKind::parse(&self.kind).ok_or_else(|| stored(format!("kind of key {}", self.id)))?,
            id: self.id,
            name: self.name,
            created_at: Timestamp::from_unix_seconds(self.created_at),
            replaced_at: Timestamp::from_unix_seconds(self.replaced_at),
        })
    }
}

#[async_trait]
impl KeyRepository for SqliteSandboxKeys {
    async fn list(&self) -> Result<Vec<Key>, PortError> {
        let rows = sqlx::query_as!(
            KeyRow,
            "SELECT id, name, kind, created_at, replaced_at FROM sandbox_keys ORDER BY name"
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(db_error)?;
        rows.into_iter().map(KeyRow::key).collect()
    }

    async fn find(&self, id: i64) -> Result<Option<Key>, PortError> {
        let row = sqlx::query_as!(
            KeyRow,
            "SELECT id, name, kind, created_at, replaced_at FROM sandbox_keys WHERE id = ?",
            id
        )
        .fetch_optional(self.db.pool())
        .await
        .map_err(db_error)?;
        row.map(KeyRow::key).transpose()
    }

    async fn add(
        &self,
        name: &str,
        kind: KeyKind,
        secret: &KeySecret,
        at: Timestamp,
    ) -> Result<Option<i64>, PortError> {
        let (kind, secret, at) = (kind.as_str(), secret.expose(), at.unix_seconds());
        let added = sqlx::query_scalar!(
            "INSERT INTO sandbox_keys (name, kind, secret, created_at, replaced_at) VALUES (?, ?, ?, ?, ?)
             RETURNING id",
            name,
            kind,
            secret,
            at,
            at
        )
        .fetch_one(self.db.pool())
        .await;
        match added {
            Ok(id) => Ok(Some(id)),
            Err(error) if is_unique_violation(&error) => Ok(None),
            Err(error) => Err(db_error(error)),
        }
    }

    async fn change(
        &self,
        id: i64,
        name: &str,
        secret: Option<&KeySecret>,
        at: Timestamp,
    ) -> Result<KeyChange, PortError> {
        let (secret, at) = (secret.map(KeySecret::expose), at.unix_seconds());
        let done = sqlx::query!(
            "UPDATE sandbox_keys SET name = ?1, secret = coalesce(?2, secret),
                 replaced_at = CASE WHEN ?2 IS NULL THEN replaced_at ELSE ?3 END
             WHERE id = ?4",
            name,
            secret,
            at,
            id
        )
        .execute(self.db.pool())
        .await;
        match done {
            Ok(done) if done.rows_affected() == 1 => Ok(KeyChange::Changed),
            Ok(_) => Ok(KeyChange::Gone),
            Err(error) if is_unique_violation(&error) => Ok(KeyChange::NameTaken),
            Err(error) => Err(db_error(error)),
        }
    }

    async fn remove(&self, id: i64) -> Result<KeyRemoval, PortError> {
        let done = sqlx::query!("DELETE FROM sandbox_keys WHERE id = ?", id).execute(self.db.pool()).await;
        match done {
            Ok(done) if done.rows_affected() == 1 => Ok(KeyRemoval::Removed),
            Ok(_) => Ok(KeyRemoval::Gone),
            Err(error) if is_foreign_key_violation(&error) => Ok(KeyRemoval::InUse),
            Err(error) => Err(db_error(error)),
        }
    }

    async fn secrets(&self, ids: &[i64]) -> Result<BTreeMap<i64, GatewayKey>, PortError> {
        let mut found = BTreeMap::new();
        for &id in ids {
            let row = sqlx::query!("SELECT kind, secret FROM sandbox_keys WHERE id = ?", id)
                .fetch_optional(self.db.pool())
                .await
                .map_err(db_error)?;
            let Some(row) = row else { continue };
            let kind = KeyKind::parse(&row.kind).ok_or_else(|| stored(format!("kind of key {id}")))?;
            // The error names the key, never what its secret holds.
            let secret = KeySecret::new(&row.secret).map_err(|_| stored(format!("secret of key {id}")))?;
            found.insert(id, GatewayKey { kind, secret });
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_sandboxes::application::SandboxRepository;
    use zendiloos_sandboxes::domain::{AgentKind, Record, Resources, Sandbox, SandboxKeys};

    use super::*;
    use crate::sqlite::SqliteSandboxes;
    use crate::sqlite::tests::temporary_database;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_unix_seconds(seconds)
    }

    fn secret(text: &str) -> KeySecret {
        KeySecret::new(text).unwrap()
    }

    #[tokio::test]
    async fn keys_are_kept_named_once_and_their_secrets_only_for_the_relay() {
        let (_dir, db) = temporary_database().await;
        let keys = SqliteSandboxKeys::new(db.clone());
        let team =
            keys.add("Team", KeyKind::AnthropicApiKey, &secret("sk-ant-api03-ONE"), at(100)).await.unwrap();
        let team = team.unwrap();
        assert_eq!(keys.add("Team", KeyKind::OpenaiApiKey, &secret("sk-x"), at(100)).await.unwrap(), None);
        let codex =
            keys.add("Codex", KeyKind::OpenaiApiKey, &secret("sk-proj-TWO"), at(110)).await.unwrap().unwrap();
        let listed = keys.list().await.unwrap();
        assert_eq!(listed.iter().map(|key| key.name.as_str()).collect::<Vec<_>>(), ["Codex", "Team"]);
        assert_eq!(
            keys.find(team).await.unwrap(),
            Some(Key {
                id: team,
                name: "Team".into(),
                kind: KeyKind::AnthropicApiKey,
                created_at: at(100),
                replaced_at: at(100)
            })
        );
        // Renamed: the secret and when it was replaced stay.
        assert_eq!(keys.change(team, "Claude", None, at(200)).await.unwrap(), KeyChange::Changed);
        let renamed = keys.find(team).await.unwrap().unwrap();
        assert_eq!((renamed.name.as_str(), renamed.replaced_at), ("Claude", at(100)));
        assert_eq!(keys.secrets(&[team]).await.unwrap()[&team].secret.expose(), "sk-ant-api03-ONE");
        // Replaced.
        assert_eq!(
            keys.change(team, "Claude", Some(&secret("sk-ant-api03-NEW")), at(300)).await.unwrap(),
            KeyChange::Changed
        );
        assert_eq!(keys.find(team).await.unwrap().unwrap().replaced_at, at(300));
        let secrets = keys.secrets(&[team, codex, 99]).await.unwrap();
        assert_eq!(secrets.len(), 2);
        assert_eq!(secrets[&team].secret.expose(), "sk-ant-api03-NEW");
        assert_eq!(secrets[&codex].kind, KeyKind::OpenaiApiKey);
        assert_eq!(keys.change(team, "Codex", None, at(300)).await.unwrap(), KeyChange::NameTaken);
        assert_eq!(keys.change(99, "x", None, at(300)).await.unwrap(), KeyChange::Gone);
        // No listing holds a secret.
        assert!(!format!("{:?}", keys.list().await.unwrap()).contains("sk-"));
        assert_eq!(keys.remove(codex).await.unwrap(), KeyRemoval::Removed);
        assert_eq!(keys.remove(codex).await.unwrap(), KeyRemoval::Gone);
    }

    #[tokio::test]
    async fn a_key_a_sandbox_uses_is_not_removed() {
        let (_dir, db) = temporary_database().await;
        let keys = SqliteSandboxKeys::new(db.clone());
        let key =
            keys.add("Team", KeyKind::ClaudeToken, &secret("sk-ant-oat01-X"), at(1)).await.unwrap().unwrap();
        let sandboxes = SqliteSandboxes::new(db);
        let sandbox = Sandbox {
            id: "0a1b2c3d4e5f".into(),
            name: "website".into(),
            agent: AgentKind::ClaudeCode,
            account: "alice".into(),
            folder: None,
            resources: Resources::default(),
            autostart: false,
            keys: SandboxKeys { anthropic: Some(key), openai: None },
            run_at_start: None,
            checkpoints_keep: 10,
            openings: Vec::new(),
            cid: 1000,
            uuid: "8b45cec4-586f-4885-973a-9e24c63b82fe".into(),
            base: 1,
            record: Record::Ready,
            created_at: at(1),
            started_at: None,
            stopped_at: None,
        };
        assert!(sandboxes.create(&sandbox).await.unwrap());
        assert_eq!(sandboxes.find(&sandbox.id).await.unwrap().unwrap().keys.anthropic, Some(key));
        assert_eq!(keys.remove(key).await.unwrap(), KeyRemoval::InUse);
        // A key that is not there cannot be given.
        let mut stray = sandbox.clone();
        stray.keys.openai = Some(key + 1);
        assert!(sandboxes.update(&stray).await.is_err());
        let mut none = sandbox.clone();
        none.keys = SandboxKeys::default();
        assert!(sandboxes.update(&none).await.unwrap());
        assert_eq!(keys.remove(key).await.unwrap(), KeyRemoval::Removed);
    }
}
