//! Sandboxes through the API: the plugin's hardware check, its packages
//! installed in a job, its storage set up on a pool in a job and taken off
//! it, base images built in a job with their log and removed; sandboxes
//! made, started, stopped, edited, reset and removed, and their terminal's
//! windows; for administrators only.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use zendiloos_identity::domain::Role;

use super::vms::finished;
use crate::tests::{
    Harness, Reply, Session, assert_problem, changing, empty, get, json, socket_request, with_csrf,
};

async fn send(h: &Harness, session: &Session, method: Method, uri: &str, body: Value) -> Reply {
    let builder = with_csrf(changing(method, uri), session);
    h.send(if body.is_null() { empty(builder) } else { json(builder, body) }).await
}

async fn plugin(h: &Harness, session: &Session) -> Reply {
    h.send(empty(with_csrf(get("/api/v1/sandboxes/plugin"), session))).await
}

#[tokio::test]
async fn only_administrators_reach_the_plugin() {
    let h = Harness::new();
    h.sandboxes.host.set_up();
    let changes = [
        ("/api/v1/sandboxes/plugin/install", Value::Null),
        ("/api/v1/sandboxes/plugin/storage", json!({ "pool": "tank" })),
        ("/api/v1/sandboxes/plugin/storage/delete", Value::Null),
        ("/api/v1/sandboxes/bases", Value::Null),
        ("/api/v1/sandboxes/bases/1/delete", Value::Null),
    ];
    for role in [Role::User, Role::ReadOnly] {
        let session = h.sign_in(&format!("{role:?}").to_lowercase(), role).await;
        assert_problem(&plugin(&h, &session).await, StatusCode::FORBIDDEN, "forbidden");
        for (uri, body) in &changes {
            let refused = send(&h, &session, Method::POST, uri, body.clone()).await;
            assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
        }
    }
    assert_eq!(*h.sandboxes.host.storage_removed.lock().unwrap(), 0, "nothing done");
    assert!(h.sandboxes.bases.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_hardware_check_then_the_plugin_installed_and_set_up_in_jobs() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    let page = plugin(&h, &admin).await;
    assert_eq!(page.status, StatusCode::OK, "{:?}", page.body);
    assert_eq!(
        page.body["hardware"],
        json!({ "architecture": "amd64", "architecture_supported": true, "kvm": true, "cpu_virtualization": "vmx",
                "vsock": true, "cores": 8, "memory_bytes": 17_179_869_184u64, "memory_low": false })
    );
    assert_eq!((page.body["installed"].as_bool(), page.body["ready"].as_bool()), (Some(false), Some(false)));
    assert!(page.body["missing_packages"].as_array().unwrap().iter().any(|package| package == "mmdebstrap"));
    assert_eq!(page.body["storage"], Value::Null);
    assert_eq!(page.body["pools"][0]["pool"], "tank");

    // Not before installing.
    let early =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage", json!({ "pool": "tank" })).await;
    assert_problem(&early, StatusCode::CONFLICT, "sandboxes_not_installed");

    let install = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_eq!(install.status, StatusCode::ACCEPTED, "{:?}", install.body);
    assert_eq!(install.body["kind"], "sandboxes.install");
    assert_eq!(finished(&h, &install.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let again = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_problem(&again, StatusCode::CONFLICT, "sandboxes_installed");

    let nowhere =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage", json!({ "pool": "nope" })).await;
    assert_problem(&nowhere, StatusCode::NOT_FOUND, "not_found");
    let odd =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage", json!({ "pool": "tank", "x": 1 }))
            .await;
    assert_eq!(odd.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", odd.body);
    let storage =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage", json!({ "pool": "tank" })).await;
    assert_eq!(storage.status, StatusCode::ACCEPTED, "{:?}", storage.body);
    assert_eq!(finished(&h, &storage.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let page = plugin(&h, &admin).await;
    assert_eq!(page.body["storage"], json!({ "pool": "tank", "volume": 1 }));
    assert_eq!(
        (page.body["host_prepared"].as_bool(), page.body["relay_enabled"].as_bool()),
        (Some(true), Some(true))
    );
    assert_eq!(page.body["unused_storage"], json!([]));
    let elsewhere =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage", json!({ "pool": "cold" })).await;
    assert_problem(&elsewhere, StatusCode::CONFLICT, "sandboxes_storage_elsewhere");
    assert_eq!(elsewhere.body["detail"], "tank");

    // A step of the host's missing: installing again is offered.
    h.sandboxes.host.facts.lock().unwrap().ssh_generator_masked = false;
    assert_eq!(plugin(&h, &admin).await.body["host_prepared"], false);
    let again = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{:?}", again.body);
    assert_eq!(finished(&h, &again.body).await.state, zendiloos_jobs::JobState::Succeeded);
    assert_eq!(plugin(&h, &admin).await.body["host_prepared"], true);
    // A second pool with sandboxes' storage is said, not used.
    h.sandboxes.host.facts.lock().unwrap().unused_storage = vec!["cold".into()];
    assert_eq!(plugin(&h, &admin).await.body["unused_storage"], json!(["cold"]));
}

#[tokio::test]
async fn the_storage_comes_off_its_pool_once_empty() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    let remove = || send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/storage/delete", Value::Null);
    assert_problem(&remove().await, StatusCode::CONFLICT, "sandboxes_not_set_up");
    h.sandboxes.host.set_up();
    let build = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases", Value::Null).await;
    finished(&h, &build.body).await;

    let held = remove().await;
    assert_problem(&held, StatusCode::CONFLICT, "sandboxes_storage_in_use");
    assert_eq!(held.body["detail"], "base-1");
    let removed = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases/1/delete", Value::Null).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{:?}", removed.body);

    let off = remove().await;
    assert_eq!(off.status, StatusCode::NO_CONTENT, "{:?}", off.body);
    let page = plugin(&h, &admin).await;
    assert_eq!(page.body["storage"], Value::Null);
    assert_eq!(*h.sandboxes.settings.0.lock().unwrap(), None);
    let log = h.send(empty(with_csrf(get("/api/v1/logs/audit?prefix=sandboxes."), &admin))).await;
    let actions: Vec<&str> =
        log.body["entries"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(actions[0], "sandboxes.storage_remove", "{:?}", log.body);
}

#[tokio::test]
async fn a_machine_that_cannot_run_sandboxes_is_told_why() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    h.sandboxes.host.facts.lock().unwrap().kvm = false;
    let refused = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_problem(&refused, StatusCode::CONFLICT, "kvm_missing");
    h.sandboxes.host.facts.lock().unwrap().architecture = "riscv64".into();
    let refused = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_problem(&refused, StatusCode::CONFLICT, "sandboxes_architecture");
    assert_eq!(refused.body["detail"], "riscv64");
}

#[tokio::test]
async fn base_images_are_built_with_their_log_and_removed_once_unused() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    let early = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases", Value::Null).await;
    assert_problem(&early, StatusCode::CONFLICT, "sandboxes_not_installed");
    h.sandboxes.host.facts.lock().unwrap().missing.clear();
    let early = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases", Value::Null).await;
    assert_problem(&early, StatusCode::CONFLICT, "sandboxes_not_set_up");
    h.sandboxes.host.set_up();

    let build = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases", Value::Null).await;
    assert_eq!(build.status, StatusCode::ACCEPTED, "{:?}", build.body);
    assert_eq!(
        (build.body["kind"].as_str(), build.body["target"].as_str()),
        (Some("sandboxes.image"), Some("base-1"))
    );
    let done = finished(&h, &build.body).await;
    assert_eq!(done.state, zendiloos_jobs::JobState::Succeeded);
    assert_eq!(done.output.len(), 2, "the log is the job's");
    let page = plugin(&h, &admin).await;
    assert_eq!(page.body["ready"], true);
    let base = &page.body["bases"][0];
    assert_eq!((base["number"].as_u64(), base["state"].as_str()), (Some(1), Some("ready")));
    assert_eq!((base["debian"].as_str(), base["newest"].as_bool()), (Some("13.2"), Some(true)));
    assert_eq!(base["used_by"], json!([]));

    h.sandboxes.users.0.lock().unwrap().insert(1, vec!["website".into()]);
    let used = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases/1/delete", Value::Null).await;
    assert_problem(&used, StatusCode::CONFLICT, "sandbox_base_in_use");
    assert_eq!(used.body["detail"], "website");
    h.sandboxes.users.0.lock().unwrap().clear();
    let removed = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases/1/delete", Value::Null).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{:?}", removed.body);
    let gone = send(&h, &admin, Method::POST, "/api/v1/sandboxes/bases/1/delete", Value::Null).await;
    assert_problem(&gone, StatusCode::NOT_FOUND, "not_found");
    assert_eq!(plugin(&h, &admin).await.body["bases"], json!([]));
}

// The sandboxes themselves.

/// Every route of the sandboxes themselves, with a body it takes.
fn sandbox_routes() -> [(Method, &'static str, Value); 13] {
    let edit = json!({ "name": "website", "agent": "shell", "account": "alice", "folder": null, "autostart": false,
                       "resources": { "vcpus": 2, "memory_mib": 4096, "system_gib": 32, "home_gib": 8 } });
    [
        (Method::GET, "/api/v1/sandboxes", Value::Null),
        (Method::POST, "/api/v1/sandboxes", json!({ "name": "website", "agent": "shell" })),
        (Method::GET, "/api/v1/sandboxes/0a1b2c3d4e5f", Value::Null),
        (Method::PUT, "/api/v1/sandboxes/0a1b2c3d4e5f", edit),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/start", Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/stop", json!({ "force": true })),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/resume", Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/restart", Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/reset", Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/delete", json!({ "confirm": "website" })),
        (Method::POST, "/api/v1/sandboxes/unrecorded/0a1b2c3d4e5f/stop", Value::Null),
        (Method::POST, "/api/v1/sandboxes/unrecorded/0a1b2c3d4e5f/delete", json!({ "confirm": "website" })),
        (Method::GET, "/api/v1/sandboxes/0a1b2c3d4e5f/serial-log", Value::Null),
    ]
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

async fn made(h: &Harness, admin: &Session, name: &str) -> String {
    let body = json!({ "name": name, "agent": "claude-code",
                       "folder": { "share_id": 7, "path": "website", "read_only": false } });
    let created = send(h, admin, Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{:?}", created.body);
    assert_eq!(finished(h, &created.body["job"]).await.state, zendiloos_jobs::JobState::Succeeded);
    created.body["sandbox"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn only_administrators_reach_the_sandboxes() {
    let h = Harness::new();
    ready(&h);
    for role in [Role::User, Role::ReadOnly] {
        let session = h.sign_in(&format!("{role:?}").to_lowercase(), role).await;
        for (method, uri, body) in sandbox_routes() {
            let refused = send(&h, &session, method, uri, body).await;
            assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
        }
        let terminal = "/api/v1/sandboxes/0a1b2c3d4e5f/terminal";
        assert_problem(
            &h.send(empty(with_csrf(get(terminal), &session))).await,
            StatusCode::FORBIDDEN,
            "forbidden",
        );
    }
    assert!(h.sandboxes.sandboxes.0.lock().unwrap().is_empty());
    assert!(h.sandboxes.runtime.calls().is_empty(), "nothing done");
}

#[tokio::test]
async fn a_sandbox_is_made_started_edited_stopped_reset_and_removed() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    let early =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes", json!({ "name": "website", "agent": "shell" }))
            .await;
    assert_problem(&early, StatusCode::CONFLICT, "sandboxes_not_installed");
    ready(&h);
    let odd =
        send(&h, &admin, Method::POST, "/api/v1/sandboxes", json!({ "name": "Web Site", "agent": "shell" }))
            .await;
    assert_problem(&odd, StatusCode::UNPROCESSABLE_ENTITY, "invalid_input");
    let nobody = json!({ "name": "website", "agent": "shell", "account": "mallory" });
    assert_problem(
        &send(&h, &admin, Method::POST, "/api/v1/sandboxes", nobody).await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "sandbox_account_unknown",
    );
    let id = made(&h, &admin, "website").await;

    let list = h.send(empty(with_csrf(get("/api/v1/sandboxes"), &admin))).await;
    assert_eq!(list.status, StatusCode::OK, "{:?}", list.body);
    let sandbox = &list.body["sandboxes"][0];
    assert_eq!((sandbox["name"].as_str(), sandbox["power"].as_str()), (Some("website"), Some("stopped")));
    assert_eq!((sandbox["share"].as_str(), sandbox["account"].as_str()), (Some("projects"), Some("alice")));
    assert_eq!(
        sandbox["resources"],
        json!({ "vcpus": 2, "memory_mib": 4096, "system_gib": 32, "home_gib": 8 })
    );
    assert_eq!((list.body["running"].as_u64(), list.body["relay"].as_bool()), (Some(0), Some(true)));

    // Without the relay none starts.
    h.sandboxes.relay.absent.store(true, std::sync::atomic::Ordering::SeqCst);
    let start_uri = format!("/api/v1/sandboxes/{id}/start");
    let start = || send(&h, &admin, Method::POST, &start_uri, Value::Null);
    assert_problem(&start().await, StatusCode::CONFLICT, "sandbox_relay_absent");
    h.sandboxes.relay.absent.store(false, std::sync::atomic::Ordering::SeqCst);
    let started = start().await;
    assert_eq!(started.status, StatusCode::ACCEPTED, "{:?}", started.body);
    assert_eq!(started.body["kind"], "sandboxes.start");
    assert_eq!(finished(&h, &started.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let one = h.send(empty(with_csrf(get(&format!("/api/v1/sandboxes/{id}")), &admin))).await;
    assert_eq!(one.body["power"], "running");
    assert_eq!(one.body["load"]["memory_used_bytes"], 1u64 << 30);

    // Resources only while stopped; the name while it runs.
    let edit = |name: &str, memory: u32| {
        json!({ "name": name, "agent": "codex", "account": "bob", "folder": null, "autostart": true,
                "resources": { "vcpus": 2, "memory_mib": memory, "system_gib": 32, "home_gib": 8 } })
    };
    let refused =
        send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/{id}"), edit("website", 8192)).await;
    assert_problem(&refused, StatusCode::CONFLICT, "sandbox_running");
    let stop =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/stop"), json!({ "force": true }))
            .await;
    assert_eq!(finished(&h, &stop.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let edited = send(&h, &admin, Method::PUT, &format!("/api/v1/sandboxes/{id}"), edit("site", 8192)).await;
    assert_eq!(edited.status, StatusCode::OK, "{:?}", edited.body);
    assert_eq!((edited.body["name"].as_str(), edited.body["agent"].as_str()), (Some("site"), Some("codex")));
    assert_eq!(edited.body["folder"], Value::Null);

    let reset = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/reset"), Value::Null).await;
    assert_eq!(finished(&h, &reset.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let log = h.send(empty(with_csrf(get(&format!("/api/v1/sandboxes/{id}/serial-log")), &admin))).await;
    assert!(log.body["text"].as_str().unwrap().contains("multi-user"), "{:?}", log.body);

    let wrong = send(
        &h,
        &admin,
        Method::POST,
        &format!("/api/v1/sandboxes/{id}/delete"),
        json!({ "confirm": "website" }),
    )
    .await;
    assert_problem(&wrong, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let removed = send(
        &h,
        &admin,
        Method::POST,
        &format!("/api/v1/sandboxes/{id}/delete"),
        json!({ "confirm": "site" }),
    )
    .await;
    assert_eq!(removed.status, StatusCode::ACCEPTED, "{:?}", removed.body);
    assert_eq!(finished(&h, &removed.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let gone = h.send(empty(with_csrf(get(&format!("/api/v1/sandboxes/{id}")), &admin))).await;
    assert_problem(&gone, StatusCode::NOT_FOUND, "not_found");

    let log = h.send(empty(with_csrf(get("/api/v1/logs/audit?prefix=sandboxes."), &admin))).await;
    let actions: Vec<&str> =
        log.body["entries"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for action in [
        "sandboxes.create",
        "sandboxes.start",
        "sandboxes.stop",
        "sandboxes.edit",
        "sandboxes.reset",
        "sandboxes.remove",
    ] {
        assert!(actions.contains(&action), "{action}: {actions:?}");
    }
}

#[tokio::test]
async fn a_start_that_would_leave_the_nas_too_little_memory_is_refused() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    ready(&h);
    let id = made(&h, &admin, "website").await;
    *h.sandboxes.runtime.others_given.lock().unwrap() = 12 << 30;
    let refused = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_problem(&refused, StatusCode::CONFLICT, "sandbox_memory");
    assert!(refused.body["detail"].as_str().unwrap().contains("4096 MiB asked"), "{:?}", refused.body);
}

#[tokio::test]
async fn a_sandboxs_terminal_runs_over_a_socket() {
    use axum::http::header;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    ready(&h);
    let id = made(&h, &admin, "website").await;
    let terminal = format!("/api/v1/sandboxes/{id}/terminal");
    let foreign = get(&terminal).header(header::ORIGIN, "https://evil.example");
    assert_problem(&h.send(empty(with_csrf(foreign, &admin))).await, StatusCode::FORBIDDEN, "csrf_rejected");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, h.app.clone()).into_future());
    let open = |query: &str| {
        socket_request(
            &format!("ws://{address}{terminal}{query}"),
            &admin,
            &format!("http://{address}"),
            "zendiloos",
        )
    };
    let next = async |socket: &mut tokio_tungstenite::WebSocketStream<_>| loop {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next()).await;
        match message.unwrap().unwrap().unwrap() {
            Message::Ping(_) | Message::Pong(_) => {}
            other => break other,
        }
    };
    // Stopped: none.
    let (mut stopped, _) = tokio_tungstenite::connect_async(open("")).await.unwrap();
    let refused: Value = serde_json::from_str(next(&mut stopped).await.to_text().unwrap()).unwrap();
    assert_eq!(refused["type"], "error");
    assert!(refused["message"].as_str().unwrap().contains("not running"), "{refused}");

    let started = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    finished(&h, &started.body).await;
    let (mut socket, _) =
        tokio_tungstenite::connect_async(open("?columns=100&rows=30&session=work")).await.unwrap();
    socket.send(Message::Binary(b"ls\r".to_vec().into())).await.unwrap();
    assert_eq!(next(&mut socket).await, Message::Binary(b"ls\r".to_vec().into()));
    socket.send(Message::Text(r#"{"type":"resize","columns":120,"rows":40}"#.into())).await.unwrap();
    assert_eq!(next(&mut socket).await, Message::Binary(b"40 120".to_vec().into()));
    assert_eq!(h.sandboxes.terminals.opened.lock().unwrap()[0], (id.clone(), 100, 30, "work".to_owned()));
    let log = h.send(empty(with_csrf(get("/api/v1/logs/audit?prefix=sandboxes."), &admin))).await;
    assert!(
        log.body["entries"].as_array().unwrap().iter().any(|entry| entry["action"] == "sandboxes.terminal")
    );
}

// Checkpoints, and a configuration restored.

#[tokio::test]
async fn only_administrators_reach_the_checkpoints() {
    let h = Harness::new();
    ready(&h);
    let label = "zdl-2026-12-07_10.00.01";
    let routes = [
        (Method::GET, "/api/v1/sandboxes/0a1b2c3d4e5f/checkpoints".to_owned(), Value::Null),
        (Method::POST, "/api/v1/sandboxes/0a1b2c3d4e5f/checkpoints".to_owned(), Value::Null),
        (Method::GET, format!("/api/v1/sandboxes/0a1b2c3d4e5f/checkpoints/{label}/changes"), Value::Null),
        (
            Method::POST,
            format!("/api/v1/sandboxes/0a1b2c3d4e5f/checkpoints/{label}/undo"),
            json!({ "confirm": "website" }),
        ),
    ];
    for role in [Role::User, Role::ReadOnly] {
        let session = h.sign_in(&format!("{role:?}").to_lowercase(), role).await;
        for (method, uri, body) in &routes {
            let refused = send(&h, &session, method.clone(), uri, body.clone()).await;
            assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
        }
    }
    assert!(h.sandboxes.runtime.checkpoints.calls().is_empty(), "nothing done");
}

#[tokio::test]
async fn checkpoints_are_listed_taken_compared_and_undone_while_stopped() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    ready(&h);
    let id = made(&h, &admin, "website").await;
    let started = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_eq!(finished(&h, &started.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let list_uri = format!("/api/v1/sandboxes/{id}/checkpoints");
    let listed = h.send(empty(with_csrf(get(&list_uri), &admin))).await;
    assert_eq!(listed.status, StatusCode::OK, "{:?}", listed.body);
    assert_eq!(
        (listed.body["keep"].as_u64(), listed.body["share"].as_str(), listed.body["folder"].as_str()),
        (Some(10), Some("projects"), Some("website"))
    );
    assert_eq!(listed.body["at_start"], true);
    assert_eq!(listed.body["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["checkpoints"][0]["why"], "start");

    // By hand, while it runs.
    let taken = send(&h, &admin, Method::POST, &list_uri, Value::Null).await;
    assert_eq!(taken.status, StatusCode::CREATED, "{:?}", taken.body);
    assert_eq!(taken.body["why"], "hand");
    let label = taken.body["label"].as_str().unwrap().to_owned();

    // What changed since, capped.
    let changes = h
        .send(empty(with_csrf(
            get(&format!("/api/v1/sandboxes/{id}/checkpoints/{label}/changes?limit=2")),
            &admin,
        )))
        .await;
    assert_eq!(changes.status, StatusCode::OK, "{:?}", changes.body);
    assert_eq!((changes.body["total"].as_u64(), changes.body["more"].as_bool()), (Some(3), Some(true)));
    assert_eq!(
        changes.body["changes"][0],
        json!({ "kind": "changed", "path": "index.html", "to": null, "folder": false })
    );
    let unknown = h
        .send(empty(with_csrf(
            get(&format!("/api/v1/sandboxes/{id}/checkpoints/zdl-2001-01-01_00.00.00/changes")),
            &admin,
        )))
        .await;
    assert_problem(&unknown, StatusCode::NOT_FOUND, "not_found");

    // Undo: only while stopped, its name typed again.
    let undo_uri = format!("/api/v1/sandboxes/{id}/checkpoints/{label}/undo");
    let running = send(&h, &admin, Method::POST, &undo_uri, json!({ "confirm": "website" })).await;
    assert_problem(&running, StatusCode::CONFLICT, "sandbox_running");
    let stopped =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/stop"), json!({ "force": true }))
            .await;
    finished(&h, &stopped.body).await;
    let wrong = send(&h, &admin, Method::POST, &undo_uri, json!({ "confirm": "web" })).await;
    assert_problem(&wrong, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let undone = send(&h, &admin, Method::POST, &undo_uri, json!({ "confirm": "website" })).await;
    assert_eq!(undone.status, StatusCode::ACCEPTED, "{:?}", undone.body);
    assert_eq!(undone.body["kind"], "sandboxes.undo");
    assert_eq!(finished(&h, &undone.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let calls = h.sandboxes.runtime.checkpoints.calls();
    assert!(
        calls.contains(&format!("take {id} undo")) && calls.contains(&format!("undo {id} {label}")),
        "{calls:?}"
    );

    // How many it keeps: in its settings; left out, as it is.
    let edit = |keep: Option<u32>| {
        let mut body = json!({ "name": "website", "agent": "claude-code", "account": "alice",
            "folder": { "share_id": 7, "path": "website", "read_only": false }, "autostart": false,
            "resources": { "vcpus": 2, "memory_mib": 4096, "system_gib": 32, "home_gib": 8 } });
        if let Some(keep) = keep {
            body["checkpoints_keep"] = keep.into();
        }
        body
    };
    let uri = format!("/api/v1/sandboxes/{id}");
    let kept = send(&h, &admin, Method::PUT, &uri, edit(Some(2))).await;
    assert_eq!(
        (kept.status, kept.body["checkpoints_keep"].as_u64()),
        (StatusCode::OK, Some(2)),
        "{:?}",
        kept.body
    );
    let listed = h.send(empty(with_csrf(get(&list_uri), &admin))).await;
    assert_eq!(listed.body["checkpoints"].as_array().unwrap().len(), 2, "the oldest went");
    let as_it_is = send(&h, &admin, Method::PUT, &uri, edit(None)).await;
    assert_eq!(as_it_is.body["checkpoints_keep"], 2);
    let none = send(&h, &admin, Method::PUT, &uri, edit(Some(0))).await;
    assert_problem(&none, StatusCode::UNPROCESSABLE_ENTITY, "invalid_input");

    // Without a folder: none.
    let body = json!({ "name": "nothing", "agent": "shell" });
    let created = send(&h, &admin, Method::POST, "/api/v1/sandboxes", body).await;
    finished(&h, &created.body["job"]).await;
    let bare = created.body["sandbox"]["id"].as_str().unwrap();
    let refused =
        send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{bare}/checkpoints"), Value::Null).await;
    assert_problem(&refused, StatusCode::CONFLICT, "sandbox_no_folder");
}

#[tokio::test]
async fn a_sandbox_whose_disks_are_gone_after_a_restore_says_so_and_can_only_be_removed() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    ready(&h);
    let id = made(&h, &admin, "website").await;
    // Its storage's pool is only not imported: it waits for it.
    let storage = h.sandboxes.host.facts.lock().unwrap().storage.take();
    h.sandboxes.host.facts.lock().unwrap().ssh_generator_masked = false;
    let install = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_eq!(finished(&h, &install.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let start = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_problem(&start, StatusCode::CONFLICT, "sandbox_storage_missing");
    h.sandboxes.host.facts.lock().unwrap().storage = storage;
    h.sandboxes.runtime.states.lock().unwrap().clear();
    h.sandboxes.runtime.disks_gone.lock().unwrap().insert(id.clone());
    // The plugin installed again on the NAS installed afresh: its sandboxes
    // are looked at.
    h.sandboxes.host.facts.lock().unwrap().ssh_generator_masked = false;
    let install = send(&h, &admin, Method::POST, "/api/v1/sandboxes/plugin/install", Value::Null).await;
    assert_eq!(finished(&h, &install.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let one = h.send(empty(with_csrf(get(&format!("/api/v1/sandboxes/{id}")), &admin))).await;
    assert_eq!(one.body["missing"]["reason"], "disks", "{:?}", one.body);
    let start = send(&h, &admin, Method::POST, &format!("/api/v1/sandboxes/{id}/start"), Value::Null).await;
    assert_problem(&start, StatusCode::CONFLICT, "sandbox_disks_missing");
    let removed = send(
        &h,
        &admin,
        Method::POST,
        &format!("/api/v1/sandboxes/{id}/delete"),
        json!({ "confirm": "website" }),
    )
    .await;
    assert_eq!(removed.status, StatusCode::ACCEPTED, "{:?}", removed.body);
    assert_eq!(finished(&h, &removed.body).await.state, zendiloos_jobs::JobState::Succeeded);
}

/// A sandbox QEMU paused is shown so and let go on; one the NAS has and
/// zendiloOS has no record of is listed, stopped and removed.
#[tokio::test]
async fn a_paused_sandbox_goes_on_and_one_without_a_record_can_be_removed() {
    use zendiloos_sandboxes::application::KeptOnHost;

    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    ready(&h);
    let id = made(&h, &admin, "website").await;
    let resume_uri = format!("/api/v1/sandboxes/{id}/resume");
    let resume = || send(&h, &admin, Method::POST, &resume_uri, Value::Null);
    assert_problem(&resume().await, StatusCode::CONFLICT, "sandbox_not_paused");
    h.sandboxes.runtime.states.lock().unwrap().insert(id.clone(), "paused".into());
    let list = h.send(empty(with_csrf(get("/api/v1/sandboxes"), &admin))).await;
    assert_eq!(list.body["sandboxes"][0]["power"], "paused");
    assert_eq!(list.body["unrecorded"], json!([]));
    assert_eq!(resume().await.status, StatusCode::NO_CONTENT);
    let one = h.send(empty(with_csrf(get(&format!("/api/v1/sandboxes/{id}")), &admin))).await;
    assert_eq!(one.body["power"], "running");

    let later = "0a1b2c3d4e5f";
    h.sandboxes.runtime.states.lock().unwrap().insert(later.into(), "running".into());
    h.sandboxes.runtime.kept.lock().unwrap().push(KeptOnHost {
        id: later.into(),
        cid: 1007,
        name: Some("later".into()),
    });
    let list = h.send(empty(with_csrf(get("/api/v1/sandboxes"), &admin))).await;
    let found = json!([{ "id": later, "name": "later", "power": "running", "busy": null }]);
    assert_eq!(list.body["unrecorded"], found);
    let at = |id: &str, what: &str| format!("/api/v1/sandboxes/unrecorded/{id}/{what}");
    let recorded = send(&h, &admin, Method::POST, &at(&id, "stop"), Value::Null).await;
    assert_problem(&recorded, StatusCode::NOT_FOUND, "not_found");
    let stop = send(&h, &admin, Method::POST, &at(later, "stop"), Value::Null).await;
    assert_eq!(finished(&h, &stop.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let wrong = send(&h, &admin, Method::POST, &at(later, "delete"), json!({ "confirm": "late" })).await;
    assert_problem(&wrong, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let removed = send(&h, &admin, Method::POST, &at(later, "delete"), json!({ "confirm": "later" })).await;
    assert_eq!(removed.status, StatusCode::ACCEPTED, "{:?}", removed.body);
    assert_eq!(finished(&h, &removed.body).await.state, zendiloos_jobs::JobState::Succeeded);
    let list = h.send(empty(with_csrf(get("/api/v1/sandboxes"), &admin))).await;
    assert_eq!(list.body["unrecorded"], json!([]));
}
