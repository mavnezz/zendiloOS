//! Tailscale's use cases: installing and removing it, its page, signing
//! in and out, connecting and disconnecting, and the watch over the key.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use zendiloos_jobs::{Job, JobError, Jobs};
use zendiloos_kernel::{Actor, AuditEntry, AuditLog, Clock, Outcome, PortError, RequestContext};
use zendiloos_notify::{Level, NewNotification, Notifier};

use crate::domain::{Node, Stage, State, Watched, days_until};

/// What was told of the key's expiry.
#[async_trait]
pub trait WatchStore: Send + Sync {
    async fn load(&self) -> Result<Watched, PortError>;
    async fn save(&self, watched: &Watched) -> Result<(), PortError>;
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The host refused, with its reason.
    #[error("{0}")]
    Refused(String),
    /// A program failed, in its words.
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// Tailscale on the NAS.
#[async_trait]
pub trait TailscaleHost: Send + Sync {
    /// The NAS in its network; none while Tailscale is not installed.
    async fn node(&self, context: &RequestContext) -> Result<Option<Node>, HostError>;
    /// Adds Tailscale's archive and installs it; returns when it is done.
    async fn install(&self, context: &RequestContext) -> Result<(), HostError>;
    /// Signs the NAS out and removes Tailscale with all that was added for
    /// it; returns when it is done.
    async fn remove(&self, context: &RequestContext) -> Result<(), HostError>;
    /// Connects the NAS, or asks for the page to sign it in at.
    async fn connect(&self, context: &RequestContext) -> Result<Node, HostError>;
    async fn disconnect(&self, context: &RequestContext) -> Result<Node, HostError>;
    async fn sign_out(&self, context: &RequestContext) -> Result<Node, HostError>;
}

pub struct TailscalePorts {
    pub store: Arc<dyn WatchStore>,
    pub host: Arc<dyn TailscaleHost>,
    pub jobs: Jobs,
    pub notifier: Notifier,
    pub audit: Arc<dyn AuditLog>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, thiserror::Error)]
pub enum TailscaleError {
    #[error("Tailscale is not installed")]
    NotInstalled,
    #[error("Tailscale is installed already")]
    Installed,
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    HostFailed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<HostError> for TailscaleError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Refused(reason) => Self::Refused(reason),
            HostError::Failed(reason) => Self::HostFailed(reason),
            HostError::Port(error) => Self::Port(error),
        }
    }
}

/// A use case's error as its job tells it.
fn job_error(error: &TailscaleError) -> JobError {
    let code = if matches!(error, TailscaleError::Refused(_)) { "refused" } else { "agent_failed" };
    JobError::new(code, Some(error.to_string()))
}

#[derive(Clone)]
pub struct Tailscale {
    ports: Arc<TailscalePorts>,
    /// Someone asked to sign the NAS in, and it is not yet: the page's
    /// address is shown only then. Tailscale goes on naming one it gave out
    /// before, also after signing out.
    signing_in: Arc<AtomicBool>,
}

impl Tailscale {
    pub fn new(ports: TailscalePorts) -> Self {
        Self { ports: Arc::new(ports), signing_in: Arc::default() }
    }

    /// The NAS in its network; none while Tailscale is not installed.
    pub async fn node(&self, context: &RequestContext) -> Result<Option<Node>, TailscaleError> {
        Ok(self.ports.host.node(context).await?.map(|node| self.shown(node)))
    }

    fn shown(&self, mut node: Node) -> Node {
        // Signed in; while its service starts, that is still to be seen.
        if matches!(node.state, State::Connected | State::Disconnected | State::NeedsApproval) {
            self.signing_in.store(false, Ordering::Relaxed);
        }
        if node.state != State::SignedOut || !self.signing_in.load(Ordering::Relaxed) {
            node.sign_in_url = None;
        }
        node
    }

    /// Installs Tailscale, in a job.
    pub async fn install(&self, actor: &Actor, context: &RequestContext) -> Result<Job, TailscaleError> {
        if self.ports.host.node(context).await?.is_some() {
            return Err(TailscaleError::Installed);
        }
        let this = self.clone();
        self.job("tailscale.install", actor, context, |context| async move {
            this.ports.host.install(&context).await?;
            // One told of before is another machine's, from a backup of its
            // configuration, or of a Tailscale removed by hand.
            this.forget().await;
            Ok(())
        })
        .await
    }

    /// Signs the NAS out and removes Tailscale, in a job.
    pub async fn remove(&self, actor: &Actor, context: &RequestContext) -> Result<Job, TailscaleError> {
        if self.ports.host.node(context).await?.is_none() {
            return Err(TailscaleError::NotInstalled);
        }
        let this = self.clone();
        self.job("tailscale.remove", actor, context, |context| async move {
            this.ports.host.remove(&context).await?;
            this.forget().await;
            Ok(())
        })
        .await
    }

    async fn job<F>(
        &self,
        action: &'static str,
        actor: &Actor,
        context: &RequestContext,
        work: impl FnOnce(RequestContext) -> F + Send + 'static,
    ) -> Result<Job, TailscaleError>
    where
        F: Future<Output = Result<(), TailscaleError>> + Send + 'static,
    {
        let (this, who, context) = (self.clone(), actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start(action, Some("tailscale".into()), Some(actor), move |progress| async move {
                progress.step("packages", Some(0.05)).await;
                let done = work(context.clone()).await;
                this.audit(action, done.is_ok(), &who, &context).await;
                done.map_err(|error| job_error(&error))
            })
            .await?;
        Ok(job)
    }

    /// Connects the NAS; one that is not signed in gets the page for that,
    /// if not at once then with a later look at [`Tailscale::node`].
    pub async fn connect(&self, actor: &Actor, context: &RequestContext) -> Result<Node, TailscaleError> {
        self.needed(context).await?;
        self.signing_in.store(true, Ordering::Relaxed);
        let done = self.ports.host.connect(context).await;
        if done.is_err() {
            self.signing_in.store(false, Ordering::Relaxed);
        }
        self.audit("tailscale.connect", done.is_ok(), actor, context).await;
        Ok(self.shown(done?))
    }

    pub async fn disconnect(&self, actor: &Actor, context: &RequestContext) -> Result<Node, TailscaleError> {
        self.needed(context).await?;
        self.signing_in.store(false, Ordering::Relaxed);
        let done = self.ports.host.disconnect(context).await;
        self.audit("tailscale.disconnect", done.is_ok(), actor, context).await;
        Ok(self.shown(done?))
    }

    pub async fn sign_out(&self, actor: &Actor, context: &RequestContext) -> Result<Node, TailscaleError> {
        self.needed(context).await?;
        self.signing_in.store(false, Ordering::Relaxed);
        let done = self.ports.host.sign_out(context).await;
        self.audit("tailscale.sign_out", done.is_ok(), actor, context).await;
        let node = done?;
        self.forget().await;
        Ok(self.shown(node))
    }

    async fn needed(&self, context: &RequestContext) -> Result<(), TailscaleError> {
        match self.ports.host.node(context).await? {
            Some(_) => Ok(()),
            None => Err(TailscaleError::NotInstalled),
        }
    }

    /// Signed out on purpose, no key is left whose expiry could be told.
    async fn forget(&self) {
        if let Err(error) = self.ports.store.save(&Watched::default()).await {
            tracing::warn!(%error, "tailscale: cannot forget the key's expiry");
        }
    }

    /// One look at the key's expiry, and a notification for a stage
    /// reached since the last. Called every hour.
    pub async fn watch(&self) {
        let node = match self.ports.host.node(&RequestContext::default()).await {
            Ok(Some(node)) => node,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "tailscale: cannot read where the NAS stands");
                return;
            }
        };
        let kept = match self.ports.store.load().await {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!(%error, "tailscale: cannot read what was told of the key's expiry");
                return;
            }
        };
        let now = self.ports.clock.now();
        let (watched, news) = kept.look(&node, now);
        if watched != kept
            && let Err(error) = self.ports.store.save(&watched).await
        {
            // Told all the same: twice is better than never.
            tracing::warn!(%error, "tailscale: cannot keep what was told of the key's expiry");
        }
        let told = match (news, watched.expires_at) {
            (Some(Stage::Expired), _) => NewNotification::new(Level::Error, "tailscale_key_expired"),
            (Some(Stage::Soon | Stage::VerySoon), Some(at)) => {
                NewNotification::new(Level::Warning, "tailscale_key_expires")
                    .with("days", days_until(at, now).to_string())
            }
            _ => return,
        };
        self.ports.notifier.notify(told).await;
    }

    async fn audit(&self, action: &'static str, done: bool, actor: &Actor, context: &RequestContext) {
        let outcome = if done { Outcome::Success } else { Outcome::Failure };
        let entry = AuditEntry::new(self.ports.clock.now(), action, outcome, context)
            .by(actor)
            .target("tailscale".to_owned());
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, action, "tailscale: cannot write the audit log");
        }
    }
}

#[cfg(test)]
mod tests;
