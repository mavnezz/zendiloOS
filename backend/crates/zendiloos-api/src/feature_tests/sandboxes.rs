//! Sandboxes through the API: the plugin's hardware check, its packages
//! installed in a job, its storage set up on a pool in a job and taken off
//! it, base images built in a job with their log and removed; for
//! administrators only.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use zendiloos_identity::domain::Role;

use super::vms::finished;
use crate::tests::{Harness, Reply, Session, assert_problem, changing, empty, get, json, with_csrf};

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
