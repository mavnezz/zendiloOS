//! Sandboxes (`sandboxes.manage`, administrators): the App Center's plugin
//! with its hardware check, its packages, its storage on a pool (set up,
//! and taken off once empty) and the base images every sandbox's system
//! disk is cloned from.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_sandboxes::application::{self as sandboxes, SandboxesError};
use zendiloos_sandboxes::domain::{self as domain, BaseState};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, ApiPath as Path, Client};
use crate::routes::jobs::Job;
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(sandbox_plugin))
        .routes(routes!(install_sandbox_plugin))
        .routes(routes!(set_up_sandbox_storage))
        .routes(routes!(remove_sandbox_storage))
        .routes(routes!(build_sandbox_base))
        .routes(routes!(remove_sandbox_base))
}

impl From<SandboxesError> for ApiError {
    fn from(error: SandboxesError) -> Self {
        let rejected = |status, code, detail| ApiError::Rejected { status, code, detail };
        match error {
            SandboxesError::NotFound | SandboxesError::PoolNotFound => ApiError::NotFound,
            SandboxesError::Architecture(architecture) => {
                rejected(StatusCode::CONFLICT, "sandboxes_architecture", Some(architecture))
            }
            SandboxesError::NoKvm => rejected(StatusCode::CONFLICT, "kvm_missing", None),
            SandboxesError::NotInstalled => rejected(StatusCode::CONFLICT, "sandboxes_not_installed", None),
            SandboxesError::Installed => rejected(StatusCode::CONFLICT, "sandboxes_installed", None),
            SandboxesError::NotSetUp => rejected(StatusCode::CONFLICT, "sandboxes_not_set_up", None),
            SandboxesError::StorageElsewhere(pool) => {
                rejected(StatusCode::CONFLICT, "sandboxes_storage_elsewhere", Some(pool))
            }
            SandboxesError::Building => rejected(StatusCode::CONFLICT, "sandbox_base_building", None),
            SandboxesError::BaseInUse(users) => {
                rejected(StatusCode::CONFLICT, "sandbox_base_in_use", Some(users.join(", ")))
            }
            SandboxesError::StorageInUse(held) => {
                rejected(StatusCode::CONFLICT, "sandboxes_storage_in_use", Some(held.join(", ")))
            }
            SandboxesError::Refused(detail) => rejected(StatusCode::CONFLICT, "refused", Some(detail)),
            SandboxesError::HostFailed(detail) => {
                rejected(StatusCode::BAD_GATEWAY, "agent_failed", Some(detail))
            }
            SandboxesError::Port(e) => ApiError::internal(e),
        }
    }
}

/// What the machine offers sandboxes.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxHardware {
    /// Debian's name of the machine's architecture: `amd64`, `arm64`.
    pub architecture: String,
    /// zendiloOS offers sandboxes on that architecture: amd64 and arm64
    /// (`sandboxes_architecture` otherwise).
    pub architecture_supported: bool,
    /// `/dev/kvm` is there: the kernel can run VMs with the CPU's help.
    pub kvm: bool,
    /// `vmx` (Intel VT-x) or `svm` (AMD-V) on amd64; none if the CPU has
    /// neither, it is off in the firmware, or on arm64, which names none.
    pub cpu_virtualization: Option<String>,
    /// The kernel brings `vhost_vsock`, over which a sandbox reaches its
    /// only way out, the relay on the NAS.
    pub vsock: bool,
    /// Threads and memory of the machine.
    pub cores: u32,
    pub memory_bytes: u64,
    /// Less than the 8 GiB the NAS, ZFS's cache and one sandbox need: said,
    /// not refused.
    pub memory_low: bool,
}

/// Where the sandboxes' storage is, or a pool zendiloOS made where it can go.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxPoolInfo {
    pub pool: String,
    pub volume: u16,
    /// ZFS's word: `online`, `degraded`, `faulted`, …
    pub health: String,
    /// Space as files see it.
    pub used_bytes: u64,
    pub available_bytes: u64,
}

/// Where the sandboxes' storage is: `<pool>/zendiloos.sandboxes`, mounted at
/// `/volume<N>/@sandboxes`.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxStoragePlace {
    pub pool: String,
    pub volume: u16,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBaseState {
    /// Its job builds it.
    Building,
    /// Sandboxes are made from it.
    Ready,
}

/// A base image: Debian built on the NAS from Debian's signed archives.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxBase {
    /// Counted up from 1; its zvol is `base-<number>`.
    pub number: u32,
    pub state: SandboxBaseState,
    /// `/etc/debian_version` of its tree: `13.2`; none while it is built.
    pub debian: Option<String>,
    /// Its kernel's version.
    pub kernel: Option<String>,
    /// What it takes on the pool.
    pub bytes: Option<u64>,
    /// Unix seconds.
    pub started_at: i64,
    pub built_at: Option<i64>,
    /// The newest ready one: new sandboxes are made from it.
    pub newest: bool,
    /// The sandboxes whose system disks are clones of it, by name: it goes
    /// only once none is left.
    pub used_by: Vec<String>,
}

/// The plugin: the hardware check, its packages, where its storage is and
/// the base images.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxPlugin {
    pub hardware: SandboxHardware,
    /// Every package of the plugin is there.
    pub installed: bool,
    /// The plugin's packages that are missing, by Debian's name: installing
    /// again brings them.
    pub missing_packages: Vec<String>,
    /// The relay, which carries the sandboxes' connections, came with this
    /// release of zendiloOS.
    pub relay: bool,
    /// The relay's unit is enabled, as the installation leaves it.
    pub relay_enabled: bool,
    /// What the installation does to the host besides the packages is all
    /// there: QEMU's folder of libvirt's given its mode, systemd's SSH
    /// generator masked, the relay enabled where it is there. Otherwise
    /// installing again brings what is missing.
    pub host_prepared: bool,
    /// None before the storage is set up.
    pub storage: Option<SandboxStoragePlace>,
    /// Other pools that carry a dataset `zendiloos.sandboxes` (imported
    /// from another installation): left unmounted, never used.
    pub unused_storage: Vec<String>,
    /// Where the storage can go.
    pub pools: Vec<SandboxPoolInfo>,
    /// The base images, the oldest first.
    pub bases: Vec<SandboxBase>,
    /// The number of the base being built now.
    pub building: Option<u32>,
    /// Installed, the storage set up and a base image ready: sandboxes can
    /// be made.
    pub ready: bool,
}

fn plugin_dto(plugin: sandboxes::SandboxPlugin) -> SandboxPlugin {
    let ready = plugin.ready();
    let host_prepared = plugin.facts.host_prepared();
    let facts = plugin.facts;
    SandboxPlugin {
        hardware: SandboxHardware {
            architecture_supported: facts.architecture_supported(),
            memory_low: facts.memory_low(),
            architecture: facts.architecture,
            kvm: facts.kvm,
            cpu_virtualization: facts.cpu_virtualization,
            vsock: facts.vsock,
            cores: facts.cores,
            memory_bytes: facts.memory_bytes,
        },
        installed: facts.missing.is_empty(),
        missing_packages: facts.missing,
        relay: facts.relay,
        relay_enabled: facts.relay_enabled,
        host_prepared,
        storage: plugin
            .storage
            .map(|storage| SandboxStoragePlace { pool: storage.pool, volume: storage.volume }),
        unused_storage: facts.unused_storage,
        pools: plugin
            .pools
            .into_iter()
            .map(|pool| SandboxPoolInfo {
                pool: pool.storage.pool,
                volume: pool.storage.volume,
                health: pool.health,
                used_bytes: pool.used_bytes,
                available_bytes: pool.available_bytes,
            })
            .collect(),
        bases: plugin.bases.into_iter().map(base_dto).collect(),
        building: plugin.building,
        ready,
    }
}

fn base_dto(view: sandboxes::BaseView) -> SandboxBase {
    let base: domain::Base = view.base;
    SandboxBase {
        number: base.number,
        state: match base.state {
            BaseState::Building => SandboxBaseState::Building,
            BaseState::Ready => SandboxBaseState::Ready,
        },
        debian: base.debian,
        kernel: base.kernel,
        bytes: base.bytes,
        started_at: base.started_at.unix_seconds(),
        built_at: base.built_at.map(|at| at.unix_seconds()),
        newest: view.newest,
        used_by: view.users,
    }
}

/// The plugin: hardware, installation, storage and base images. Needs
/// `sandboxes.manage`.
#[utoipa::path(get, path = "/sandboxes/plugin", tag = "sandboxes", security(("session" = [])), responses((status = OK, body = SandboxPlugin)))]
async fn sandbox_plugin(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<SandboxPlugin>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    Ok(Json(plugin_dto(state.sandboxes.plugin(&client).await?)))
}

/// Installs libvirt, QEMU, virtiofsd and mmdebstrap from Debian (without
/// libvirt's own network), as a job; again, what is missing (a package, or
/// a step of the host's). Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/plugin/install",
    tag = "sandboxes",
    security(("session" = [])),
    responses(
        (status = ACCEPTED, body = Job),
        (status = CONFLICT, body = Problem, description = "`sandboxes_architecture`: not offered on the machine's architecture (the detail names it); `kvm_missing`: the machine cannot run sandboxes; `sandboxes_installed`: every package and step of the host's is there"),
    )
)]
async fn install_sandbox_plugin(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.install(&auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxStorageRequest {
    /// A pool zendiloOS made.
    pub pool: String,
}

/// Puts the sandboxes' storage on a pool, as a job: `<pool>/zendiloos.sandboxes`,
/// mounted at `/volume<N>/@sandboxes`; libvirt is enabled. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/plugin/storage",
    tag = "sandboxes",
    security(("session" = [])),
    request_body = SandboxStorageRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such pool"),
        (status = CONFLICT, body = Problem, description = "`sandboxes_not_installed`; `sandboxes_storage_elsewhere`: the storage is on another pool (the detail names it)"),
    )
)]
async fn set_up_sandbox_storage(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<SandboxStorageRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.set_up(&request.pool, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Takes the sandboxes' storage off its pool, so the pool can be deleted or
/// the storage go on another: its dataset and mount unit go. Refused while
/// a base image is there or being built. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/plugin/storage/delete",
    tag = "sandboxes",
    security(("session" = [])),
    responses(
        (status = NO_CONTENT),
        (status = CONFLICT, body = Problem, description = "`sandboxes_not_set_up`; `sandboxes_storage_in_use`: base images are on it (the detail names them); `sandbox_base_building`; `refused`: the host keeps a disk there"),
    )
)]
async fn remove_sandbox_storage(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.remove_storage(&auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Builds the next base image from Debian's newest packages, as a job with
/// its log (`sandboxes.image`). Sandboxes keep the base they were made from
/// until they are reset. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/bases",
    tag = "sandboxes",
    security(("session" = [])),
    responses(
        (status = ACCEPTED, body = Job),
        (status = CONFLICT, body = Problem, description = "`sandboxes_not_installed`, `sandboxes_not_set_up`; `sandbox_base_building`: one is being built"),
    )
)]
async fn build_sandbox_base(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.build_base(&auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Removes a base image no sandbox uses: its zvol, kernel and initramfs.
/// Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/bases/{number}/delete",
    tag = "sandboxes",
    security(("session" = [])),
    params(("number" = u32, Path)),
    responses(
        (status = NO_CONTENT),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_base_in_use`: sandboxes use it (the detail names them); `sandbox_base_building`; `refused`: the host keeps a disk cloned from it"),
    )
)]
async fn remove_sandbox_base(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(number): Path<u32>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.remove_base(number, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}
