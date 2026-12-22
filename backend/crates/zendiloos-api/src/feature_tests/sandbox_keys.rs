//! The sandboxes' keys, their connection log and their agent through the
//! API: keys added, renamed, replaced and removed, never shown again (no
//! answer and no audit entry holds a secret); a key a sandbox uses is not
//! removed; a running sandbox's keys and openings reach the relay; the
//! log read across the sandboxes and one's; the agent's state and its
//! installer asked for again; for administrators only.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use zendiloos_identity::domain::Role;
use zendiloos_sandboxes::application::ConnectionLog;
use zendiloos_sandboxes::domain::{
    AgentState, AgentStatus, Connection, KeyKind, LogEntry, LostWhy, Outcome, Service,
};

use super::vms::finished;
use crate::tests::{Harness, Reply, Session, assert_problem, changing, empty, get, json, with_csrf};

const SECRET: &str = "sk-ant-api03-zendiloos-SECRET-VALUE";
const NEW_SECRET: &str = "sk-ant-api03-zendiloos-REPLACED-VALUE";
const TOKEN: &str = "sk-ant-oat01-zendiloos-TOKEN-VALUE";

async fn send(h: &Harness, session: &Session, method: Method, uri: &str, body: Value) -> Reply {
    let builder = with_csrf(changing(method, uri), session);
    h.send(if body.is_null() { empty(builder) } else { json(builder, body) }).await
}

async fn look(h: &Harness, session: &Session, uri: &str) -> Reply {
    h.send(empty(with_csrf(get(uri), session))).await
}

/// Installed, the storage on tank, base 1 ready.
fn ready(h: &Harness) {
    h.sandboxes.host.set_up();
    h.sandboxes.host.facts.lock().unwrap().bases.push(zendiloos_sandboxes::application::BaseOnHost {
        number: 1,
        ready: true,
        bytes: 1,
        clones: 0,
    });
}

/// Every new route, with a body it takes.
fn routes() -> [(Method, &'static str, Value); 6] {
    [
        (Method::GET, "/api/v1/sandboxes/keys", Value::Null),
        (
            Method::POST,
            "/api/v1/sandboxes/keys",
            json!({ "name": "Team", "kind": "anthropic_api_key", "secret": SECRET }),
        ),
        (Method::PUT, "/api/v1/sandboxes/keys/1", json!({ "name": "Team", "secret": NEW_SECRET })),
        (Method::POST, "/api/v1/sandboxes/keys/1/delete", Value::Null),
        (Method::GET, "/api/v1/sandboxes/connections", Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/agent/install", Value::Null),
    ]
}

#[tokio::test]
async fn only_administrators_reach_the_keys_the_log_and_the_agents_installer() {
    let h = Harness::new();
    ready(&h);
    h.sandboxes.keys.add_key("Team", KeyKind::AnthropicApiKey, SECRET);
    for role in [Role::User, Role::ReadOnly] {
        let session = h.sign_in(&format!("{role:?}").to_lowercase(), role).await;
        for (method, uri, body) in routes() {
            let refused = send(&h, &session, method, uri, body).await;
            assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
            assert!(!format!("{:?}", refused.body).contains("zendiloos-"), "{:?}", refused.body);
        }
    }
    let kept = h.sandboxes.keys.0.lock().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[&1].1.expose(), SECRET, "nothing changed");
    assert!(h.sandboxes.terminals.installs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keys_are_write_only_and_a_key_in_use_stays() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let mut answers = Vec::new();
    let added = send(
        &h,
        &admin,
        Method::POST,
        "/api/v1/sandboxes/keys",
        json!({ "name": "Team", "kind": "anthropic_api_key", "secret": SECRET }),
    )
    .await;
    assert_eq!(added.status, StatusCode::CREATED, "{:?}", added.body);
    let id = added.body["id"].as_i64().unwrap();
    assert_eq!(
        (added.body["name"].as_str(), added.body["kind"].as_str(), added.body["provider"].as_str()),
        (Some("Team"), Some("anthropic_api_key"), Some("anthropic"))
    );
    assert_eq!(added.body["used_by"], json!([]));
    answers.push(added.body.clone());
    let twice = send(
        &h,
        &admin,
        Method::POST,
        "/api/v1/sandboxes/keys",
        json!({ "name": "Team", "kind": "openai_api_key", "secret": "sk-x" }),
    )
    .await;
    assert_problem(&twice, StatusCode::CONFLICT, "name_taken");
    let spaced = send(
        &h,
        &admin,
        Method::POST,
        "/api/v1/sandboxes/keys",
        json!({ "name": "Other", "kind": "openai_api_key", "secret": "sk with SECRET in it" }),
    )
    .await;
    assert_problem(&spaced, StatusCode::UNPROCESSABLE_ENTITY, "invalid_input");
    assert!(!spaced.body.to_string().contains("SECRET"), "{:?}", spaced.body);
    let unknown = send(
        &h,
        &admin,
        Method::POST,
        "/api/v1/sandboxes/keys",
        json!({ "name": "Git", "kind": "github_token", "secret": "ghp_x" }),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", unknown.body);

    // Renamed without a secret: the secret stays; then replaced.
    let renamed =
        send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/keys/{id}"), json!({ "name": "Claude" }))
            .await;
    assert_eq!(renamed.status, StatusCode::OK, "{:?}", renamed.body);
    assert_eq!(h.sandboxes.keys.0.lock().unwrap()[&id].1.expose(), SECRET);
    let replaced = send(
        &h,
        &admin,
        Method::PUT,
        &format!("/api/v1/sandboxes/keys/{id}"),
        json!({ "name": "Claude", "secret": NEW_SECRET }),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{:?}", replaced.body);
    assert_eq!(h.sandboxes.keys.0.lock().unwrap()[&id].1.expose(), NEW_SECRET);
    answers.push(replaced.body.clone());

    // A sandbox given the key: it names it; the key names the sandbox and
    // is not removed.
    let body = json!({ "name": "website", "agent": "claude-code", "keys": { "anthropic": id } });
    let created = send(&h, &admin, Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{:?}", created.body);
    finished(&h, &created.body["job"]).await;
    let sandbox = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let one = look(&h, &admin, &format!("/api/v1/sandboxes/{sandbox}")).await;
    assert_eq!(
        one.body["keys"],
        json!({ "anthropic": { "id": id, "name": "Claude", "kind": "anthropic_api_key", "provider": "anthropic" },
                "openai": null })
    );
    answers.push(one.body.clone());
    let crossed = json!({ "name": "other", "agent": "codex", "keys": { "openai": id } });
    assert_problem(
        &send(&h, &admin, Method::POST, "/api/v1/sandboxes", crossed).await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_input",
    );
    let missing = json!({ "name": "other", "agent": "codex", "keys": { "openai": 999 } });
    assert_problem(
        &send(&h, &admin, Method::POST, "/api/v1/sandboxes", missing).await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "sandbox_key_unknown",
    );
    let listed = look(&h, &admin, "/api/v1/sandboxes/keys").await;
    assert_eq!(listed.body[0]["used_by"], json!(["website"]));
    answers.push(listed.body.clone());
    answers.push(look(&h, &admin, "/api/v1/sandboxes").await.body);
    let used =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/keys/{id}/delete"), Value::Null).await;
    assert_problem(&used, StatusCode::CONFLICT, "key_used_by_sandboxes");
    assert_eq!(used.body["detail"], "website");

    // Given no key, the key goes.
    let edit = json!({ "name": "website", "agent": "claude-code", "account": "alice", "folder": null,
                       "autostart": false, "keys": { "anthropic": null },
                       "resources": { "vcpus": 2, "memory_mib": 4096, "system_gib": 32, "home_gib": 8 } });
    let edited = send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/{sandbox}"), edit).await;
    assert_eq!(edited.status, StatusCode::OK, "{:?}", edited.body);
    let removed =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/keys/{id}/delete"), Value::Null).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{:?}", removed.body);
    assert_eq!(look(&h, &admin, "/api/v1/sandboxes/keys").await.body, json!([]));

    // No answer, and no entry of the audit log, holds a secret.
    let log = look(&h, &admin, "/api/v1/logs/audit?prefix=sandboxes.").await;
    let actions: Vec<&str> =
        log.body["entries"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for action in
        ["sandboxes.key_add", "sandboxes.key_rename", "sandboxes.key_replace", "sandboxes.key_remove"]
    {
        assert!(actions.contains(&action), "{action}: {actions:?}");
    }
    answers.push(log.body.clone());
    for answer in answers {
        let text = answer.to_string();
        assert!(!text.contains("SECRET") && !text.contains("REPLACED"), "{text}");
    }
}

#[tokio::test]
async fn a_running_sandboxs_keys_reach_the_relay_and_a_token_goes_as_one() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let token = h.sandboxes.keys.add_key("Max", KeyKind::ClaudeToken, TOKEN);
    let body = json!({ "name": "website", "agent": "claude-code", "keys": { "anthropic": token } });
    let created = send(&h, &admin, Method::POST, "/api/v1/sandboxes", body).await;
    finished(&h, &created.body["job"]).await;
    let id = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let started = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_eq!(finished(&h, &started.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let told = h.sandboxes.relay.last_told();
    let key = told[0].anthropic.as_ref().unwrap();
    assert_eq!((key.kind, key.secret.expose()), (KeyKind::ClaudeToken, TOKEN));
    // Replaced while it runs: the relay has the new one at once.
    let replaced = send(
        &h,
        &admin,
        Method::PUT,
        &format!("/api/v1/sandboxes/keys/{token}"),
        json!({ "name": "Max", "secret": "sk-ant-oat01-zendiloos-SECOND" }),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{:?}", replaced.body);
    let told = h.sandboxes.relay.last_told();
    assert_eq!(told[0].anthropic.as_ref().unwrap().secret.expose(), "sk-ant-oat01-zendiloos-SECOND");
}

fn connection(sandbox: Option<&str>, outcome: Outcome, destination: &str, name: Option<&str>) -> LogEntry {
    LogEntry::Connection(Connection {
        sandbox: sandbox.map(str::to_owned),
        cid: 1000,
        service: Service::Tcp,
        started_ms: 1_765_000_000_000,
        duration_ms: 1200,
        destination: Some(destination.into()),
        name: name.map(str::to_owned),
        status: None,
        up: 812,
        down: 40_211,
        outcome,
        reason: (outcome == Outcome::Refused).then(|| "host_address".into()),
        suppressed: 0,
    })
}

#[tokio::test]
async fn the_connection_log_across_the_sandboxes_and_one_sandboxs() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let created =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes", json!({ "name": "website", "agent": "shell" }))
            .await;
    finished(&h, &created.body["job"]).await;
    let id = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    h.sandboxes
        .connections
        .append(&[
            connection(Some(&id), Outcome::Ok, "151.101.2.132:443", Some("deb.debian.org")),
            connection(Some(&id), Outcome::Refused, "10.0.2.15:80", None),
            connection(Some("0a1b2c3d4e60"), Outcome::Ok, "140.82.121.4:443", Some("github.com")),
            LogEntry::lagged(1_765_000_000_500, 12),
            LogEntry::Lost {
                at_ms: 1_765_000_000_600,
                entries: 5000,
                why: LostWhy::TooFast,
                sandbox: Some(id.clone()),
                cid: 1000,
            },
        ])
        .await
        .unwrap();
    let all = look(&h, &admin, "/api/v1/sandboxes/connections").await;
    assert_eq!(all.status, StatusCode::OK, "{:?}", all.body);
    let entries = all.body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    // Made too fast by the sandbox: its, and said so.
    assert_eq!(
        (entries[0]["outcome"].as_str(), entries[0]["count"].as_u64(), entries[0]["reason"].as_str()),
        (Some("lost"), Some(5000), Some("too_fast"))
    );
    assert_eq!(
        (entries[0]["sandbox_name"].as_str(), entries[0]["cid"].as_u64()),
        (Some("website"), Some(1000))
    );
    assert_eq!((entries[1]["outcome"].as_str(), entries[1]["count"].as_u64()), (Some("lost"), Some(12)));
    assert_eq!((entries[1]["sandbox"].clone(), entries[1]["reason"].clone()), (Value::Null, Value::Null));
    assert_eq!(entries[2]["sandbox_name"], Value::Null, "a sandbox that is gone");
    assert_eq!(entries[3]["sandbox_name"], "website");
    assert_eq!(
        (entries[3]["outcome"].as_str(), entries[3]["reason"].as_str()),
        (Some("refused"), Some("host_address"))
    );
    // A refused one says the opening that lets it through; others none.
    assert_eq!(entries[3]["opening"], "10.0.2.15:80");
    assert_eq!((entries[0]["opening"].clone(), entries[4]["opening"].clone()), (Value::Null, Value::Null));
    assert_eq!(entries[4]["name"], "deb.debian.org");
    assert_eq!(all.body["older"], Value::Null);
    let refused = look(&h, &admin, "/api/v1/sandboxes/connections?refused=true").await;
    assert_eq!(refused.body["entries"].as_array().unwrap().len(), 1);
    let ones = look(&h, &admin, &format!("/api/v1/sandboxes/connections?sandbox={id}&limit=2")).await;
    let page = ones.body["entries"].as_array().unwrap();
    assert_eq!(page.len(), 2);
    let older = ones.body["older"].as_i64().unwrap();
    assert_eq!((page[0]["reason"].as_str(), page[1]["reason"].clone()), (Some("too_fast"), Value::Null));
    let next = look(&h, &admin, &format!("/api/v1/sandboxes/connections?sandbox={id}&before={older}")).await;
    let next = next.body["entries"].as_array().unwrap();
    assert_eq!((next.len(), next[1]["name"].as_str()), (2, Some("deb.debian.org")), "{next:?}");
    let unknown = look(&h, &admin, "/api/v1/sandboxes/connections?sandbox=ffffffffffff").await;
    assert_problem(&unknown, StatusCode::NOT_FOUND, "not_found");
    let odd = look(&h, &admin, "/api/v1/sandboxes/connections?what=1").await;
    assert_eq!(odd.status, StatusCode::BAD_REQUEST, "{:?}", odd.body);
}

/// What is opened to a sandbox: set, shown with it, taken by the relay at
/// once while it runs; what no opening can be refused; administrators
/// only.
#[tokio::test]
async fn openings_are_set_shown_and_told_the_relay() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let created =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes", json!({ "name": "website", "agent": "shell" }))
            .await;
    finished(&h, &created.body["job"]).await;
    assert_eq!(created.body["sandbox"]["openings"], json!([]));
    let id = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/sandboxes/{id}/openings");
    let started = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_eq!(finished(&h, &started.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let set = send(
        &h,
        &admin,
        Method::PUT,
        &path,
        json!({ "openings": ["192.168.1.20", "192.168.1.77/24", " 10.20.30.79:5432 "] }),
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{:?}", set.body);
    let openings = &set.body["openings"];
    assert_eq!(openings, &json!(["192.168.1.20", "192.168.1.0/24", "10.20.30.79:5432"]));
    assert_eq!(set.body["openings_in_force"], true);
    let told: Vec<String> = h.sandboxes.relay.last_told()[0].open.iter().map(ToString::to_string).collect();
    assert_eq!(told, ["192.168.1.20", "192.168.1.0/24", "10.20.30.79:5432"]);
    let shown = look(&h, &admin, &format!("/api/v1/sandboxes/{id}")).await;
    assert_eq!(&shown.body["openings"], openings);
    for wrong in [json!({ "openings": ["127.0.0.1:5432"] }), json!({ "openings": ["nas.local"] })] {
        let refused = send(&h, &admin, Method::PUT, &path, wrong).await;
        assert_problem(&refused, StatusCode::UNPROCESSABLE_ENTITY, "invalid_input");
    }
    let odd = send(&h, &admin, Method::PUT, &path, json!({ "openings": [], "all": true })).await;
    assert_eq!(odd.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", odd.body);
    let unknown =
        send(&h, &admin, Method::PUT, "/api/v1/sandboxes/ffffffffffff/openings", json!({ "openings": [] }))
            .await;
    assert_problem(&unknown, StatusCode::NOT_FOUND, "not_found");
    let user = h.sign_in("bob", Role::User).await;
    let forbidden = send(&h, &user, Method::PUT, &path, json!({ "openings": [] })).await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{:?}", forbidden.body);
    // The relay does not take it: kept, and said not to be in force yet.
    *h.sandboxes.relay.refuses.lock().unwrap() = Some("busy".into());
    let waiting = send(&h, &admin, Method::PUT, &path, json!({ "openings": [] })).await;
    assert_eq!((waiting.status, &waiting.body["openings_in_force"]), (StatusCode::OK, &json!(false)));
    *h.sandboxes.relay.refuses.lock().unwrap() = None;
    let cleared = send(&h, &admin, Method::PUT, &path, json!({ "openings": [] })).await;
    assert_eq!(cleared.body["openings"], json!([]));
    assert_eq!(cleared.body["openings_in_force"], true);
    assert!(h.sandboxes.relay.last_told()[0].open.is_empty());
}

#[tokio::test]
async fn a_sandboxs_agent_shows_where_it_stands_and_its_installer_is_asked_for_again() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let body = json!({ "name": "website", "agent": "opencode", "run_at_start": "opencode run 'tidy up'" });
    let created = send(&h, &admin, Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{:?}", created.body);
    assert_eq!(created.body["sandbox"]["agent"], "opencode");
    assert_eq!(created.body["sandbox"]["run_at_start"], "opencode run 'tidy up'");
    finished(&h, &created.body["job"]).await;
    let id = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let install = format!("/api/v1/sandboxes/{id}/agent/install");
    assert_problem(
        &send(&h, &admin, Method::POST, &install, Value::Null).await,
        StatusCode::CONFLICT,
        "sandbox_not_running",
    );
    let started = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    finished(&h, &started.body).await;
    h.sandboxes
        .terminals
        .agents
        .lock()
        .unwrap()
        .insert(id.clone(), AgentStatus { state: AgentState::Failed, detail: "curl: (6) no host".into() });
    let one = look(&h, &admin, &format!("/api/v1/sandboxes/{id}")).await;
    assert_eq!(one.body["agent_status"], json!({ "state": "failed", "detail": "curl: (6) no host" }));
    let asked = send(&h, &admin, Method::POST, &install, Value::Null).await;
    assert_eq!(asked.status, StatusCode::ACCEPTED, "{:?}", asked.body);
    assert_eq!(*h.sandboxes.terminals.installs.lock().unwrap(), std::slice::from_ref(&id));
    let multiline = json!({ "name": "other", "agent": "shell", "run_at_start": "a\nb" });
    assert_problem(
        &send(&h, &admin, Method::POST, "/api/v1/sandboxes", multiline).await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_input",
    );
    let shell =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes", json!({ "name": "shell", "agent": "shell" }))
            .await;
    finished(&h, &shell.body["job"]).await;
    let shell = shell.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let started =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{shell}/start"), Value::Null).await;
    finished(&h, &started.body).await;
    assert_problem(
        &send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{shell}/agent/install"), Value::Null)
            .await,
        StatusCode::CONFLICT,
        "sandbox_no_agent",
    );
}

/// A change that leaves `keys` and `run_at_start` out keeps them, as it
/// keeps how many checkpoints it keeps; `null` takes them away.
#[tokio::test]
async fn a_change_without_keys_or_command_keeps_them_and_null_clears_them() {
    let h = Harness::new();
    ready(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let key = h.sandboxes.keys.add_key("Max", KeyKind::ClaudeToken, TOKEN);
    let body = json!({ "name": "website", "agent": "claude-code", "keys": { "anthropic": key },
                       "run_at_start": "claude -p 'go on'" });
    let created = send(&h, &admin, Method::POST, "/api/v1/sandboxes", body).await;
    finished(&h, &created.body["job"]).await;
    let id = created.body["sandbox"]["id"].as_str().unwrap().to_owned();
    let settings = json!({ "name": "site", "agent": "claude-code", "account": "alice", "folder": null,
                           "autostart": false,
                           "resources": { "vcpus": 2, "memory_mib": 4096, "system_gib": 32, "home_gib": 8 } });
    let edited = send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/{id}"), settings.clone()).await;
    assert_eq!(edited.status, StatusCode::OK, "{:?}", edited.body);
    assert_eq!(edited.body["name"], "site");
    assert_eq!(edited.body["keys"]["anthropic"]["name"], "Max");
    assert_eq!(edited.body["run_at_start"], "claude -p 'go on'");
    assert_eq!(edited.body["checkpoints_keep"], 10);
    let mut cleared = settings;
    cleared["keys"] = Value::Null;
    cleared["run_at_start"] = Value::Null;
    let edited = send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/{id}"), cleared).await;
    assert_eq!(edited.status, StatusCode::OK, "{:?}", edited.body);
    assert_eq!(
        (edited.body["keys"]["anthropic"].clone(), edited.body["run_at_start"].clone()),
        (Value::Null, Value::Null)
    );
}
