use async_trait::async_trait;
use zendiloos_kernel::{PortError, Secret, Timestamp};
use zendiloos_recovery::application::{Operators, PlanRepository};
use zendiloos_recovery::domain::{FolderFile, Frequency, LastRun, Plan, Schedule, Target, WrittenBackup};

use super::Database;

/// [`PlanRepository`] on `configuration_backup`, one row; none yet is the
/// default plan (off).
#[derive(Debug, Clone)]
pub struct SqliteConfigurationPlans {
    db: Database,
}

impl SqliteConfigurationPlans {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("configuration backup", error)
}

fn stored(what: &'static str) -> PortError {
    PortError::new("stored configuration backup", what)
}

/// A target as its columns: kind, share, drive, folder.
fn columns(target: &Target) -> (&'static str, Option<i64>, Option<&str>, &str) {
    match target {
        Target::Share { share_id, folder } => ("share", Some(*share_id), None, folder.as_str()),
        Target::Drive { drive, folder } => ("drive", None, Some(drive.as_str()), folder.as_str()),
    }
}

#[async_trait]
impl PlanRepository for SqliteConfigurationPlans {
    async fn get(&self) -> Result<Plan, PortError> {
        let row = sqlx::query!(
            r#"SELECT enabled AS "enabled: bool", frequency, weekday, hour, minute, target_kind, share_id, drive,
                      folder, keep, passphrase, account_id, since, last_at, last_ok AS "last_ok: bool", last_file,
                      last_error
               FROM configuration_backup WHERE id = 1"#
        )
        .fetch_optional(self.db.pool())
        .await
        .map_err(db_error)?;
        let Some(row) = row else { return Ok(Plan::default()) };
        let small = |value: i64, what| u8::try_from(value).map_err(|_| stored(what));
        let frequency = match (row.frequency.as_str(), row.weekday) {
            ("daily", _) => Frequency::Daily,
            ("weekly", Some(day)) => Frequency::Weekly { weekday: small(day, "weekday")? },
            _ => return Err(stored("frequency")),
        };
        let target = match (row.target_kind.as_deref(), row.share_id, row.drive) {
            (Some("share"), Some(share_id), _) => Some(Target::Share { share_id, folder: row.folder }),
            (Some("drive"), _, Some(drive)) => Some(Target::Drive { drive, folder: row.folder }),
            _ => None,
        };
        let last = row.last_at.map(|at| LastRun {
            at: Timestamp::from_unix_seconds(at),
            succeeded: row.last_ok.unwrap_or(false),
            file: row.last_file,
            error: row.last_error,
        });
        Ok(Plan {
            enabled: row.enabled,
            schedule: Schedule {
                frequency,
                hour: small(row.hour, "hour")?,
                minute: small(row.minute, "minute")?,
            },
            target,
            keep: small(row.keep, "keep")?,
            account_id: row.account_id,
            passphrase: row.passphrase.map(Secret::new),
            since: Timestamp::from_unix_seconds(row.since),
            last,
        })
    }

    async fn save(&self, plan: &Plan) -> Result<(), PortError> {
        let (frequency, weekday) = match plan.schedule.frequency {
            Frequency::Daily => ("daily", None),
            Frequency::Weekly { weekday } => ("weekly", Some(i64::from(weekday))),
        };
        let (kind, share_id, drive, folder) = match &plan.target {
            Some(Target::Share { share_id, folder }) => {
                (Some("share"), Some(*share_id), None, folder.as_str())
            }
            Some(Target::Drive { drive, folder }) => {
                (Some("drive"), None, Some(drive.as_str()), folder.as_str())
            }
            None => (None, None, None, ""),
        };
        let (hour, minute, keep) =
            (i64::from(plan.schedule.hour), i64::from(plan.schedule.minute), i64::from(plan.keep));
        let passphrase = plan.passphrase.as_ref().map(Secret::expose);
        let since = plan.since.unix_seconds();
        sqlx::query!(
            "INSERT INTO configuration_backup
                 (id, enabled, frequency, weekday, hour, minute, target_kind, share_id, drive, folder, keep,
                  passphrase, account_id, since)
             VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET
                 enabled = excluded.enabled, frequency = excluded.frequency, weekday = excluded.weekday,
                 hour = excluded.hour, minute = excluded.minute, target_kind = excluded.target_kind,
                 share_id = excluded.share_id, drive = excluded.drive, folder = excluded.folder,
                 keep = excluded.keep, passphrase = excluded.passphrase, account_id = excluded.account_id,
                 since = excluded.since",
            plan.enabled,
            frequency,
            weekday,
            hour,
            minute,
            kind,
            share_id,
            drive,
            folder,
            keep,
            passphrase,
            plan.account_id,
            since,
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn begin(&self, at: Timestamp, scheduled: bool) -> Result<(), PortError> {
        let (at, running) = (at.unix_seconds(), if scheduled { "schedule" } else { "manual" });
        sqlx::query!("UPDATE configuration_backup SET since = ?, running = ? WHERE id = 1", at, running)
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn under_way(&self) -> Result<Option<bool>, PortError> {
        let running = sqlx::query_scalar!("SELECT running FROM configuration_backup WHERE id = 1")
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(running.flatten().map(|running| running == "schedule"))
    }

    async fn due_again(&self, noted: Timestamp, since: Timestamp) -> Result<bool, PortError> {
        let (noted, since) = (noted.unix_seconds(), since.unix_seconds());
        let done = sqlx::query!(
            "UPDATE configuration_backup SET since = ? WHERE id = 1 AND since = ?",
            since,
            noted
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(done.rows_affected() == 1)
    }

    async fn record(&self, run: &LastRun) -> Result<(), PortError> {
        let at = run.at.unix_seconds();
        sqlx::query!(
            "UPDATE configuration_backup
             SET last_at = ?, last_ok = ?, last_file = ?, last_error = ?, running = NULL WHERE id = 1",
            at,
            run.succeeded,
            run.file,
            run.error,
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn written(&self, target: &Target) -> Result<Vec<WrittenBackup>, PortError> {
        let (kind, share_id, drive, folder) = columns(target);
        let rows = sqlx::query!(
            r#"SELECT id AS "id!", name, bytes FROM configuration_backup_files
               WHERE target_kind = ? AND share_id IS ? AND drive IS ? AND folder = ? ORDER BY id"#,
            kind,
            share_id,
            drive,
            folder,
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                let bytes = u64::try_from(row.bytes).map_err(|_| stored("size"))?;
                Ok(WrittenBackup { id: row.id, name: row.name, bytes })
            })
            .collect()
    }

    async fn add_written(&self, target: &Target, file: &FolderFile) -> Result<(), PortError> {
        let (kind, share_id, drive, folder) = columns(target);
        let bytes = i64::try_from(file.bytes).map_err(|_| stored("size"))?;
        sqlx::query!(
            "INSERT INTO configuration_backup_files (target_kind, share_id, drive, folder, name, bytes)
             VALUES (?, ?, ?, ?, ?, ?)",
            kind,
            share_id,
            drive,
            folder,
            file.name,
            bytes,
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn forget_written(&self, id: i64) -> Result<(), PortError> {
        sqlx::query!("DELETE FROM configuration_backup_files WHERE id = ?", id)
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

/// [`Operators`] on `accounts`: an administrator is an account with the
/// role `admin` that is not disabled.
#[derive(Debug, Clone)]
pub struct SqliteOperators {
    db: Database,
}

impl SqliteOperators {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Operators for SqliteOperators {
    async fn name(&self, account_id: i64) -> Result<Option<String>, PortError> {
        sqlx::query_scalar!("SELECT name FROM accounts WHERE id = ?", account_id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(db_error)
    }

    async fn administrator(&self, account_id: i64) -> Result<Option<String>, PortError> {
        sqlx::query_scalar!(
            "SELECT name FROM accounts WHERE id = ? AND role = 'admin' AND disabled = 0",
            account_id
        )
        .fetch_optional(self.db.pool())
        .await
        .map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_kernel::Secret;

    use super::*;
    use crate::sqlite::tests::temporary_database;

    #[tokio::test]
    async fn the_plan_is_kept_with_its_last_run() {
        let (_dir, db) = temporary_database().await;
        let plans = SqliteConfigurationPlans::new(db.clone());
        assert!(!plans.get().await.unwrap().enabled, "off until set");
        sqlx::query("INSERT INTO accounts (name, role, password_hash, created_at, updated_at) VALUES ('alice', 'admin', 'x', 0, 0)")
            .execute(db.pool())
            .await
            .unwrap();
        let plan = Plan {
            enabled: true,
            schedule: Schedule { frequency: Frequency::Weekly { weekday: 6 }, hour: 4, minute: 30 },
            target: Some(Target::Drive { drive: "1A2B-3C4D".into(), folder: "backups/nas".into() }),
            keep: 9,
            account_id: Some(1),
            passphrase: Some(Secret::new("correct horse battery")),
            since: Timestamp::from_unix_seconds(1_800_000_000),
            last: None,
        };
        plans.save(&plan).await.unwrap();
        assert_eq!(plans.under_way().await.unwrap(), None);
        for scheduled in [false, true] {
            plans.begin(Timestamp::from_unix_seconds(1_800_000_050), scheduled).await.unwrap();
            assert_eq!(plans.under_way().await.unwrap(), Some(scheduled));
        }
        assert_eq!(plans.get().await.unwrap().since.unix_seconds(), 1_800_000_050);
        assert!(!plans.due_again(plan.since, plan.since).await.unwrap(), "noted anew meanwhile");
        assert!(plans.due_again(Timestamp::from_unix_seconds(1_800_000_050), plan.since).await.unwrap());
        assert_eq!(plans.get().await.unwrap().since, plan.since);
        plans
            .record(&LastRun {
                at: Timestamp::from_unix_seconds(1_800_000_100),
                succeeded: false,
                file: None,
                error: Some("No space left on device".into()),
            })
            .await
            .unwrap();
        assert_eq!(plans.under_way().await.unwrap(), None, "recorded: it ended");
        plans.save(&Plan { keep: 3, ..plan.clone() }).await.unwrap();

        let kept = plans.get().await.unwrap();
        assert_eq!((kept.enabled, kept.schedule, kept.keep), (true, plan.schedule, 3));
        assert_eq!(kept.target, plan.target);
        assert_eq!(kept.passphrase.unwrap().expose(), "correct horse battery");
        assert_eq!(kept.last.unwrap().error.as_deref(), Some("No space left on device"), "kept by a save");

        let operators = SqliteOperators::new(db.clone());
        assert_eq!(operators.administrator(1).await.unwrap().as_deref(), Some("alice"));
        sqlx::query("UPDATE accounts SET disabled = 1").execute(db.pool()).await.unwrap();
        assert_eq!(operators.administrator(1).await.unwrap(), None);
        assert_eq!(operators.name(1).await.unwrap().as_deref(), Some("alice"));
        assert_eq!(operators.name(7).await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_backups_written_are_kept_by_folder_in_the_order_written() {
        let (_dir, db) = temporary_database().await;
        let plans = SqliteConfigurationPlans::new(db.clone());
        sqlx::query(
            "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at) VALUES ('backup', 'tank', 1, 0, 0, 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let share = Target::Share { share_id: 1, folder: "zendiloOS".into() };
        let drive = Target::Drive { drive: "1A2B-3C4D".into(), folder: "zendiloOS".into() };
        let file = |name: &str, bytes| FolderFile { name: name.into(), bytes };
        plans.add_written(&share, &file("b", 2)).await.unwrap();
        plans.add_written(&drive, &file("x", 9)).await.unwrap();
        plans.add_written(&share, &file("a", 1)).await.unwrap();
        plans
            .add_written(&Target::Share { share_id: 1, folder: "other".into() }, &file("c", 3))
            .await
            .unwrap();

        let written = plans.written(&share).await.unwrap();
        assert_eq!(
            written.iter().map(|w| (w.name.as_str(), w.bytes)).collect::<Vec<_>>(),
            [("b", 2), ("a", 1)]
        );
        assert_eq!(plans.written(&drive).await.unwrap().len(), 1);
        plans.forget_written(written[0].id).await.unwrap();
        assert_eq!(plans.written(&share).await.unwrap()[0].name, "a");

        // A share that goes takes its records with it.
        sqlx::query("DELETE FROM shares").execute(db.pool()).await.unwrap();
        assert!(plans.written(&share).await.unwrap().is_empty());
        assert_eq!(plans.written(&drive).await.unwrap().len(), 1);
    }
}
