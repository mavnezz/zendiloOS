//! What the sandboxes reach (`sandboxes.manage`): what is opened to a
//! sandbox in the LAN; the relay's connection log across the sandboxes or
//! one's, refused ones on their own; and a sandbox's agent installed again.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_sandboxes::domain::{
    LOG_PAGE_MOST, LogEntry, LogQuery, LostWhy, Outcome, Service, opening_for,
};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, ApiPath as Path, ApiQuery, Client};
use crate::routes::sandboxes::{Sandbox, sandbox_dto};
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(sandbox_connections))
        .routes(routes!(set_sandbox_openings))
        .routes(routes!(install_sandbox_agent))
}

/// What is to be opened to a sandbox.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxOpeningsRequest {
    /// Each an IPv4 address or network (`/8` at the widest), with a port
    /// or without: `192.168.1.20`, `192.168.1.0/24`, `10.20.30.79:5432`.
    /// The same one once; empty: none.
    #[schema(max_items = 64)]
    pub openings: Vec<String>,
}

/// What is opened to a sandbox now.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxOpeningsSet {
    pub sandbox: Sandbox,
    /// The relay goes by them (or the sandbox does not run). False where it
    /// could not be told: until it is, asked again every half minute, it
    /// goes by those of before.
    pub in_force: bool,
}

/// Sets what is opened to a sandbox although the relay's rules close it
/// (`sandboxes.openings`): hosts and networks in the LAN, a VPN's or
/// Docker's, with all their ports or one. The NAS itself opens only on a
/// port named, and never on one of its own services' (its web interface,
/// SSH, Samba, NFS, being found, NUT's server); the loopback, link-local,
/// multicast and reserved addresses never. At any time: the relay takes
/// them at once while the sandbox runs (one taken away is refused from
/// then on, and what it held open is closed); its guest lets a new one through from its next start. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    put,
    path = "/sandboxes/{id}/openings",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = SandboxOpeningsRequest,
    responses(
        (status = OK, body = SandboxOpeningsSet),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`; `refused`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`: not an address or network, too wide, never opened, more than 64"),
    )
)]
async fn set_sandbox_openings(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<SandboxOpeningsRequest>,
) -> Result<Json<SandboxOpeningsSet>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let (view, in_force) =
        state.sandboxes.set_openings(&id, &request.openings, &auth.0.actor(), &client).await?;
    Ok(Json(SandboxOpeningsSet { sandbox: sandbox_dto(view), in_force }))
}

/// The entries a page holds unless asked for fewer.
const DEFAULT_LIMIT: u32 = 200;
/// A lost entry's reason where one peer made its entries faster than the
/// log takes them.
const TOO_FAST: &str = "too_fast";

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ConnectionParams {
    /// One sandbox's, by id (and the entries lost while the log was read too
    /// slowly, which may have been its).
    pub sandbox: Option<String>,
    /// The refused only.
    #[serde(default)]
    pub refused: bool,
    /// `older` of the previous page.
    pub before: Option<i64>,
    /// 1 to 500; 200 if absent.
    pub limit: Option<u32>,
}

/// The relay's service a connection used.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionService {
    /// A TCP connection of the guest's.
    Tcp,
    /// A DNS query.
    Dns,
    /// A request through the gateway, which adds the sandbox's key.
    Gateway,
    /// Not a connection: entries that never reached the log.
    Lost,
}

/// How a connection ended.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionOutcome {
    Ok,
    /// Refused by the relay: a closed address (the NAS, the LAN), a peer
    /// that is no running sandbox, too many at once.
    Refused,
    /// Allowed, but it could not be carried out.
    Failed,
    /// Entries that never reached the log (`count` says how many).
    Lost,
}

/// An entry of the connection log.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxConnection {
    pub id: i64,
    /// When it began, in milliseconds since 1970 (UTC).
    pub at_ms: i64,
    /// The sandbox's id; none for a peer that was no running sandbox, and
    /// for entries lost while the log was read too slowly.
    pub sandbox: Option<String>,
    /// Its name, while it is there.
    pub sandbox_name: Option<String>,
    pub cid: u32,
    pub service: ConnectionService,
    pub duration_ms: u64,
    /// `address:port`, the provider's host and port for the gateway.
    pub destination: Option<String>,
    /// The TLS server name or HTTP `Host`, the DNS question and its type,
    /// the gateway's method and path.
    pub name: Option<String>,
    /// The provider's HTTP status (gateway).
    pub status: Option<u16>,
    /// Bytes from the sandbox, and to it.
    pub up: u64,
    pub down: u64,
    pub outcome: ConnectionOutcome,
    /// The relay's word for a refusal or failure: `closed_address`,
    /// `host_address`, `unknown_peer`, `too_many`, `timeout`, …; for a lost
    /// entry `too_fast` where one peer made them faster than the log takes
    /// them (none: the log was read too slowly).
    pub reason: Option<String>,
    /// Refusals like it left out since its last entry; for a lost entry,
    /// how many were lost.
    pub count: u64,
    /// For a TCP connection refused as closed (`closed_address`,
    /// `host_address`): the opening that lets it through, its address and
    /// port (`192.168.1.20:445`); none where no opening can.
    pub opening: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxConnections {
    /// Newest first.
    pub entries: Vec<SandboxConnection>,
    /// Pass as `before` for the next, older page; absent at the end.
    pub older: Option<i64>,
}

/// The connection log, newest first: across the sandboxes, or one's, or
/// the refused only. Kept 14 days and 100 000 entries at most. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/connections",
    tag = "sandboxes",
    security(("session" = [])),
    params(ConnectionParams),
    responses(
        (status = OK, body = SandboxConnections),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such sandbox"),
    )
)]
async fn sandbox_connections(
    auth: Auth,
    State(state): State<ApiState>,
    ApiQuery(params): ApiQuery<ConnectionParams>,
) -> Result<Json<SandboxConnections>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, LOG_PAGE_MOST);
    let query = LogQuery { sandbox: params.sandbox, refused: params.refused, before: params.before, limit };
    let view = state.sandboxes.connections(query).await?;
    let older =
        (view.entries.len() >= limit as usize).then(|| view.entries.last().map(|logged| logged.id)).flatten();
    let entries = view
        .entries
        .into_iter()
        .map(|logged| match logged.entry {
            LogEntry::Connection(connection) => SandboxConnection {
                opening: (connection.service == Service::Tcp
                    && connection.outcome == Outcome::Refused
                    && matches!(connection.reason.as_deref(), Some("closed_address" | "host_address")))
                .then(|| connection.destination.as_deref().and_then(opening_for))
                .flatten()
                .map(|opening| opening.to_string()),
                id: logged.id,
                at_ms: connection.started_ms,
                sandbox_name: connection.sandbox.as_ref().and_then(|id| view.names.get(id).cloned()),
                sandbox: connection.sandbox,
                cid: connection.cid,
                service: match connection.service {
                    Service::Tcp => ConnectionService::Tcp,
                    Service::Dns => ConnectionService::Dns,
                    Service::Gateway => ConnectionService::Gateway,
                },
                duration_ms: connection.duration_ms,
                destination: connection.destination,
                name: connection.name,
                status: connection.status,
                up: connection.up,
                down: connection.down,
                outcome: match connection.outcome {
                    Outcome::Ok => ConnectionOutcome::Ok,
                    Outcome::Refused => ConnectionOutcome::Refused,
                    Outcome::Failed => ConnectionOutcome::Failed,
                },
                reason: connection.reason,
                count: connection.suppressed,
            },
            LogEntry::Lost { at_ms, entries, why, sandbox, cid } => SandboxConnection {
                id: logged.id,
                at_ms,
                sandbox_name: sandbox.as_ref().and_then(|id| view.names.get(id).cloned()),
                sandbox,
                cid,
                service: ConnectionService::Lost,
                duration_ms: 0,
                destination: None,
                name: None,
                status: None,
                up: 0,
                down: 0,
                outcome: ConnectionOutcome::Lost,
                reason: match why {
                    LostWhy::Lagged => None,
                    LostWhy::TooFast => Some(TOO_FAST.to_owned()),
                },
                count: entries,
                opening: None,
            },
        })
        .collect();
    Ok(Json(SandboxConnections { entries, older }))
}

/// Asks a running sandbox's guest tools to run its agent's installer again
/// (after a failure, or over one that is there to repair it;
/// `sandboxes.agent_install`); its output shows in the tmux session
/// `install`. Asked while it runs, it is that run. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/agent/install",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = ACCEPTED),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_not_running`; `sandbox_busy`; `sandbox_no_agent`: a shell only; `refused`: its guest tools are not there"),
    )
)]
async fn install_sandbox_agent(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.install_agent(&id, &auth.0.actor(), &client).await?;
    Ok(StatusCode::ACCEPTED)
}
