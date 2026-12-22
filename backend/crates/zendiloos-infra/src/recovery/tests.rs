use std::sync::Arc;

use zendiloos_agent_proto::{AgentTransport, PoolName, Request, ShareName as ProtoShare, VolumeNumber};
use zendiloos_kernel::{Actor, AuditEntry, Outcome, RequestContext};
use zendiloos_recovery::application::{BackupFolders, Restart, RestoreError, Restorer, Snapshots};
use zendiloos_recovery::domain::{Passphrase, Target};
use zendiloos_sim::SimulatedAgent;

use super::*;
use crate::SystemClock;
use crate::agent::AgentFiles;
use crate::sqlite::tests::temporary_database;

fn passphrase() -> Passphrase {
    Passphrase::new("correct horse battery").unwrap()
}

fn audit() -> AuditEntry {
    AuditEntry::new(
        Timestamp::from_unix_seconds(1_800_000_000),
        "configuration.restore",
        Outcome::Success,
        &RequestContext::default(),
    )
    .by(&Actor { account_id: 9, name: "alice".into() })
}

#[tokio::test]
async fn a_backup_is_restored_on_another_installation_with_its_database_staged() {
    let (_dir, db) = temporary_database().await;
    let state = tempfile::tempdir().unwrap();
    let agent: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots = ConfigurationSnapshots::new(
        db.clone(),
        agent.clone(),
        state.path().to_owned(),
        "0.1.0",
        Arc::new(SystemClock),
    );

    let archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();

    assert!(archive.name.starts_with("zendiloos-config-zendiloos-"), "{}", archive.name);
    assert_eq!(archive.manifest.schema, Database::supported_schema());
    assert!(fs::read_dir(state.path().join("configuration")).unwrap().next().is_none(), "no copy left");

    let fresh = tempfile::tempdir().unwrap();
    let restorer = ConfigurationRestorer::new(agent, fresh.path().to_owned());
    let wrong = restorer
        .restore(
            archive.bytes.clone(),
            &Passphrase::new("another passphrase").unwrap(),
            audit(),
            &RequestContext::default(),
        )
        .await;
    assert!(matches!(wrong, Err(RestoreError::WrongPassphrase)), "{wrong:?}");

    let restored =
        restorer.restore(archive.bytes, &passphrase(), audit(), &RequestContext::default()).await.unwrap();

    assert_eq!(restored.manifest.host_name, "zendiloos");
    assert_eq!(restored.https_port, None, "the web server's settings never set");
    assert!(restored.warnings.is_empty(), "{:?}", restored.warnings);
    let staged = fresh.path().join("restore/zendiloos.db");
    let leftovers: Vec<_> = fs::read_dir(fresh.path().join("restore")).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "only the staged database");

    // The next start puts it in place, the database before kept aside.
    let live = fresh.path().join("zendiloos.db");
    fs::write(&live, b"before").unwrap();
    fs::write(fresh.path().join("zendiloos.db-wal"), b"wal").unwrap();
    let before = stage_restored_database(fresh.path(), &live, &fresh.path().join("backup")).unwrap().unwrap();
    assert!(!staged.exists());
    assert_eq!(fs::read(&before).unwrap(), b"before");
    assert_eq!(fs::read(format!("{}-wal", before.display())).unwrap(), b"wal");
    assert!(!fresh.path().join("zendiloos.db-wal").exists());
    assert!(restore_to_follow_up(fresh.path()), "the start follows the restore up");
    assert_eq!(stage_restored_database(fresh.path(), &live, &fresh.path().join("backup")).unwrap(), None);
    restore_followed_up(fresh.path()).unwrap();
    assert!(!restore_to_follow_up(fresh.path()));
    restore_followed_up(fresh.path()).unwrap();
    let (restored_db, report) = Database::open(&live, &fresh.path().join("backup")).await.unwrap();
    assert!(report.applied.is_empty());
    let actions: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT action, actor, target FROM audit_log")
            .fetch_all(restored_db.pool())
            .await
            .unwrap();
    assert_eq!(
        actions,
        [("configuration.restore".to_owned(), Some("alice".to_owned()), Some("zendiloos".to_owned()))],
        "written into the restored database"
    );
}

/// A restore cut off leaves the backup's database, in the clear, beside
/// what a finished one staged: the next start removes it, and that only.
#[test]
fn what_a_restore_cut_off_left_goes_at_the_next_start() {
    let state = tempfile::tempdir().unwrap();
    forget_cut_off_restores(state.path());
    let restore = state.path().join("restore");
    fs::create_dir(&restore).unwrap();
    for name in ["incoming-12-34.db", "incoming-12-34.db-wal", "zendiloos.db", "follow-up"] {
        fs::write(restore.join(name), b"secret").unwrap();
    }

    forget_cut_off_restores(state.path());

    let mut left: Vec<_> = fs::read_dir(&restore)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["follow-up", "zendiloos.db"]);
}

/// The sandboxes' connection log is no configuration: the backup leaves
/// its rows out (the keys stay), and the restored database takes new ones.
#[tokio::test]
async fn the_connection_log_is_left_out_of_a_backup_and_a_restore_starts_it_empty() {
    use zendiloos_sandboxes::application::ConnectionLog;
    use zendiloos_sandboxes::domain::{LogEntry, LogQuery};

    let (_dir, db) = temporary_database().await;
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO sandbox_connections (at_ms, sandbox, cid, service, destination, outcome)
         SELECT i, '0a1b2c3d4e5f', 1000, 'tcp', '140.82.121.4:443', 'ok' FROM n",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sandbox_keys (name, kind, secret, created_at, replaced_at)
         VALUES ('team', 'anthropic_api_key', 'sk-ant-kept', 1, 1)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let agent: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots = ConfigurationSnapshots::new(
        db.clone(),
        agent.clone(),
        state.path().to_owned(),
        "0.1.0",
        Arc::new(SystemClock),
    );
    let archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sandbox_connections").fetch_one(db.pool()).await.unwrap();
    assert_eq!(rows, 5000, "the live log is left as it is");

    let fresh = tempfile::tempdir().unwrap();
    ConfigurationRestorer::new(agent, fresh.path().to_owned())
        .restore(archive.bytes, &passphrase(), audit(), &RequestContext::default())
        .await
        .unwrap();
    let live = fresh.path().join("zendiloos.db");
    stage_restored_database(fresh.path(), &live, &fresh.path().join("backup")).unwrap();
    let (restored, _) = Database::open(&live, &fresh.path().join("backup")).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_connections")
        .fetch_one(restored.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let secret: String = sqlx::query_scalar("SELECT secret FROM sandbox_keys WHERE name = 'team'")
        .fetch_one(restored.pool())
        .await
        .unwrap();
    assert_eq!(secret, "sk-ant-kept", "the keys are configuration");
    let log = crate::sqlite::SqliteSandboxConnections::new(restored);
    log.append(&[LogEntry::lagged(1, 2)]).await.unwrap();
    let kept = log.list(&LogQuery { sandbox: None, refused: false, before: None, limit: 10 }).await.unwrap();
    assert_eq!((kept.len(), kept[0].id), (1, 1));
}

#[tokio::test]
async fn a_database_newer_than_this_release_is_refused_and_nothing_is_staged() {
    let (_dir, db) = temporary_database().await;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, installed_on, success, checksum, execution_time)
         VALUES (9999, 'from the future', CURRENT_TIMESTAMP, 1, x'00', 0)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let agent: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots = ConfigurationSnapshots::new(
        db,
        agent.clone(),
        state.path().to_owned(),
        "9.0.0",
        Arc::new(SystemClock),
    );
    let archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();
    assert_eq!(archive.manifest.schema, 9999);

    let fresh = tempfile::tempdir().unwrap();
    let refused = ConfigurationRestorer::new(agent, fresh.path().to_owned())
        .restore(archive.bytes, &passphrase(), audit(), &RequestContext::default())
        .await;

    assert!(matches!(refused, Err(RestoreError::TooNew { found: 9999, .. })), "{refused:?}");
    assert!(fs::read_dir(fresh.path().join("restore")).unwrap().next().is_none());
}

/// The agent refuses the accounts (a UID is another's here): refused in
/// its words, nothing staged.
#[tokio::test]
async fn a_restore_the_host_refuses_stages_nothing() {
    use zendiloos_agent_proto::{ErrorCode, RequestId, Response, TransportError};

    struct Refusing(SimulatedAgent);

    #[async_trait::async_trait]
    impl AgentTransport for Refusing {
        async fn call(&self, request: Request, id: Option<RequestId>) -> Result<Response, TransportError> {
            match request {
                Request::RestoreAccounts { .. } => Ok(Response::Error {
                    code: ErrorCode::Forbidden,
                    message: "refused: UID 2001 of anna is eve's here".into(),
                }),
                other => self.0.call(other, id).await,
            }
        }
    }

    let (_dir, db) = temporary_database().await;
    let state = tempfile::tempdir().unwrap();
    let source: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots =
        ConfigurationSnapshots::new(db, source, state.path().to_owned(), "0.1.0", Arc::new(SystemClock));
    let mut archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();
    // An archive with an account in it, as a machine with people has.
    let opened = archive::read(&archive.bytes, "correct horse battery", &state.path().join("x.db")).unwrap();
    let accounts = br#"{"users":[{"name":"anna","uid":2001}],"groups":[]}"#;
    let manifest = opened.manifest.clone();
    let contents = archive::Contents {
        manifest: &manifest,
        settings: &opened.settings,
        accounts,
        database: &state.path().join("x.db"),
        files: &opened.files,
    };
    archive.bytes = archive::write(&contents, "correct horse battery").unwrap();

    let fresh = tempfile::tempdir().unwrap();
    let refused =
        ConfigurationRestorer::new(Arc::new(Refusing(SimulatedAgent::new())), fresh.path().to_owned())
            .restore(archive.bytes, &passphrase(), audit(), &RequestContext::default())
            .await;

    assert!(matches!(&refused, Err(RestoreError::Refused(why)) if why.contains("eve's")), "{refused:?}");
    assert!(fs::read_dir(fresh.path().join("restore")).unwrap().next().is_none());
}

/// The agent keeps the host id while pools are imported: said as a
/// warning of its own, the other files put back all the same.
#[tokio::test]
async fn a_host_id_the_agent_keeps_is_told_and_the_other_files_come_back() {
    use std::sync::Mutex;

    use zendiloos_agent_proto::{ErrorCode, RequestId, Response, TransportError};

    #[derive(Default)]
    struct KeepingHostId {
        agent: SimulatedAgent,
        restored: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl AgentTransport for KeepingHostId {
        async fn call(&self, request: Request, id: Option<RequestId>) -> Result<Response, TransportError> {
            match request {
                Request::RestoreConfiguration { files } => {
                    self.restored
                        .lock()
                        .unwrap()
                        .push(files.iter().map(|file| file.path.as_path()).collect());
                    if files.iter().any(|file| file.path == ConfigurationPath::HostId) {
                        return Ok(Response::Error {
                            code: ErrorCode::Forbidden,
                            message: "refused: /etc/hostid: kept as it is, as pools are imported here (data)"
                                .into(),
                        });
                    }
                    Ok(Response::Done)
                }
                other => self.agent.call(other, id).await,
            }
        }
    }

    let (_dir, db) = temporary_database().await;
    let state = tempfile::tempdir().unwrap();
    let source: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots =
        ConfigurationSnapshots::new(db, source, state.path().to_owned(), "0.1.0", Arc::new(SystemClock));
    let archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();

    let agent = Arc::new(KeepingHostId::default());
    let fresh = tempfile::tempdir().unwrap();
    let restored = ConfigurationRestorer::new(agent.clone(), fresh.path().to_owned())
        .restore(archive.bytes, &passphrase(), audit(), &RequestContext::default())
        .await
        .unwrap();

    let requests = agent.restored.lock().unwrap().clone();
    assert_eq!(
        requests[requests.len() - 2..],
        [vec!["/var/lib/samba/private/passdb.tdb".to_owned()], vec!["/etc/hostid".to_owned()]],
        "each alone, last: {requests:?}"
    );
    assert!(requests[0].iter().any(|path| path == "/etc/zendiloos/tls/zendiloos.key"), "{requests:?}");
    assert_eq!(restored.warnings.len(), 1, "{:?}", restored.warnings);
    assert!(
        restored.warnings[0].starts_with("not put back: /etc/hostid (")
            && restored.warnings[0].contains("data"),
        "{:?}",
        restored.warnings
    );
}

/// What the agent left out (an account of a name a package takes, Samba's
/// password of someone who is not one of the people) is told, and the rest
/// restored.
#[tokio::test]
async fn what_the_agent_leaves_out_is_told() {
    use zendiloos_agent_proto::{RequestId, Response, TransportError};

    struct LeavingOut(SimulatedAgent);

    #[async_trait::async_trait]
    impl AgentTransport for LeavingOut {
        async fn call(&self, request: Request, id: Option<RequestId>) -> Result<Response, TransportError> {
            match request {
                Request::RestoreAccounts { .. } => {
                    Ok(Response::RestoredWithout { left_out: vec!["group docker: not restored".into()] })
                }
                Request::RestoreConfiguration { files }
                    if files.iter().any(|file| file.path == ConfigurationPath::SambaPasswords) =>
                {
                    Ok(Response::RestoredWithout {
                        left_out: vec!["Samba's password of \"root\": taken out".into()],
                    })
                }
                other => self.0.call(other, id).await,
            }
        }
    }

    let (_dir, db) = temporary_database().await;
    let state = tempfile::tempdir().unwrap();
    let source: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots =
        ConfigurationSnapshots::new(db, source, state.path().to_owned(), "0.1.0", Arc::new(SystemClock));
    let mut archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();
    let opened = archive::read(&archive.bytes, "correct horse battery", &state.path().join("x.db")).unwrap();
    let accounts = br#"{"users":[],"groups":[{"name":"docker","gid":2005,"members":[]}]}"#;
    let manifest = opened.manifest.clone();
    let contents = archive::Contents {
        manifest: &manifest,
        settings: &opened.settings,
        accounts,
        database: &state.path().join("x.db"),
        files: &opened.files,
    };
    archive.bytes = archive::write(&contents, "correct horse battery").unwrap();

    let fresh = tempfile::tempdir().unwrap();
    let restored =
        ConfigurationRestorer::new(Arc::new(LeavingOut(SimulatedAgent::new())), fresh.path().to_owned())
            .restore(archive.bytes, &passphrase(), audit(), &RequestContext::default())
            .await
            .unwrap();
    assert_eq!(
        restored.warnings,
        ["group docker: not restored", "Samba's password of \"root\": taken out"],
        "{:?}",
        restored.warnings
    );
}

#[tokio::test]
async fn backups_are_written_into_a_share_and_listed_and_removed() {
    let (_dir, db) = temporary_database().await;
    sqlx::query("INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at) VALUES ('backups', 'tank', 1, 0, 0, 0)")
        .execute(db.pool())
        .await
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let agent = Arc::new(SimulatedAgent::new().with_files(root.path()));
    let share = Request::CreateShare {
        pool: PoolName::parse("tank").unwrap(),
        volume: VolumeNumber::new(1).unwrap(),
        name: ProtoShare::parse("backups").unwrap(),
    };
    agent.call(share, None).await.unwrap();
    let folders = AgentBackupFolders::new(Arc::new(AgentFiles::new(agent)), db);
    let target = Target::Share { share_id: 1, folder: "zendiloOS/config".into() };
    let context = RequestContext::default();

    folders
        .write(
            &target,
            "alice",
            "zendiloos-config-nas-20261112T030000Z.tar.zst.age",
            b"one".to_vec(),
            &context,
        )
        .await
        .unwrap();
    folders
        .write(
            &target,
            "alice",
            "zendiloos-config-nas-20261113T030000Z.tar.zst.age",
            b"two".to_vec(),
            &context,
        )
        .await
        .unwrap();

    let folder = root.path().join("volume1/backups/zendiloOS/config");
    assert_eq!(fs::read(folder.join("zendiloos-config-nas-20261113T030000Z.tar.zst.age")).unwrap(), b"two");
    let mut files = folders.files(&target, "alice", &context).await.unwrap();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(files.len(), 2, "{files:?}");
    assert_eq!(files[1].bytes, 3, "with its size");
    folders.remove(&target, "alice", &files[0].name, &context).await.unwrap();
    assert_eq!(folders.files(&target, "alice", &context).await.unwrap().len(), 1);
    let gone = Target::Share { share_id: 7, folder: String::new() };
    assert!(folders.write(&gone, "alice", "x", vec![], &context).await.is_err());
}

#[tokio::test]
async fn a_restart_comes_once_asked_for() {
    let restart = ProcessRestart::new();
    assert!(!restart.was_requested());
    let waiting = tokio::spawn({
        let restart = restart.clone();
        async move { restart.requested().await }
    });
    tokio::task::yield_now().await;
    restart.restart();
    tokio::time::timeout(Duration::from_secs(10), waiting).await.unwrap().unwrap();
    assert!(restart.was_requested());
}

#[tokio::test]
async fn a_restored_database_forgets_what_the_backed_up_machine_was_in_the_middle_of() {
    let (_dir, db) = temporary_database().await;
    let account = crate::sqlite::tests::insert_account(db.pool(), "alice", "admin").await.unwrap();
    for sql in [
        // `media` was being deleted when the backup was taken; `photos` is a share.
        "INSERT INTO shares (name, pool, volume, recycle_bin, created_at, updated_at, deleting, dataset_guid)
         VALUES ('media', 'tank', 1, 0, 0, 0, 1, '111'), ('photos', 'tank', 1, 0, 0, 0, 0, '222')",
        "INSERT INTO docker_owed_starts (container, volume, since) VALUES ('web', 'web-data', 0)",
        "INSERT INTO vms (id, name, os, cpus, memory_mib, firmware, autostart, boot, created_at, ready)
         VALUES ('0a1b2c3d4e5f', 'making', 'linux', 1, 512, 'uefi', 0, 'disk:0', 0, 0),
                ('0a1b2c3d4e60', 'made', 'linux', 1, 512, 'uefi', 0, 'disk:0', 0, 1)",
        "INSERT INTO vm_images (id, name, bytes, origin, share, path, volume, added_at, ready)
         VALUES ('aaaaaaaaaaaa', 'copying.iso', NULL, 'upload', NULL, 'copying.iso', 1, 0, 0),
                ('bbbbbbbbbbbb', 'debian.iso', 1, 'upload', NULL, 'debian.iso', 1, 0, 1)",
        "INSERT INTO notification_channels (name, kind, settings, min_level, language, created_at, updated_at)
         VALUES ('mail', 'email', '{}', 'info', 'en', 0, 0)",
        "INSERT INTO notification_deliveries (channel_id, notification_id, raised_at, level, code, params, state, attempts, at)
         VALUES (1, 1, 0, 'error', 'disk_failing', '{}', 'waiting', 0, 0),
                (1, 2, 0, 'error', 'disk_failing', '{}', 'failed', 3, 0)",
        "INSERT INTO configuration_backup_files (target_kind, share_id, folder, name, bytes)
         VALUES ('share', 2, 'zendiloOS', 'zendiloos-config-nas-20261112T030000Z.tar.zst.age', 1)",
        // The backup restored was itself under way, and so was a task's run.
        "INSERT INTO configuration_backup (id, enabled, frequency, hour, minute, folder, keep, since, running)
         VALUES (1, 1, 'daily', 3, 0, '', 7, 0, 'schedule')",
        "INSERT INTO backup_tasks (id, name, folder, source_kind, source_share, source_path, target_kind,
             target_share, target_path, mode, on_plug, excludes, hidden, notify_success, since, created_at)
         VALUES (1, 'Photos', 'Photos', 'share', 2, '', 'share', 2, '', 'mirror', 0, '', 0, 0, 0, 0)",
        "INSERT INTO backup_runs (task_id, cause, started_at, outcome) VALUES (1, 'schedule', 60, 'running')",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO sessions (token_hash, account_id, csrf_token, created_at, last_seen_at, expires_at)
         VALUES (zeroblob(32), ?, 'csrf', 0, 0, 4000000000)",
    )
    .bind(account)
    .execute(db.pool())
    .await
    .unwrap();

    let forgotten = forget_unfinished_work(&db).await.unwrap();

    assert_eq!(
        forgotten,
        Forgotten { shares: 1, container_starts: 1, vms: 1, images: 1, sessions: 1, deliveries: 1 }
    );
    async fn number(db: &Database, sql: &'static str) -> i64 {
        sqlx::query_scalar::<_, i64>(sql).fetch_one(db.pool()).await.unwrap()
    }
    let count = |sql| number(&db, sql);
    assert_eq!(count("SELECT count(*) FROM shares WHERE dataset_guid IS NULL").await, 2, "noted anew");
    assert_eq!(
        count("SELECT count(*) FROM shares WHERE deleting = 0").await,
        2,
        "media is offered again, its data left alone, to be deleted again"
    );
    assert_eq!(count("SELECT count(*) FROM vms WHERE name = 'made'").await, 1);
    assert_eq!(count("SELECT count(*) FROM vm_images").await, 1);
    assert_eq!(count("SELECT count(*) FROM notification_deliveries").await, 1, "the failed one stays");
    assert_eq!(count("SELECT count(*) FROM configuration_backup_files").await, 0);
    assert_eq!(count("SELECT count(*) FROM configuration_backup WHERE running IS NULL").await, 1);
    assert_eq!(count("SELECT count(*) FROM backup_runs WHERE outcome = 'interrupted'").await, 1);
    assert_eq!(forget_unfinished_work(&db).await.unwrap(), Forgotten::default(), "done twice, nothing more");
}

#[tokio::test]
async fn the_backup_key_acme_shs_files_and_the_projects_go_back_in_requests_of_their_own() {
    let (_dir, db) = temporary_database().await;
    let state = tempfile::tempdir().unwrap();
    let source: Arc<dyn AgentTransport> = Arc::new(SimulatedAgent::new());
    let snapshots =
        ConfigurationSnapshots::new(db, source, state.path().to_owned(), "0.1.0", Arc::new(SystemClock));
    let archive = snapshots.create(&passphrase(), &RequestContext::default()).await.unwrap();
    let target = Arc::new(SimulatedAgent::new());
    let fresh = tempfile::tempdir().unwrap();
    let transport: Arc<dyn AgentTransport> = target.clone();
    let restorer = ConfigurationRestorer::new(transport, fresh.path().to_owned());

    let restored =
        restorer.restore(archive.bytes, &passphrase(), audit(), &RequestContext::default()).await.unwrap();

    assert!(restored.warnings.is_empty(), "{:?}", restored.warnings);
    let batches: Vec<Vec<String>> = target
        .received()
        .into_iter()
        .filter_map(|request| match request {
            Request::RestoreConfiguration { files } => {
                Some(files.into_iter().map(|file| file.path.as_path()).collect())
            }
            _ => None,
        })
        .collect();
    let key_pair = ["/var/lib/zendiloos-backup/id_ed25519", "/var/lib/zendiloos-backup/id_ed25519.pub"];
    assert!(
        batches.iter().any(|batch| batch == &key_pair),
        "the key pair in a request of its own: {batches:?}"
    );
    assert!(
        batches.iter().any(|batch| batch == &["/etc/zendiloos/projects/immich.json"]),
        "a project's file alone: {batches:?}"
    );
    // acme.sh's files apart from the others: one the agent refuses keeps
    // neither the web interface's certificates nor the IDs from coming back.
    let acme = "/var/lib/zendiloos-acme/accounts/1/ca/acme-v02.api.letsencrypt.org/directory/account.key";
    let with_acme: Vec<&Vec<String>> =
        batches.iter().filter(|batch| batch.iter().any(|path| path == acme)).collect();
    assert_eq!(with_acme.len(), 1, "{batches:?}");
    assert!(
        with_acme[0].iter().all(|path| path.starts_with("/var/lib/zendiloos-acme/")),
        "acme.sh's files in a request of their own: {batches:?}"
    );
    assert!(
        batches.iter().any(|batch| batch == &["/etc/zendiloos/vms/zendiloos-0a1b2c3d4e5f.devices"]),
        "the VMs' devices apart from the others: {batches:?}"
    );
    assert!(batches[0].iter().any(|path| path.ends_with("zendiloos.key")), "{batches:?}");
    assert!(!batches[0].iter().any(|path| path.starts_with("/var/lib/zendiloos-acme/")), "{batches:?}");
}
