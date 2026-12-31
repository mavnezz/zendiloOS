use zendiloos_jobs::{Job, JobState};
use zendiloos_kernel::{Actor, RequestContext, Timestamp};

use super::*;
use crate::testing::{Fakes, PAGE, tailscale};

const DAY: i64 = 24 * 3600;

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

fn told(fakes: &Fakes) -> Vec<String> {
    fakes.notifications.all().into_iter().map(|notification| notification.code).collect()
}

#[tokio::test]
async fn it_is_installed_once_and_removed_once() {
    let fakes = Fakes::default();
    let tailscale = tailscale(&fakes);
    assert_eq!(tailscale.node(&context()).await.unwrap(), None);
    let missing = tailscale.remove(&alice(), &context()).await.unwrap_err();
    assert!(matches!(missing, TailscaleError::NotInstalled));
    let missing = tailscale.connect(&alice(), &context()).await.unwrap_err();
    assert!(matches!(missing, TailscaleError::NotInstalled));

    let old = Watched { expires_at: Some(Timestamp::from_unix_seconds(DAY)), told: Some(Stage::Soon) };
    *fakes.store.0.lock().unwrap() = old;
    let job = tailscale.install(&alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(tailscale.node(&context()).await.unwrap().unwrap().state, State::SignedOut);
    assert_eq!(*fakes.store.0.lock().unwrap(), Watched::default(), "a restored backup's key is not this one");
    let again = tailscale.install(&alice(), &context()).await.unwrap_err();
    assert!(matches!(again, TailscaleError::Installed));

    *fakes.store.0.lock().unwrap() = old;
    let job = tailscale.remove(&alice(), &context()).await.unwrap();
    assert_eq!(finished(&fakes, &job).await.state, JobState::Succeeded);
    assert_eq!(tailscale.node(&context()).await.unwrap(), None);
    assert_eq!(*fakes.store.0.lock().unwrap(), Watched::default());
    assert_eq!(fakes.audit.actions(), ["tailscale.install", "tailscale.remove"]);
}

#[tokio::test]
async fn an_installation_that_fails_says_why() {
    let fakes = Fakes::default();
    *fakes.host.fails.lock().unwrap() = Some("apt-get update failed".into());
    let job = tailscale(&fakes).install(&alice(), &context()).await.unwrap();
    let job = finished(&fakes, &job).await;
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.unwrap();
    assert_eq!(
        (error.code.as_str(), error.detail.as_deref()),
        ("agent_failed", Some("apt-get update failed"))
    );
}

#[tokio::test]
async fn the_page_to_sign_in_at_is_shown_only_to_who_asked_for_it() {
    let fakes = Fakes::default();
    let tailscale = tailscale(&fakes);
    fakes.host.stands(State::SignedOut);
    let url = async |tailscale: &Tailscale| tailscale.node(&context()).await.unwrap().unwrap().sign_in_url;

    let node = tailscale.connect(&alice(), &context()).await.unwrap();
    assert_eq!(node.sign_in_url.as_deref(), Some(PAGE));
    assert_eq!(url(&tailscale).await.as_deref(), Some(PAGE), "as long as it is not used");

    // Signed in there, then out again here: Tailscale still names the page.
    fakes.host.node.lock().unwrap().as_mut().unwrap().state = State::Connected;
    assert_eq!(url(&tailscale).await, None);
    let node = tailscale.sign_out(&alice(), &context()).await.unwrap();
    assert_eq!((node.state, node.sign_in_url), (State::SignedOut, None));
    assert_eq!(url(&tailscale).await, None);

    // Connecting that fails leaves none to show.
    *fakes.host.fails.lock().unwrap() = Some("no".into());
    let error = tailscale.connect(&alice(), &context()).await.unwrap_err();
    assert!(matches!(error, TailscaleError::HostFailed(_)));
    assert_eq!(url(&tailscale).await, None);
    assert_eq!(fakes.audit.actions(), ["tailscale.connect", "tailscale.sign_out", "tailscale.connect"]);
}

#[tokio::test]
async fn a_signed_in_nas_is_disconnected_and_connected_again() {
    let fakes = Fakes::default();
    let tailscale = tailscale(&fakes);
    fakes.host.stands(State::Connected);
    assert_eq!(tailscale.disconnect(&alice(), &context()).await.unwrap().state, State::Disconnected);
    assert_eq!(tailscale.connect(&alice(), &context()).await.unwrap().state, State::Connected);
}

#[tokio::test]
async fn the_keys_end_is_told_in_time_and_once() {
    let fakes = Fakes::default();
    let tailscale = tailscale(&fakes);
    tailscale.watch().await;
    fakes.host.stands(State::Connected);
    fakes.host.node.lock().unwrap().as_mut().unwrap().key_expires_at =
        Some(Timestamp::from_unix_seconds(180 * DAY));
    let look = async |day: i64| {
        *fakes.clock.0.lock().unwrap() = day * DAY;
        tailscale.watch().await;
        tailscale.watch().await;
    };
    look(100).await;
    assert!(told(&fakes).is_empty());
    look(166).await;
    look(177).await;
    look(180).await;
    assert_eq!(told(&fakes), ["tailscale_key_expires", "tailscale_key_expires", "tailscale_key_expired"]);
    let days: Vec<Option<String>> =
        fakes.notifications.all().iter().map(|n| n.params.get("days").cloned()).collect();
    assert_eq!(days, [Some("14".into()), Some("3".into()), None]);

    // Signed out on purpose: no key, nothing to tell.
    tailscale.sign_out(&alice(), &context()).await.unwrap();
    look(200).await;
    assert_eq!(told(&fakes).len(), 3);
}
