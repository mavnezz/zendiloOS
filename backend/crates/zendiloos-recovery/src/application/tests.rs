use std::sync::atomic::Ordering;

use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, Outcome, RequestContext, RunningWork, WorkHold};

use super::*;
use crate::domain::{Frequency, Schedule, Target, archive_name};
use crate::testing::{Fakes, NOW, Pause, recovery};

fn alice() -> Actor {
    Actor { account_id: 1, name: "alice".into() }
}

fn context() -> RequestContext {
    RequestContext::default()
}

fn share() -> Target {
    Target::Share { share_id: 3, folder: "zendiloOS".into() }
}

fn change(enabled: bool, passphrase: Option<&str>) -> PlanChange {
    PlanChange {
        enabled,
        schedule: Schedule { frequency: Frequency::Daily, hour: 3, minute: 0 },
        target: Some(share()),
        keep: 2,
        passphrase: passphrase.map(str::to_owned),
    }
}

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

#[tokio::test]
async fn a_download_is_encrypted_with_the_passphrase_and_audited() {
    let (recovery, fakes) = recovery();

    let archive = recovery.download("correct horse battery", &alice(), &context()).await.unwrap();

    assert_eq!(archive.bytes, b"backup:correct horse battery");
    assert!(archive.name.starts_with("zendiloos-config-nas-"));
    assert_eq!(fakes.audit.actions(), [("configuration.download", Outcome::Success)]);
    assert!(matches!(
        recovery.download("short", &alice(), &context()).await,
        Err(RecoveryError::Passphrase(_))
    ));
    *fakes.snapshots.fail.lock().unwrap() = Some("disk full".into());
    assert!(matches!(
        recovery.download("correct horse battery", &alice(), &context()).await,
        Err(RecoveryError::Port(_))
    ));
    assert_eq!(fakes.audit.actions()[1], ("configuration.download", Outcome::Failure));
}

#[tokio::test]
async fn a_plan_keeps_its_passphrase_and_never_shows_it() {
    let (recovery, fakes) = recovery();
    assert!(matches!(
        recovery.set_plan(change(true, None), &alice(), &context()).await,
        Err(RecoveryError::Plan(InvalidPlan::NoPassphrase))
    ));

    let plan =
        recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();

    assert!(plan.enabled && plan.passphrase_set);
    assert_eq!(plan.account.as_deref(), Some("alice"));
    assert_eq!(
        plan.next_at,
        Some(zendiloos_kernel::Timestamp::from_unix_seconds(1_800_068_400)),
        "03:00 tomorrow"
    );
    // Changed without one: kept.
    let plan =
        recovery.set_plan(PlanChange { keep: 5, ..change(true, None) }, &alice(), &context()).await.unwrap();
    assert!(plan.passphrase_set && plan.keep == 5);
    assert_eq!(fakes.plans.0.lock().unwrap().passphrase.as_ref().unwrap().expose(), "correct horse battery");
    assert!(matches!(
        recovery.set_plan(change(true, Some("short")), &alice(), &context()).await,
        Err(RecoveryError::Passphrase(_))
    ));
    assert_eq!(
        fakes.audit.actions().iter().filter(|(a, _)| *a == "configuration.backup_settings").count(),
        2
    );
}

#[tokio::test]
async fn a_scheduled_backup_goes_into_its_folder_once_and_the_oldest_beyond_those_kept_go() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    assert!(recovery.run_due().await.is_none(), "not before its time");

    for day in 1..=3 {
        fakes.clock.0.store(NOW + day * 86_400, Ordering::SeqCst);
        let job = recovery.run_due().await.expect("due");
        assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
        assert!(recovery.run_due().await.is_none(), "once");
    }

    let names = fakes.folders.files.lock().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(names.len(), 2, "two kept: {names:?}");
    assert!(names.iter().all(|name| name.starts_with("share3:zendiloOS/zendiloos-config-nas-")));
    assert_eq!(fakes.folders.writers.lock().unwrap()[..], ["alice", "alice", "alice"]);
    let plan = recovery.plan().await.unwrap();
    let last = plan.last.unwrap();
    assert!(last.succeeded && last.file.is_some() && last.error.is_none());
}

#[tokio::test]
async fn a_backup_that_fails_is_told_and_noted() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    *fakes.folders.fail.lock().unwrap() = true;

    let job = recovery.run_now(&alice(), &context()).await.unwrap();

    let job = finished(&fakes, &job).await;
    assert_eq!(job.state, JobState::Failed);
    let codes: Vec<String> = fakes.notifications.all().into_iter().map(|n| n.code).collect();
    assert_eq!(codes, ["configuration_backup_failed"]);
    let last = recovery.plan().await.unwrap().last.unwrap();
    assert!(!last.succeeded && last.error.unwrap().contains("No space left"));
}

#[tokio::test]
async fn a_scheduled_backup_that_fails_is_tried_again_before_that_is_told() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    let run = async |seconds: i64| {
        fakes.clock.0.store(NOW + seconds, Ordering::SeqCst);
        let job = recovery.run_due().await?;
        Some(finished(&fakes, &job).await.state)
    };
    // Switched on in the morning, the share's pool still being imported.
    *fakes.folders.fail.lock().unwrap() = true;
    assert_eq!(run(86_400).await, Some(JobState::Failed));
    assert_eq!(run(86_400 + 599).await, None, "not at once");
    assert!(fakes.notifications.all().is_empty(), "nor told yet");
    *fakes.folders.fail.lock().unwrap() = false;
    assert_eq!(run(86_400 + 600).await, Some(JobState::Succeeded));
    assert_eq!(run(86_400 + 3600).await, None, "it worked");
    assert!(fakes.notifications.all().is_empty());

    // For good: told once, after the last try, and due the next day.
    *fakes.folders.fail.lock().unwrap() = true;
    let mut runs = 0;
    for minute in 0..120 {
        runs += usize::from(run(2 * 86_400 + minute * 60).await.is_some());
    }
    assert_eq!((runs, fakes.notifications.all().len()), (4, 1));
}

/// "Back up now" that comes to nothing takes nothing from the schedule.
#[tokio::test]
async fn a_backup_by_hand_that_fails_leaves_the_scheduled_one_due() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    fakes.clock.0.store(NOW + 86_400, Ordering::SeqCst);
    let held = fakes.restoring.take().unwrap();
    assert!(recovery.run_due().await.is_none(), "it waits");
    assert!(recovery.run_now(&alice(), &context()).await.is_err());
    drop(held);
    *fakes.folders.fail.lock().unwrap() = true;
    let job = recovery.run_now(&alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    *fakes.folders.fail.lock().unwrap() = false;
    let job = recovery.run_due().await.expect("still due");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
}

#[tokio::test]
async fn one_backup_is_written_at_a_time() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    fakes.clock.0.store(NOW + 86_400, Ordering::SeqCst);
    let writing = Arc::clone(&recovery.writing).lock_owned().await;
    let second = recovery.run_now(&alice(), &context()).await;
    assert!(matches!(second, Err(RecoveryError::Running)), "{second:?}");
    assert!(recovery.run_due().await.is_none(), "nor on schedule");
    drop(writing);
    let job = recovery.run_due().await.expect("due still");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
}

#[tokio::test]
async fn a_backup_cut_off_is_told_and_made_up_once() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    assert!(!recovery.recover().await.unwrap(), "none was under way");
    let codes = || fakes.notifications.all().into_iter().map(|n| n.code).collect::<Vec<_>>();

    // By hand: told, not made up.
    fakes.plans.begin(Timestamp::from_unix_seconds(NOW + 60), false).await.unwrap();
    assert!(recovery.recover().await.unwrap());
    assert_eq!(codes(), ["configuration_backup_failed"]);
    assert!(recovery.run_due().await.is_none());
    recovery.ports.plans.record(&LastRun { error: None, ..last_of(&recovery).await }).await.unwrap();

    // On schedule: told, and once zendiloosd is back it runs again.
    fakes.clock.0.store(NOW + 86_400, Ordering::SeqCst);
    for made_up in [true, false] {
        fakes.plans.begin(Timestamp::from_unix_seconds(NOW + 86_400), true).await.unwrap();
        assert!(recovery.recover().await.unwrap());
        assert!(!recovery.recover().await.unwrap(), "once");
        let last = last_of(&recovery).await;
        assert!(!last.succeeded && last.error.as_deref() == Some(CUT_OFF));
        let plan = fakes.plans.get().await.unwrap();
        let due = plan.schedule.is_due(plan.since, Timestamp::from_unix_seconds(NOW + 86_400), &|_| 0);
        assert_eq!(due, made_up, "not after two in a row");
    }
    assert_eq!(codes().len(), 3);
}

#[tokio::test]
async fn a_backup_that_cannot_start_leaves_no_run_under_way() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    let _restoring = fakes.restoring.take().unwrap();

    assert!(recovery.run_now(&alice(), &context()).await.is_err());

    assert_eq!(fakes.plans.under_way().await.unwrap(), None);
}

async fn last_of(recovery: &Recovery) -> LastRun {
    recovery.plan().await.unwrap().last.unwrap()
}

#[tokio::test]
async fn a_plan_whose_administrator_is_one_no_longer_fails() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    fakes.operators.0.lock().unwrap().insert(1, ("alice".into(), false));

    let job = recovery.run_now(&alice(), &context()).await.unwrap();

    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    assert!(fakes.folders.files.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_runs_without_a_plan() {
    let (recovery, _) = recovery();
    assert!(matches!(recovery.run_now(&alice(), &context()).await, Err(RecoveryError::NotPlanned)));
    assert!(recovery.run_due().await.is_none());
}

#[tokio::test]
async fn a_restore_checks_the_backup_then_restarts_with_it() {
    let (recovery, fakes) = recovery();
    let (admin, request) = (alice(), context());
    let restore = |archive: &'static str, passphrase: &'static str| {
        recovery.restore(archive.as_bytes().to_vec(), passphrase, Some(&admin), &request)
    };

    assert!(matches!(
        restore("backup:other passphrase", "correct horse battery").await,
        Err(RecoveryError::WrongPassphrase)
    ));
    assert!(matches!(
        restore("too-new:correct horse battery", "correct horse battery").await,
        Err(RecoveryError::TooNew { found: 56, supported: 55 })
    ));
    assert!(matches!(
        restore("format:correct horse battery", "correct horse battery").await,
        Err(RecoveryError::UnsupportedFormat(2))
    ));
    assert!(matches!(restore("garbage", "correct horse battery").await, Err(RecoveryError::NotABackup(_))));
    assert_eq!(fakes.restart.0.load(Ordering::SeqCst), 0);

    let restored = restore("backup:correct horse battery", "correct horse battery").await.unwrap();

    assert_eq!(restored.manifest.host_name, "nas");
    assert_eq!(fakes.restart.0.load(Ordering::SeqCst), 1);
    let entries = fakes.restorer.audit.lock().unwrap();
    assert_eq!((entries[0].action, entries[0].actor.as_deref()), ("configuration.restore", Some("alice")));
    let actions = fakes.audit.actions();
    assert_eq!(actions.iter().filter(|a| **a == ("configuration.restore", Outcome::Failure)).count(), 4);
    assert_eq!(actions.last(), Some(&("configuration.restore", Outcome::Success)));
}

#[tokio::test]
async fn no_restore_while_jobs_run() {
    let (recovery, fakes) = recovery();
    fakes.work.0.lock().unwrap().push("storage.create_pool".into());

    let refused = recovery
        .restore(b"backup:correct horse battery".to_vec(), "correct horse battery", None, &context())
        .await;

    assert!(matches!(refused, Err(RecoveryError::JobsRunning(named)) if named == ["storage.create_pool"]));
    assert!(fakes.restorer.restored.lock().unwrap().is_empty());
}

fn folder_names(fakes: &Fakes) -> Vec<String> {
    let files = fakes.folders.files.lock().unwrap();
    files.keys().filter_map(|path| path.strip_prefix("share3:zendiloOS/").map(str::to_owned)).collect()
}

fn plant(fakes: &Fakes, name: &str) {
    fakes.folders.files.lock().unwrap().insert(format!("share3:zendiloOS/{name}"), b"planted".to_vec());
}

fn stamped(host: &str, unix: i64) -> String {
    archive_name(host, zendiloos_kernel::Timestamp::from_unix_seconds(unix))
}

#[tokio::test]
async fn names_stamped_ahead_in_the_folder_never_make_a_backup_go() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    // Someone who may write the share puts names there years ahead, and
    // another machine's backups lie there.
    let planted: Vec<String> = ["nas", "a", "b"].iter().map(|host| stamped(host, 32_503_680_000)).collect();
    for name in &planted {
        plant(&fakes, name);
    }
    plant(&fakes, &stamped("old-nas", NOW - 86_400));

    for _ in 0..3 {
        let job = recovery.run_now(&alice(), &context()).await.unwrap();
        assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    }

    let names = folder_names(&fakes);
    let last = recovery.plan().await.unwrap().last.unwrap().file.unwrap();
    assert!(names.contains(&last), "the backup just written is there: {names:?}");
    let ours: Vec<&String> =
        names.iter().filter(|name| name.starts_with("zendiloos-config-nas-2027")).collect();
    assert_eq!(ours.len(), 2, "two kept: {names:?}");
    for name in planted.iter().chain([&stamped("old-nas", NOW - 86_400)]) {
        assert!(names.contains(name), "{name} is not this plan's to remove");
    }
}

#[tokio::test]
async fn a_backup_written_while_the_clock_is_behind_stays() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    for _ in 0..2 {
        let job = recovery.run_now(&alice(), &context()).await.unwrap();
        assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    }
    // The clock lost a year: the next is stamped before the others.
    *fakes.snapshots.first.lock().unwrap() = Some(NOW - 365 * 86_400 - 7200);

    let job = recovery.run_now(&alice(), &context()).await.unwrap();

    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    // The third is made two hours after `first`, a year before the others.
    assert_eq!(folder_names(&fakes), [stamped("nas", NOW - 365 * 86_400), stamped("nas", NOW + 3600)]);
}

#[tokio::test]
async fn this_machines_backups_from_before_are_taken_on_once() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    for days in [3, 2, 1] {
        plant(&fakes, &stamped("nas", NOW - days * 86_400));
    }
    plant(&fakes, &stamped("other", NOW - 4 * 86_400));

    let job = recovery.run_now(&alice(), &context()).await.unwrap();

    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(
        folder_names(&fakes),
        [stamped("nas", NOW - 86_400), stamped("nas", NOW), stamped("other", NOW - 4 * 86_400)],
        "the newest older one and the new one kept; another machine's left"
    );
    assert_eq!(fakes.plans.1.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_plan_noted_while_the_clock_was_ahead_runs_at_its_next_time_not_again_at_once() {
    let (recovery, fakes) = recovery();
    // Set at NOW (2027-01-15 08:00 UTC), daily at 03:00.
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    let day = 86_400;
    // The next morning the clock starts an hour ahead (a hardware clock in
    // local time): the backup missed at 03:00 runs.
    fakes.clock.0.store(NOW + day - 3 * 3_600 + 3_600, Ordering::SeqCst);
    let job = recovery.run_due().await.expect("missed: due");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(fakes.plans.1.lock().unwrap().len(), 1);

    // NTP puts it right: it ran, so it does not run again now.
    let right = NOW + day - 3 * 3_600 + 60;
    fakes.clock.0.store(right, Ordering::SeqCst);
    assert!(recovery.run_due().await.is_none(), "not a second time");
    assert_eq!(fakes.plans.0.lock().unwrap().since.unix_seconds(), right, "noted at the time that holds");
    assert!(recovery.run_due().await.is_none());
    assert_eq!(fakes.plans.1.lock().unwrap().len(), 1, "no backup more, none less kept");

    // At its next time it runs, also after a clock that was a year ahead.
    fakes.clock.0.store(NOW + 2 * day - 5 * 3_600, Ordering::SeqCst);
    let job = recovery.run_due().await.expect("due at its next time");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    fakes.plans.0.lock().unwrap().since = zendiloos_kernel::Timestamp::from_unix_seconds(NOW + 365 * day);
    assert!(recovery.run_due().await.is_none());
    fakes.clock.0.store(NOW + 3 * day - 5 * 3_600, Ordering::SeqCst);
    assert!(recovery.run_due().await.is_some(), "not a year later");
}

#[tokio::test]
async fn a_restore_holds_other_work_back_until_the_restart() {
    let (recovery, fakes) = recovery();
    recovery.set_plan(change(true, Some("correct horse battery")), &alice(), &context()).await.unwrap();
    let pause = std::sync::Arc::new(Pause::default());
    *fakes.restorer.pause.lock().unwrap() = Some(pause.clone());
    let restoring = {
        let recovery = recovery.clone();
        tokio::spawn(async move {
            recovery
                .restore(b"backup:correct horse battery".to_vec(), "correct horse battery", None, &context())
                .await
        })
    };
    pause.began.notified().await;

    // While it puts the host's part back: no job starts, nothing that waits
    // for running work goes ahead, another restore is refused.
    assert!(recovery.run_now(&alice(), &context()).await.is_err(), "a job is refused");
    assert_eq!(fakes.restoring.running().await, ["configuration.restore"]);
    assert_eq!(fakes.restoring.holding().await.as_deref(), Some("configuration.restore"));
    let second = recovery
        .restore(b"backup:correct horse battery".to_vec(), "correct horse battery", None, &context())
        .await;
    assert!(matches!(second, Err(RecoveryError::JobsRunning(named)) if named == ["configuration.restore"]));
    fakes.clock.0.store(NOW + 86_400, Ordering::SeqCst);
    assert!(recovery.run_due().await.is_none(), "the schedule waits");
    let since = fakes.plans.0.lock().unwrap().since;
    assert_eq!(since.unix_seconds(), NOW, "and stays due");

    pause.go.notify_one();
    restoring.await.unwrap().unwrap();

    assert_eq!(fakes.restart.0.load(Ordering::SeqCst), 1);
    assert_eq!(fakes.restoring.running().await, ["configuration.restore"], "held until zendiloosd stops");
    assert!(fakes.jobs.all().is_empty(), "no job ran: {:?}", fakes.jobs.all());
}

#[tokio::test]
async fn a_restore_that_does_not_go_ahead_lets_go() {
    let (recovery, fakes) = recovery();
    let wrong =
        recovery.restore(b"backup:other phrase!".to_vec(), "correct horse battery", None, &context()).await;
    assert!(matches!(wrong, Err(RecoveryError::WrongPassphrase)));
    assert!(fakes.restoring.running().await.is_empty());

    fakes.work.0.lock().unwrap().push("storage.create_pool".into());
    let refused = recovery
        .restore(b"backup:correct horse battery".to_vec(), "correct horse battery", None, &context())
        .await;
    assert!(matches!(refused, Err(RecoveryError::JobsRunning(_))));
    assert!(fakes.restoring.holding().await.is_none(), "let go of when refused");
}
