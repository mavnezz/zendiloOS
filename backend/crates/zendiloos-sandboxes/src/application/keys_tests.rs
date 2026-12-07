//! The keys, the relay told them, the connection log and the agent's
//! installer, against the in-memory adapters.

use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, RequestContext};

use crate::application::{BaseOnHost, KeyEdit, NewKey, NewSandbox, SandboxChange, Sandboxes, SandboxesError};
use crate::domain::{
    AgentKind, AgentState, AgentStatus, Connection, KeyKind, LogEntry, LogQuery, Outcome, Power, Resources,
    SandboxKeys, Service,
};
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

fn ready() -> Fakes {
    let fakes = Fakes::default();
    fakes.host.set_up();
    fakes.host.facts.lock().unwrap().bases.push(BaseOnHost { number: 1, ready: true, bytes: 1, clones: 0 });
    fakes
}

fn new_sandbox(name: &str, keys: SandboxKeys) -> NewSandbox {
    NewSandbox {
        name: name.into(),
        agent: AgentKind::ClaudeCode,
        account: None,
        folder: None,
        resources: Resources::default(),
        autostart: false,
        keys,
        run_at_start: String::new(),
    }
}

async fn made(fakes: &Fakes, use_cases: &Sandboxes, name: &str, keys: SandboxKeys) -> String {
    let (view, job) = use_cases.create(new_sandbox(name, keys), &alice(), &context()).await.unwrap();
    assert_eq!(finished(fakes, &job).await.state, JobState::Succeeded);
    view.sandbox.id
}

async fn started(fakes: &Fakes, use_cases: &Sandboxes, id: &str) {
    let job = use_cases.start(id, &alice(), &context()).await.unwrap();
    assert_eq!(finished(fakes, &job).await.state, JobState::Succeeded);
}

fn key(name: &str, kind: KeyKind, secret: &str) -> NewKey {
    NewKey { name: name.into(), kind, secret: secret.into() }
}

fn change(use_cases_sandbox: &crate::domain::Sandbox, keys: SandboxKeys) -> SandboxChange {
    SandboxChange {
        name: use_cases_sandbox.name.clone(),
        agent: use_cases_sandbox.agent,
        account: use_cases_sandbox.account.clone(),
        folder: use_cases_sandbox.folder.clone(),
        resources: use_cases_sandbox.resources,
        autostart: use_cases_sandbox.autostart,
        keys,
        run_at_start: String::new(),
        checkpoints_keep: use_cases_sandbox.checkpoints_keep,
    }
}

#[tokio::test]
async fn keys_are_added_renamed_replaced_and_removed_never_with_their_secret_in_the_audit_log() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let added = use_cases
        .add_key(key("  Team  ", KeyKind::AnthropicApiKey, " sk-ant-api03-SECRET "), &alice(), &context())
        .await
        .unwrap();
    assert_eq!((added.key.name.as_str(), added.key.kind), ("Team", KeyKind::AnthropicApiKey));
    assert!(added.used_by.is_empty());
    let id = added.key.id;
    assert_eq!(fakes.keys.0.lock().unwrap()[&id].1.expose(), "sk-ant-api03-SECRET");
    // A name once, a secret that is one.
    let twice = use_cases.add_key(key("Team", KeyKind::OpenaiApiKey, "sk-x"), &alice(), &context()).await;
    assert!(matches!(twice, Err(SandboxesError::KeyNameTaken)));
    let bad =
        use_cases.add_key(key("Other", KeyKind::OpenaiApiKey, "sk with space"), &alice(), &context()).await;
    assert!(matches!(bad, Err(SandboxesError::Invalid(_))));
    let blank = use_cases.add_key(key(" ", KeyKind::OpenaiApiKey, "sk-x"), &alice(), &context()).await;
    assert!(matches!(blank, Err(SandboxesError::Invalid(_))));
    // Renamed: the secret stays.
    let renamed =
        use_cases.change_key(id, KeyEdit { name: "Claude".into(), secret: None }, &alice(), &context()).await;
    assert_eq!(renamed.unwrap().key.name, "Claude");
    assert_eq!(fakes.keys.0.lock().unwrap()[&id].1.expose(), "sk-ant-api03-SECRET");
    // Replaced.
    let edit = KeyEdit { name: "Claude".into(), secret: Some("sk-ant-api03-NEW".into()) };
    use_cases.change_key(id, edit, &alice(), &context()).await.unwrap();
    assert_eq!(fakes.keys.0.lock().unwrap()[&id].1.expose(), "sk-ant-api03-NEW");
    let gone =
        use_cases.change_key(99, KeyEdit { name: "x".into(), secret: None }, &alice(), &context()).await;
    assert!(matches!(gone, Err(SandboxesError::NotFound)));
    use_cases.remove_key(id, &alice(), &context()).await.unwrap();
    assert!(use_cases.keys().await.unwrap().is_empty());
    assert!(matches!(use_cases.remove_key(id, &alice(), &context()).await, Err(SandboxesError::NotFound)));
    let actions = fakes.audit.actions();
    assert_eq!(
        actions,
        // What is no key at all is refused before it is tried: not audited.
        [
            "sandboxes.key_add",
            "sandboxes.key_add",
            "sandboxes.key_rename",
            "sandboxes.key_replace",
            "sandboxes.key_remove"
        ]
    );
    let entries = format!("{:?}", fakes.audit.0.lock().unwrap());
    assert!(!entries.contains("SECRET") && !entries.contains("NEW"), "{entries}");
    assert!(entries.contains("Team → Claude"), "{entries}");
}

#[tokio::test]
async fn a_key_a_sandbox_uses_is_not_removed_and_each_goes_to_its_provider_only() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let anthropic = fakes.keys.add_key("Max", KeyKind::ClaudeToken, "sk-ant-oat01-SECRET");
    let openai = fakes.keys.add_key("Codex", KeyKind::OpenaiApiKey, "sk-proj-SECRET");
    // A key of the other provider, or none there: refused.
    let crossed = SandboxKeys { anthropic: Some(openai), openai: None };
    let refused = use_cases.create(new_sandbox("website", crossed), &alice(), &context()).await;
    assert!(matches!(refused, Err(SandboxesError::Invalid(message)) if message.contains("Codex")));
    let missing = SandboxKeys { anthropic: Some(42), openai: None };
    let refused = use_cases.create(new_sandbox("website", missing), &alice(), &context()).await;
    assert!(matches!(refused, Err(SandboxesError::KeyUnknown(42))));
    let keys = SandboxKeys { anthropic: Some(anthropic), openai: Some(openai) };
    let id = made(&fakes, &use_cases, "website", keys).await;
    let view = use_cases.get(&id, &context()).await.unwrap();
    let names: Vec<&str> = view.keys.iter().map(|key| key.name.as_str()).collect();
    assert_eq!(names, ["Codex", "Max"]);
    let listed = use_cases.keys().await.unwrap();
    assert!(listed.iter().all(|view| view.used_by == ["website"]), "{listed:?}");
    match use_cases.remove_key(anthropic, &alice(), &context()).await {
        Err(SandboxesError::KeyInUse(users)) => assert_eq!(users, ["website"]),
        other => panic!("{other:?}"),
    }
    assert_eq!(fakes.keys.0.lock().unwrap().len(), 2);
    assert_eq!(fakes.audit.0.lock().unwrap().last().unwrap().outcome, zendiloos_kernel::Outcome::Failure);
}

#[tokio::test]
async fn the_relay_gets_a_running_sandboxs_keys_and_every_change_of_them_at_once() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let token = fakes.keys.add_key("Max", KeyKind::ClaudeToken, "sk-ant-oat01-FIRST");
    let api = fakes.keys.add_key("API", KeyKind::AnthropicApiKey, "sk-ant-api03-OTHER");
    let id = made(&fakes, &use_cases, "website", SandboxKeys { anthropic: Some(token), openai: None }).await;
    let other = made(&fakes, &use_cases, "other", SandboxKeys::default()).await;
    started(&fakes, &use_cases, &id).await;
    started(&fakes, &use_cases, &other).await;
    let told = fakes.relay.last_told();
    let website = told.iter().find(|sandbox| sandbox.id == id).unwrap();
    let given = website.anthropic.as_ref().unwrap();
    assert_eq!((given.kind, given.secret.expose()), (KeyKind::ClaudeToken, "sk-ant-oat01-FIRST"));
    assert!(website.openai.is_none());
    let bare = told.iter().find(|sandbox| sandbox.id == other).unwrap();
    assert!(bare.anthropic.is_none() && bare.openai.is_none(), "only to the sandbox given it");
    // Its key replaced: the relay has the new one at once.
    let edit = KeyEdit { name: "Max".into(), secret: Some("sk-ant-oat01-SECOND".into()) };
    use_cases.change_key(token, edit, &alice(), &context()).await.unwrap();
    let told = fakes.relay.last_told();
    let website = told.iter().find(|sandbox| sandbox.id == id).unwrap();
    assert_eq!(website.anthropic.as_ref().unwrap().secret.expose(), "sk-ant-oat01-SECOND");
    // Another key chosen while it runs: taken at once too, and the domain
    // defined anew for the next start.
    let sandbox = fakes.sandboxes.0.lock().unwrap()[&id].clone();
    let view = use_cases
        .edit(&id, change(&sandbox, SandboxKeys { anthropic: Some(api), openai: None }), &alice(), &context())
        .await
        .unwrap();
    assert_eq!(view.keys[0].name, "API");
    let told = fakes.relay.last_told();
    let website = told.iter().find(|sandbox| sandbox.id == id).unwrap();
    assert_eq!(website.anthropic.as_ref().unwrap().kind, KeyKind::AnthropicApiKey);
    // Followed: the set with its keys again (the relay may have started
    // anew meanwhile).
    let sets = fakes.relay.told.lock().unwrap().len();
    use_cases.follow_once(&context()).await;
    assert_eq!(fakes.relay.told.lock().unwrap().len(), sets + 1);
    assert!(fakes.relay.last_told().iter().any(|sandbox| sandbox.anthropic.is_some()));
    // A sandbox that is not running: no set for its keys.
    let stopped = made(&fakes, &use_cases, "stopped", SandboxKeys::default()).await;
    let sets = fakes.relay.told.lock().unwrap().len();
    let record = fakes.sandboxes.0.lock().unwrap()[&stopped].clone();
    use_cases
        .edit(
            &stopped,
            change(&record, SandboxKeys { anthropic: Some(token), openai: None }),
            &alice(),
            &context(),
        )
        .await
        .unwrap();
    assert_eq!(fakes.relay.told.lock().unwrap().len(), sets);
}

fn connection(sandbox: Option<&str>, outcome: Outcome) -> LogEntry {
    LogEntry::Connection(Connection {
        sandbox: sandbox.map(str::to_owned),
        cid: 1000,
        service: Service::Tcp,
        started_ms: 1,
        duration_ms: 2,
        destination: Some("192.168.1.20:445".into()),
        name: None,
        status: None,
        up: 0,
        down: 0,
        outcome,
        reason: Some("closed_address".into()),
        suppressed: 0,
    })
}

#[tokio::test]
async fn the_connection_log_is_kept_and_its_oldest_forgotten_now_and_then() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website", SandboxKeys::default()).await;
    use_cases.record_connections(&[connection(Some(&id), Outcome::Refused)]).await.unwrap();
    use_cases.record_connections(&[connection(None, Outcome::Refused)]).await.unwrap();
    use_cases.record_connections(&[]).await.unwrap();
    // Pruned once, by age and count: not again within ten minutes.
    let prunes = fakes.connections.prunes.lock().unwrap().clone();
    assert_eq!(prunes.len(), 1);
    assert_eq!(prunes[0].1, crate::domain::LOG_KEEP_ENTRIES);
    let query = LogQuery { sandbox: Some(id.clone()), refused: false, before: None, limit: 9999 };
    let view = use_cases.connections(query).await.unwrap();
    assert_eq!(view.entries.len(), 1);
    assert_eq!(view.names[&id], "website");
    let all = LogQuery { sandbox: None, refused: true, before: None, limit: 0 };
    assert_eq!(use_cases.connections(all).await.unwrap().entries.len(), 1, "at least one asked for");
    let unknown = LogQuery { sandbox: Some("ffffffffffff".into()), refused: false, before: None, limit: 10 };
    assert!(matches!(use_cases.connections(unknown).await, Err(SandboxesError::NotFound)));
}

#[tokio::test]
async fn the_agents_installer_is_asked_for_again_while_it_runs_and_its_state_shown() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let id = made(&fakes, &use_cases, "website", SandboxKeys::default()).await;
    assert!(matches!(
        use_cases.install_agent(&id, &alice(), &context()).await,
        Err(SandboxesError::NotRunning)
    ));
    started(&fakes, &use_cases, &id).await;
    let failed = AgentStatus { state: AgentState::Failed, detail: "curl: (6) no host".into() };
    fakes.terminals.agents.lock().unwrap().insert(id.clone(), failed.clone());
    assert_eq!(use_cases.get(&id, &context()).await.unwrap().agent, Some(failed));
    use_cases.install_agent(&id, &alice(), &context()).await.unwrap();
    assert_eq!(*fakes.terminals.installs.lock().unwrap(), std::slice::from_ref(&id));
    assert_eq!(fakes.audit.actions().last(), Some(&"sandboxes.agent_install"));
    // Followed while it runs, so what its guest says arrives.
    use_cases.follow_once(&context()).await;
    assert!(fakes.terminals.followed.lock().unwrap().contains(&id));
    // A shell only has none.
    let mut shell = new_sandbox("shell", SandboxKeys::default());
    shell.agent = AgentKind::Shell;
    let (view, job) = use_cases.create(shell, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    let shell = view.sandbox.id;
    started(&fakes, &use_cases, &shell).await;
    fakes
        .terminals
        .agents
        .lock()
        .unwrap()
        .insert(shell.clone(), AgentStatus { state: AgentState::Installed, detail: String::new() });
    assert_eq!(use_cases.get(&shell, &context()).await.unwrap().agent, None);
    assert!(matches!(
        use_cases.install_agent(&shell, &alice(), &context()).await,
        Err(SandboxesError::NoAgent)
    ));
    // Stopped: nothing shown.
    let job = use_cases.stop(&id, true, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    let view = use_cases.get(&id, &context()).await.unwrap();
    assert_eq!((view.power, view.agent), (Power::Stopped, None));
}

#[tokio::test]
async fn a_command_run_at_start_is_one_line_and_kept() {
    let fakes = ready();
    let use_cases = sandboxes(&fakes);
    let mut request = new_sandbox("website", SandboxKeys::default());
    request.run_at_start = "claude -p 'go on'\nrm -rf /".into();
    assert!(matches!(
        use_cases.create(request.clone(), &alice(), &context()).await,
        Err(SandboxesError::Invalid(_))
    ));
    request.run_at_start = "  claude -p 'review the open pull requests'  ".into();
    let (view, job) = use_cases.create(request, &alice(), &context()).await.unwrap();
    finished(&fakes, &job).await;
    assert_eq!(view.sandbox.run_at_start.as_deref(), Some("claude -p 'review the open pull requests'"));
    let record = fakes.sandboxes.0.lock().unwrap()[&view.sandbox.id].clone();
    let mut cleared = change(&record, SandboxKeys::default());
    cleared.run_at_start = "   ".into();
    let after = use_cases.edit(&record.id, cleared, &alice(), &context()).await.unwrap();
    assert_eq!(after.sandbox.run_at_start, None);
}
