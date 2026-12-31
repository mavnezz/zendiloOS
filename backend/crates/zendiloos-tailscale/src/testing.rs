//! In-memory adapters for Tailscale's ports, for tests here and in the API
//! crate.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zendiloos_jobs::Jobs;
use zendiloos_jobs::testing::MemoryJobs;
use zendiloos_kernel::{AuditEntry, AuditLog, Clock, PortError, RequestContext, Timestamp};
use zendiloos_notify::Notifier;
use zendiloos_notify::testing::MemoryNotifications;

use crate::application::{HostError, Tailscale, TailscaleHost, TailscalePorts, WatchStore};
use crate::domain::{Node, State, Watched};

/// The page a [`FakeHost`] is signed in at.
pub const PAGE: &str = "https://login.tailscale.com/a/1b2c3d";

#[derive(Default)]
pub struct MemoryWatch(pub Mutex<Watched>);

#[async_trait]
impl WatchStore for MemoryWatch {
    async fn load(&self) -> Result<Watched, PortError> {
        Ok(*self.0.lock().unwrap())
    }

    async fn save(&self, watched: &Watched) -> Result<(), PortError> {
        *self.0.lock().unwrap() = *watched;
        Ok(())
    }
}

/// Tailscale as a test sets it: `node` as the NAS stands, none while it is
/// not installed; every change fails while `fails` holds a reason.
#[derive(Default)]
pub struct FakeHost {
    pub node: Mutex<Option<Node>>,
    pub fails: Mutex<Option<String>>,
}

impl FakeHost {
    /// Installed, in `state`.
    pub fn stands(&self, state: State) {
        *self.node.lock().unwrap() = Some(Node::only(state));
    }

    fn change(&self, change: impl FnOnce(&mut Node)) -> Result<Node, HostError> {
        self.done()?;
        let mut node = self.node.lock().unwrap();
        let node = node.as_mut().ok_or_else(|| HostError::Refused("Tailscale is not installed".into()))?;
        change(node);
        Ok(node.clone())
    }

    fn done(&self) -> Result<(), HostError> {
        self.fails.lock().unwrap().clone().map_or(Ok(()), |reason| Err(HostError::Failed(reason)))
    }
}

#[async_trait]
impl TailscaleHost for FakeHost {
    async fn node(&self, _: &RequestContext) -> Result<Option<Node>, HostError> {
        Ok(self.node.lock().unwrap().clone())
    }

    async fn install(&self, _: &RequestContext) -> Result<(), HostError> {
        self.done()?;
        self.stands(State::SignedOut);
        Ok(())
    }

    async fn remove(&self, _: &RequestContext) -> Result<(), HostError> {
        self.done()?;
        *self.node.lock().unwrap() = None;
        Ok(())
    }

    async fn connect(&self, _: &RequestContext) -> Result<Node, HostError> {
        self.change(|node| match node.state {
            // Tailscale names the page from now on, whatever comes after.
            State::SignedOut => node.sign_in_url = Some(PAGE.to_owned()),
            _ => node.state = State::Connected,
        })
    }

    async fn disconnect(&self, _: &RequestContext) -> Result<Node, HostError> {
        self.change(|node| {
            if node.state != State::SignedOut {
                node.state = State::Disconnected;
            }
        })
    }

    async fn sign_out(&self, _: &RequestContext) -> Result<Node, HostError> {
        self.change(|node| {
            node.state = State::SignedOut;
            node.key_expires_at = None;
        })
    }
}

#[derive(Default)]
pub struct MemoryAudit(pub Mutex<Vec<AuditEntry>>);

impl MemoryAudit {
    pub fn actions(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().iter().map(|entry| entry.action).collect()
    }
}

#[async_trait]
impl AuditLog for MemoryAudit {
    async fn record(&self, entry: AuditEntry) -> Result<(), PortError> {
        self.0.lock().unwrap().push(entry);
        Ok(())
    }
}

/// A clock a test sets.
#[derive(Default)]
pub struct SetClock(pub Mutex<i64>);

impl Clock for SetClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_seconds(*self.0.lock().unwrap())
    }
}

/// The fakes behind a [`Tailscale`], for a test to look into.
#[derive(Default)]
pub struct Fakes {
    pub store: Arc<MemoryWatch>,
    pub host: Arc<FakeHost>,
    pub jobs: Arc<MemoryJobs>,
    pub notifications: Arc<MemoryNotifications>,
    pub audit: Arc<MemoryAudit>,
    pub clock: Arc<SetClock>,
}

/// The use cases over `fakes`.
pub fn tailscale(fakes: &Fakes) -> Tailscale {
    let clock = fakes.clock.clone();
    Tailscale::new(TailscalePorts {
        store: fakes.store.clone(),
        host: fakes.host.clone(),
        jobs: Jobs::new(fakes.jobs.clone(), clock.clone()),
        notifier: Notifier::new(fakes.notifications.clone(), clock.clone()),
        audit: fakes.audit.clone(),
        clock,
    })
}
