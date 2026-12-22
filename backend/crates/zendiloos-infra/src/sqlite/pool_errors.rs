use std::collections::BTreeMap;

use async_trait::async_trait;
use zendiloos_kernel::{PortError, Timestamp};
use zendiloos_storage::application::ports::PoolErrorsTold;
use zendiloos_storage::domain::ErrorsTold;

use super::Database;

/// [`PoolErrorsTold`] on the `pool_errors_told` table.
#[derive(Debug, Clone)]
pub struct SqlitePoolErrorsTold {
    db: Database,
}

impl SqlitePoolErrorsTold {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

fn told_error(error: sqlx::Error) -> PortError {
    PortError::new("the pools' errors told", error)
}

#[async_trait]
impl PoolErrorsTold for SqlitePoolErrorsTold {
    async fn told(&self) -> Result<BTreeMap<String, ErrorsTold>, PortError> {
        let rows = sqlx::query!("SELECT guid, data_errors, scan_started_at FROM pool_errors_told")
            .fetch_all(self.db.pool())
            .await
            .map_err(told_error)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let told = ErrorsTold {
                    data_errors: u64::try_from(row.data_errors).unwrap_or(0),
                    scan_started_at: row.scan_started_at.map(Timestamp::from_unix_seconds),
                };
                (row.guid, told)
            })
            .collect())
    }

    async fn tell(&self, guid: &str, told: ErrorsTold) -> Result<(), PortError> {
        let data_errors = i64::try_from(told.data_errors).unwrap_or(i64::MAX);
        let scan_started_at = told.scan_started_at.map(Timestamp::unix_seconds);
        sqlx::query!(
            "INSERT INTO pool_errors_told (guid, data_errors, scan_started_at) VALUES (?, ?, ?)
             ON CONFLICT (guid) DO UPDATE SET data_errors = excluded.data_errors,
                 scan_started_at = excluded.scan_started_at",
            guid,
            data_errors,
            scan_started_at
        )
        .execute(self.db.pool())
        .await
        .map_err(told_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::tests::temporary_database;

    #[tokio::test]
    async fn what_was_told_of_a_pool_is_kept_by_its_guid() {
        let (_dir, db) = temporary_database().await;
        let store = SqlitePoolErrorsTold::new(db.clone());
        assert!(store.told().await.unwrap().is_empty());
        let scan = Some(Timestamp::from_unix_seconds(1_766_000_000));

        store
            .tell("18446744073709551615", ErrorsTold { data_errors: 3, scan_started_at: None })
            .await
            .unwrap();
        store.tell("7", ErrorsTold { data_errors: 0, scan_started_at: scan }).await.unwrap();
        store
            .tell("18446744073709551615", ErrorsTold { data_errors: 1, scan_started_at: scan })
            .await
            .unwrap();

        let told: Vec<_> = store.told().await.unwrap().into_iter().collect();
        assert_eq!(
            told,
            [
                ("18446744073709551615".to_owned(), ErrorsTold { data_errors: 1, scan_started_at: scan }),
                ("7".to_owned(), ErrorsTold { data_errors: 0, scan_started_at: scan }),
            ]
        );
        db.close().await;
    }
}
