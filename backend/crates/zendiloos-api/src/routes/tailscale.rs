//! Tailscale: the NAS as a device of its owner's network, a plugin of the
//! App Center (docs/architecture.md, 4.19).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_tailscale::application::TailscaleError;
use zendiloos_tailscale::domain::{Node, State as NodeState};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::Client;
use crate::routes::jobs::Job;
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(tailscale))
        .routes(routes!(install_tailscale))
        .routes(routes!(remove_tailscale))
        .routes(routes!(connect_tailscale))
        .routes(routes!(disconnect_tailscale))
        .routes(routes!(sign_out_tailscale))
}

impl From<TailscaleError> for ApiError {
    fn from(error: TailscaleError) -> Self {
        let rejected = |status, code, detail| ApiError::Rejected { status, code, detail };
        match error {
            TailscaleError::NotInstalled => rejected(StatusCode::CONFLICT, "tailscale_not_installed", None),
            TailscaleError::Installed => rejected(StatusCode::CONFLICT, "tailscale_installed", None),
            TailscaleError::Refused(detail) => rejected(StatusCode::CONFLICT, "refused", Some(detail)),
            TailscaleError::HostFailed(detail) => {
                rejected(StatusCode::BAD_GATEWAY, "agent_failed", Some(detail))
            }
            TailscaleError::Port(e) => ApiError::internal(e),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TailscaleState {
    /// Its service does not answer; connecting starts it.
    NotRunning,
    /// Not signed in, or the key has expired.
    SignedOut,
    /// Signed in, but the network's owner must approve the NAS first.
    NeedsApproval,
    /// Signed in, and disconnected on purpose.
    Disconnected,
    Connecting,
    Connected,
}

/// Another device of the network.
#[derive(Debug, Serialize, ToSchema)]
pub struct TailscaleDevice {
    pub name: String,
    pub os: String,
    pub addresses: Vec<String>,
    pub online: bool,
    /// When it was last there, Unix seconds, where that is known.
    pub last_seen: Option<i64>,
    pub account: Option<String>,
}

/// The NAS in its network.
#[derive(Debug, Serialize, ToSchema)]
pub struct TailscaleNode {
    pub state: TailscaleState,
    /// The page of Tailscale's to sign the NAS in at; there once someone
    /// asked to connect it, and until it is signed in.
    pub sign_in_url: Option<String>,
    /// Its name in the network, where devices find it.
    pub name: Option<String>,
    pub addresses: Vec<String>,
    pub network: Option<String>,
    pub account: Option<String>,
    /// When its key expires, Unix seconds; null for one that does not.
    pub key_expires_at: Option<i64>,
    pub key_expired: bool,
    /// What Tailscale itself complains about, in its words.
    pub problems: Vec<String>,
    pub devices: Vec<TailscaleDevice>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TailscaleOverview {
    pub installed: bool,
    /// Null while it is not installed.
    pub node: Option<TailscaleNode>,
}

impl From<Node> for TailscaleNode {
    fn from(node: Node) -> Self {
        Self {
            state: match node.state {
                NodeState::NotRunning => TailscaleState::NotRunning,
                NodeState::SignedOut => TailscaleState::SignedOut,
                NodeState::NeedsApproval => TailscaleState::NeedsApproval,
                NodeState::Disconnected => TailscaleState::Disconnected,
                NodeState::Connecting => TailscaleState::Connecting,
                NodeState::Connected => TailscaleState::Connected,
            },
            sign_in_url: node.sign_in_url,
            name: node.name,
            addresses: node.addresses.iter().map(ToString::to_string).collect(),
            network: node.network,
            account: node.account,
            key_expires_at: node.key_expires_at.map(|at| at.unix_seconds()),
            key_expired: node.key_expired,
            problems: node.problems,
            devices: node
                .devices
                .into_iter()
                .map(|device| TailscaleDevice {
                    name: device.name,
                    os: device.os,
                    addresses: device.addresses.iter().map(ToString::to_string).collect(),
                    online: device.online,
                    last_seen: device.last_seen.map(|at| at.unix_seconds()),
                    account: device.account,
                })
                .collect(),
        }
    }
}

impl From<Option<Node>> for TailscaleOverview {
    fn from(node: Option<Node>) -> Self {
        Self { installed: node.is_some(), node: node.map(Into::into) }
    }
}

/// Whether Tailscale is installed, where the NAS stands in its network, and
/// the network's devices. Needs `system.manage`: whoever has the page to
/// sign in at can take the NAS into a network of their own.
#[utoipa::path(
    get,
    path = "/tailscale",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = OK, body = TailscaleOverview),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`"),
    )
)]
async fn tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<TailscaleOverview>, ApiError> {
    auth.require(Permission::SystemManage)?;
    Ok(Json(state.tailscale.node(&client).await?.into()))
}

/// Adds Tailscale's archive and installs Tailscale from it, as a job. Needs
/// `system.manage`.
#[utoipa::path(
    post,
    path = "/tailscale/install",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = ACCEPTED, body = Job),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`, `csrf_rejected`"),
        (status = CONFLICT, body = Problem, description = "`tailscale_installed`"),
    )
)]
async fn install_tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SystemManage)?;
    let job = state.tailscale.install(&auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Signs the NAS out and removes Tailscale, its archive and the NAS's key,
/// as a job. Needs `system.manage`.
#[utoipa::path(
    post,
    path = "/tailscale/remove",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = ACCEPTED, body = Job),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`, `csrf_rejected`"),
        (status = CONFLICT, body = Problem, description = "`tailscale_not_installed`"),
    )
)]
async fn remove_tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SystemManage)?;
    let job = state.tailscale.remove(&auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Connects the NAS to its network. One that is not signed in gets a page
/// of Tailscale's to do that at (`sign_in_url`), at once or a moment later.
/// Needs `system.manage`.
#[utoipa::path(
    post,
    path = "/tailscale/connect",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = OK, body = TailscaleOverview),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`, `csrf_rejected`"),
        (status = CONFLICT, body = Problem, description = "`tailscale_not_installed`, `refused`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`"),
    )
)]
async fn connect_tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<TailscaleOverview>, ApiError> {
    auth.require(Permission::SystemManage)?;
    Ok(Json(Some(state.tailscale.connect(&auth.0.actor(), &client).await?).into()))
}

/// Disconnects the NAS from its network; it stays signed in. Needs
/// `system.manage`.
#[utoipa::path(
    post,
    path = "/tailscale/disconnect",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = OK, body = TailscaleOverview),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`, `csrf_rejected`"),
        (status = CONFLICT, body = Problem, description = "`tailscale_not_installed`, `refused`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`"),
    )
)]
async fn disconnect_tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<TailscaleOverview>, ApiError> {
    auth.require(Permission::SystemManage)?;
    Ok(Json(Some(state.tailscale.disconnect(&auth.0.actor(), &client).await?).into()))
}

/// Signs the NAS out of its network: its key is void. Needs
/// `system.manage`.
#[utoipa::path(
    post,
    path = "/tailscale/sign-out",
    tag = "tailscale",
    security(("session" = [])),
    responses(
        (status = OK, body = TailscaleOverview),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`, `csrf_rejected`"),
        (status = CONFLICT, body = Problem, description = "`tailscale_not_installed`, `refused`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`"),
    )
)]
async fn sign_out_tailscale(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<TailscaleOverview>, ApiError> {
    auth.require(Permission::SystemManage)?;
    Ok(Json(Some(state.tailscale.sign_out(&auth.0.actor(), &client).await?).into()))
}
