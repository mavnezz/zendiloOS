use std::sync::Arc;

use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, RequestContext, Timestamp};

use super::*;
use crate::testing::{Fakes, sandboxes};

fn alice() -> Actor {
    Actor { account_id: 1, name: "alice".into() }
}

fn context() -> RequestContext {
    RequestContext::default()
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
async fn the_hardware_check_refuses_what_could_never_run_a_sandbox() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    let plugin = use_cases.plugin(&context()).await.unwrap();
    assert!(!plugin.facts.installed() && plugin.storage.is_none() && !plugin.ready());
    assert!(plugin.facts.architecture_supported() && !plugin.facts.memory_low());
    assert_eq!(plugin.pools.len(), 2);

    fakes.host.facts.lock().unwrap().kvm = false;
    assert!(matches!(use_cases.install(&alice(), &context()).await, Err(SandboxesError::NoKvm)));
    fakes.host.facts.lock().unwrap().architecture = "riscv64".into();
    match use_cases.install(&alice(), &context()).await {
        Err(SandboxesError::Architecture(architecture)) => assert_eq!(architecture, "riscv64"),
        other => panic!("{other:?}"),
    }
    // arm64 is offered: its `virt` machine needs no firmware.
    let mut facts = fakes.host.facts.lock().unwrap().clone();
    facts.architecture = "arm64".into();
    facts.memory_bytes = 4 << 30;
    assert!(facts.architecture_supported() && facts.memory_low());
    assert!(fakes.jobs.all().is_empty(), "nothing started");
}

#[tokio::test]
async fn installing_runs_in_a_job_and_brings_what_is_missing() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    let job = use_cases.install(&alice(), &context()).await.unwrap();
    assert_eq!(job.kind, "sandboxes.install");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(use_cases.plugin(&context()).await.unwrap().facts.installed());
    assert_eq!(fakes.audit.actions(), ["sandboxes.install"]);
    assert!(matches!(use_cases.install(&alice(), &context()).await, Err(SandboxesError::Installed)));
    // A package gone (installed by an earlier release): installing again.
    fakes.host.facts.lock().unwrap().missing = vec!["virtiofsd".into()];
    assert!(use_cases.install(&alice(), &context()).await.is_ok());
}

#[tokio::test]
async fn installing_again_brings_a_step_of_the_hosts_that_is_missing() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    fakes.host.set_up();
    assert!(matches!(use_cases.install(&alice(), &context()).await, Err(SandboxesError::Installed)));
    let missing: [fn(&mut HostFacts); 3] = [
        |facts| facts.relay_enabled = false,
        |facts| facts.qemu_folder_overridden = false,
        |facts| facts.ssh_generator_masked = false,
    ];
    for undo in missing {
        fakes.host.set_up();
        undo(&mut fakes.host.facts.lock().unwrap());
        let plugin = use_cases.plugin(&context()).await.unwrap();
        assert!(plugin.facts.installed() && !plugin.facts.host_prepared());
        let job = use_cases.install(&alice(), &context()).await.unwrap();
        assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
        assert!(use_cases.plugin(&context()).await.unwrap().facts.host_prepared());
    }
    // A release without the relay: nothing to enable, nothing missing.
    fakes.host.set_up();
    {
        let mut facts = fakes.host.facts.lock().unwrap();
        facts.relay = false;
        facts.relay_enabled = false;
        assert!(facts.host_prepared());
    }
    assert!(matches!(use_cases.install(&alice(), &context()).await, Err(SandboxesError::Installed)));
}

#[tokio::test]
async fn the_storage_goes_on_one_pool_in_a_job_and_is_kept() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    assert!(matches!(
        use_cases.set_up("tank", &alice(), &context()).await,
        Err(SandboxesError::NotInstalled)
    ));
    fakes.host.facts.lock().unwrap().missing.clear();
    assert!(matches!(
        use_cases.set_up("nope", &alice(), &context()).await,
        Err(SandboxesError::PoolNotFound)
    ));

    let job = use_cases.set_up("tank", &alice(), &context()).await.unwrap();
    assert_eq!((job.kind.as_str(), job.target.as_deref()), ("sandboxes.storage", Some("tank")));
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let tank = Storage { pool: "tank".into(), volume: 1 };
    assert_eq!(*fakes.settings.0.lock().unwrap(), Some(tank.clone()));
    assert_eq!(use_cases.plugin(&context()).await.unwrap().storage, Some(tank));
    assert_eq!(fakes.audit.actions(), ["sandboxes.storage"]);

    // One pool holds it; again on it repairs.
    match use_cases.set_up("cold", &alice(), &context()).await {
        Err(SandboxesError::StorageElsewhere(pool)) => assert_eq!(pool, "tank"),
        other => panic!("{other:?}"),
    }
    assert!(use_cases.set_up("tank", &alice(), &context()).await.is_ok());
}

#[tokio::test]
async fn a_base_is_built_in_a_job_with_its_log_and_numbered_on() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    fakes.host.facts.lock().unwrap().missing.clear();
    assert!(matches!(use_cases.build_base(&alice(), &context()).await, Err(SandboxesError::NotSetUp)));
    fakes.host.set_up();

    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    assert_eq!((job.kind.as_str(), job.target.as_deref()), ("sandboxes.image", Some("base-1")));
    let done = finished(&fakes, &job).await;
    assert_eq!(done.state, JobState::Succeeded);
    assert_eq!(done.output, ["I: downloading packages with apt...", "I: success in 214.3260 seconds"]);
    let plugin = use_cases.plugin(&context()).await.unwrap();
    assert!(plugin.ready());
    let base = &plugin.bases[0];
    assert!(base.newest && base.users.is_empty());
    assert_eq!(base.base.state, BaseState::Ready);
    assert_eq!(
        (base.base.debian.as_deref(), base.base.kernel.as_deref()),
        (Some("13.2"), Some("6.12.57+deb13-cloud-amd64"))
    );
    assert_eq!(base.base.bytes, Some(812 << 20));
    assert!(base.base.built_at.is_some());
    assert_eq!(fakes.audit.actions(), ["sandboxes.image"]);

    // Built again: the next number, the newest is that one.
    let again = use_cases.build_base(&alice(), &context()).await.unwrap();
    assert_eq!(again.target.as_deref(), Some("base-2"));
    finished(&fakes, &again).await;
    let plugin = use_cases.plugin(&context()).await.unwrap();
    let newest: Vec<(u32, bool)> = plugin.bases.iter().map(|view| (view.base.number, view.newest)).collect();
    assert_eq!(newest, [(1, false), (2, true)]);
}

#[tokio::test]
async fn one_build_at_a_time_and_a_failed_one_leaves_nothing() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    fakes.host.set_up();
    let hold = Arc::new(tokio::sync::Notify::new());
    *fakes.host.hold.lock().unwrap() = Some(hold.clone());
    *fakes.host.fails.lock().unwrap() = Some("mmdebstrap failed".into());

    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(use_cases.build_base(&alice(), &context()).await, Err(SandboxesError::Building)));
    let plugin = use_cases.plugin(&context()).await.unwrap();
    assert_eq!(plugin.building, Some(1));
    assert_eq!(plugin.bases[0].base.state, BaseState::Building, "shown while it is built");
    assert!(matches!(use_cases.remove_base(1, &alice(), &context()).await, Err(SandboxesError::Building)));

    hold.notify_one();
    let done = finished(&fakes, &job).await;
    assert_eq!(done.state, JobState::Failed);
    assert_eq!(done.error.and_then(|error| error.detail).as_deref(), Some("mmdebstrap failed"));
    let plugin = use_cases.plugin(&context()).await.unwrap();
    assert!(plugin.bases.is_empty() && plugin.building.is_none());
    assert!(fakes.bases.0.lock().unwrap().is_empty());

    // The next try takes the next number: a number is never used twice.
    *fakes.host.hold.lock().unwrap() = None;
    *fakes.host.fails.lock().unwrap() = None;
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    assert_eq!(job.target.as_deref(), Some("base-2"), "base-1 stays given, though nothing of it is left");
    finished(&fakes, &job).await;

    // Nor is the newest's once it is removed.
    use_cases.remove_base(2, &alice(), &context()).await.unwrap();
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    assert_eq!(job.target.as_deref(), Some("base-3"));
}

/// A look at the plugin while a build starts never takes the new build's
/// record for one a restart cut off.
#[tokio::test]
async fn a_build_that_starts_while_the_plugin_is_read_keeps_its_record() {
    let fakes = Arc::new(Fakes::default());
    let use_cases = sandboxes(&fakes);
    fakes.host.set_up();
    let held = Arc::new(tokio::sync::Notify::new());
    *fakes.host.hold.lock().unwrap() = Some(Arc::new(tokio::sync::Notify::new()));
    *fakes.bases.2.lock().unwrap() = Some(held.clone());

    // The page is read: its listing of the records waits.
    let reading = tokio::spawn({
        let use_cases = use_cases.clone();
        async move { use_cases.plugin(&context()).await.unwrap() }
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    // Meanwhile a build starts (or waits for the look to end).
    let starting = tokio::spawn({
        let use_cases = use_cases.clone();
        async move { use_cases.build_base(&alice(), &context()).await.unwrap() }
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    held.notify_one();
    reading.await.unwrap();
    let job = starting.await.unwrap();
    assert_eq!(job.target.as_deref(), Some("base-1"));
    let kept: Vec<(u32, BaseState)> =
        fakes.bases.0.lock().unwrap().values().map(|base| (base.number, base.state)).collect();
    assert_eq!(kept, [(1, BaseState::Building)], "the build's record stays");
    let plugin = use_cases.plugin(&context()).await.unwrap();
    assert_eq!(plugin.building, Some(1));
    assert_eq!(plugin.bases.len(), 1);
}

#[tokio::test]
async fn a_build_cut_off_by_a_restart_is_forgotten_or_taken_in() {
    let fakes = Fakes::default();
    fakes.host.set_up();
    let building = |number| Base {
        number,
        state: BaseState::Building,
        debian: None,
        kernel: None,
        bytes: None,
        started_at: Timestamp::from_unix_seconds(1),
        built_at: None,
    };
    // Cut off before the host had it: gone. Cut off after: kept as ready.
    fakes.bases.0.lock().unwrap().insert(1, building(1));
    fakes.bases.0.lock().unwrap().insert(2, building(2));
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 2, ready: true, bytes: 5, clones: 0 });
    // One the host has and the records not (a configuration from before).
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 3, ready: true, bytes: 7, clones: 0 });

    let plugin = sandboxes(&fakes).plugin(&context()).await.unwrap();
    let seen: Vec<(u32, BaseState, Option<u64>)> =
        plugin.bases.iter().map(|view| (view.base.number, view.base.state, view.base.bytes)).collect();
    assert_eq!(seen, [(2, BaseState::Ready, Some(5)), (3, BaseState::Ready, Some(7))]);
    assert_eq!(fakes.bases.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_storage_comes_off_its_pool_once_nothing_is_on_it() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    fakes.host.facts.lock().unwrap().missing.clear();
    assert!(matches!(
        use_cases.remove_storage(false, &alice(), &context()).await,
        Err(SandboxesError::NotSetUp)
    ));
    let job = use_cases.set_up("tank", &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;

    // Not while a base is there, nor while one is built.
    match use_cases.remove_storage(false, &alice(), &context()).await {
        Err(SandboxesError::StorageInUse(held)) => assert_eq!(held, ["base-1"]),
        other => panic!("{other:?}"),
    }
    use_cases.remove_base(1, &alice(), &context()).await.unwrap();
    let hold = Arc::new(tokio::sync::Notify::new());
    *fakes.host.hold.lock().unwrap() = Some(hold.clone());
    *fakes.host.fails.lock().unwrap() = Some("cut off".into());
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        use_cases.remove_storage(false, &alice(), &context()).await,
        Err(SandboxesError::Building)
    ));
    hold.notify_one();
    finished(&fakes, &job).await;
    assert_eq!(*fakes.host.storage_removed.lock().unwrap(), 0);

    use_cases.remove_storage(false, &alice(), &context()).await.unwrap();
    assert_eq!(*fakes.host.storage_removed.lock().unwrap(), 1);
    assert_eq!(*fakes.settings.0.lock().unwrap(), None, "no pool is held for it any more");
    assert_eq!(use_cases.plugin(&context()).await.unwrap().storage, None);
    assert!(fakes.audit.actions().contains(&"sandboxes.storage_remove"));
    // Then on another pool; the numbers given stay taken.
    *fakes.host.hold.lock().unwrap() = None;
    *fakes.host.fails.lock().unwrap() = None;
    let job = use_cases.set_up("cold", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    assert_eq!(job.target.as_deref(), Some("base-3"));
}

#[tokio::test]
async fn a_base_goes_only_once_no_sandbox_uses_it() {
    let fakes = Fakes::default();
    let use_cases = sandboxes(&fakes);
    fakes.host.set_up();
    let job = use_cases.build_base(&alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    assert!(matches!(use_cases.remove_base(7, &alice(), &context()).await, Err(SandboxesError::NotFound)));

    fakes.users.0.lock().unwrap().insert(1, vec!["website".into()]);
    match use_cases.remove_base(1, &alice(), &context()).await {
        Err(SandboxesError::BaseInUse(users)) => assert_eq!(users, ["website"]),
        other => panic!("{other:?}"),
    }
    assert!(use_cases.plugin(&context()).await.unwrap().bases[0].users == ["website"]);
    fakes.users.0.lock().unwrap().clear();

    use_cases.remove_base(1, &alice(), &context()).await.unwrap();
    assert_eq!(*fakes.host.removed.lock().unwrap(), [1]);
    assert!(use_cases.plugin(&context()).await.unwrap().bases.is_empty());
    assert_eq!(fakes.audit.actions(), ["sandboxes.image", "sandboxes.image_remove"]);
}
