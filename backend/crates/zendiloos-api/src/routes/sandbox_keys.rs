//! The keys the sandboxes' gateway adds (`sandboxes.manage`): listed with
//! the sandboxes that use them, added, renamed, replaced and removed; a
//! secret goes in and never comes out, in no answer and no log.

use std::fmt;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_sandboxes::application::{self as sandboxes, KeyView};
use zendiloos_sandboxes::domain::{self as domain, KeyKind, Provider};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, ApiPath as Path, Client};
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(list_sandbox_keys, add_sandbox_key))
        .routes(routes!(change_sandbox_key))
        .routes(routes!(remove_sandbox_key))
}

/// What a key is: its provider, and the header the gateway puts it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKeyKind {
    /// Anthropic's API key, sent as `x-api-key`.
    AnthropicApiKey,
    /// A Claude subscription token (`claude setup-token`), sent as
    /// `Authorization: Bearer` with the beta `oauth-2025-04-20`.
    ClaudeToken,
    /// OpenAI's API key, sent as `Authorization: Bearer`.
    OpenaiApiKey,
}

impl From<SandboxKeyKind> for KeyKind {
    fn from(kind: SandboxKeyKind) -> Self {
        match kind {
            SandboxKeyKind::AnthropicApiKey => Self::AnthropicApiKey,
            SandboxKeyKind::ClaudeToken => Self::ClaudeToken,
            SandboxKeyKind::OpenaiApiKey => Self::OpenaiApiKey,
        }
    }
}

impl From<KeyKind> for SandboxKeyKind {
    fn from(kind: KeyKind) -> Self {
        match kind {
            KeyKind::AnthropicApiKey => Self::AnthropicApiKey,
            KeyKind::ClaudeToken => Self::ClaudeToken,
            KeyKind::OpenaiApiKey => Self::OpenaiApiKey,
        }
    }
}

/// A provider the gateway has a route for.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProvider {
    Anthropic,
    Openai,
}

impl From<Provider> for SandboxProvider {
    fn from(provider: Provider) -> Self {
        match provider {
            Provider::Anthropic => Self::Anthropic,
            Provider::Openai => Self::Openai,
        }
    }
}

/// A key as a sandbox names it: never its secret.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxKeyRef {
    pub id: i64,
    pub name: String,
    pub kind: SandboxKeyKind,
    pub provider: SandboxProvider,
}

pub(super) fn key_ref(key: &domain::Key) -> SandboxKeyRef {
    SandboxKeyRef {
        id: key.id,
        name: key.name.clone(),
        kind: key.kind.into(),
        provider: key.kind.provider().into(),
    }
}

/// A key: its secret is set (there is no key without one) and never shown.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxKey {
    pub id: i64,
    pub name: String,
    pub kind: SandboxKeyKind,
    pub provider: SandboxProvider,
    /// The sandboxes that use it, by name: it is not removed while any
    /// does.
    pub used_by: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
    /// When its secret was last replaced (or it was added), Unix seconds.
    pub replaced_at: i64,
}

fn key_dto(view: KeyView) -> SandboxKey {
    let key = view.key;
    SandboxKey {
        kind: key.kind.into(),
        provider: key.kind.provider().into(),
        used_by: view.used_by,
        created_at: key.created_at.unix_seconds(),
        replaced_at: key.replaced_at.unix_seconds(),
        id: key.id,
        name: key.name,
    }
}

/// The keys, by name, with the sandboxes that use each; never a secret.
/// Needs `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/keys",
    tag = "sandboxes",
    security(("session" = [])),
    responses((status = OK, body = Vec<SandboxKey>), (status = FORBIDDEN, body = Problem, description = "`forbidden`"))
)]
async fn list_sandbox_keys(
    auth: Auth,
    State(state): State<ApiState>,
) -> Result<Json<Vec<SandboxKey>>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    Ok(Json(state.sandboxes.keys().await?.into_iter().map(key_dto).collect()))
}

/// A key to add. Its `Debug` shows nothing of the secret.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSandboxKeyRequest {
    /// 1 to 64 characters.
    pub name: String,
    pub kind: SandboxKeyKind,
    /// 1 to 4096 visible characters; spaces around it are dropped.
    pub secret: String,
}

impl fmt::Debug for AddSandboxKeyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddSandboxKeyRequest").field("name", &self.name).field("kind", &self.kind).finish()
    }
}

/// Adds a key (`sandboxes.key_add`, its name in the audit log, never its
/// secret). Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/keys",
    tag = "sandboxes",
    security(("session" = [])),
    request_body = AddSandboxKeyRequest,
    responses(
        (status = CREATED, body = SandboxKey),
        (status = CONFLICT, body = Problem, description = "`name_taken`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`: a name or secret out of range"),
    )
)]
async fn add_sandbox_key(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<AddSandboxKeyRequest>,
) -> Result<(StatusCode, Json<SandboxKey>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let new =
        sandboxes::NewKey { name: request.name, kind: request.kind.into(), secret: request.secret.into() };
    let view = state.sandboxes.add_key(new, &auth.0.actor(), &client).await?;
    Ok((StatusCode::CREATED, Json(key_dto(view))))
}

/// A key's change: its name, and a new secret where one is given. Its
/// `Debug` shows nothing of the secret.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeSandboxKeyRequest {
    pub name: String,
    /// Replaces the secret; left out or empty, it stays.
    #[serde(default)]
    pub secret: Option<String>,
}

impl fmt::Debug for ChangeSandboxKeyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangeSandboxKeyRequest")
            .field("name", &self.name)
            .field("secret", &self.secret.as_ref().map(|_| "…"))
            .finish()
    }
}

/// Renames a key and, where a secret is given, replaces it
/// (`sandboxes.key_replace`; a rename alone `sandboxes.key_rename`): the
/// running sandboxes that use it get the new one at once. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    put,
    path = "/sandboxes/keys/{id}",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = i64, Path)),
    request_body = ChangeSandboxKeyRequest,
    responses(
        (status = OK, body = SandboxKey),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`name_taken`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`"),
    )
)]
async fn change_sandbox_key(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<i64>,
    ApiJson(request): ApiJson<ChangeSandboxKeyRequest>,
) -> Result<Json<SandboxKey>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let secret = request.secret.filter(|secret| !secret.trim().is_empty()).map(Into::into);
    let edit = sandboxes::KeyEdit { name: request.name, secret };
    Ok(Json(key_dto(state.sandboxes.change_key(id, edit, &auth.0.actor(), &client).await?)))
}

/// Removes a key no sandbox uses (`sandboxes.key_remove`). Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/keys/{id}/delete",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = i64, Path)),
    responses(
        (status = NO_CONTENT),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`key_used_by_sandboxes`: sandboxes use it (the detail names them)"),
    )
)]
async fn remove_sandbox_key(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.remove_key(id, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}
