//! Sandboxes (`sandboxes.manage`, administrators): the App Center's plugin
//! with its hardware check, its packages, its storage on a pool (set up,
//! and taken off once empty) and the base images every sandbox's system
//! disk is cloned from; the sandboxes themselves, made, started, stopped,
//! reset, edited and removed, with their use, their serial log, their
//! keys and their agent. Their terminal is a WebSocket of its own
//! (`sandbox_terminal`); the keys (`sandbox_keys`) and the connection log
//! (`sandbox_network`) have routes of their own.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use zendiloos_identity::domain::Permission;
use zendiloos_sandboxes::application::{self as sandboxes, SandboxesError};
use zendiloos_sandboxes::domain::{self as domain, AgentState, BaseState, Power, Provider};

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, ApiPath as Path, ApiQuery, Client};
use crate::routes::jobs::Job;
use crate::routes::sandbox_keys::{SandboxKeyRef, key_ref};
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(sandbox_plugin))
        .routes(routes!(install_sandbox_plugin))
        .routes(routes!(set_up_sandbox_storage))
        .routes(routes!(remove_sandbox_storage))
        .routes(routes!(build_sandbox_base))
        .routes(routes!(remove_sandbox_base))
        .routes(routes!(list_sandboxes, create_sandbox))
        .routes(routes!(get_sandbox, edit_sandbox))
        .routes(routes!(start_sandbox))
        .routes(routes!(stop_sandbox))
        .routes(routes!(resume_sandbox))
        .routes(routes!(restart_sandbox))
        .routes(routes!(reset_sandbox))
        .routes(routes!(remove_sandbox))
        .routes(routes!(stop_unrecorded_sandbox))
        .routes(routes!(remove_unrecorded_sandbox))
        .routes(routes!(sandbox_serial_log))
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
            SandboxesError::NameTaken => ApiError::NameTaken,
            SandboxesError::Invalid(detail) => ApiError::InvalidInput(detail),
            SandboxesError::Running => rejected(StatusCode::CONFLICT, "sandbox_running", None),
            SandboxesError::NotRunning => rejected(StatusCode::CONFLICT, "sandbox_not_running", None),
            SandboxesError::Busy(doing) => {
                rejected(StatusCode::CONFLICT, "sandbox_busy", Some(doing.to_owned()))
            }
            SandboxesError::RelayAbsent => rejected(StatusCode::CONFLICT, "sandbox_relay_absent", None),
            SandboxesError::MemoryReserve(detail) => {
                rejected(StatusCode::CONFLICT, "sandbox_memory", Some(detail))
            }
            SandboxesError::NoBase => rejected(StatusCode::CONFLICT, "sandbox_no_base", None),
            SandboxesError::ConfirmationMismatch => {
                rejected(StatusCode::UNPROCESSABLE_ENTITY, "confirmation_mismatch", None)
            }
            SandboxesError::AccountUnknown(account) => {
                rejected(StatusCode::UNPROCESSABLE_ENTITY, "sandbox_account_unknown", Some(account))
            }
            SandboxesError::ShareNotFound => {
                rejected(StatusCode::UNPROCESSABLE_ENTITY, "share_not_found", None)
            }
            SandboxesError::NoFolder => rejected(StatusCode::CONFLICT, "sandbox_no_folder", None),
            SandboxesError::DisksMissing => rejected(StatusCode::CONFLICT, "sandbox_disks_missing", None),
            SandboxesError::StorageMissing(pool) => {
                rejected(StatusCode::CONFLICT, "sandbox_storage_missing", pool)
            }
            SandboxesError::FolderBusy(name) => {
                rejected(StatusCode::CONFLICT, "sandbox_folder_busy", Some(name))
            }
            SandboxesError::NotPaused => rejected(StatusCode::CONFLICT, "sandbox_not_paused", None),
            SandboxesError::HostFailed(detail) => {
                rejected(StatusCode::BAD_GATEWAY, "agent_failed", Some(detail))
            }
            SandboxesError::KeyNameTaken => ApiError::NameTaken,
            SandboxesError::KeyInUse(users) => {
                rejected(StatusCode::CONFLICT, "key_used_by_sandboxes", Some(users.join(", ")))
            }
            SandboxesError::KeyUnknown(id) => {
                rejected(StatusCode::UNPROCESSABLE_ENTITY, "sandbox_key_unknown", Some(id.to_string()))
            }
            SandboxesError::NoAgent => rejected(StatusCode::CONFLICT, "sandbox_no_agent", None),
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

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct RemoveStorageParams {
    /// Its pool, not imported and on no disk here, is gone for good.
    #[serde(default)]
    pub pool_gone: bool,
}

/// Takes the sandboxes' storage off its pool, so the pool can be deleted or
/// the storage go on another: its dataset and mount unit go. Refused while
/// a sandbox or a base image is there or one is being built. Off a pool
/// that is gone for good (not imported and on no disk here) once no sandbox
/// is left, where `pool_gone` says so: what was on it went with it. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/plugin/storage/delete",
    tag = "sandboxes",
    security(("session" = [])),
    params(RemoveStorageParams),
    responses(
        (status = NO_CONTENT),
        (status = CONFLICT, body = Problem, description = "`sandboxes_not_set_up`; `sandbox_storage_missing`: its pool (named) is not imported; `sandboxes_storage_in_use`: base images are on it (the detail names them); `sandbox_base_building`; `refused`: the host keeps a disk there"),
    )
)]
async fn remove_sandbox_storage(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiQuery(params): ApiQuery<RemoveStorageParams>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.remove_storage(params.pool_gone, &auth.0.actor(), &client).await?;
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

// The sandboxes themselves.

/// Which agent a sandbox is made for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxAgent {
    ClaudeCode,
    Codex,
    Opencode,
    /// No agent: a shell only.
    Shell,
}

impl From<SandboxAgent> for domain::AgentKind {
    fn from(agent: SandboxAgent) -> Self {
        match agent {
            SandboxAgent::ClaudeCode => Self::ClaudeCode,
            SandboxAgent::Codex => Self::Codex,
            SandboxAgent::Opencode => Self::Opencode,
            SandboxAgent::Shell => Self::Shell,
        }
    }
}

impl From<domain::AgentKind> for SandboxAgent {
    fn from(agent: domain::AgentKind) -> Self {
        match agent {
            domain::AgentKind::ClaudeCode => Self::ClaudeCode,
            domain::AgentKind::Codex => Self::Codex,
            domain::AgentKind::Opencode => Self::Opencode,
            domain::AgentKind::Shell => Self::Shell,
        }
    }
}

/// The key a sandbox is to use per provider, by id; none: the guest's own
/// credentials pass unchanged (a login inside the sandbox).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxKeyChoice {
    #[serde(default)]
    pub anthropic: Option<i64>,
    #[serde(default)]
    pub openai: Option<i64>,
}

impl From<SandboxKeyChoice> for domain::SandboxKeys {
    fn from(choice: SandboxKeyChoice) -> Self {
        Self { anthropic: choice.anthropic, openai: choice.openai }
    }
}

/// The keys a sandbox uses, per provider.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct SandboxKeys {
    pub anthropic: Option<SandboxKeyRef>,
    pub openai: Option<SandboxKeyRef>,
}

/// Where a sandbox's agent stands, as its guest tools said it last.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAgentState {
    /// Its installer runs (the first start, or again after a failure); the
    /// tmux session `install` shows it.
    Installing,
    /// It is there and brought up to date, at every start.
    Updating,
    Installed,
    /// Its installer failed: it can be asked for again.
    Failed,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxAgentStatus {
    pub state: SandboxAgentState,
    /// Its version once installed, or why its installer failed.
    pub detail: String,
}

/// What a sandbox does, as libvirt says it.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPower {
    /// Its job makes it.
    Creating,
    Running,
    /// Held by QEMU, most likely because its storage has no space left: it
    /// keeps its memory, and `resume` lets it go on.
    Paused,
    Stopped,
    /// libvirt has no domain for it (its storage's pool not imported).
    Missing,
    /// libvirt could not be asked.
    Unknown,
}

impl From<Power> for SandboxPower {
    fn from(power: Power) -> Self {
        match power {
            Power::Creating => Self::Creating,
            Power::Running => Self::Running,
            Power::Paused => Self::Paused,
            Power::Stopped => Self::Stopped,
            Power::Missing => Self::Missing,
            Power::Unknown => Self::Unknown,
        }
    }
}

/// The folder a sandbox works on: a folder of a share, never its root.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxFolder {
    pub share_id: i64,
    /// In the share: names separated by `/`.
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
}

/// What a sandbox is given. Disks only grow.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxResources {
    pub vcpus: u16,
    /// 1024 at least.
    pub memory_mib: u32,
    /// 8 at least.
    pub system_gib: u32,
    /// 1 at least.
    pub home_gib: u32,
}

impl From<SandboxResources> for domain::Resources {
    fn from(r: SandboxResources) -> Self {
        Self { vcpus: r.vcpus, memory_mib: r.memory_mib, system_gib: r.system_gib, home_gib: r.home_gib }
    }
}

impl From<domain::Resources> for SandboxResources {
    fn from(r: domain::Resources) -> Self {
        Self { vcpus: r.vcpus, memory_mib: r.memory_mib, system_gib: r.system_gib, home_gib: r.home_gib }
    }
}

/// What a running sandbox uses.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxLoad {
    /// Busy share of its vCPUs, 0 to 100; none at the first look.
    pub cpu_percent: Option<f32>,
    /// As its guest says through the balloon, else what QEMU holds.
    pub memory_used_bytes: Option<u64>,
}

/// A sandbox: a small VM a coding agent works in.
#[derive(Debug, Serialize, ToSchema)]
pub struct Sandbox {
    pub id: String,
    /// Also its guest's host name.
    pub name: String,
    pub agent: SandboxAgent,
    /// The account its folder's files belong to.
    pub account: String,
    pub folder: Option<SandboxFolder>,
    /// The share of its folder, by name, and its volume.
    pub share: Option<String>,
    pub volume: Option<u16>,
    pub resources: SandboxResources,
    /// Started by the NAS as it starts.
    pub autostart: bool,
    pub power: SandboxPower,
    /// What a job does with it now: `creating`, `starting`, `booting` (its
    /// domain runs and its start waits for the guest's tools; it may be
    /// stopped), `stopping`, `resuming`, `resetting`, `removing`,
    /// `changing`.
    pub busy: Option<String>,
    pub load: Option<SandboxLoad>,
    /// Why its last start did not come to a ready guest: its serial log
    /// tells more.
    pub problem: Option<String>,
    /// The keys the gateway adds for it.
    pub keys: SandboxKeys,
    /// Started in the tmux session `run-at-start` at every start.
    pub run_at_start: Option<String>,
    /// Where its agent stands while it runs; none for a shell only, while
    /// it is stopped and before its guest tools said anything.
    pub agent_status: Option<SandboxAgentStatus>,
    /// Why libvirt has no domain for it after a configuration was restored
    /// onto a NAS installed afresh; none where it has one.
    pub missing: Option<SandboxMissing>,
    /// How many of its checkpoints it keeps.
    pub checkpoints_keep: u32,
    /// What is opened to it although the relay's rules close it: hosts and
    /// networks in the LAN (`192.168.1.20`, `192.168.1.0/24`), the NAS
    /// itself on a port named (`10.20.30.79:5432`).
    pub openings: Vec<String>,
    /// The relay goes by them (or the sandbox does not run). False where it
    /// could not be told: until it is, asked again every half minute, it
    /// goes by those of before.
    pub openings_in_force: bool,
    /// The base image its system disk is a clone of.
    pub base: u32,
    /// Unix seconds.
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub stopped_at: Option<i64>,
}

/// Why a sandbox has no domain after a configuration was restored.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxMissing {
    /// `disks`: its disks are not on the storage (it can only be removed);
    /// `storage`: the sandboxes' storage is not there (its pool not
    /// imported): the sandbox comes back with it; `failed`: libvirt or the agent refused.
    pub reason: String,
    /// The disks missing, the storage's pool, or the refusal's words.
    pub detail: Option<String>,
}

fn missing_dto(missing: sandboxes::DomainMissing) -> SandboxMissing {
    let (reason, detail) = match missing {
        sandboxes::DomainMissing::Disks(disks) => ("disks", Some(disks.join(", "))),
        sandboxes::DomainMissing::Storage(pool) => ("storage", pool),
        sandboxes::DomainMissing::Failed(why) => ("failed", Some(why)),
    };
    SandboxMissing { reason: reason.to_owned(), detail }
}

pub(super) fn sandbox_dto(view: sandboxes::SandboxView) -> Sandbox {
    let sandbox = view.sandbox;
    let of = |provider: Provider| view.keys.iter().find(|key| key.kind.provider() == provider).map(key_ref);
    let keys = SandboxKeys { anthropic: of(Provider::Anthropic), openai: of(Provider::Openai) };
    Sandbox {
        keys,
        run_at_start: sandbox.run_at_start,
        agent_status: view.agent.map(|status| SandboxAgentStatus {
            state: match status.state {
                AgentState::Installing => SandboxAgentState::Installing,
                AgentState::Updating => SandboxAgentState::Updating,
                AgentState::Installed => SandboxAgentState::Installed,
                AgentState::Failed => SandboxAgentState::Failed,
            },
            detail: status.detail,
        }),
        missing: view.missing.map(missing_dto),
        checkpoints_keep: sandbox.checkpoints_keep,
        openings_in_force: view.openings_in_force,
        openings: sandbox.openings.iter().map(ToString::to_string).collect(),
        power: view.power.into(),
        busy: view.busy.map(str::to_owned),
        load: view.load.map(|load| SandboxLoad {
            cpu_percent: load.cpu_percent,
            memory_used_bytes: load.memory_used_bytes,
        }),
        problem: view.problem,
        share: view.share.as_ref().map(|share| share.name.clone()),
        volume: view.share.as_ref().map(|share| share.volume),
        folder: sandbox.folder.map(|folder| SandboxFolder {
            share_id: folder.share_id,
            path: folder.path,
            read_only: folder.read_only,
        }),
        agent: sandbox.agent.into(),
        resources: sandbox.resources.into(),
        autostart: sandbox.autostart,
        base: sandbox.base,
        created_at: sandbox.created_at.unix_seconds(),
        started_at: sandbox.started_at.map(|at| at.unix_seconds()),
        stopped_at: sandbox.stopped_at.map(|at| at.unix_seconds()),
        id: sandbox.id,
        name: sandbox.name,
        account: sandbox.account,
    }
}

/// A sandbox the NAS has and zendiloOS has no record of: made after the
/// configuration was backed up that was restored. It can only be stopped
/// and removed.
#[derive(Debug, Serialize, ToSchema)]
pub struct UnrecordedSandbox {
    pub id: String,
    /// The name it had last, where it is known.
    pub name: Option<String>,
    pub power: SandboxPower,
    /// What a job does with it now: `stopping`, `removing`.
    pub busy: Option<String>,
}

/// The sandboxes and what they take of the machine.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxesOverview {
    pub sandboxes: Vec<Sandbox>,
    /// Those the NAS has and zendiloOS has no record of.
    pub unrecorded: Vec<UnrecordedSandbox>,
    /// How many run, those paused too.
    pub running: usize,
    /// What the running sandboxes were given.
    pub sandboxes_memory_bytes: u64,
    /// What every running domain was given, VMs' too.
    pub given_bytes: u64,
    pub host_memory_bytes: u64,
    /// What the NAS keeps for itself: 2 GiB and ZFS's least cache. A start
    /// is refused when it would be left less.
    pub reserve_bytes: u64,
    /// The relay, the sandboxes' only way out, is connected: they can start.
    pub relay: bool,
}

/// The sandboxes, what each does and uses, and what they take of the
/// machine. Needs `sandboxes.manage`.
#[utoipa::path(get, path = "/sandboxes", tag = "sandboxes", security(("session" = [])), responses((status = OK, body = SandboxesOverview)))]
async fn list_sandboxes(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<SandboxesOverview>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let overview = state.sandboxes.list(&client).await?;
    Ok(Json(SandboxesOverview {
        running: overview.running,
        sandboxes_memory_bytes: overview.sandboxes_memory_bytes,
        given_bytes: overview.given_bytes,
        host_memory_bytes: overview.host_memory_bytes,
        reserve_bytes: overview.reserve_bytes,
        relay: overview.relay,
        unrecorded: overview
            .unrecorded
            .into_iter()
            .map(|found| UnrecordedSandbox {
                id: found.id,
                name: found.name,
                power: found.power.into(),
                busy: found.busy.map(str::to_owned),
            })
            .collect(),
        sandboxes: overview.sandboxes.into_iter().map(sandbox_dto).collect(),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSandboxRequest {
    pub name: String,
    pub agent: SandboxAgent,
    /// An account zendiloOS manages; the administrator making it if none.
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub folder: Option<SandboxFolder>,
    /// 2 vCPUs, 4 GiB, a system disk of 32 GiB and a home disk of 8 if none.
    #[serde(default)]
    pub resources: Option<SandboxResources>,
    #[serde(default)]
    pub autostart: bool,
    /// The key the gateway adds per provider.
    #[serde(default)]
    pub keys: SandboxKeyChoice,
    /// Started in a tmux session of its own at every start: one line of
    /// 1024 bytes at most; empty or left out for none.
    #[serde(default)]
    pub run_at_start: Option<String>,
}

/// A sandbox being made, and the job making it.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedSandbox {
    pub sandbox: Sandbox,
    pub job: Job,
}

fn folder(folder: Option<SandboxFolder>) -> Option<domain::Folder> {
    folder.map(|folder| domain::Folder {
        share_id: folder.share_id,
        path: folder.path,
        read_only: folder.read_only,
    })
}

/// Makes a sandbox from the newest base image, as a job (`sandboxes.create`).
/// Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes",
    tag = "sandboxes",
    security(("session" = [])),
    request_body = CreateSandboxRequest,
    responses(
        (status = ACCEPTED, body = CreatedSandbox),
        (status = CONFLICT, body = Problem, description = "`sandboxes_not_installed`, `sandboxes_not_set_up`; `sandbox_no_base`: no base image is ready; `name_taken`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`: a name that is no host name, resources out of range, a share's root, a key of the other provider, a command run at start of more than one line; `sandbox_account_unknown`; `share_not_found`; `sandbox_key_unknown`"),
    )
)]
async fn create_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<CreateSandboxRequest>,
) -> Result<(StatusCode, Json<CreatedSandbox>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let new = sandboxes::NewSandbox {
        name: request.name,
        agent: request.agent.into(),
        account: request.account,
        folder: folder(request.folder),
        resources: request.resources.map(Into::into).unwrap_or_default(),
        autostart: request.autostart,
        keys: request.keys.into(),
        run_at_start: request.run_at_start.unwrap_or_default(),
    };
    let (view, job) = state.sandboxes.create(new, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(CreatedSandbox { sandbox: sandbox_dto(view), job: job.into() })))
}

/// One sandbox. Needs `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/{id}",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses((status = OK, body = Sandbox), (status = NOT_FOUND, body = Problem, description = "`not_found`"))
)]
async fn get_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<Json<Sandbox>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    Ok(Json(sandbox_dto(state.sandboxes.get(&id, &client).await?)))
}

/// A sandbox's settings as they are to be.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditSandboxRequest {
    pub name: String,
    pub agent: SandboxAgent,
    pub account: String,
    pub folder: Option<SandboxFolder>,
    pub resources: SandboxResources,
    pub autostart: bool,
    /// The key the gateway adds per provider, taken at once while it runs:
    /// as they are if left out; `null`, or a provider left out or `null` in
    /// it, for none.
    #[serde(default, deserialize_with = "given")]
    #[schema(value_type = Option<SandboxKeyChoice>)]
    pub keys: Option<Option<SandboxKeyChoice>>,
    /// The command run at start: as it is if left out; `null` or empty for
    /// none.
    #[serde(default, deserialize_with = "given")]
    #[schema(value_type = Option<String>)]
    pub run_at_start: Option<Option<String>>,
    /// How many of its checkpoints it keeps, 1 to 100; as it is if left
    /// out.
    #[serde(default)]
    pub checkpoints_keep: Option<u32>,
}

/// A field that is there, `null` too: `Some`, so one left out (`None`, by
/// `#[serde(default)]`) is told from one set to nothing.
fn given<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Changes a sandbox's settings: its name, agent, account, command run at
/// start and start with the NAS at any time (for its next start), its keys
/// at any time (the relay takes them at once), its resources and folder
/// only while it is stopped; disks only grow. Its keys, command run at
/// start and how many checkpoints it keeps stay as they are where left
/// out. Needs `sandboxes.manage`.
#[utoipa::path(
    put,
    path = "/sandboxes/{id}",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = EditSandboxRequest,
    responses(
        (status = OK, body = Sandbox),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_running`: its resources or folder change while it runs; `sandbox_busy`; `name_taken`; `refused`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`: a disk shrunk, resources out of range, a key of the other provider; `sandbox_account_unknown`; `share_not_found`; `sandbox_key_unknown`"),
    )
)]
async fn edit_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<EditSandboxRequest>,
) -> Result<Json<Sandbox>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let change = sandboxes::SandboxChange {
        name: request.name,
        agent: request.agent.into(),
        account: request.account,
        folder: folder(request.folder),
        resources: request.resources.into(),
        autostart: request.autostart,
        keys: request.keys.map(|keys| keys.map(Into::into).unwrap_or_default()),
        run_at_start: request.run_at_start.map(Option::unwrap_or_default),
        checkpoints_keep: request.checkpoints_keep,
    };
    Ok(Json(sandbox_dto(state.sandboxes.edit(&id, change, &auth.0.actor(), &client).await?)))
}

/// Starts a sandbox as a job (`sandboxes.start`): its folder pinned, its
/// domain started, the relay told, its guest's ready waited for (five
/// minutes at most; then the job fails with `sandbox_not_ready` and the
/// sandbox runs on, its serial log to look at). Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/start",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_running`; `sandbox_busy`; `sandbox_relay_absent`: the relay is not running; `sandbox_memory`: it would leave the NAS too little memory (the detail says how much); `sandbox_folder_busy`: another sandbox's folder (named) that is its, around it or in it is copied back; `sandbox_disks_missing`, `sandbox_storage_missing`; `sandboxes_not_set_up`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`sandbox_account_unknown`, `share_not_found`: what it works for is gone"),
    )
)]
async fn start_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.start(&id, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StopSandboxRequest {
    /// Powered off at once rather than shut down.
    #[serde(default)]
    pub force: bool,
}

/// Stops a sandbox as a job (`sandboxes.stop`): its guest shut down, a
/// minute at most (at once with `force`), its folder unpinned, the relay
/// told. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/stop",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = StopSandboxRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`"),
    )
)]
async fn stop_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<StopSandboxRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.stop(&id, request.force, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Lets a paused sandbox go on: one whose storage had no space left. Where
/// it still has none, it is paused again at its next write. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/resume",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = NO_CONTENT),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_not_paused`; `sandbox_busy`; `refused`"),
    )
)]
async fn resume_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    state.sandboxes.resume(&id, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Stops a sandbox zendiloOS has no record of, as a job (`sandboxes.stop`);
/// it does not start with the NAS again. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/unrecorded/{id}/stop",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: none, or one zendiloOS has a record of"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`"),
    )
)]
async fn stop_unrecorded_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.stop_unrecorded(&id, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Removes a sandbox zendiloOS has no record of, as a job
/// (`sandboxes.remove`): powered off, its domain, disks, account and units
/// gone. Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/unrecorded/{id}/delete",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = RemoveSandboxRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: none, or one zendiloOS has a record of"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`; `sandboxes_not_set_up`; `sandbox_storage_missing`: its pool (named) is not imported"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn remove_unrecorded_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<RemoveSandboxRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state
        .sandboxes
        .remove_unrecorded(&id, &request.confirm, request.pool_gone, &auth.0.actor(), &client)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Stops and starts a sandbox again in one job (`sandboxes.restart`).
/// Needs `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/restart",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`; `sandbox_relay_absent`; `sandbox_folder_busy`; `sandbox_disks_missing`, `sandbox_storage_missing`"),
    )
)]
async fn restart_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.restart(&id, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Gives a stopped sandbox a new system disk from the newest base image, as
/// a job (`sandboxes.reset`); its home disk and folder stay. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/reset",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_running`; `sandbox_busy`; `sandbox_no_base`"),
    )
)]
async fn reset_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job = state.sandboxes.reset(&id, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveSandboxRequest {
    /// The sandbox's name, typed again (the id of one without a name).
    pub confirm: String,
    /// The storage's pool, not imported and on no disk here, is gone for
    /// good: its disks there are not looked for.
    #[serde(default)]
    pub pool_gone: bool,
}

/// Removes a sandbox as a job (`sandboxes.remove`): powered off, its
/// domain, disks, kernel, account and units gone; its folder stays in its
/// share, and so do its checkpoints, as the share's snapshots. Where its
/// storage's pool is gone for good and `pool_gone` says so, its disks are
/// not looked for. Needs
/// `sandboxes.manage`.
#[utoipa::path(
    post,
    path = "/sandboxes/{id}/delete",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = RemoveSandboxRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`sandbox_busy`; `sandbox_storage_missing`: the storage's pool (named) is not imported"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn remove_sandbox(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<RemoveSandboxRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::SandboxesManage)?;
    let job =
        state.sandboxes.remove(&id, &request.confirm, request.pool_gone, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// The end of a sandbox's serial console, from its last start.
#[derive(Debug, Serialize, ToSchema)]
pub struct SandboxSerialLog {
    /// Printable, at most 64 KiB; empty while it is stopped.
    pub text: String,
}

/// What a sandbox's serial console wrote since its last start: to look at
/// when its guest did not come up. Needs `sandboxes.manage`.
#[utoipa::path(
    get,
    path = "/sandboxes/{id}/serial-log",
    tag = "sandboxes",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses((status = OK, body = SandboxSerialLog), (status = NOT_FOUND, body = Problem, description = "`not_found`"))
)]
async fn sandbox_serial_log(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(id): Path<String>,
) -> Result<Json<SandboxSerialLog>, ApiError> {
    auth.require(Permission::SandboxesManage)?;
    Ok(Json(SandboxSerialLog { text: state.sandboxes.serial_log(&id, &client).await? }))
}
