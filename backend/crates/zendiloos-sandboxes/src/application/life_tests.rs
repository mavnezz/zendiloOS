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
    let job = use_cases.remove(&id, "website", false, &alice(), &context()).await.unwrap();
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
        use_cases.remove(&id, "web", false, &alice(), &context()).await,
        Err(SandboxesError::ConfirmationMismatch)
    ));
    // The storage is not taken off its pool while a sandbox is there.
    match use_cases.remove_storage(false, &alice(), &context()).await {
        Err(SandboxesError::StorageInUse(held)) => assert!(held.contains(&"website".to_owned()), "{held:?}"),
        other => panic!("{other:?}"),
    }
    let job = use_cases.remove(&id, " website ", false, &alice(), &context()).await.unwrap();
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
        keys: None,
        run_at_start: None,
        checkpoints_keep: None,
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

/// What is opened to a sandbox is kept, and taken by the relay at once
/// while it runs, with the ports of the NAS's own services.
#[tokio::test]
async fn openings_are_kept_defined_and_told_the_relay_at_once() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let texts = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
    let view = use_cases
        .set_openings(
            &id,
            &texts(&["192.168.1.20", "192.168.1.77/24", "192.168.1.20 "]),
            &alice(),
            &context(),
        )
        .await
        .unwrap();
    let written: Vec<String> = view.sandbox.openings.iter().map(ToString::to_string).collect();
    assert_eq!(written, ["192.168.1.20", "192.168.1.0/24"]);
    assert!(
        view.openings_in_force && fakes.relay.told.lock().unwrap().is_empty(),
        "stopped: nothing to tell"
    );
    // Running: the relay takes them at once, the NAS's services with them.
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    let told = fakes.relay.last_told();
    assert_eq!(told[0].open, view.sandbox.openings);
    let view =
        use_cases.set_openings(&id, &texts(&["10.20.30.79:5432"]), &alice(), &context()).await.unwrap();
    let told = fakes.relay.last_told();
    assert_eq!(told[0].open, view.sandbox.openings);
    assert_eq!(told[0].open[0].to_string(), "10.20.30.79:5432");
    assert_eq!(fakes.relay.services.lock().unwrap().last().unwrap(), &[22, 80, 443]);
    // What no opening can be is refused, and nothing changes.
    for wrong in [&["127.0.0.1:5432"][..], &["nas.local"], &["10.0.0.0/7"]] {
        assert!(matches!(
            use_cases.set_openings(&id, &texts(wrong), &alice(), &context()).await,
            Err(SandboxesError::Invalid(_))
        ));
    }
    let many: Vec<String> = (0..=64).map(|i| format!("10.0.{i}.1")).collect();
    assert!(matches!(
        use_cases.set_openings(&id, &many, &alice(), &context()).await,
        Err(SandboxesError::Invalid(_))
    ));
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&id].openings, view.sandbox.openings);
    // None: closed again only once the relay took it, which is said.
    *fakes.relay.refuses.lock().unwrap() = Some("busy".into());
    let view = use_cases.set_openings(&id, &[], &alice(), &context()).await.unwrap();
    assert!(view.sandbox.openings.is_empty() && !view.openings_in_force);
    // Looked at again (another page, a reload), it still says so.
    assert!(!use_cases.get(&id, &context()).await.unwrap().openings_in_force);
    assert!(!fakes.relay.last_told()[0].open.is_empty(), "still open there");
    *fakes.relay.refuses.lock().unwrap() = None;
    let view = use_cases.set_openings(&id, &[], &alice(), &context()).await.unwrap();
    assert!(
        view.openings_in_force && fakes.relay.last_told()[0].open.is_empty(),
        "asked again as it is, told again"
    );
    assert_eq!(fakes.audit.actions().iter().filter(|action| **action == "sandboxes.openings").count(), 4);
    assert!(matches!(
        use_cases.set_openings("000000000000", &[], &alice(), &context()).await,
        Err(SandboxesError::NotFound)
    ));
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

/// What the checks of a change read holds until it is made: nothing else
/// changes the sandbox in between.
#[tokio::test]
async fn a_change_holds_the_sandbox_from_its_first_look_on() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    let sandbox = fakes.sandboxes.0.lock().unwrap()[&id].clone();
    let hold = Arc::new(tokio::sync::Notify::new());
    *fakes.accounts.1.lock().unwrap() = Some(Arc::clone(&hold));
    let editing = {
        let (use_cases, id) = (use_cases.clone(), id.clone());
        let change = SandboxChange {
            name: "site".into(),
            agent: sandbox.agent,
            account: sandbox.account,
            folder: sandbox.folder,
            resources: sandbox.resources,
            autostart: false,
            keys: None,
            run_at_start: None,
            checkpoints_keep: None,
        };
        tokio::spawn(async move { use_cases.edit(&id, change, &alice(), &context()).await })
    };
    while fakes.accounts.1.lock().unwrap().is_some() {
        tokio::task::yield_now().await;
    }
    let openings = ["192.168.1.20".to_owned()];
    assert!(matches!(
        use_cases.set_openings(&id, &openings, &alice(), &context()).await,
        Err(SandboxesError::Busy("changing"))
    ));
    assert!(matches!(
        use_cases.start(&id, &alice(), &context()).await,
        Err(SandboxesError::Busy("changing"))
    ));
    hold.notify_one();
    editing.await.unwrap().unwrap();
    use_cases.set_openings(&id, &openings, &alice(), &context()).await.unwrap();
    let kept = fakes.sandboxes.0.lock().unwrap()[&id].clone();
    assert_eq!((kept.name.as_str(), kept.openings.len()), ("site", 1), "neither undid the other");
}

/// A look taken before a sandbox was started again does not stop it.
#[tokio::test]
async fn an_old_look_never_stops_a_sandbox_that_runs() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    *fakes.runtime.stale_states.lock().unwrap() = Some([(id.clone(), "shut off".to_owned())].into());
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.runtime.state(&id).as_deref(), Some("running"));
    assert!(!fakes.runtime.calls().contains(&format!("force-stop {id}")));
    assert_eq!(fakes.relay.last(), [(1000, id)]);
}

/// Paused (its storage was full), it counts as running and is let go on.
#[tokio::test]
async fn a_paused_sandbox_is_shown_so_and_goes_on() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    assert!(matches!(use_cases.resume(&id, &alice(), &context()).await, Err(SandboxesError::NotPaused)));
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    fakes.runtime.states.lock().unwrap().insert(id.clone(), "paused".into());
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.relay.last(), [(1000, id.clone())], "the relay keeps it");
    let overview = use_cases.list(&context()).await.unwrap();
    assert_eq!((overview.sandboxes[0].power, overview.running), (Power::Paused, 1));
    assert!(matches!(use_cases.start(&id, &alice(), &context()).await, Err(SandboxesError::Running)));
    assert!(matches!(use_cases.reset(&id, &alice(), &context()).await, Err(SandboxesError::Running)));
    assert!(matches!(
        use_cases.open_terminal(&id, 80, 24, "main", &alice(), &context()).await,
        Err(SandboxesError::NotRunning)
    ));
    use_cases.resume(&id, &alice(), &context()).await.unwrap();
    assert_eq!(use_cases.get(&id, &context()).await.unwrap().power, Power::Running);
    assert_eq!(fakes.audit.actions().last(), Some(&"sandboxes.resume"));
}

/// What the host has and no record knows (made after the configuration was
/// backed up that was restored) is listed, stopped and removed; its CID is
/// not given again.
#[tokio::test]
async fn sandboxes_no_record_knows_are_listed_and_can_be_stopped_and_removed() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    fakes.runtime.kept.lock().unwrap().extend([
        KeptOnHost { id: id.clone(), cid: 1000, name: Some("website".into()) },
        KeptOnHost { id: "0a1b2c3d4e5f".into(), cid: 1001, name: Some("later".into()) },
    ]);
    fakes.runtime.states.lock().unwrap().insert("0a1b2c3d4e5f".into(), "running".into());
    fakes.runtime.states.lock().unwrap().insert("ffffffffffff".into(), "shut off".into());
    let overview = use_cases.list(&context()).await.unwrap();
    let found: Vec<_> =
        overview.unrecorded.iter().map(|found| (found.called().to_owned(), found.power)).collect();
    assert_eq!(found, [("ffffffffffff".to_owned(), Power::Stopped), ("later".to_owned(), Power::Running)]);
    assert_eq!(overview.sandboxes.len(), 1);
    let next = made(&fakes, &use_cases, "next").await;
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&next].cid, 1002);
    // Never one that is recorded.
    assert!(matches!(
        use_cases.stop_unrecorded(&id, &alice(), &context()).await,
        Err(SandboxesError::NotFound)
    ));
    let job = use_cases.stop_unrecorded("0a1b2c3d4e5f", &alice(), &context()).await.unwrap();
    assert_eq!((job.kind.as_str(), job.target.as_deref()), ("sandboxes.stop", Some("later")));
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&"stop-unrecorded 0a1b2c3d4e5f".to_owned()));
    assert!(matches!(
        use_cases.remove_unrecorded("0a1b2c3d4e5f", "website", false, &alice(), &context()).await,
        Err(SandboxesError::ConfirmationMismatch)
    ));
    let job =
        use_cases.remove_unrecorded("0a1b2c3d4e5f", "later", false, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let job = use_cases
        .remove_unrecorded("ffffffffffff", "ffffffffffff", false, &alice(), &context())
        .await
        .unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(use_cases.list(&context()).await.unwrap().unrecorded.is_empty());
    assert!(fakes.sandboxes.0.lock().unwrap().contains_key(&id));
}

/// With its storage's pool gone for good, a sandbox goes without its
/// disks, and the storage can be let go of after it.
#[tokio::test]
async fn a_pool_gone_for_good_keeps_neither_its_sandboxes_nor_the_storage() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    use_cases.plugin(&context()).await.unwrap();
    let id = made(&fakes, &use_cases, "website").await;
    // Not imported: what is on it is not known, and it may come back.
    fakes.host.pools.lock().unwrap().retain(|pool| pool.storage.pool != "tank");
    {
        let mut facts = fakes.host.facts.lock().unwrap();
        facts.bases.clear();
        facts.bases_known = false;
    }
    let missing = |found: &SandboxesError| matches!(found, SandboxesError::StorageMissing(Some(pool)) if pool == "tank");
    let storage = use_cases.remove_storage(true, &alice(), &context()).await.unwrap_err();
    assert!(missing(&storage), "{storage:?}");
    let sandbox = use_cases.remove(&id, "website", true, &alice(), &context()).await.unwrap_err();
    assert!(missing(&sandbox), "{sandbox:?}");
    // On no disk here, which one unplugged is not either: gone once said so.
    fakes.lost.0.lock().unwrap().insert("tank".into());
    let unsaid = use_cases.remove(&id, "website", false, &alice(), &context()).await.unwrap_err();
    assert!(missing(&unsaid), "{unsaid:?}");
    let unsaid = use_cases.remove_storage(false, &alice(), &context()).await.unwrap_err();
    assert!(missing(&unsaid), "{unsaid:?}");
    match use_cases.remove_storage(true, &alice(), &context()).await {
        Err(SandboxesError::StorageInUse(held)) => assert_eq!(held, ["website"], "a base is no reason"),
        other => panic!("{other:?}"),
    }
    let job = use_cases.remove(&id, "website", true, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(fakes.runtime.calls().contains(&format!("remove-gone {id}")));
    use_cases.remove_storage(true, &alice(), &context()).await.unwrap();
    assert_eq!(*fakes.settings.0.lock().unwrap(), None);
    assert!(fakes.bases.0.lock().unwrap().is_empty());
    // On a NAS installed afresh the host never had it: the setting goes.
    *fakes.settings.0.lock().unwrap() = Some(Storage { pool: "tank".into(), volume: 1 });
    use_cases.remove_storage(true, &alice(), &context()).await.unwrap();
    assert_eq!(*fakes.settings.0.lock().unwrap(), None);
    assert_eq!(*fakes.host.storage_removed.lock().unwrap(), 1);
}

// Checkpoints.

/// A sandbox on a read-write folder, made and started once (its start's
/// checkpoint taken), then stopped.
async fn with_checkpoint(fakes: &Fakes, use_cases: &Sandboxes) -> String {
    let id = made(fakes, use_cases, "website").await;
    assert_eq!(started(fakes, use_cases, &id).await.state, JobState::Succeeded);
    let job = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    assert_eq!(finished(fakes, &job).await.state, JobState::Succeeded);
    id
}

#[tokio::test]
async fn a_start_takes_a_checkpoint_of_a_read_write_folder_and_keeps_the_newest() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let view = use_cases.checkpoints(&id, &context()).await.unwrap();
    assert_eq!(view.checkpoints.len(), 1);
    assert_eq!(view.checkpoints[0].why, Some(crate::domain::CheckpointWhy::Start));
    assert!(view.at_start && view.keep == 10);
    assert_eq!(view.folder.as_deref(), Some("website"));
    let audit = fakes.audit.0.lock().unwrap().clone();
    let checkpoint = audit.iter().find(|entry| entry.action == "sandboxes.checkpoint").unwrap();
    assert_eq!(checkpoint.target.as_deref(), Some(format!("website@{}", view.checkpoints[0].label).as_str()));
    // For whom started it.
    assert_eq!(checkpoint.actor.as_deref(), Some("alice"));
    // Another sandbox's and the share's own stay whatever this one keeps.
    let other = fakes.runtime.checkpoints.add("0a1b2c3d4e6f", Some(crate::domain::CheckpointWhy::Hand));
    // Kept: 3; a fourth by hand lets go of the oldest of its own alone.
    let sandbox = fakes.sandboxes.0.lock().unwrap()[&id].clone();
    let change = SandboxChange {
        name: sandbox.name.clone(),
        agent: sandbox.agent,
        account: sandbox.account.clone(),
        folder: sandbox.folder.clone(),
        resources: sandbox.resources,
        autostart: false,
        keys: Some(Default::default()),
        run_at_start: Some(String::new()),
        checkpoints_keep: Some(3),
    };
    use_cases.edit(&id, change.clone(), &alice(), &context()).await.unwrap();
    let first = fakes.runtime.checkpoints.labels(&id)[0].clone();
    for _ in 0..3 {
        use_cases.checkpoint_now(&id, &alice(), &context()).await.unwrap();
    }
    let mine = fakes.runtime.checkpoints.labels(&id);
    assert_eq!(mine.len(), 3);
    assert!(!mine.contains(&first), "the oldest went");
    assert!(fakes.runtime.checkpoints.labels("0a1b2c3d4e6f").contains(&other), "never another's");
    // Fewer kept: the oldest go at once.
    use_cases
        .edit(&id, SandboxChange { checkpoints_keep: Some(1), ..change.clone() }, &alice(), &context())
        .await
        .unwrap();
    assert_eq!(fakes.runtime.checkpoints.labels(&id).len(), 1);
    assert!(matches!(
        use_cases
            .edit(&id, SandboxChange { checkpoints_keep: Some(0), ..change }, &alice(), &context())
            .await,
        Err(SandboxesError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_checkpoint_of_a_start_that_then_failed_is_audited_and_its_old_ones_go() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    for _ in 0..9 {
        fakes.runtime.checkpoints.add(&id, Some(crate::domain::CheckpointWhy::Hand));
    }
    let oldest = fakes.runtime.checkpoints.labels(&id)[0].clone();
    // The agent took the start's checkpoint; then libvirt refused.
    fakes.runtime.fails.lock().unwrap().insert("after-checkpoint", "libvirt refused".into());
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Failed);
    let mine = fakes.runtime.checkpoints.labels(&id);
    let taken = mine.last().unwrap().clone();
    assert_eq!(mine.len(), 10, "kept as after any checkpoint");
    assert!(!mine.contains(&oldest), "the oldest went");
    let audit = fakes.audit.0.lock().unwrap().clone();
    let entries: Vec<_> = audit.iter().filter(|entry| entry.action == "sandboxes.checkpoint").collect();
    assert_eq!(entries.len(), 2, "the first start's and the failed one's alone");
    assert_eq!(entries[1].target.as_deref(), Some(format!("website@{taken}").as_str()));
    assert_eq!(entries[1].actor.as_deref(), Some("alice"));
    // A start that failed before its checkpoint audits none.
    fakes.runtime.fails.lock().unwrap().insert("start", "no memory".into());
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Failed);
    assert_eq!(fakes.audit.actions().iter().filter(|action| **action == "sandboxes.checkpoint").count(), 2);
}

#[tokio::test]
async fn a_read_only_folder_takes_none_at_start_and_a_sandbox_without_one_has_none() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let mut request = new_sandbox("reader");
    request.folder.as_mut().unwrap().read_only = true;
    let (view, job) = use_cases.create(request, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(started(&fakes, &use_cases, &view.sandbox.id).await.state, JobState::Succeeded);
    let listed = use_cases.checkpoints(&view.sandbox.id, &context()).await.unwrap();
    assert!(listed.checkpoints.is_empty() && !listed.at_start);
    let mut request = new_sandbox("nothing");
    request.folder = None;
    let (view, job) = use_cases.create(request, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert!(use_cases.checkpoints(&view.sandbox.id, &context()).await.unwrap().share.is_none());
    assert!(matches!(
        use_cases.checkpoint_now(&view.sandbox.id, &alice(), &context()).await,
        Err(SandboxesError::NoFolder)
    ));
}

#[tokio::test]
async fn changes_are_of_its_own_checkpoints_capped() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    let changes = use_cases.changes(&id, &label, 2, &context()).await.unwrap();
    assert_eq!((changes.changes.len(), changes.total, changes.more), (2, 3, true));
    let all = use_cases.changes(&id, &label, 50_000, &context()).await.unwrap();
    assert_eq!(all.changes.len(), 3);
    assert!(fakes.runtime.checkpoints.calls().contains(&format!("changes {label} 1000")), "capped");
    let other = fakes.runtime.checkpoints.add("0a1b2c3d4e6f", None);
    assert!(matches!(use_cases.changes(&id, &other, 10, &context()).await, Err(SandboxesError::NotFound)));
}

#[tokio::test]
async fn undo_is_a_job_while_stopped_after_its_name_and_a_checkpoint_first() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    assert!(matches!(
        use_cases.undo(&id, &label, "wrong", &alice(), &context()).await,
        Err(SandboxesError::ConfirmationMismatch)
    ));
    let other = fakes.runtime.checkpoints.add("0a1b2c3d4e6f", None);
    assert!(matches!(
        use_cases.undo(&id, &other, "website", &alice(), &context()).await,
        Err(SandboxesError::NotFound)
    ));
    // Running: refused.
    assert_eq!(started(&fakes, &use_cases, &id).await.state, JobState::Succeeded);
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    assert!(matches!(
        use_cases.undo(&id, &label, "website", &alice(), &context()).await,
        Err(SandboxesError::Running)
    ));
    let job = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    let job = use_cases.undo(&id, &label, " website ", &alice(), &context()).await.unwrap();
    assert_eq!((job.kind.as_str(), job.target.as_deref()), ("sandboxes.undo", Some("website")));
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    let calls = fakes.runtime.checkpoints.calls();
    let before = calls.iter().position(|call| call == &format!("take {id} undo")).unwrap();
    let undo = calls.iter().position(|call| call == &format!("undo {id} {label}")).unwrap();
    assert!(before < undo, "{calls:?}");
    let audit = fakes.audit.0.lock().unwrap().clone();
    let undone = audit.iter().find(|entry| entry.action == "sandboxes.undo").unwrap();
    assert_eq!(undone.target.as_deref(), Some(format!("website@{label}").as_str()));
    // A failed copy back fails the job and is audited so.
    fakes.runtime.checkpoints.fails.lock().unwrap().insert("undo", "no space".into());
    let job = use_cases.undo(&id, &label, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    let audit = fakes.audit.0.lock().unwrap().clone();
    assert_eq!(
        audit.last().map(|entry| (entry.action, entry.outcome)),
        Some(("sandboxes.undo", zendiloos_kernel::Outcome::Failure))
    );
}

/// A copy back and a sandbox that writes in the same folder, around it or
/// in it exclude each other.
#[tokio::test]
async fn a_folder_is_not_copied_back_while_another_sandbox_writes_there() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    let mut inner = new_sandbox("inner");
    inner.folder.as_mut().unwrap().path = "website/src".into();
    let (view, job) = use_cases.create(inner, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    let inner = view.sandbox.id;
    assert_eq!(started(&fakes, &use_cases, &inner).await.state, JobState::Succeeded);
    match use_cases.undo(&id, &label, "website", &alice(), &context()).await {
        Err(SandboxesError::FolderBusy(name)) => assert_eq!(name, "inner"),
        other => panic!("{other:?}"),
    }
    let job = use_cases.stop(&inner, true, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    // While one is copied back, the other does not start.
    {
        let _undoing = use_cases.take(&id, UNDOING).unwrap();
        for refused in [
            use_cases.start(&inner, &alice(), &context()).await,
            use_cases.restart(&inner, &alice(), &context()).await,
        ] {
            assert!(matches!(refused, Err(SandboxesError::FolderBusy(_))), "{refused:?}");
        }
    }
    let job = use_cases.undo(&id, &label, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(started(&fakes, &use_cases, &inner).await.state, JobState::Succeeded);
}

/// What folder a sandbox without a record writes in is not known: nothing
/// is copied back while one runs.
#[tokio::test]
async fn a_folder_is_not_copied_back_while_a_sandbox_without_a_record_runs() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    fakes.runtime.kept.lock().unwrap().push(KeptOnHost {
        id: "0a1b2c3d4e5f".into(),
        cid: 1001,
        name: Some("later".into()),
    });
    fakes.runtime.states.lock().unwrap().insert("0a1b2c3d4e5f".into(), "running".into());
    match use_cases.undo(&id, &label, "website", &alice(), &context()).await {
        Err(SandboxesError::FolderBusy(name)) => assert_eq!(name, "later"),
        other => panic!("{other:?}"),
    }
    fakes.runtime.states.lock().unwrap().insert("0a1b2c3d4e5f".into(), "shut off".into());
    let job = use_cases.undo(&id, &label, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
}

/// Checkpoints that say a later time than now (the clock was ahead) go
/// before those taken since.
#[tokio::test]
async fn checkpoints_taken_with_the_clock_ahead_do_not_take_the_real_ones_places() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    for _ in 0..10 {
        fakes.runtime.checkpoints.add(&id, Some(crate::domain::CheckpointWhy::Start));
    }
    let real = {
        let mut found = fakes.runtime.checkpoints.found.lock().unwrap();
        for checkpoint in found.iter_mut().take(2) {
            checkpoint.taken_at = zendiloos_kernel::Timestamp::from_unix_seconds(1_700_000_000);
        }
        [found[0].label.clone(), found[1].label.clone()]
    };
    let taken = use_cases.checkpoint_now(&id, &alice(), &context()).await.unwrap();
    let kept = fakes.runtime.checkpoints.labels(&id);
    assert_eq!(kept.len(), 10);
    assert!(kept.contains(&real[0]) && kept.contains(&real[1]) && kept.contains(&taken.label), "{kept:?}");
}

#[tokio::test]
async fn an_undo_the_agent_refuses_leaves_no_checkpoint_behind() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = with_checkpoint(&fakes, &use_cases).await;
    let label = fakes.runtime.checkpoints.labels(&id)[0].clone();
    let before = fakes.audit.actions().iter().filter(|action| **action == "sandboxes.checkpoint").count();
    // Another copy back of its folder still runs (the agent restarted).
    fakes
        .runtime
        .checkpoints
        .refuses
        .lock()
        .unwrap()
        .insert("undo", "its folder is being copied back".into());
    let job = use_cases.undo(&id, &label, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    assert_eq!(fakes.runtime.checkpoints.labels(&id), [label.as_str()], "the undo's checkpoint went again");
    let calls = fakes.runtime.checkpoints.calls();
    assert!(calls.iter().any(|call| call.starts_with(&format!("release {id} "))), "{calls:?}");
    let audit = fakes.audit.0.lock().unwrap().clone();
    assert_eq!(audit.iter().filter(|entry| entry.action == "sandboxes.checkpoint").count(), before);
    assert_eq!(
        audit.last().map(|entry| (entry.action, entry.outcome)),
        Some(("sandboxes.undo", zendiloos_kernel::Outcome::Failure))
    );
    // One that failed on the way may have changed the folder: its
    // checkpoint stays, audited.
    fakes.runtime.checkpoints.fails.lock().unwrap().insert("undo", "no space".into());
    let job = use_cases.undo(&id, &label, "website", &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Failed);
    assert_eq!(fakes.runtime.checkpoints.labels(&id).len(), 2);
    assert_eq!(
        fakes.audit.actions().iter().filter(|action| **action == "sandboxes.checkpoint").count(),
        before + 1
    );
}

// A configuration restored onto a NAS installed afresh.

#[tokio::test]
async fn sandboxes_are_defined_again_where_their_disks_are_and_otherwise_can_only_be_removed() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let kept = made(&fakes, &use_cases, "website").await;
    let gone = made(&fakes, &use_cases, "scripts").await;
    // libvirt knows neither; the disks of one are on another pool.
    fakes.runtime.states.lock().unwrap().clear();
    fakes.runtime.disks_gone.lock().unwrap().insert(gone.clone());
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert_eq!((done.defined, done.missing, done.building), (vec!["website".to_owned()], 1, None));
    assert_eq!(fakes.runtime.state(&kept).as_deref(), Some("shut off"));
    assert!(fakes.audit.actions().contains(&"sandboxes.define_again"));
    let view = use_cases.get(&gone, &context()).await.unwrap();
    assert!(matches!(view.missing, Some(DomainMissing::Disks(_))), "{:?}", view.missing);
    assert!(use_cases.get(&kept, &context()).await.unwrap().missing.is_none());
    assert!(matches!(use_cases.start(&gone, &alice(), &context()).await, Err(SandboxesError::DisksMissing)));
    assert!(matches!(use_cases.reset(&gone, &alice(), &context()).await, Err(SandboxesError::DisksMissing)));
    // Only removed.
    let job = use_cases.remove(&gone, "scripts", false, &alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    // Again: what is there is left as it is.
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert!(done.defined.is_empty() && done.missing == 0);
}

#[tokio::test]
async fn a_base_the_configuration_had_is_built_again_once_the_storage_lacks_it() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    // The records know base 1; the storage (on another pool now) has none.
    use_cases.plugin(&context()).await.unwrap();
    fakes.host.facts.lock().unwrap().bases.clear();
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert_eq!(done.building, Some(2));
    let job = fakes.jobs.all().into_iter().find(|job| job.kind == "sandboxes.image").unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    // Built: not again.
    assert_eq!(use_cases.define_missing(&context()).await.unwrap().building, None);
    // No storage at all (its pool not imported): each says so, nothing built.
    let id = made(&fakes, &use_cases, "website").await;
    fakes.host.facts.lock().unwrap().storage = None;
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert_eq!((done.missing, done.building), (1, None));
    assert!(matches!(use_cases.get(&id, &context()).await.unwrap().missing, Some(DomainMissing::Storage(_))));
    match use_cases.start(&id, &alice(), &context()).await {
        Err(SandboxesError::StorageMissing(pool)) => assert_eq!(pool.as_deref(), Some("tank")),
        other => panic!("it only waits for its pool: {other:?}"),
    }
}

/// The storage is set up and its pool not imported: nothing on it is
/// known, so no base is built again and no sandbox given up.
#[tokio::test]
async fn a_pool_not_imported_yet_neither_builds_a_base_nor_gives_sandboxes_up() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    use_cases.plugin(&context()).await.unwrap();
    let id = made(&fakes, &use_cases, "website").await;
    let pools = std::mem::take(&mut *fakes.host.pools.lock().unwrap());
    let bases = {
        let mut facts = fakes.host.facts.lock().unwrap();
        facts.bases_known = false;
        std::mem::take(&mut facts.bases)
    };
    let refusal = "the pool tank is not imported".to_owned();
    fakes.runtime.fails.lock().unwrap().insert("define-again", refusal);
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert_eq!((done.missing, done.building), (1, None));
    assert_eq!(
        use_cases.get(&id, &context()).await.unwrap().missing,
        Some(DomainMissing::Storage(Some("tank".into())))
    );
    // Imported: as before.
    *fakes.host.pools.lock().unwrap() = pools;
    {
        let mut facts = fakes.host.facts.lock().unwrap();
        facts.bases_known = true;
        facts.bases = bases;
    }
    let done = use_cases.define_missing(&context()).await.unwrap();
    assert_eq!((done.missing, done.building), (0, None));
    assert_eq!(use_cases.get(&id, &context()).await.unwrap().missing, None);
}

#[tokio::test]
async fn one_started_with_the_nas_has_its_old_checkpoints_let_go_once_seen_running() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    for _ in 0..12 {
        fakes.runtime.checkpoints.add(&id, Some(crate::domain::CheckpointWhy::Start));
    }
    // The agent started it as the NAS started: no job of zendiloosd's.
    fakes.runtime.states.lock().unwrap().insert(id.clone(), "running".into());
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.runtime.checkpoints.labels(&id).len(), 10);
    // Its start's checkpoint audited, as the system's, and the start kept.
    let newest = fakes.runtime.checkpoints.found.lock().unwrap().last().cloned().unwrap();
    let audit = fakes.audit.0.lock().unwrap().clone();
    let entries: Vec<_> = audit.iter().filter(|entry| entry.action == "sandboxes.checkpoint").collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].target.as_deref(), Some(format!("website@{}", newest.label).as_str()));
    assert_eq!((entries[0].actor.as_deref(), entries[0].at), (None, newest.taken_at));
    assert_eq!(fakes.sandboxes.0.lock().unwrap()[&id].started_at, Some(newest.taken_at));
    // Seen again: nothing more to let go of, nothing asked again.
    let released = fakes.runtime.checkpoints.calls().len();
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.runtime.checkpoints.calls().len(), released);
    // zendiloosd started again: seen running anew, its start audited once.
    let again = sandboxes(&fakes);
    again.follow_once(&context()).await;
    assert_eq!(fakes.audit.actions().iter().filter(|action| **action == "sandboxes.checkpoint").count(), 1);
}

/// The NAS started with its clock behind: the checkpoint of that start says
/// an older time than all others, and stays all the same.
#[tokio::test]
async fn the_checkpoint_of_a_start_with_the_clock_behind_stays() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website").await;
    for _ in 0..12 {
        fakes.runtime.checkpoints.add(&id, Some(crate::domain::CheckpointWhy::Start));
    }
    let newest = {
        let mut found = fakes.runtime.checkpoints.found.lock().unwrap();
        let newest = found.last_mut().unwrap();
        newest.taken_at = zendiloos_kernel::Timestamp::from_unix_seconds(1_000);
        newest.label.clone()
    };
    fakes.runtime.states.lock().unwrap().insert(id.clone(), "running".into());
    use_cases.follow_once(&context()).await;
    let kept = fakes.runtime.checkpoints.labels(&id);
    assert!(kept.len() == 10 && kept.contains(&newest), "{kept:?}");
}
