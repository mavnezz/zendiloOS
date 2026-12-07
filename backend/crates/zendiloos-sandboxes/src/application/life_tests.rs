use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, RequestContext};

use super::*;
use crate::application::BaseOnHost;
use crate::domain::{AgentKind, Folder, Power, Resources};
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

/// Installed, the storage on tank, base 1 ready.
fn ready() -> Fakes {
    let fakes = Fakes::default();
    fakes.host.set_up();
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 1, ready: true, bytes: 1, clones: 0 });
    fakes
}

fn new_sandbox(name: &str) -> NewSandbox {
    NewSandbox {
        name: name.into(),
        agent: AgentKind::ClaudeCode,
        account: None,
        folder: Some(Folder { share_id: 7, path: "/website/".into(), read_only: false }),
        resources: Resources::default(),
        autostart: false,
        keys: Default::default(),
        run_at_start: String::new(),
    }
}

/// A sandbox made, its job done.
async fn made(fakes: &Fakes, use_cases: &Sandboxes, name: &str) -> String {
    let (view, job) = use_cases.create(new_sandbox(name), &alice(), &context()).await.unwrap();
    assert_eq!(finished(fakes, &job).await.state, JobState::Succeeded);
    view.sandbox.id
}

async fn started(fakes: &Fakes, use_cases: &Sandboxes, id: &str) -> Job {
    let job = use_cases.start(id, &alice(), &context()).await.unwrap();
    finished(fakes, &job).await
}

#[tokio::test]
async fn a_sandbox_is_made_in_a_job_from_the_newest_base() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 3, ready: true, bytes: 1, clones: 0 });
    let (view, job) = use_cases.create(new_sandbox("website"), &alice(), &context()).await.unwrap();
    assert_eq!((job.kind.as_str(), job.target.as_deref()), ("sandboxes.create", Some("website")));
    assert_eq!(view.power, Power::Creating);
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let sandbox = fakes.sandboxes.0.lock().unwrap().get(&view.sandbox.id).cloned().unwrap();
    assert_eq!(sandbox.record, crate::domain::Record::Ready);
    assert_eq!((sandbox.cid, sandbox.base), (1000, 3));
    assert_eq!(sandbox.account, "alice", "the administrator making it");
    assert_eq!(sandbox.folder.unwrap().path, "website");
    assert_eq!(fakes.runtime.calls(), [format!("create {}", sandbox.id)]);
    assert_eq!(fakes.audit.actions(), ["sandboxes.create"]);
    // Its view: stopped, its share by name.
    let view = use_cases.get(&sandbox.id, &context()).await.unwrap();
    assert_eq!(view.power, Power::Stopped);
    assert_eq!(view.share.unwrap().name, "projects");
    // The next gets the next CID.
    let other = made(&fakes, &use_cases, "other").await;
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&other].cid, 1001);
}

#[tokio::test]
async fn what_a_sandbox_may_not_be_is_refused_before_anything_is_made() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let refused = |change: fn(&mut NewSandbox)| {
        let mut request = new_sandbox("website");
        change(&mut request);
        request
    };
    type Change = fn(&mut NewSandbox);
    let attempts: [(Change, &str); 6] = [
        (|r| r.name = "Web Site".into(), "Invalid"),
        (|r| r.folder.as_mut().unwrap().path = "/".into(), "Invalid"),
        (|r| r.folder.as_mut().unwrap().share_id = 8, "ShareNotFound"),
        (|r| r.account = Some("mallory".into()), "AccountUnknown"),
        (|r| r.resources.memory_mib = 512, "Invalid"),
        (|r| r.resources.vcpus = 9, "Invalid"),
    ];
    for (change, kind) in attempts {
        let error = use_cases.create(refused(change), &alice(), &context()).await.unwrap_err();
        assert!(format!("{error:?}").starts_with(kind), "{kind}: {error:?}");
    }
    made(&fakes, &use_cases, "website").await;
    assert!(matches!(
        use_cases.create(new_sandbox("website"), &alice(), &context()).await,
        Err(SandboxesError::NameTaken)
    ));
    // No base ready: none is made.
    let none = Fakes::default();
    none.host.set_up();
    assert!(matches!(
        sandboxes(&none).create(new_sandbox("website"), &alice(), &context()).await,
        Err(SandboxesError::NoBase)
    ));
}

#[tokio::test]
async fn a_sandbox_that_could_not_be_made_is_not_kept() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    fakes.runtime.fails.lock().unwrap().insert("create", "out of space".into());
    let (_, job) = use_cases.create(new_sandbox("website"), &alice(), &context()).await.unwrap();
    let done = finished(&fakes, &job).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(fakes.sandboxes.0.lock().unwrap().is_empty());
    assert_eq!(fakes.audit.0.lock().unwrap()[0].outcome, zendiloos_kernel::Outcome::Failure);
}

#[tokio::test]
async fn a_start_needs_the_relay_and_leaves_the_nas_its_memory() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    fakes.relay.absent.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(use_cases.start(&id, &alice(), &context()).await, Err(SandboxesError::RelayAbsent)));
    fakes.relay.absent.store(false, std::sync::atomic::Ordering::SeqCst);
    // 16 GiB: 1 for ZFS, 2 for the NAS, 10 given to VMs: no 4 left.
    *fakes.runtime.others_given.lock().unwrap() = 10 << 30;
    match use_cases.start(&id, &alice(), &context()).await {
        Err(SandboxesError::MemoryReserve(detail)) => {
            assert!(detail.contains("4096 MiB asked, 3072 MiB free"), "{detail}")
        }
        other => panic!("{other:?}"),
    }
    *fakes.runtime.others_given.lock().unwrap() = 9 << 30;
    let job = started(&fakes, &use_cases, &id).await;
    assert_eq!(job.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&format!("start {id}")));
    // The relay is told once the domain runs.
    assert_eq!(fakes.relay.last(), [(1000, id.clone())]);
    assert!(matches!(use_cases.start(&id, &alice(), &context()).await, Err(SandboxesError::Running)));
    let overview = use_cases.list(&context()).await.unwrap();
    assert_eq!((overview.running, overview.sandboxes_memory_bytes), (1, 4 << 30));
    assert_eq!(
        (overview.given_bytes, overview.host_memory_bytes, overview.reserve_bytes),
        (13 << 30, 16 << 30, 3 << 30)
    );
    assert!(overview.relay);
}

#[tokio::test]
async fn a_guest_that_never_says_ready_fails_the_start_and_shows_why() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    fakes.terminals.not_ready.store(true, std::sync::atomic::Ordering::SeqCst);
    let job = started(&fakes, &use_cases, &id).await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.error.unwrap().code, "sandbox_not_ready");
    let view = use_cases.get(&id, &context()).await.unwrap();
    assert_eq!(view.power, Power::Running, "it runs on, its log to look at");
    assert!(view.problem.is_some());
    assert!(use_cases.serial_log(&id, &context()).await.unwrap().contains("multi-user"));
    // Stopped, the problem goes.
    let job = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(use_cases.get(&id, &context()).await.unwrap().problem.is_none());
}

#[tokio::test]
async fn a_relay_that_refuses_takes_the_sandbox_down_again() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    *fakes.relay.refuses.lock().unwrap() = Some("bad request".into());
    let job = started(&fakes, &use_cases, &id).await;
    assert_eq!(job.error.unwrap().code, "sandbox_relay_absent");
    assert_eq!(fakes.runtime.state(&id).as_deref(), Some("shut off"));
}

#[tokio::test]
async fn a_stop_leaves_the_relays_set_and_ends_the_terminal() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let other = made(&fakes, &use_cases, "other").await;
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    assert_eq!(started(&fakes, &use_cases, &other).await.state, JobState::Succeeded);
    assert_eq!(fakes.relay.last().len(), 2);
    let job = use_cases.stop(&id, false, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&format!("stop {id}")));
    assert_eq!(fakes.relay.last(), [(1001, other)]);
    assert_eq!(*fakes.terminals.forgotten.lock().unwrap(), std::slice::from_ref(&id));
    assert!(fakes.sandboxes.0.lock().unwrap()[&id].stopped_at.is_some());
    let actions = fakes.audit.actions();
    assert_eq!(actions.iter().filter(|action| **action == "sandboxes.stop").count(), 1);
    // A restart in one job: stopped and started again.
    let job = use_cases.restart(&id, &alice(), &context()).await.unwrap();
    assert_eq!(
        (job.kind.as_str(), finished(&fakes, &job).await.state),
        ("sandboxes.restart", JobState::Succeeded)
    );
    assert_eq!(fakes.relay.last().len(), 2);
}

#[tokio::test]
async fn a_start_that_waits_for_its_guest_gives_way_to_a_stop() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let other = made(&fakes, &use_cases, "other").await;
    assert_eq!(started(&fakes, &use_cases, &other).await.state, JobState::Succeeded);
    fakes.terminals.slow.store(true, std::sync::atomic::Ordering::SeqCst);
    let starting = use_cases.start(&id, &alice(), &context()).await.unwrap();
    for _ in 0..1000 {
        if use_cases.get(&id, &context()).await.unwrap().busy == Some(BOOTING) {
            break;
        }
        tokio::task::yield_now().await;
    }
    let view = use_cases.get(&id, &context()).await.unwrap();
    assert_eq!(
        (view.power, view.busy),
        (Power::Running, Some(BOOTING)),
        "its domain runs, its guest not yet"
    );
    assert_eq!(fakes.relay.last().len(), 2);
    // Neither a start, a restart nor a reset meanwhile; a stop, also forced.
    assert!(matches!(use_cases.restart(&id, &alice(), &context()).await, Err(SandboxesError::Busy(BOOTING))));
    let stopping = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    let start = finished(&fakes, &starting).await;
    assert_eq!((start.state, start.error.unwrap().code.as_str()), (JobState::Failed, "sandbox_stopped"));
    assert_eq!(finished(&fakes, &stopping).await.state, JobState::Succeeded);
    // Nothing of the start is left: its domain and units, its CID in the
    // relay's set, its terminal, a problem shown.
    assert!(fakes.runtime.calls().contains(&format!("force-stop {id}")));
    assert_eq!(fakes.runtime.state(&id).as_deref(), Some("shut off"));
    assert_eq!(fakes.relay.last(), [(1001, other)]);
    assert!(fakes.terminals.forgotten.lock().unwrap().contains(&id));
    let view = use_cases.get(&id, &context()).await.unwrap();
    assert_eq!((view.power, view.busy, view.problem), (Power::Stopped, None, None));
    // Started again, it waits again and may be stopped again.
    fakes.terminals.slow.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
}

#[tokio::test]
async fn the_relay_ends_with_the_set_taken_last() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    lock(&use_cases.life().running).insert("0a1b2c3d4e5f".into(), 1000);
    // The first set is slow to reach the relay; the sandbox stops meanwhile.
    *fakes.relay.slow_next.lock().unwrap() = Some(Duration::from_millis(100));
    let first = {
        let use_cases = use_cases.clone();
        tokio::spawn(async move { use_cases.tell_relay().await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    lock(&use_cases.life().running).clear();
    use_cases.tell_relay().await.unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(*fakes.relay.sets.lock().unwrap(), [vec![(1000, "0a1b2c3d4e5f".to_owned())], vec![]]);
    assert_eq!(fakes.relay.last(), []);
}

#[tokio::test]
async fn a_cid_the_relay_may_still_hold_is_never_given_again() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    // The relay is gone while the sandbox is removed: its set keeps 1000.
    fakes.relay.absent.store(true, std::sync::atomic::Ordering::SeqCst);
    let job = use_cases.remove(&id, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.sandboxes.0.lock().unwrap().is_empty());
    let next = made(&fakes, &use_cases, "next").await;
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&next].cid, 1001);
    // Told the set without it, 1000 is free again.
    fakes.relay.absent.store(false, std::sync::atomic::Ordering::SeqCst);
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.relay.last(), []);
    let after = made(&fakes, &use_cases, "after").await;
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&after].cid, 1000);
}

#[tokio::test]
async fn removing_wants_the_name_and_leaves_nothing() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert!(matches!(
        use_cases.remove(&id, "web", &alice(), &context()).await,
        Err(SandboxesError::ConfirmationMismatch)
    ));
    // The storage is not taken off its pool while a sandbox is there.
    match use_cases.remove_storage(&alice(), &context()).await {
        Err(SandboxesError::StorageInUse(held)) => assert!(held.contains(&"website".to_owned()), "{held:?}"),
        other => panic!("{other:?}"),
    }
    let job = use_cases.remove(&id, " website ", &alice(), &context()).await.unwrap();
    assert_eq!(job.kind, "sandboxes.remove");
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&format!("remove {id}")));
    assert!(fakes.sandboxes.0.lock().unwrap().is_empty());
    assert!(fakes.audit.actions().contains(&"sandboxes.remove"));
}

#[tokio::test]
async fn resources_and_the_folder_change_only_while_stopped() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let sandbox = fakes.sandboxes.0.lock().unwrap()[&id].clone();
    let change = |name: &str, resources: Resources| SandboxChange {
        name: name.into(),
        agent: AgentKind::Codex,
        account: "bob".into(),
        folder: sandbox.folder.clone(),
        resources,
        autostart: true,
        keys: Default::default(),
        run_at_start: String::new(),
    };
    let mut bigger = sandbox.resources;
    bigger.home_gib = 16;
    let view = use_cases.edit(&id, change("website", bigger), &alice(), &context()).await.unwrap();
    assert_eq!(
        (view.sandbox.account.as_str(), view.sandbox.agent, view.sandbox.autostart),
        ("bob", AgentKind::Codex, true)
    );
    assert_eq!(view.sandbox.resources.home_gib, 16);
    assert!(fakes.runtime.calls().contains(&format!("define {id}")));
    // Disks never shrink.
    assert!(matches!(
        use_cases.edit(&id, change("website", sandbox.resources), &alice(), &context()).await,
        Err(SandboxesError::Invalid(_))
    ));
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    let mut more = bigger;
    more.memory_mib = 8192;
    assert!(matches!(
        use_cases.edit(&id, change("website", more), &alice(), &context()).await,
        Err(SandboxesError::Running)
    ));
    // Its name, while it runs: for the next start.
    let view = use_cases.edit(&id, change("site", bigger), &alice(), &context()).await.unwrap();
    assert_eq!(view.sandbox.name, "site");
    made(&fakes, &use_cases, "other").await;
    assert!(matches!(
        use_cases.edit(&id, change("other", bigger), &alice(), &context()).await,
        Err(SandboxesError::NameTaken)
    ));
    assert_eq!(fakes.audit.actions().iter().filter(|action| **action == "sandboxes.edit").count(), 2);
}

#[tokio::test]
async fn a_reset_takes_the_newest_base_while_stopped() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    assert!(matches!(use_cases.reset(&id, &alice(), &context()).await, Err(SandboxesError::Running)));
    let job = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 2, ready: true, bytes: 1, clones: 0 });
    let job = use_cases.reset(&id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&format!("reset {id} base-2")));
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&id].base, 2);
    assert!(fakes.audit.actions().contains(&"sandboxes.reset"));
}

#[tokio::test]
async fn one_job_at_a_time_works_on_a_sandbox() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let _busy = use_cases.take(&id, "starting").unwrap();
    assert!(matches!(
        use_cases.start(&id, &alice(), &context()).await,
        Err(SandboxesError::Busy("starting"))
    ));
    assert_eq!(use_cases.get(&id, &context()).await.unwrap().busy, Some("starting"));
}

#[tokio::test]
async fn sandboxes_that_start_or_stop_by_themselves_are_followed() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    // Started by the agent with the NAS: the relay is told.
    fakes.runtime.states.lock().unwrap().insert(id.clone(), "running".into());
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.relay.last(), [(1000, id.clone())]);
    // Powered off from inside: what it left goes, the relay forgets it.
    fakes.runtime.states.lock().unwrap().insert(id.clone(), "shut off".into());
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.relay.last(), []);
    assert!(fakes.runtime.calls().contains(&format!("force-stop {id}")));
    assert_eq!(*fakes.terminals.forgotten.lock().unwrap(), [id]);
}

#[tokio::test]
async fn a_terminals_windows_reach_a_running_sandbox() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert!(matches!(
        use_cases.open_terminal(&id, 80, 24, "main", &alice(), &context()).await,
        Err(SandboxesError::NotRunning)
    ));
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    let mut terminal = use_cases.open_terminal(&id, 120, 40, "main", &alice(), &context()).await.unwrap();
    assert_eq!(terminal.name, "website");
    terminal.window.input.send(WindowInput::Data(b"ls\n".to_vec())).await.unwrap();
    assert_eq!(terminal.window.output.recv().await, Some(WindowOutput::Data(b"ls\n".to_vec())));
    assert_eq!(fakes.terminals.opened.lock().unwrap()[0], (id.clone(), 120, 40, "main".to_owned()));
    assert!(fakes.audit.actions().contains(&"sandboxes.terminal"));
    let mut open = vec![terminal];
    for _ in 1..WINDOWS_PER_SANDBOX {
        open.push(use_cases.open_terminal(&id, 80, 24, "main", &alice(), &context()).await.unwrap());
    }
    assert!(matches!(
        use_cases.open_terminal(&id, 80, 24, "main", &alice(), &context()).await,
        Err(SandboxesError::Refused(_))
    ));
    open.pop();
    assert!(use_cases.open_terminal(&id, 80, 24, "main", &alice(), &context()).await.is_ok());
}

#[tokio::test]
async fn the_load_comes_from_two_looks() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    let first = use_cases.get(&id, &context()).await.unwrap().load.unwrap();
    assert_eq!((first.cpu_percent, first.memory_used_bytes), (None, Some(1 << 30)));
    assert_eq!(use_cases.using_share(7).await.unwrap(), ["website"]);
    assert!(use_cases.using_share(8).await.unwrap().is_empty());
}
