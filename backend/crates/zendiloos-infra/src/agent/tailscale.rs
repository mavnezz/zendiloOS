use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_agent_proto::{
    AgentTransport, ErrorCode, PackageRunState, PackageTask, Request, Response, TailscaleState,
    TailscaleStatus,
};
use zendiloos_kernel::{RequestContext, Timestamp};
use zendiloos_tailscale::application::{HostError, TailscaleHost};
use zendiloos_tailscale::domain::{Device, Node, State};

use super::{call_raw, refusal, unexpected};

const PACKAGES_POLL: Duration = if cfg!(test) { Duration::from_millis(5) } else { Duration::from_secs(2) };
const PACKAGES_TIMEOUT: Duration = Duration::from_secs(3600);

/// [`TailscaleHost`] through the system agent.
pub struct AgentTailscale {
    transport: Arc<dyn AgentTransport>,
}

/// A time as tailscaled writes it (RFC 3339); the year 1 is its "never".
fn time(text: Option<String>) -> Option<Timestamp> {
    let seconds = text?.parse::<jiff::Timestamp>().ok()?.as_second();
    (seconds > 0).then(|| Timestamp::from_unix_seconds(seconds))
}

fn node(told: TailscaleStatus) -> Node {
    Node {
        state: match told.state {
            TailscaleState::NotRunning => State::NotRunning,
            TailscaleState::NeedsLogin => State::SignedOut,
            TailscaleState::NeedsApproval => State::NeedsApproval,
            TailscaleState::Stopped => State::Disconnected,
            TailscaleState::Starting => State::Connecting,
            TailscaleState::Connected => State::Connected,
        },
        sign_in_url: told.sign_in_url,
        name: told.name,
        addresses: told.addresses,
        network: told.network,
        account: told.account,
        key_expires_at: time(told.key_expires_at),
        key_expired: told.key_expired,
        problems: told.problems,
        devices: told
            .devices
            .into_iter()
            .map(|device| Device {
                name: device.name,
                os: device.os,
                addresses: device.addresses,
                online: device.online,
                last_seen: time(device.last_seen),
                account: device.account,
            })
            .collect(),
    }
}

/// The agent's answer, with what it refused or could not do as an error.
fn answer(response: Response) -> Result<Response, HostError> {
    match response {
        Response::Error { code: ErrorCode::Forbidden | ErrorCode::Conflict, message } => {
            Err(HostError::Refused(refusal(&message)))
        }
        Response::Error { message, .. } => Err(HostError::Failed(message)),
        response => Ok(response),
    }
}

impl AgentTailscale {
    pub fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self { transport }
    }

    async fn call(&self, request: Request, context: &RequestContext) -> Result<Option<Node>, HostError> {
        match answer(call_raw(self.transport.as_ref(), request, context).await?)? {
            Response::Tailscale { installed: true, node: Some(told) } => Ok(Some(node(told))),
            Response::Tailscale { .. } => Ok(None),
            other => Err(unexpected(other).into()),
        }
    }

    async fn changed(&self, request: Request, context: &RequestContext) -> Result<Node, HostError> {
        self.call(request, context)
            .await?
            .ok_or_else(|| HostError::Refused("Tailscale is not installed".into()))
    }

    /// Runs `task` of apt and waits for its end, for an hour at most.
    async fn packages(&self, task: PackageTask, context: &RequestContext) -> Result<(), HostError> {
        let request = Request::StartPackages { task, release: None };
        let id = match answer(call_raw(self.transport.as_ref(), request, context).await?)? {
            Response::PackagesStarted { id } => id,
            other => return Err(unexpected(other).into()),
        };
        let deadline = tokio::time::Instant::now() + PACKAGES_TIMEOUT;
        loop {
            tokio::time::sleep(PACKAGES_POLL).await;
            let state = call_raw(self.transport.as_ref(), Request::PackagesState {}, context).await?;
            let run = match answer(state)? {
                Response::Packages { run, .. } => run,
                other => return Err(unexpected(other).into()),
            };
            match run {
                Some(run) if run.id == id && run.state == PackageRunState::Succeeded => return Ok(()),
                Some(run) if run.id == id && run.state == PackageRunState::Failed => {
                    return Err(HostError::Failed(run.error.unwrap_or_else(|| "apt failed".into())));
                }
                _ if tokio::time::Instant::now() > deadline => {
                    return Err(HostError::Failed("apt did not finish within an hour".into()));
                }
                _ => {}
            }
        }
    }
}

#[async_trait]
impl TailscaleHost for AgentTailscale {
    async fn node(&self, context: &RequestContext) -> Result<Option<Node>, HostError> {
        self.call(Request::TailscaleState {}, context).await
    }

    async fn install(&self, context: &RequestContext) -> Result<(), HostError> {
        self.packages(PackageTask::InstallTailscale, context).await
    }

    async fn remove(&self, context: &RequestContext) -> Result<(), HostError> {
        self.packages(PackageTask::RemoveTailscale, context).await
    }

    async fn connect(&self, context: &RequestContext) -> Result<Node, HostError> {
        self.changed(Request::ConnectTailscale {}, context).await
    }

    async fn disconnect(&self, context: &RequestContext) -> Result<Node, HostError> {
        self.changed(Request::DisconnectTailscale {}, context).await
    }

    async fn sign_out(&self, context: &RequestContext) -> Result<Node, HostError> {
        self.changed(Request::SignOutTailscale {}, context).await
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_agent_proto::{PackageRun, TailscaleDevice};

    use super::*;
    use crate::agent::scripted::Scripted;

    fn context() -> RequestContext {
        RequestContext::default()
    }

    fn run(state: PackageRunState, error: Option<&str>) -> Response {
        Response::Packages {
            run: Some(PackageRun {
                id: "ab".into(),
                task: PackageTask::InstallTailscale,
                state,
                step: "install".into(),
                started_at: 1,
                finished_at: None,
                error: error.map(str::to_owned),
                release: None,
                report: None,
            }),
            update: None,
            running_kernel: None,
        }
    }

    #[tokio::test]
    async fn the_state_is_told_in_the_contexts_words() {
        let told = TailscaleStatus {
            key_expires_at: Some("2027-06-30T08:00:00Z".into()),
            devices: vec![TailscaleDevice {
                name: "phone".into(),
                os: "iOS".into(),
                addresses: vec![],
                online: true,
                last_seen: Some("0001-01-01T00:00:00Z".into()),
                account: None,
            }],
            ..TailscaleStatus::only(TailscaleState::Connected)
        };
        let scripted = Arc::new(Scripted::answering([
            Response::Tailscale { installed: false, node: None },
            Response::Tailscale { installed: true, node: Some(told) },
        ]));
        let host = AgentTailscale::new(scripted.clone());
        assert_eq!(host.node(&context()).await.unwrap(), None);
        let node = host.node(&context()).await.unwrap().unwrap();
        assert_eq!(node.state, State::Connected);
        assert_eq!(node.key_expires_at, Some(Timestamp::from_unix_seconds(1_814_342_400)));
        assert_eq!(node.devices[0].last_seen, None, "the year 1 is never");
    }

    #[tokio::test]
    async fn installing_waits_for_apt_and_tells_its_failure() {
        let scripted = Arc::new(Scripted::answering([
            Response::PackagesStarted { id: "ab".into() },
            run(PackageRunState::Running, None),
            run(PackageRunState::Succeeded, None),
            Response::PackagesStarted { id: "ab".into() },
            run(PackageRunState::Failed, Some("apt-get update failed")),
            Response::Error { code: ErrorCode::Forbidden, message: "refused: apt is busy".into() },
        ]));
        let host = AgentTailscale::new(scripted.clone());
        host.install(&context()).await.unwrap();
        let failed = host.remove(&context()).await.unwrap_err();
        assert!(matches!(failed, HostError::Failed(reason) if reason == "apt-get update failed"));
        let busy = host.install(&context()).await.unwrap_err();
        assert!(matches!(busy, HostError::Refused(reason) if reason == "apt is busy"));
        let asked = scripted.asked();
        assert!(matches!(asked[0], Request::StartPackages { task: PackageTask::InstallTailscale, .. }));
        assert!(matches!(asked[3], Request::StartPackages { task: PackageTask::RemoveTailscale, .. }));
    }
}
