//! Pools of another installation through the API: those the configuration
//! names that are not imported, found or missing, and others on the disks;
//! imported as their volume or adopted as another, by force only when
//! another machine used them last.

use axum::http::StatusCode;
use serde_json::{Value, json};
use zendiloos_identity::domain::Role;
use zendiloos_storage::domain::{ImportablePool, KnownPool, VolumeNumber};

use crate::tests::{Harness, assert_problem, empty, get, job_done, json, post, with_csrf};

fn found(name: &str, id: u64, other_host: bool) -> ImportablePool {
    ImportablePool {
        name: name.into(),
        id,
        state: "ONLINE".into(),
        other_host,
        can_import: true,
        status: other_host.then(|| "The pool was last accessed by another system.".into()),
        action: Some("The pool can be imported using its name or numeric identifier.".into()),
        devices: vec![("ata-TEST_HDD_T3-part1".into(), "ONLINE".into())],
    }
}

/// tank, volume 1 with the share photos, is on the disks but not imported,
/// as on a machine installed afresh with the configuration restored; cold,
/// volume 2, is on no disk; stray is a pool the configuration does not name.
fn restored(h: &Harness) {
    *h.storage.tank_absent.lock().unwrap() = true;
    h.storage.known.lock().unwrap().extend([
        KnownPool {
            name: "tank".into(),
            volume: VolumeNumber::new(1).unwrap(),
            shares: vec!["photos".into()],
            guid: None,
            docker: false,
        },
        KnownPool {
            name: "cold".into(),
            volume: VolumeNumber::new(2).unwrap(),
            shares: Vec::new(),
            guid: None,
            docker: false,
        },
    ]);
    h.storage
        .importable
        .lock()
        .unwrap()
        .extend([found("tank", 9_846_106_214_133_009_000, true), found("stray", 42, false)]);
}

#[tokio::test]
async fn administrators_see_the_pools_to_import_and_import_them() {
    let h = Harness::new();
    restored(&h);
    let admin = h.sign_in("alice", Role::Admin).await;
    let absent = h.send(empty(with_csrf(get("/api/v1/storage/pools/absent"), &admin))).await;
    assert_eq!(absent.status, StatusCode::OK, "{:?}", absent.body);
    assert_eq!(
        absent.body["known"],
        json!([{
            "pool": { "name": "tank", "volume": 1, "mount_point": "/volume1", "shares": ["photos"], "docker": false },
            "found": {
                "name": "tank", "id": "9846106214133009000", "state": "ONLINE", "other_host": true,
                "can_import": true, "status": "The pool was last accessed by another system.",
                "action": "The pool can be imported using its name or numeric identifier.",
                "devices": [{ "name": "ata-TEST_HDD_T3-part1", "state": "ONLINE" }],
                "name_taken": false,
            },
        }])
    );
    assert_eq!(
        absent.body["missing"],
        json!([{ "name": "cold", "volume": 2, "mount_point": "/volume2", "shares": [], "docker": false }])
    );
    assert_eq!(absent.body["foreign"][0]["name"], "stray");
    assert_eq!(absent.body["free_volume"], 3);

    let import = |body: Value| h.send(json(with_csrf(post("/api/v1/storage/pools/import"), &admin), body));
    let tank = || json!({ "name": "tank", "id": "9846106214133009000" });
    assert_problem(&import(tank()).await, StatusCode::CONFLICT, "other_host");
    let mut mistyped = tank();
    mistyped["force"] = json!(true);
    mistyped["confirm"] = json!("tnak");
    assert_problem(&import(mistyped).await, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let odd = import(json!({ "name": "tank", "id": "-1" })).await;
    assert_problem(&odd, StatusCode::UNPROCESSABLE_ENTITY, "invalid_input");
    let unknown = import(json!({ "name": "tank", "id": "7" })).await;
    assert_problem(&unknown, StatusCode::NOT_FOUND, "not_found");

    let mut forced = tank();
    forced["force"] = json!(true);
    forced["confirm"] = json!("tank");
    let started = import(forced).await;
    assert_eq!(started.status, StatusCode::ACCEPTED, "{:?}", started.body);
    let job = job_done(&h, started.body["id"].as_i64().unwrap()).await;
    assert_eq!(job.state, zendiloos_jobs::JobState::Succeeded, "{:?}", job.error);

    let taken = import(json!({ "name": "stray", "id": "42", "volume": 1 })).await;
    assert_problem(&taken, StatusCode::CONFLICT, "volume_taken");
    let adopted = import(json!({ "name": "stray", "id": "42" })).await;
    assert_eq!(adopted.status, StatusCode::ACCEPTED);
    job_done(&h, adopted.body["id"].as_i64().unwrap()).await;
    assert_eq!(
        h.storage.calls(),
        [
            "import tank 9846106214133009000 1 adopt=false force=true",
            "mount tank 1 photos",
            "import stray 42 3 adopt=true force=false",
            "mount stray 3 ",
        ]
    );
    assert_eq!(*h.storage.volumes_back.lock().unwrap(), [1, 3], "Samba and NFS followed each");
    let imported: Vec<_> = h
        .identity
        .audit
        .entries()
        .into_iter()
        .filter(|entry| entry.action == "storage.import_pool")
        .map(|entry| entry.target)
        .collect();
    assert_eq!(imported, [Some("tank".to_owned()), Some("stray".to_owned())]);
}

/// Another pool called as the configuration's: adopted only under a name
/// of its own, or it would be taken for the configuration's pool.
#[tokio::test]
async fn a_pool_named_as_the_configurations_is_adopted_under_another_name() {
    let h = Harness::new();
    restored(&h);
    h.storage.known.lock().unwrap()[0].guid = Some(9_846_106_214_133_009_000);
    h.storage.importable.lock().unwrap().push(found("tank", 66, false));
    let admin = h.sign_in("alice", Role::Admin).await;
    let absent = h.send(empty(with_csrf(get("/api/v1/storage/pools/absent"), &admin))).await;
    let foreign = absent.body["foreign"].as_array().unwrap();
    let other = foreign.iter().find(|pool| pool["id"] == "66").unwrap();
    assert_eq!(other["name_taken"], true);
    assert_eq!(foreign.iter().find(|pool| pool["id"] == "42").unwrap()["name_taken"], false);

    let import = |body: Value| h.send(json(with_csrf(post("/api/v1/storage/pools/import"), &admin), body));
    assert_problem(&import(json!({ "name": "tank", "id": "66" })).await, StatusCode::CONFLICT, "name_taken");
    let taken = import(json!({ "name": "tank", "id": "66", "rename": "cold" })).await;
    assert_problem(&taken, StatusCode::CONFLICT, "name_taken");
    let renamed = import(json!({ "name": "tank", "id": "66", "rename": "tank2" })).await;
    assert_eq!(renamed.status, StatusCode::ACCEPTED);
    job_done(&h, renamed.body["id"].as_i64().unwrap()).await;
    assert_eq!(h.storage.calls()[0], "import tank 66 3 adopt=true force=false as tank2");
}

/// A pool imported under the configuration's name, though another than its
/// own: offered, and taken as the configuration's once confirmed.
#[tokio::test]
async fn another_pool_of_the_configurations_name_is_taken_as_its_own() {
    let h = Harness::new();
    h.storage.known.lock().unwrap().push(KnownPool {
        name: "tank".into(),
        volume: VolumeNumber::new(1).unwrap(),
        shares: vec!["photos".into()],
        guid: Some(1),
        docker: false,
    });
    let admin = h.sign_in("alice", Role::Admin).await;
    let absent = h.send(empty(with_csrf(get("/api/v1/storage/pools/absent"), &admin))).await;
    assert_eq!(
        absent.body["not_the_configurations"],
        json!([{
            "pool": { "name": "tank", "volume": 1, "mount_point": "/volume1", "shares": ["photos"], "docker": false },
            "guid": "9846106214133009000",
        }])
    );
    let claim = |body: Value| h.send(json(with_csrf(post("/api/v1/storage/pools/claim"), &admin), body));
    let mistyped = claim(json!({ "name": "tank", "confirm": "tnak" })).await;
    assert_problem(&mistyped, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let taken = claim(json!({ "name": "tank", "confirm": "tank" })).await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT, "{:?}", taken.body);
    assert_eq!(h.storage.calls(), ["mount tank 1 photos"]);

    let viewer = h.sign_in("bob", Role::ReadOnly).await;
    let body = json!({ "name": "tank", "confirm": "tank" });
    let refused = h.send(json(with_csrf(post("/api/v1/storage/pools/claim"), &viewer), body)).await;
    assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
}

#[tokio::test]
async fn importing_is_for_administrators_only() {
    let h = Harness::new();
    restored(&h);
    let viewer = h.sign_in("bob", Role::ReadOnly).await;
    let absent = h.send(empty(with_csrf(get("/api/v1/storage/pools/absent"), &viewer))).await;
    assert_problem(&absent, StatusCode::FORBIDDEN, "forbidden");
    let body = json!({ "name": "stray", "id": "42" });
    let import = h.send(json(with_csrf(post("/api/v1/storage/pools/import"), &viewer), body)).await;
    assert_problem(&import, StatusCode::FORBIDDEN, "forbidden");
    assert!(h.storage.calls().is_empty());
}

/// A pool on no disk is forgotten once its name is typed again; one on the
/// disks is not, and only administrators may.
#[tokio::test]
async fn a_pool_gone_for_good_is_forgotten() {
    let h = Harness::new();
    restored(&h);
    let forget = |who, body: Value| h.send(json(with_csrf(post("/api/v1/storage/pools/forget"), who), body));
    let viewer = h.sign_in("bob", Role::ReadOnly).await;
    let refused = forget(&viewer, json!({ "name": "cold", "confirm": "cold" })).await;
    assert_problem(&refused, StatusCode::FORBIDDEN, "forbidden");
    let admin = h.sign_in("alice", Role::Admin).await;
    let mistyped = forget(&admin, json!({ "name": "cold", "confirm": "clod" })).await;
    assert_problem(&mistyped, StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch");
    let on_the_disks = forget(&admin, json!({ "name": "tank", "confirm": "tank" })).await;
    assert_problem(&on_the_disks, StatusCode::NOT_FOUND, "not_found");
    assert!(h.storage.calls().is_empty());

    let forgotten = forget(&admin, json!({ "name": "cold", "confirm": "cold" })).await;

    assert_eq!(forgotten.status, StatusCode::NO_CONTENT, "{:?}", forgotten.body);
    assert_eq!(h.storage.calls(), ["forget cold 2"]);
    assert_eq!(*h.storage.pools_forgotten.lock().unwrap(), ["cold"]);

    // Docker's data goes with it only when the request says so.
    h.storage.occupants.lock().unwrap().push((2, zendiloos_storage::domain::Occupant::Docker));
    let refused = forget(&admin, json!({ "name": "cold", "confirm": "cold" })).await;
    assert_problem(&refused, StatusCode::CONFLICT, "pool_in_use");
    let forgotten = forget(&admin, json!({ "name": "cold", "confirm": "cold", "docker": true })).await;
    assert_eq!(forgotten.status, StatusCode::NO_CONTENT, "{:?}", forgotten.body);
    assert_eq!(h.storage.calls()[1], "forget cold 2 with Docker's data");
}
