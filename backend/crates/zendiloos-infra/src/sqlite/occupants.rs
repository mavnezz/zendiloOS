use std::sync::Arc;

use async_trait::async_trait;
use zendiloos_kernel::{PortError, RequestContext};
use zendiloos_storage::application::ports::{KnownPools, VolumeOccupants};
use zendiloos_storage::domain::{KnownPool, Occupant, VolumeNumber};

use super::Database;

/// Where the host itself says volumes and Docker's data are.
#[derive(Debug, Clone, Default)]
pub struct HostVolumes {
    /// The pools there are mount units for, with their volume numbers.
    pub pools: Vec<(String, VolumeNumber)>,
    pub docker: Option<DockerData>,
}

/// The volume Docker's data is on, and its pool; none where no mount unit
/// names it.
#[derive(Debug, Clone)]
pub struct DockerData {
    pub volume: VolumeNumber,
    pub pool: Option<String>,
}

impl HostVolumes {
    fn docker_on(&self, pool: &str, volume: VolumeNumber) -> bool {
        self.docker
            .as_ref()
            .is_some_and(|data| data.pool.as_ref().map_or(data.volume == volume, |named| named == pool))
    }
}

/// The host's side of [`Occupants`]: the system agent's.
#[async_trait]
pub trait VolumePlaces: Send + Sync {
    async fn volumes(&self, context: &RequestContext) -> Result<HostVolumes, PortError>;
}

/// Storage's [`VolumeOccupants`]: the shares and installed apps made on a
/// volume, the personal folders' place, a location of the virtual
/// machines' storage, the sandboxes' storage, and Docker's data as the host
/// has it.
pub struct Occupants {
    db: Database,
    host: Arc<dyn VolumePlaces>,
}

impl Occupants {
    pub fn new(db: Database, host: Arc<dyn VolumePlaces>) -> Self {
        Self { db, host }
    }
}

/// What is on a volume or pool, in the order it is named.
fn occupants(
    shares: Vec<String>,
    apps: Vec<String>,
    homes: bool,
    vms: bool,
    sandboxes: bool,
    docker: bool,
) -> Vec<Occupant> {
    let places = [
        (homes, Occupant::Homes),
        (vms, Occupant::VirtualMachines),
        (sandboxes, Occupant::Sandboxes),
        (docker, Occupant::Docker),
    ];
    shares
        .into_iter()
        .map(Occupant::Share)
        .chain(apps.into_iter().map(Occupant::App))
        .chain(places.into_iter().filter(|(there, _)| *there).map(|(_, occupant)| occupant))
        .collect()
}

fn db_error(error: sqlx::Error) -> PortError {
    PortError::new("what lives on a volume", error)
}

#[async_trait]
impl VolumeOccupants for Occupants {
    async fn on_volume(
        &self,
        volume: VolumeNumber,
        context: &RequestContext,
    ) -> Result<Vec<Occupant>, PortError> {
        let number = i64::from(volume.get());
        let pool = self.db.pool();
        let shares = sqlx::query_scalar!("SELECT name FROM shares WHERE volume = ? ORDER BY name", number)
            .fetch_all(pool)
            .await
            .map_err(db_error)?;
        let apps = sqlx::query_scalar!("SELECT id FROM installed_apps WHERE volume = ? ORDER BY id", number)
            .fetch_all(pool)
            .await
            .map_err(db_error)?;
        let homes = sqlx::query_scalar!("SELECT volume FROM homes_location WHERE id = 1")
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let vms = sqlx::query_scalar!("SELECT pool FROM vm_locations WHERE volume = ?", number)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let sandboxes = sqlx::query_scalar!("SELECT pool FROM sandbox_settings WHERE volume = ?", number)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let docker = self.host.volumes(context).await?.docker.is_some_and(|data| data.volume == volume);
        Ok(occupants(shares, apps, homes == Some(number), vms.is_some(), sandboxes.is_some(), docker))
    }

    async fn of_pool(
        &self,
        name: &str,
        volume: VolumeNumber,
        context: &RequestContext,
    ) -> Result<Vec<Occupant>, PortError> {
        let pool = self.db.pool();
        let shares = sqlx::query_scalar!("SELECT name FROM shares WHERE pool = ? ORDER BY name", name)
            .fetch_all(pool)
            .await
            .map_err(db_error)?;
        let apps = sqlx::query_scalar!("SELECT id FROM installed_apps WHERE pool = ? ORDER BY id", name)
            .fetch_all(pool)
            .await
            .map_err(db_error)?;
        let homes = sqlx::query_scalar!("SELECT pool FROM homes_location WHERE id = 1")
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let vms = sqlx::query_scalar!("SELECT pool FROM vm_locations WHERE pool = ?", name)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let sandboxes = sqlx::query_scalar!("SELECT pool FROM sandbox_settings WHERE pool = ?", name)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
        let docker = self.host.volumes(context).await?.docker_on(name, volume);
        let homes = homes.is_some_and(|pool| pool == name);
        Ok(occupants(shares, apps, homes, vms.is_some(), sandboxes.is_some(), docker))
    }
}

/// Storage's [`KnownPools`]: every pool a share, an installed app, the
/// personal folders, a location of the virtual machines' storage or a VM's
/// disk is on, with its volume number (the first, should rows disagree),
/// the shares on it that are not being deleted, and its GUID where kept
/// (`pool_guids`); then the pools only the host's mount units name, such as
/// one with nothing but Docker's data on it, so that it can be imported
/// again or forgotten too.
#[async_trait]
impl KnownPools for Occupants {
    async fn known(&self) -> Result<Vec<KnownPool>, PortError> {
        let db = self.db.pool();
        let places = sqlx::query!(
            r#"SELECT pool AS "pool!: String", volume AS "volume!: i64" FROM shares
               UNION SELECT pool, volume FROM installed_apps
               UNION SELECT pool, volume FROM homes_location
               UNION SELECT pool, volume FROM vm_locations
               UNION SELECT pool, volume FROM vm_disks
               UNION SELECT pool, volume FROM sandbox_settings
               ORDER BY 1, 2"#
        )
        .fetch_all(db)
        .await
        .map_err(db_error)?;
        let shares = sqlx::query!("SELECT name, pool FROM shares WHERE deleting = 0 ORDER BY name")
            .fetch_all(db)
            .await
            .map_err(db_error)?;
        let guids =
            sqlx::query!("SELECT pool, guid FROM pool_guids").fetch_all(db).await.map_err(db_error)?;
        let guid_of = |name: &str| -> Option<u64> {
            guids.iter().find(|row| row.pool == name).and_then(|row| row.guid.parse().ok())
        };
        let mut known: Vec<KnownPool> = Vec::new();
        for place in places {
            let number = u16::try_from(place.volume).ok().and_then(VolumeNumber::new);
            let Some(volume) = number else { continue };
            match known.iter().find(|pool| pool.name == place.pool) {
                Some(pool) if pool.volume != volume => {
                    tracing::warn!(
                        pool = place.pool,
                        "storage: the configuration names the pool as two volumes"
                    );
                }
                Some(_) => {}
                None => {
                    let guid = guid_of(&place.pool);
                    known.push(KnownPool {
                        name: place.pool,
                        volume,
                        shares: Vec::new(),
                        guid,
                        docker: false,
                    });
                }
            }
        }
        match self.host.volumes(&RequestContext::default()).await {
            Ok(host) => {
                for (name, volume) in &host.pools {
                    if !known.iter().any(|pool| &pool.name == name) {
                        let guid = guid_of(name);
                        known.push(KnownPool {
                            name: name.clone(),
                            volume: *volume,
                            shares: Vec::new(),
                            guid,
                            docker: false,
                        });
                    }
                }
                for pool in &mut known {
                    pool.docker = host.docker_on(&pool.name, pool.volume);
                }
                known.sort_by(|a, b| a.name.cmp(&b.name));
            }
            Err(error) => {
                tracing::warn!(%error, "storage: the pools the host has mounts for are not known now");
            }
        }
        for share in shares {
            if let Some(pool) = known.iter_mut().find(|pool| pool.name == share.pool) {
                pool.shares.push(share.name);
            }
        }
        Ok(known)
    }

    async fn remember_guid(&self, name: &str, guid: u64) -> Result<(), PortError> {
        let guid = guid.to_string();
        sqlx::query!(
            "INSERT INTO pool_guids (pool, guid) VALUES (?, ?) ON CONFLICT (pool) DO UPDATE SET guid = excluded.guid",
            name,
            guid
        )
        .execute(self.db.pool())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn forget_guid(&self, name: &str) -> Result<(), PortError> {
        sqlx::query!("DELETE FROM pool_guids WHERE pool = ?", name)
            .execute(self.db.pool())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::tests::temporary_database;

    /// Mount units and Docker's data, as `(pool, volume)`.
    #[derive(Default)]
    struct Host {
        units: Vec<(&'static str, u16)>,
        docker: Option<(Option<&'static str>, u16)>,
    }

    #[async_trait]
    impl VolumePlaces for Host {
        async fn volumes(&self, _: &RequestContext) -> Result<HostVolumes, PortError> {
            Ok(HostVolumes {
                pools: self.units.iter().map(|&(pool, volume)| (pool.to_owned(), number(volume))).collect(),
                docker: self.docker.map(|(pool, volume)| DockerData {
                    volume: number(volume),
                    pool: pool.map(str::to_owned),
                }),
            })
        }
    }

    fn number(volume: u16) -> VolumeNumber {
        VolumeNumber::new(volume).unwrap()
    }

    #[tokio::test]
    async fn finds_shares_apps_homes_and_dockers_data_by_volume() {
        let (_dir, db) = temporary_database().await;
        let pool = db.pool();
        for (name, volume) in [("photos", 1), ("media", 1), ("backup", 2)] {
            sqlx::query(
                "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at)
                 VALUES (?, 'tank', ?, 0, 0, 0)",
            )
            .bind(name)
            .bind(volume)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO installed_apps (id, source_id, manifest, compose, icon, digest, pool, volume, shares,
                 ports, settings, state, installed_at, updated_at)
             VALUES ('immich', 1, '{}', '', '', '', 'tank', 1, '{}', '{}', '{}', 'installed', 0, 0)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO homes_location (id, pool, volume) VALUES (1, 'tank', 1)")
            .execute(pool)
            .await
            .unwrap();
        // The VMs' storage on both pools: each is refused on its own.
        for (vms_pool, volume, position) in [("tank", 1, 1), ("cold", 2, 2)] {
            sqlx::query("INSERT INTO vm_locations (pool, volume, position) VALUES (?, ?, ?)")
                .bind(vms_pool)
                .bind(volume)
                .bind(position)
                .execute(pool)
                .await
                .unwrap();
        }
        // The sandboxes' storage on the first.
        sqlx::query("INSERT INTO sandbox_settings (id, pool, volume) VALUES (1, 'tank', 1)")
            .execute(pool)
            .await
            .unwrap();
        let occupants =
            Occupants::new(db.clone(), Arc::new(Host { docker: Some((None, 1)), ..Host::default() }));
        let context = RequestContext::default();

        let first = occupants.on_volume(VolumeNumber::new(1).unwrap(), &context).await.unwrap();
        assert_eq!(
            first,
            [
                Occupant::Share("media".into()),
                Occupant::Share("photos".into()),
                Occupant::App("immich".into()),
                Occupant::Homes,
                Occupant::VirtualMachines,
                Occupant::Sandboxes,
                Occupant::Docker,
            ]
        );
        let second = occupants.on_volume(VolumeNumber::new(2).unwrap(), &context).await.unwrap();
        assert_eq!(second, [Occupant::Share("backup".into()), Occupant::VirtualMachines]);
        let elsewhere = Occupants::new(db.clone(), Arc::new(Host::default()));
        let third = elsewhere.on_volume(VolumeNumber::new(3).unwrap(), &context).await.unwrap();
        assert!(third.is_empty());

        // The pools named, with the shares on each that are not being deleted.
        sqlx::query("UPDATE shares SET deleting = 1 WHERE name = 'media'").execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at)
             VALUES ('odd', 'cold', 7, 0, 0, 0)",
        )
        .execute(pool)
        .await
        .unwrap();
        let known = elsewhere.known().await.unwrap();
        let named: Vec<(&str, u16, Vec<&str>)> = known
            .iter()
            .map(|pool| {
                (pool.name.as_str(), pool.volume.get(), pool.shares.iter().map(String::as_str).collect())
            })
            .collect();
        assert_eq!(named, [("cold", 2, vec!["odd"]), ("tank", 1, vec!["backup", "photos"])]);
        assert!(known.iter().all(|pool| pool.guid.is_none()), "none kept yet");

        // A GUID kept, changed, and forgotten with its pool; the whole range
        // of 64 bits.
        elsewhere.remember_guid("tank", 1).await.unwrap();
        elsewhere.remember_guid("tank", u64::MAX).await.unwrap();
        elsewhere.remember_guid("gone", 7).await.unwrap();
        let guids: Vec<(String, Option<u64>)> =
            elsewhere.known().await.unwrap().into_iter().map(|pool| (pool.name, pool.guid)).collect();
        assert_eq!(guids, [("cold".to_owned(), None), ("tank".to_owned(), Some(u64::MAX))]);
        elsewhere.forget_guid("tank").await.unwrap();
        assert!(elsewhere.known().await.unwrap().iter().all(|pool| pool.guid.is_none()));
    }

    /// By its name: another pool became the volume a pool gone was, and has
    /// what is on it now. A pool only the host's units name is known too.
    #[tokio::test]
    async fn a_pool_gone_is_known_by_its_name_whatever_its_volume_is_now() {
        let (_dir, db) = temporary_database().await;
        for (name, pool) in [("photos", "gone"), ("media", "data")] {
            sqlx::query(
                "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at)
                 VALUES (?, ?, 1, 0, 0, 0)",
            )
            .bind(name)
            .bind(pool)
            .execute(db.pool())
            .await
            .unwrap();
        }
        let context = RequestContext::default();
        let host = Host { units: vec![("data", 1), ("apps", 4)], docker: Some((Some("apps"), 4)) };
        let occupants = Occupants::new(db.clone(), Arc::new(host));
        let of =
            async |pool: &str, volume: u16| occupants.of_pool(pool, number(volume), &context).await.unwrap();
        assert_eq!(of("gone", 1).await, [Occupant::Share("photos".into())]);
        assert_eq!(of("data", 1).await, [Occupant::Share("media".into())]);
        assert_eq!(of("apps", 4).await, [Occupant::Docker]);

        occupants.remember_guid("apps", 7).await.unwrap();
        let known: Vec<(String, u16, Option<u64>, bool)> = occupants
            .known()
            .await
            .unwrap()
            .into_iter()
            .map(|pool| (pool.name, pool.volume.get(), pool.guid, pool.docker))
            .collect();
        assert_eq!(
            known,
            [
                ("apps".to_owned(), 4, Some(7), true),
                ("data".to_owned(), 1, None, false),
                ("gone".to_owned(), 1, None, false),
            ]
        );
    }
}
