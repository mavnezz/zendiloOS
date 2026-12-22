//! A sandbox's checkpoints (`sandboxes.manage`, administrators): snapshots
//! of its folder's share taken before each start of a read-write folder, by
//! hand and before an undo; what changed in the folder since one; the
//! folder copied back from one while the sandbox is stopped (a job).

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_sandboxes::domain::{self as domain, ChangeKind, CheckpointWhy, MAX_CHANGES};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, ApiPath as Path, Client};
use crate::routes::jobs::Job;
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(list_checkpoints, take_checkpoint))
        .routes(routes!(checkpoint_changes))
        .routes(routes!(undo_to_checkpoint))
}

/// Why a checkpoint was taken: before a start, by hand, or before the
/// folder was copied back from another.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxCheckpointWhy {
    Start,
    Hand,
    Undo,
}

/// A checkpoint of a sandbox's folder: a snapshot of its share, shown in
/// the share's snapshots too.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxCheckpoint {
    /// The share's snapshot: `zdl-YYYY-MM-DD_HH.MM.SS` (UTC).
    pub label: String,
    /// Unix seconds, as ZFS took it.
    pub taken_at: i64,
    /// None where it is not said.
    pub why: Option<SandboxCheckpointWhy>,
    /// What it holds that the share no longer does.
    pub used_bytes: u64,
}

fn checkpoint_dto(checkpoint: domain::Checkpoint) -> SandboxCheckpoint {
    SandboxCheckpoint {
        label: checkpoint.label,
        taken_at: checkpoint.taken_at.unix_seconds(),
        why: checkpoint.why.map(|why| match why {
            CheckpointWhy::Start => SandboxCheckpointWhy::Start,
            CheckpointWhy::Hand => SandboxCheckpointWhy::Hand,
            CheckpointWhy::Undo => SandboxCheckpointWhy::Undo,
        }),
        used_bytes: checkpoint.used_bytes,
    }
}

/// A sandbox's checkpoints.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxCheckpoints {
    /// Newest first.
    pub checkpoints: Vec<SandboxCheckpoint>,
    /// How many it keeps; older ones of its own go.
    pub keep: u32,
    /// The share of its folder and the folder in it; none for a sandbox
    /// without a folder, which has no checkpoints.
    pub share: Option<String>,
    pub folder: Option<String>,
    /// Its folder is read-write: one is taken before each start.
    pub at_start: bool,
}

/// A sandbox's checkpoints, newest first. Needs `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/{id}/checkpoints",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = OK, body = SandboxCheckpoints),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`"),
    )
)]
async fn list_checkpoints(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<Json<SandboxCheckpoints>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let view = state.sandboxes.checkpoints(&id, &client).await?;
    Ok(Json(SandboxCheckpoints {
        checkpoints: view.checkpoints.into_iter().map(checkpoint_dto).collect(),
        keep: view.keep,
        share: view.share.map(|share| share.name),
        folder: view.folder,
        at_start: view.at_start,
    }))
}

/// Takes a checkpoint of the sandbox's folder now (`sandboxes.checkpoint`),
/// running or stopped; older ones of its own beyond what it keeps go.
/// Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/checkpoints",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = CREATED, body = SandboxCheckpoint),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_no_folder`: it works on no folder; `sandbox_busy`; `refused`: the share's snapshots of this second and the next two are taken"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`share_not_found`"),
    )
)]
async fn take_checkpoint(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<SandboxCheckpoint>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let checkpoint = state.sandboxes.checkpoint_now(&id, &auth.0.actor(), &client).await?;
    Ok((StatusCode::CREATED, Json(checkpoint_dto(checkpoint))))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ChangesQuery {
    /// The first this many changes, 0 to 1000 (0 counts them only); 200 if
    /// left out.
    pub limit: Option<u32>,
}

/// What happened to an entry of the folder since a checkpoint.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxChangeKind {
    Added,
    Changed,
    Removed,
    Renamed,
}

/// An entry of the folder changed since a checkpoint.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxChange {
    pub kind: SandboxChangeKind,
    /// In the folder; empty for the folder itself.
    pub path: String,
    /// Where one renamed within the folder went.
    pub to: Option<String>,
    /// A folder rather than a file.
    pub folder: bool,
}

/// The folder's changes since a checkpoint.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxChanges {
    /// The first `limit`, as `zfs diff` lists them.
    pub changes: Vec<SandboxChange>,
    /// All of them.
    pub total: u64,
    /// There are more than listed.
    pub more: bool,
}

/// What changed in the sandbox's folder since one of its checkpoints:
/// added, changed, removed and renamed entries. Needs `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/{id}/checkpoints/{label}/changes",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path), ("label" = String, Path), ChangesQuery),
    responses(
        (status = OK, body = SandboxChanges),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such sandbox, or no checkpoint of its"),
        (status = CONFLICT, body = Problem, description = "`sandbox_no_folder`"),
        (status = BAD_GATEWAY, body = Problem, description = "`agent_failed`: `zfs diff`'s words"),
    )
)]
async fn checkpoint_changes(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path((id, label)): Path<(String, String)>,
    Query(query): Query<ChangesQuery>,
) -> Result<Json<SandboxChanges>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let limit = query.limit.unwrap_or(200).min(MAX_CHANGES);
    let changes = state.sandboxes.changes(&id, &label, limit, &client).await?;
    Ok(Json(SandboxChanges {
        changes: changes
            .changes
            .into_iter()
            .map(|change| SandboxChange {
                kind: match change.kind {
                    ChangeKind::Added => SandboxChangeKind::Added,
                    ChangeKind::Changed => SandboxChangeKind::Changed,
                    ChangeKind::Removed => SandboxChangeKind::Removed,
                    ChangeKind::Renamed => SandboxChangeKind::Renamed,
                },
                path: change.path,
                to: change.to,
                folder: change.folder,
            })
            .collect(),
        total: changes.total,
        more: changes.more,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoRequest {
    /// The sandbox's name, typed again.
    pub confirm: String,
}

/// Copies the sandbox's folder back from one of its checkpoints, as a job
/// (`sandboxes.undo`): only while it is stopped; a checkpoint is taken
/// first; what the checkpoint lacks is removed; the share's other folders
/// and snapshots stay as they are (never a rollback). Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/checkpoints/{label}/undo",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path), ("label" = String, Path)),
    request_body = UndoRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such sandbox, or no checkpoint of its"),
        (status = CONFLICT, body = Problem, description = "`sandbox_running`: stop it first; `sandbox_folder_busy`: another sandbox (named) works on the folder, one around it or one in it; `sandbox_busy`; `sandbox_no_folder`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn undo_to_checkpoint(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path((id, label)): Path<(String, String)>,
    ApiJson(request): ApiJson<UndoRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.undo(&id, &label, &request.confirm, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}
