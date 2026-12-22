use std::sync::Arc;

use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, RequestContext, Secret, Timestamp, WorkHold};

use super::*;
use crate::domain::{
    Existing, Filters, Frequency, Mode, NasPlace, Outcome, Place, RemotePlace, Schedule, Server, Settings,
    TaskSettings, Transport, Trigger, version_name,
};
use crate::testing::{DISK, Fakes, HostCall, NOW, STICK, backups, folder};

fn alice() -> Actor {
    Actor { account_id: 1, name: "alice".into() }
}

fn context() -> RequestContext {
    RequestContext::default()
}

fn share(id: i64, path: &str) -> Place {
    Place::Nas(NasPlace::Share { share_id: id, path: path.into() })
}

fn local(name: &str) -> TaskSettings {
    TaskSettings {
        name: name.into(),
        source: share(1, "albums"),
        target: share(2, ""),
        mode: Mode::Versioned { keep_last: Some(2), keep_days: None },
        schedule: None,
        on_plug: false,
        filters: Filters::default(),
        bwlimit_kib: None,
        notify_success: false,
        encrypted: false,
    }
}

fn daemon(host: &str, user: &str) -> Server {
    Server {
        transport: Transport::Daemon { module: "nas".into() },
        host: host.into(),
        port: 873,
        user: user.into(),
    }
}

fn push(name: &str, server: Server) -> TaskSettings {
    TaskSettings { target: Place::Remote(RemotePlace { server, path: "photos".into() }), ..local(name) }
}

/// The job once its work ended.
async fn finished(fakes: &Fakes, job: &Job) -> Job {
    for _ in 0..1000 {
        if let Some(found) = fakes.jobs.all().into_iter().find(|j| j.id == job.id)
            && found.state != JobState::Running
        {
            return found;
        }
        tokio::task::yield_now().await;
    }
    panic!("the job did not end");
}

fn codes(fakes: &Fakes) -> Vec<String> {
    fakes.notifications.all().into_iter().map(|n| n.code).collect()
}

#[tokio::test]
async fn the_plugin_installs_once() {
    let (backups, fakes) = backups();
    assert!(matches!(backups.install(&alice(), &context()).await, Err(BackupError::Installed)));
    *fakes.host.installed.lock().unwrap() = false;
    assert!(matches!(
        backups.create(local("a"), None, None, &alice(), &context()).await,
        Err(BackupError::NotInstalled)
    ));
    let job = backups.install(&alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(backups.plugin(&context()).await.unwrap().facts.rsync);
    assert!(fakes.audit.actions().contains(&("backup.install", zendiloos_kernel::Outcome::Success)));
}

#[tokio::test]
async fn the_key_pair_is_made_once_when_asked_for() {
    let (backups, fakes) = backups();
    let key = backups.public_key(&alice(), &context()).await.unwrap();
    assert!(key.starts_with("ssh-ed25519 "));
    assert_eq!(backups.public_key(&alice(), &context()).await.unwrap(), key);
    assert_eq!(fakes.host.calls().iter().filter(|c| **c == HostCall::MakeKey).count(), 1);
    let keys = backups.host_keys("nas2.lan", 22, &context()).await.unwrap();
    assert!(keys[0].fingerprint.starts_with("SHA256:"));
    assert!(backups.host_keys("-oProxyCommand=x", 22, &context()).await.is_err());
    assert!(matches!(backups.host_keys("silent.lan", 22, &context()).await, Err(BackupError::Refused(_))));
}

#[tokio::test]
async fn a_task_is_made_with_its_folder_and_names_are_unique() {
    let (backups, _) = backups();
    let made = backups.create(local(" Albums nightly "), None, None, &alice(), &context()).await.unwrap();
    assert_eq!((made.task.name(), made.task.folder.as_str()), ("Albums nightly", "Albums nightly"));
    assert!(made.reachable && !made.running && made.last_run.is_none() && made.next_at.is_none());
    assert!(matches!(
        backups.create(local("albums NIGHTLY"), None, None, &alice(), &context()).await,
        Err(BackupError::Invalid(_))
    ));
    // Another name, but the same folder in the same target.
    let mut same_folder = local("Albums nightly/");
    same_folder.name = "Albums nightly.".into();
    assert!(matches!(
        backups.create(same_folder, None, None, &alice(), &context()).await,
        Err(BackupError::FolderTaken(_))
    ));
    // A target within the other task's folder (its mirror would delete
    // what this one writes), or a folder the other's target lies in.
    let mut inside = local("Inside");
    inside.target = share(2, "Albums nightly/current");
    assert!(matches!(
        backups.create(inside, None, None, &alice(), &context()).await,
        Err(BackupError::FolderTaken(name)) if name == "Albums nightly"
    ));
    let mut deep = local("Deep");
    deep.target = share(2, "Outer");
    backups.create(deep, None, None, &alice(), &context()).await.unwrap();
    let mut around = local("Outer");
    around.target = share(2, "");
    assert!(matches!(
        backups.create(around, None, None, &alice(), &context()).await,
        Err(BackupError::FolderTaken(name)) if name == "Deep"
    ));
    // Beside the others' folders: no matter.
    let mut beside = local("Beside");
    beside.target = share(2, "Other");
    backups.create(beside, None, None, &alice(), &context()).await.unwrap();
    let mut gone = local("gone");
    gone.target = share(9, "");
    assert!(matches!(
        backups.create(gone, None, None, &alice(), &context()).await,
        Err(BackupError::ShareMissing)
    ));
    // Renamed, its folder stays.
    let renamed =
        backups.update(made.task.id, local("Albums"), None, None, &alice(), &context()).await.unwrap();
    assert_eq!((renamed.task.name(), renamed.task.folder.as_str()), ("Albums", "Albums nightly"));
}

#[tokio::test]
async fn a_daemons_password_stays_with_that_daemon() {
    let (backups, fakes) = backups();
    let made = backups
        .create(
            push("offsite", daemon("nas2.lan", "zendi")),
            Some(Secret::new("s3cret")),
            None,
            &alice(),
            &context(),
        )
        .await
        .unwrap();
    assert!(made.password_set);
    let id = made.task.id;
    // Changed otherwise, without a password typed: it stays.
    let mut renamed = push("offsite 2", daemon("NAS2.lan", "zendi"));
    renamed.bwlimit_kib = Some(1000);
    assert!(backups.update(id, renamed, None, None, &alice(), &context()).await.unwrap().password_set);
    // The server is checked with it, for the same daemon only.
    let place = RemotePlace { server: daemon("nas2.lan", "zendi"), path: "photos".into() };
    backups.check_server(&place, None, Some(id), &context()).await.unwrap();
    let other = RemotePlace { server: daemon("evil.lan", "zendi"), path: "photos".into() };
    backups.check_server(&other, None, Some(id), &context()).await.unwrap();
    assert_eq!(*fakes.host.passwords.lock().unwrap(), [Some("s3cret".to_owned()), None]);
    // Another server: it goes.
    let moved = backups
        .update(id, push("offsite 2", daemon("nas3.lan", "zendi")), None, None, &alice(), &context())
        .await;
    assert!(!moved.unwrap().password_set);
    let down = RemotePlace { server: daemon("down.lan", "zendi"), path: String::new() };
    assert!(matches!(
        backups.check_server(&down, None, None, &context()).await,
        Err(BackupError::HostFailed(_))
    ));
}

#[tokio::test]
async fn a_versioned_run_is_logged_and_retention_keeps_its_number() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let folder_at = Location::Share { volume: 2, share: "backups".into(), path: "albums".into() };
    // Two versions from before, and one cut off.
    let day = 24 * 3600;
    fakes.host.put(
        &folder_at,
        vec![
            folder(&version_name(Timestamp::from_unix_seconds(NOW - 2 * day))),
            folder(&version_name(Timestamp::from_unix_seconds(NOW - day))),
            folder(&format!("{}.incomplete", version_name(Timestamp::from_unix_seconds(NOW - 3600)))),
        ],
    );
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);

    let plan = fakes.host.runs().pop().unwrap();
    assert_eq!(plan.target, folder_at);
    assert_eq!(plan.source, Location::Share { volume: 1, share: "photos".into(), path: "albums".into() });
    assert_eq!((plan.mode, plan.stamp.as_str()), (RunMode::Versioned, "2026-11-11_070000Z"));
    // Keeps two: the oldest goes, and the version cut off.
    let pruned = fakes.host.calls().into_iter().find_map(|call| match call {
        HostCall::Prune(at, names) => Some((at, names)),
        _ => None,
    });
    assert_eq!(
        pruned,
        Some((
            folder_at,
            vec![
                version_name(Timestamp::from_unix_seconds(NOW - 2 * day)),
                format!("{}.incomplete", version_name(Timestamp::from_unix_seconds(NOW - 3600)))
            ]
        ))
    );
    let run = &backups.runs(Some(id), 10).await.unwrap()[0];
    assert_eq!(
        (run.outcome, run.trigger, run.by.as_deref()),
        (Outcome::Succeeded, Trigger::Manual, Some("alice"))
    );
    assert_eq!((run.files, run.version.as_deref(), run.transfers), (3, Some("2026-11-11_070000Z"), 3));
    let (_, transfers) = backups.transfers(run.id, 0, 10).await.unwrap();
    assert_eq!(transfers[0].path, "a.jpg");
    assert!(codes(&fakes).is_empty(), "success is told only when asked for");
    let view = backups.task(id, &context()).await.unwrap();
    assert_eq!(view.last_run.map(|run| run.outcome), Some(Outcome::Succeeded));
    let versions = backups.versions(id, &context()).await.unwrap();
    assert_eq!(versions.versions.len(), 2);
    assert!(versions.versions[0] > versions.versions[1], "newest first");
}

#[tokio::test]
async fn one_run_per_task_and_a_stopped_run_is_not_a_failure() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let gate = fakes.host.gate.lock().await;
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(backups.run_now(id, &alice(), &context()).await, Err(BackupError::Running)));
    assert!(matches!(backups.delete(id, &alice(), &context()).await, Err(BackupError::Running)));
    assert!(matches!(
        backups
            .restore(
                id,
                RestoreRequest { version: None, paths: vec![], to: None, existing: Existing::Skip },
                &alice(),
                &context()
            )
            .await,
        Err(BackupError::Running)
    ));
    assert!(backups.task(id, &context()).await.unwrap().running);
    backups.stop(id, &alice(), &context()).await.unwrap();
    drop(gate);
    let ended = finished(&fakes, &job).await;
    assert_eq!(ended.error.map(|e| e.code).as_deref(), Some("stopped"));
    assert_eq!(fakes.runs.all()[0].outcome, Outcome::Stopped);
    assert!(codes(&fakes).is_empty(), "a stop is not told");
    assert!(matches!(backups.stop(id, &alice(), &context()).await, Err(BackupError::NotRunning)));
}

#[tokio::test]
async fn failures_and_partial_runs_are_told_and_success_when_asked() {
    let (backups, fakes) = backups();
    let mut settings = local("albums");
    settings.notify_success = true;
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    *fakes.host.fail_next.lock().unwrap() =
        Some(HostError::HostKeyChanged("ED25519 key for nas2.lan".into()));
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.error.unwrap().code, "host_key_changed");
    *fakes.host.partial_next.lock().unwrap() = Some("file has vanished: a.tmp".into());
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    assert_eq!(codes(&fakes), ["backup_failed", "backup_partial", "backup_succeeded"]);
    let outcomes: Vec<Outcome> = fakes.runs.all().iter().map(|run| run.outcome).collect();
    assert_eq!(outcomes, [Outcome::Failed, Outcome::Partial, Outcome::Succeeded]);
    assert!(fakes.runs.all()[0].error.as_deref().unwrap().contains("host key changed"));
}

#[tokio::test]
async fn retention_keeps_complete_versions_over_partial_ones_and_removes_unfinished_ones() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let folder_at = Location::Share { volume: 2, share: "backups".into(), path: "albums".into() };
    let day = 24 * 3600;
    let at = |seconds: i64| version_name(Timestamp::from_unix_seconds(NOW - seconds));
    let mark = |name: String| crate::domain::Entry {
        name,
        kind: crate::domain::EntryKind::File,
        bytes: 0,
        modified: None,
    };
    // Two complete versions, then three runs that could not copy every
    // file, then one a server was still given when it was cut off; and a
    // mark whose version never got its name.
    fakes.host.put(
        &folder_at,
        vec![
            folder(&at(5 * day)),
            folder(&at(4 * day)),
            folder(&at(3 * day)),
            mark(format!("{}.partial", at(3 * day))),
            folder(&at(2 * day)),
            mark(format!("{}.partial", at(2 * day))),
            folder(&at(day)),
            mark(format!("{}.partial", at(day))),
            folder(&at(3600)),
            mark(format!("{}.finishing", at(3600))),
            folder(&format!("{}.incomplete", at(3600))),
            mark(format!("{}.partial", at(7200))),
            // What this run keeps on a server when its copy under the
            // version's name missed files.
            folder(&format!("{}.incomplete", at(0))),
        ],
    );
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let pruned = fakes.host.calls().into_iter().find_map(|call| match call {
        HostCall::Prune(_, names) => Some(names),
        _ => None,
    });
    // Keep two: of the complete versions the new one and the one before;
    // of the partial ones the newest, one of the newest two of all.
    assert_eq!(
        pruned.unwrap(),
        [
            at(5 * day),
            at(3 * day),
            format!("{}.partial", at(3 * day)),
            at(2 * day),
            format!("{}.partial", at(2 * day)),
            format!("{}.partial", at(7200)),
            at(3600),
            format!("{}.finishing", at(3600)),
            format!("{}.incomplete", at(3600)),
        ]
    );
    let versions = backups.versions(id, &context()).await.unwrap();
    assert_eq!(versions.versions.len(), 3, "the new one, the one partial and the complete one before");
}

#[tokio::test]
async fn schedules_come_due_once_and_wait_for_an_update() {
    let (backups, fakes) = backups();
    let mut settings = local("albums");
    settings.schedule = Some(Schedule { frequency: Frequency::Daily, hour: 9, minute: 0 });
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    let view = backups.task(id, &context()).await.unwrap();
    assert_eq!(view.next_at, Some(Timestamp::from_unix_seconds(NOW + 2 * 3600)));
    assert!(backups.run_due().await.is_empty(), "not yet");

    fakes.clock.set(NOW + 2 * 3600 + 5 * 60);
    struct Updating;
    #[async_trait::async_trait]
    impl WorkHold for Updating {
        async fn holding(&self) -> Option<String> {
            Some("system.update".into())
        }
    }
    let held = backups.clone();
    let jobs = zendiloos_jobs::Jobs::new(fakes.jobs.clone(), fakes.clock.clone());
    jobs.hold_while(Arc::new(Updating));
    let (on_hold, _) = {
        let ports = BackupPorts {
            tasks: fakes.tasks.clone(),
            runs: fakes.runs.clone(),
            settings: fakes.settings.clone(),
            host: fakes.host.clone(),
            shares: fakes.shares.clone(),
            drives: fakes.drives.clone(),
            accounts: fakes.accounts.clone(),
            sign_in: Arc::new(crate::testing::FakeSignIn::default()),
            jobs,
            notifier: zendiloos_notify::Notifier::new(fakes.notifications.clone(), fakes.clock.clone()),
            audit: fakes.audit.clone(),
            clock: fakes.clock.clone(),
        };
        (Backups::new(ports), ())
    };
    assert!(on_hold.run_due().await.is_empty(), "nothing starts while an update installs");

    let started = held.run_due().await;
    assert_eq!(started.len(), 1, "due, and started");
    finished(&fakes, &started[0]).await;
    assert!(backups.run_due().await.is_empty(), "once");
    assert_eq!(fakes.runs.all()[0].trigger, Trigger::Schedule);
    fakes.clock.set(NOW + 26 * 3600 + 5 * 60);
    assert_eq!(backups.run_due().await.len(), 1, "the next day");
}

#[tokio::test]
async fn plugging_in_its_drive_starts_a_task() {
    let (backups, fakes) = backups();
    fakes.drives.plug(DISK, "ext4", "boot1:100");
    let mut settings = local("to disk");
    settings.target = Place::Nas(NasPlace::Drive { drive: DISK.into(), path: "nas".into() });
    settings.on_plug = true;
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    assert!(backups.run_due().await.is_empty(), "plugged in when it was made: not a new plugging in");

    fakes.drives.pull(DISK);
    assert!(backups.run_due().await.is_empty());
    assert!(!backups.task(id, &context()).await.unwrap().reachable);
    fakes.drives.plug(DISK, "ext4", "boot1:200");
    let started = backups.run_due().await;
    assert_eq!(started.len(), 1);
    finished(&fakes, &started[0]).await;
    assert!(backups.run_due().await.is_empty(), "once per plugging in");
    let plan = fakes.host.runs().pop().unwrap();
    assert_eq!(plan.target, Location::Drive { drive: DISK.into(), path: "nas/to disk".into() });
    assert_eq!(fakes.runs.all()[0].trigger, Trigger::Plug);
}

fn hourly() -> Option<Schedule> {
    Some(Schedule { frequency: Frequency::Hourly, hour: 0, minute: 0 })
}

/// A run whose time came while the network was not up yet, or a pool still
/// being imported, is made up in some minutes rather than a period later.
#[tokio::test]
async fn a_run_on_schedule_that_fails_is_tried_again_before_it_is_told() {
    let (backups, fakes) = backups();
    let settings = TaskSettings { schedule: hourly(), ..local("albums") };
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    let fail = |fakes: &Fakes| {
        *fakes.host.fail_next.lock().unwrap() =
            Some(HostError::Failed("temporary failure in name resolution".into()));
    };
    let start = NOW + 3600;
    fakes.clock.set(start);
    fail(&fakes);
    let job = backups.run_due().await.pop().unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    assert!(codes(&fakes).is_empty(), "not told yet");
    fakes.clock.set(start + 9 * 60);
    assert!(backups.run_due().await.is_empty(), "not at once");
    fakes.clock.set(start + 10 * 60);
    let job = backups.run_due().await.pop().unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(codes(&fakes).is_empty());
    fakes.clock.set(start + 30 * 60);
    assert!(backups.run_due().await.is_empty(), "made up once");

    // It keeps failing: told once, and due again at its next time.
    for minutes in [60, 70, 80, 90] {
        assert!(codes(&fakes).is_empty(), "{minutes}");
        fakes.clock.set(start + minutes * 60);
        fail(&fakes);
        let job = backups.run_due().await.pop().unwrap();
        finished(&fakes, &job).await;
    }
    assert_eq!(codes(&fakes), ["backup_failed"]);
    fakes.clock.set(start + 110 * 60);
    assert!(backups.run_due().await.is_empty());

    // What someone has to put right is told at once; and a schedule set
    // meanwhile holds.
    fakes.clock.set(start + 120 * 60);
    *fakes.host.fail_next.lock().unwrap() = Some(HostError::HostKeyChanged("nas2.lan".into()));
    let job = backups.run_due().await.pop().unwrap();
    finished(&fakes, &job).await;
    assert_eq!(codes(&fakes).len(), 2);
    fakes.clock.set(start + 180 * 60);
    fail(&fakes);
    let job = backups.run_due().await.pop().unwrap();
    fakes.clock.set(start + 181 * 60);
    fakes.tasks.noted(id, Timestamp::from_unix_seconds(start + 181 * 60)).await.unwrap();
    finished(&fakes, &job).await;
    assert_eq!(codes(&fakes).len(), 3);
    fakes.clock.set(start + 200 * 60);
    assert!(backups.run_due().await.is_empty());

    // Backed up by hand before the next try: that was it for this time.
    fakes.clock.set(start + 300 * 60);
    fail(&fakes);
    let job = backups.run_due().await.pop().unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    fakes.clock.set(start + 304 * 60);
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    fakes.clock.set(start + 310 * 60);
    assert!(backups.run_due().await.is_empty());
}

/// Its plugging in would start the task, but it is plugged in already.
#[tokio::test]
async fn a_scheduled_run_to_a_drive_plugged_in_but_not_mounted_fails_and_is_told() {
    let (backups, fakes) = backups();
    fakes.drives.plug(DISK, "ext4", "boot1:100");
    let mut settings = local("to disk");
    settings.target = Place::Nas(NasPlace::Drive { drive: DISK.into(), path: "nas".into() });
    (settings.on_plug, settings.schedule) = (true, hourly());
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    fakes.drives.unmount(DISK);
    assert!(matches!(backups.run_now(id, &alice(), &context()).await, Err(BackupError::DriveNotMounted)));
    for minutes in [0, 10, 20, 30] {
        assert!(codes(&fakes).is_empty(), "{minutes}");
        fakes.clock.set(NOW + 3600 + minutes * 60);
        assert!(backups.run_due().await.is_empty());
    }
    assert_eq!(codes(&fakes), ["backup_failed"]);
    let runs = fakes.runs.all();
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|run| run.outcome == Outcome::Failed));
    assert!(runs[0].error.as_deref().unwrap().contains("not mounted"));

    // Not there at all: it waits for the drive.
    fakes.drives.pull(DISK);
    fakes.clock.set(NOW + 2 * 3600);
    assert!(backups.run_due().await.is_empty());
    assert_eq!((fakes.runs.all().len(), codes(&fakes).len()), (4, 1));
}

/// The log's runs of `trigger` still going when zendiloosd stopped.
async fn cut_off(fakes: &Fakes, task: i64, trigger: Trigger, at: i64) {
    let started_at = Timestamp::from_unix_seconds(at);
    let run = NewRun { task_id: task, trigger, by: None, started_at, job_id: None };
    fakes.runs.start(&run).await.unwrap();
}

#[tokio::test]
async fn a_run_cut_off_is_told_and_one_on_its_own_made_up() {
    let (backups, fakes) = backups();
    fakes.drives.plug(DISK, "ext4", "boot1:100");
    let weekly = Schedule { frequency: Frequency::Weekly { weekday: 2 }, hour: 9, minute: 0 };
    let mut settings = local("albums");
    settings.schedule = Some(weekly);
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    let mut to_disk = local("to disk");
    to_disk.target = Place::Nas(NasPlace::Drive { drive: DISK.into(), path: "nas".into() });
    to_disk.on_plug = true;
    let plugged = backups.create(to_disk, None, None, &alice(), &context()).await.unwrap().task.id;
    let start = NOW + 2 * 3600;
    fakes.tasks.noted(id, Timestamp::from_unix_seconds(start)).await.unwrap();
    cut_off(&fakes, id, Trigger::Schedule, start).await;
    cut_off(&fakes, plugged, Trigger::Plug, start).await;
    fakes.clock.set(start + 600);
    assert!(backups.run_due().await.is_empty());

    assert_eq!(backups.recover().await, 2);
    assert_eq!(codes(&fakes), ["backup_failed", "backup_failed"]);
    let jobs = backups.run_due().await;
    assert_eq!(jobs.len(), 2, "both made up");
    for job in &jobs {
        finished(&fakes, job).await;
    }
    fakes.clock.set(start + 1200);
    assert!(backups.run_due().await.is_empty(), "once");

    // By hand: told, not made up. Cut off again and again: neither.
    cut_off(&fakes, id, Trigger::Manual, start + 1200).await;
    assert_eq!(backups.recover().await, 1);
    assert!(backups.run_due().await.is_empty());
    for _ in 0..2 {
        fakes.tasks.noted(id, Timestamp::from_unix_seconds(start + 1200)).await.unwrap();
        cut_off(&fakes, id, Trigger::Schedule, start + 1200).await;
        backups.recover().await;
    }
    assert!(backups.run_due().await.is_empty(), "the third in a row waits for its next time");
    assert_eq!(codes(&fakes).len(), 5);
}

#[tokio::test]
async fn retention_removes_more_than_the_host_takes_at_once() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let folder_at = Location::Share { volume: 2, share: "backups".into(), path: "albums".into() };
    let at = |hours: i64| version_name(Timestamp::from_unix_seconds(NOW - hours * 3600));
    fakes.host.put(&folder_at, (1..=1500).map(|hours| folder(&at(hours))).collect());
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let pruned: Vec<Vec<String>> = fakes
        .host
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            HostCall::Prune(_, names) => Some(names),
            _ => None,
        })
        .collect();
    assert_eq!(pruned.iter().map(Vec::len).collect::<Vec<_>>(), [1000, 499]);
    assert_eq!(pruned[0][0], at(1500), "oldest first");
    assert_eq!(backups.versions(id, &context()).await.unwrap().versions.len(), 2);
}

/// A drive is not ejected while a run writes to it or a restore reads from
/// it or writes to it: each names the task.
#[tokio::test]
async fn runs_and_restores_name_the_drives_they_work_on() {
    let (backups, fakes) = backups();
    fakes.drives.plug(DISK, "ext4", "boot1:100");
    fakes.drives.plug(STICK, "vfat", "boot1:1");
    let mut settings = local("to disk");
    settings.target = Place::Nas(NasPlace::Drive { drive: DISK.into(), path: "nas".into() });
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    assert!(backups.drive_users(DISK).is_empty());

    let gate = fakes.host.gate.lock().await;
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    assert_eq!(backups.drive_users(DISK), ["the backup task to disk"]);
    assert!(backups.drive_users(STICK).is_empty());
    drop(gate);
    finished(&fakes, &job).await;
    assert!(backups.drive_users(DISK).is_empty(), "once the run ended");

    let gate = fakes.host.gate.lock().await;
    let onto_stick = RestoreRequest {
        version: None,
        paths: vec![],
        to: Some(NasPlace::Drive { drive: STICK.into(), path: "back".into() }),
        existing: Existing::Skip,
    };
    let job = backups.restore(id, onto_stick, &alice(), &context()).await.unwrap();
    assert_eq!(backups.drive_users(DISK), ["a restore of the backup task to disk"]);
    assert_eq!(backups.drive_users(STICK), ["a restore of the backup task to disk"]);
    drop(gate);
    finished(&fakes, &job).await;
    assert!(backups.drive_users(STICK).is_empty());
}

#[tokio::test]
async fn a_drive_without_links_takes_mirrors_only_and_a_missing_one_is_told() {
    let (backups, fakes) = backups();
    fakes.drives.plug(STICK, "vfat", "boot1:1");
    let mut versions = local("stick");
    versions.target = Place::Nas(NasPlace::Drive { drive: STICK.into(), path: String::new() });
    assert!(matches!(
        backups.create(versions.clone(), None, None, &alice(), &context()).await,
        Err(BackupError::Invalid(_))
    ));
    let mut mirror = versions;
    mirror.mode = Mode::Mirror { keep_changed_days: Some(7) };
    mirror.schedule = Some(Schedule { frequency: Frequency::Hourly, hour: 0, minute: 0 });
    let id = backups.create(mirror, None, None, &alice(), &context()).await.unwrap().task.id;
    fakes.drives.pull(STICK);
    assert!(matches!(backups.run_now(id, &alice(), &context()).await, Err(BackupError::DriveMissing)));
    // On schedule, without "when plugged in": a failed run, told.
    fakes.clock.set(NOW + 3600);
    assert!(backups.run_due().await.is_empty());
    assert_eq!(fakes.runs.all()[0].outcome, Outcome::Failed);
    assert_eq!(codes(&fakes), ["backup_failed"]);
}

#[tokio::test]
async fn a_mirror_prunes_kept_changes_by_age() {
    let (backups, fakes) = backups();
    let mut settings = local("mirror");
    settings.mode = Mode::Mirror { keep_changed_days: Some(7) };
    let id = backups.create(settings, None, None, &alice(), &context()).await.unwrap().task.id;
    let folder_at = Location::Share { volume: 2, share: "backups".into(), path: "mirror".into() };
    let day = 24 * 3600;
    fakes.host.put(
        &folder_at.join("removed"),
        vec![
            folder(&version_name(Timestamp::from_unix_seconds(NOW - 10 * day))),
            folder(&version_name(Timestamp::from_unix_seconds(NOW - day))),
        ],
    );
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    assert_eq!(fakes.host.runs()[0].mode, RunMode::Mirror { keep_changed: true });
    assert!(fakes.host.calls().contains(&HostCall::Prune(
        folder_at.clone(),
        vec![format!("removed/{}", version_name(Timestamp::from_unix_seconds(NOW - 10 * day)))]
    )));
    let versions = backups.versions(id, &context()).await.unwrap();
    assert!(versions.current && versions.versions.is_empty());
}

#[tokio::test]
async fn restores_go_back_or_elsewhere() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let version = Timestamp::from_unix_seconds(NOW - 3600);
    let request = RestoreRequest {
        version: Some(version),
        paths: vec!["2024/summer".into()],
        to: None,
        existing: Existing::Skip,
    };
    let job = backups.restore(id, request, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let restored = fakes.host.calls().into_iter().find_map(|call| match call {
        HostCall::Restore(plan) => Some(plan),
        _ => None,
    });
    let plan = restored.unwrap();
    assert_eq!(
        plan.from,
        Location::Share {
            volume: 2,
            share: "backups".into(),
            path: format!("albums/{}", version_name(version))
        }
    );
    assert_eq!(plan.to, Location::Share { volume: 1, share: "photos".into(), path: "albums".into() });
    assert_eq!(plan.paths, ["2024/summer"]);

    let elsewhere = RestoreRequest {
        version: None,
        paths: vec![],
        to: Some(NasPlace::Share { share_id: 2, path: "restored".into() }),
        existing: Existing::Replace,
    };
    let job = backups.restore(id, elsewhere, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    for bad in [vec!["../etc".to_owned()], vec![String::new()]] {
        let request = RestoreRequest { version: None, paths: bad, to: None, existing: Existing::Skip };
        assert!(matches!(
            backups.restore(id, request, &alice(), &context()).await,
            Err(BackupError::Invalid(_))
        ));
    }
    // A server's backup goes into a folder named.
    let mut pull = local("server");
    pull.source = Place::Remote(RemotePlace { server: daemon("www.lan", "backup"), path: "/srv".into() });
    let pulled = backups.create(pull, None, None, &alice(), &context()).await.unwrap().task.id;
    let request = RestoreRequest { version: None, paths: vec![], to: None, existing: Existing::Skip };
    assert!(matches!(
        backups.restore(pulled, request, &alice(), &context()).await,
        Err(BackupError::Invalid(_))
    ));
    assert!(fakes.audit.actions().contains(&("backup.restore", zendiloos_kernel::Outcome::Success)));
}

#[tokio::test]
async fn browsing_a_version_lists_its_folder() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let at = Location::Share { volume: 2, share: "backups".into(), path: "albums/current/2024".into() };
    fakes.host.put(&at, vec![folder("."), folder("summer")]);
    let entries = backups.browse(id, None, "2024", &context()).await.unwrap();
    assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["summer"]);
    assert!(backups.browse(id, None, "../x", &context()).await.is_err());
}

#[tokio::test]
async fn the_log_is_kept_for_its_days_and_runs_cut_off_are_marked() {
    let (backups, fakes) = backups();
    let id = backups.create(local("albums"), None, None, &alice(), &context()).await.unwrap().task.id;
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    fakes
        .runs
        .start(&NewRun {
            task_id: id,
            trigger: Trigger::Manual,
            by: None,
            started_at: Timestamp::from_unix_seconds(NOW),
            job_id: None,
        })
        .await
        .unwrap();
    assert_eq!(backups.recover().await, 1);
    assert_eq!(fakes.runs.all()[1].outcome, Outcome::Interrupted);
    assert!(
        backups.set_settings(Settings { log_days: 0, bwlimit_kib: 0 }, &alice(), &context()).await.is_err()
    );
    backups.set_settings(Settings { log_days: 1, bwlimit_kib: 500 }, &alice(), &context()).await.unwrap();
    fakes.clock.set(NOW + 2 * 24 * 3600);
    assert_eq!(backups.purge_log().await, 2);
    // The default bandwidth limit reaches runs that follow it.
    let job = backups.run_now(id, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    assert_eq!(fakes.host.runs().last().unwrap().bwlimit_kib, 500);
    backups.delete(id, &alice(), &context()).await.unwrap();
    assert!(matches!(backups.task(id, &context()).await, Err(BackupError::NotFound)));
}

#[tokio::test]
async fn readers_of_a_target_share_are_named() {
    let (backups, _) = backups();
    assert_eq!(backups.readers(2).await.unwrap().accounts, ["alice"]);
    assert!(matches!(backups.readers(9).await, Err(BackupError::NotFound)));
}

#[tokio::test]
async fn a_cloud_account_is_signed_in_to_with_the_address_pasted_back() {
    let (backups, fakes) = backups();
    let begun =
        backups.start_sign_in(crate::domain::Provider::OneDrive, " My OneDrive ", None, None).unwrap();
    assert!(begun.url.contains("state=state1") && begun.url.contains("client=rclone"));
    assert!(backups.start_sign_in(crate::domain::Provider::GoogleDrive, "", None, None).is_err());
    let other = "http://127.0.0.1:53682/?state=elsewhere&code=good";
    assert!(matches!(
        backups.finish_sign_in(&begun.flow, other, &alice(), &context()).await,
        Err(BackupError::Invalid(_))
    ));
    let denied = "http://localhost:53682/?error=access_denied&state=state1";
    assert!(matches!(
        backups.finish_sign_in(&begun.flow, denied, &alice(), &context()).await,
        Err(BackupError::Refused(_))
    ));
    let bad = format!("http://127.0.0.1:53682/?state={}&code=bad", begun.flow);
    assert!(matches!(
        backups.finish_sign_in(&begun.flow, &bad, &alice(), &context()).await,
        Err(BackupError::Refused(_))
    ));
    // A failed exchange ends the sign-in: it is begun again.
    let good = format!("http://127.0.0.1:53682/?state={}&code=good", begun.flow);
    assert!(matches!(
        backups.finish_sign_in(&begun.flow, &good, &alice(), &context()).await,
        Err(BackupError::SignInExpired)
    ));
    let again = backups
        .start_sign_in(
            crate::domain::Provider::OneDrive,
            "My OneDrive",
            Some("own".into()),
            Some(Secret::new("s")),
        )
        .unwrap();
    let good = format!("http://127.0.0.1:53682/?state={}&code=good", again.flow);
    let account = backups.finish_sign_in(&again.flow, &good, &alice(), &context()).await.unwrap();
    assert_eq!(
        (account.name.as_str(), account.drive_id.as_deref(), account.client_id.as_deref()),
        ("My OneDrive", Some("b!drive"), Some("own"))
    );
    assert!(fakes.accounts.token(account.id).unwrap().contains("refresh_token"));
    assert_eq!(backups.accounts().await.unwrap().len(), 1);
    assert!(fakes.audit.actions().contains(&("backup.cloud_sign_in", zendiloos_kernel::Outcome::Success)));
}

#[tokio::test]
async fn an_encrypted_cloud_task_hands_its_secrets_to_the_run_and_keeps_a_refreshed_token() {
    let (backups, fakes) = backups();
    let begun = backups.start_sign_in(crate::domain::Provider::GoogleDrive, "Drive", None, None).unwrap();
    let pasted = format!("http://127.0.0.1:53682/?state={}&code=good", begun.flow);
    let account = backups.finish_sign_in(&begun.flow, &pasted, &alice(), &context()).await.unwrap();
    let mut settings = local("to the cloud");
    settings.target = Place::Cloud(crate::domain::CloudPlace { account: account.id, path: "nas".into() });
    settings.encrypted = true;
    assert!(matches!(
        backups.create(settings.clone(), None, None, &alice(), &context()).await,
        Err(BackupError::Invalid(_))
    ));
    let crypt = Crypt { password: Secret::new("correct horse"), salt: Some(Secret::new("salt")) };
    let made = backups.create(settings.clone(), None, Some(crypt), &alice(), &context()).await.unwrap();
    assert!(made.reachable);
    fakes.host.refresh_token(r#"{"access_token":"new"}"#);
    let job = backups.run_now(made.task.id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let plan = fakes.host.runs().pop().unwrap();
    assert!(plan.encrypted);
    assert_eq!(
        plan.target,
        Location::Cloud {
            provider: crate::domain::Provider::GoogleDrive,
            account: account.id,
            path: "nas/to the cloud".into()
        }
    );
    let seen = fakes.host.secrets_seen.lock().unwrap().clone();
    assert!(seen[0].starts_with("|correct horse|{"), "{seen:?}");
    assert_eq!(
        fakes.accounts.token(account.id).as_deref(),
        Some(r#"{"access_token":"new"}"#),
        "the refreshed token is kept"
    );
    // So is one a restore refreshed.
    fakes.host.refresh_token(r#"{"access_token":"restored"}"#);
    let request = RestoreRequest {
        version: crate::domain::parse_version(&plan.stamp),
        paths: vec![],
        to: None,
        existing: Existing::Skip,
    };
    let job = backups.restore(made.task.id, request, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(fakes.accounts.token(account.id).as_deref(), Some(r#"{"access_token":"restored"}"#));
    // Changed without its password: it stays; another is refused; not
    // encrypted any more: it goes.
    backups.update(made.task.id, settings.clone(), None, None, &alice(), &context()).await.unwrap();
    let other = Crypt { password: Secret::new("another one"), salt: None };
    let refused =
        backups.update(made.task.id, settings.clone(), None, Some(other), &alice(), &context()).await;
    assert!(matches!(refused, Err(BackupError::Invalid(_))));
    assert!(fakes.tasks.crypt(made.task.id).await.unwrap().is_some());
    let mut plain = settings;
    plain.encrypted = false;
    backups.update(made.task.id, plain, None, None, &alice(), &context()).await.unwrap();
    assert!(fakes.tasks.crypt(made.task.id).await.unwrap().is_none());
    // The account stays while a task backs up into it.
    assert!(matches!(
        backups.delete_account(account.id, &alice(), &context()).await,
        Err(BackupError::AccountInUse(_))
    ));
    backups.delete(made.task.id, &alice(), &context()).await.unwrap();
    backups.delete_account(account.id, &alice(), &context()).await.unwrap();
    assert!(matches!(
        backups.delete_account(account.id, &alice(), &context()).await,
        Err(BackupError::NotFound)
    ));
    let mut gone = local("gone");
    gone.target = Place::Cloud(crate::domain::CloudPlace { account: 9, path: String::new() });
    assert!(backups.create(gone, None, None, &alice(), &context()).await.is_err());
}

#[tokio::test]
async fn versions_with_rclone_need_no_hard_links_on_a_drive() {
    let (backups, fakes) = backups();
    fakes.drives.plug(STICK, "vfat", "boot1:1");
    let mut settings = local("crypt stick");
    settings.target = Place::Nas(NasPlace::Drive { drive: STICK.into(), path: String::new() });
    settings.encrypted = true;
    let crypt = Crypt { password: Secret::new("pw"), salt: None };
    let made = backups.create(settings, None, Some(crypt), &alice(), &context()).await.unwrap();
    let job = backups.run_now(made.task.id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    fakes.host.refresh_token("ignored without a cloud");
    let versions = backups.versions(made.task.id, &context()).await.unwrap();
    assert_eq!(versions.versions.len(), 1);
}
