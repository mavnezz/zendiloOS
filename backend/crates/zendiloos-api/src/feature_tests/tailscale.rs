//! Tailscale through the API: installed in a job, signed in at a page only
//! administrators get, disconnected, signed out, removed.

use axum::http::{Method, StatusCode};
use serde_json::json;
use zendiloos_identity::domain::Role;
use zendiloos_kernel::Timestamp;
use zendiloos_tailscale::domain::{Device, Node, State};
use zendiloos_tailscale::testing::PAGE;

use crate::tests::{Harness, Reply, Session, assert_problem, changing, empty, get, with_csrf};

async fn post(h: &Harness, session: &Session, action: &str) -> Reply {
    let uri = format!("/api/v1/tailscale/{action}");
    h.send(empty(with_csrf(changing(Method::POST, &uri), session))).await
}

async fn read(h: &Harness, session: &Session) -> Reply {
    h.send(empty(with_csrf(get("/api/v1/tailscale"), session))).await
}

#[tokio::test]
async fn an_administrator_takes_the_nas_into_a_network_and_out_again() {
    let h = Harness::new();
    let admin = h.sign_in("alice", Role::Admin).await;
    assert_eq!(read(&h, &admin).await.body, json!({ "installed": false, "node": null }));
    assert_problem(&post(&h, &admin, "connect").await, StatusCode::CONFLICT, "tailscale_not_installed");
    assert_problem(&post(&h, &admin, "remove").await, StatusCode::CONFLICT, "tailscale_not_installed");

    let install = post(&h, &admin, "install").await;
    assert_eq!(install.status, StatusCode::ACCEPTED, "{:?}", install.body);
    assert_eq!(install.body["kind"], "tailscale.install");
    h.tailscale_host.stands(State::SignedOut);
    assert_problem(&post(&h, &admin, "install").await, StatusCode::CONFLICT, "tailscale_installed");

    let asked = post(&h, &admin, "connect").await;
    assert_eq!(asked.status, StatusCode::OK, "{:?}", asked.body);
    assert_eq!(
        (&asked.body["node"]["state"], &asked.body["node"]["sign_in_url"]),
        (&json!("signed_out"), &json!(PAGE))
    );

    *h.tailscale_host.node.lock().unwrap() = Some(Node {
        name: Some("nas.tail1234.ts.net".into()),
        addresses: vec!["100.64.0.1".parse().unwrap()],
        network: Some("someone@example.org".into()),
        account: Some("someone@example.org".into()),
        key_expires_at: Some(Timestamp::from_unix_seconds(1_814_342_400)),
        devices: vec![Device {
            name: "phone.tail1234.ts.net".into(),
            os: "iOS".into(),
            addresses: vec!["100.64.0.2".parse().unwrap()],
            online: false,
            last_seen: Some(Timestamp::from_unix_seconds(1_800_000_000)),
            account: None,
        }],
        ..Node::only(State::Connected)
    });
    assert_eq!(
        read(&h, &admin).await.body["node"],
        json!({
            "state": "connected",
            "sign_in_url": null,
            "name": "nas.tail1234.ts.net",
            "addresses": ["100.64.0.1"],
            "network": "someone@example.org",
            "account": "someone@example.org",
            "key_expires_at": 1_814_342_400,
            "key_expired": false,
            "problems": [],
            "devices": [{
                "name": "phone.tail1234.ts.net",
                "os": "iOS",
                "addresses": ["100.64.0.2"],
                "online": false,
                "last_seen": 1_800_000_000,
                "account": null,
            }],
        })
    );
    assert_eq!(post(&h, &admin, "disconnect").await.body["node"]["state"], "disconnected");
    assert_eq!(post(&h, &admin, "connect").await.body["node"]["state"], "connected");
    assert_eq!(post(&h, &admin, "sign-out").await.body["node"]["state"], "signed_out");

    *h.tailscale_host.fails.lock().unwrap() = Some("tailscale up: no".into());
    let failed = post(&h, &admin, "connect").await;
    assert_problem(&failed, StatusCode::BAD_GATEWAY, "agent_failed");
    *h.tailscale_host.fails.lock().unwrap() = None;
    assert_eq!(post(&h, &admin, "remove").await.body["kind"], "tailscale.remove");
}

#[tokio::test]
async fn nobody_else_sees_or_changes_anything_of_it() {
    let h = Harness::new();
    h.tailscale_host.stands(State::SignedOut);
    let viewer = h.sign_in("bob", Role::ReadOnly).await;
    assert_problem(&read(&h, &viewer).await, StatusCode::FORBIDDEN, "forbidden");
    for action in ["install", "remove", "connect", "disconnect", "sign-out"] {
        assert_problem(&post(&h, &viewer, action).await, StatusCode::FORBIDDEN, "forbidden");
    }
    let node = h.tailscale_host.node.lock().unwrap().clone();
    assert_eq!(node, Some(Node::only(State::SignedOut)), "nothing was done");
}
