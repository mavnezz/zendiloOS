use crate::extract::ApiPath as Path;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use zendiloos_identity::domain::Permission;
use zendiloos_storage::application::StorageError;
use zendiloos_storage::domain as storage;

use crate::auth::Auth;
use crate::error::{ApiError, Problem};
use crate::extract::{ApiJson, Client};
use crate::routes::jobs::Job;
use crate::state::ApiState;

pub(super) fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(overview))
        .routes(routes!(disks))
        .routes(routes!(smart))
        .routes(routes!(start_self_test))
        .routes(routes!(abort_self_test))
        .routes(routes!(self_test_plans, set_self_test_plans))
        .routes(routes!(arrays))
        .routes(routes!(pools, create_pool))
        .routes(routes!(plan_pool))
        .routes(routes!(destroy_pool))
        .routes(routes!(absent_pools))
        .routes(routes!(import_pool))
        .routes(routes!(claim_pool))
        .routes(routes!(forget_pool))
        .routes(routes!(plan_replace))
        .routes(routes!(replace_disk))
        .routes(routes!(scrub_pool))
        .routes(routes!(stop_scrub))
        .routes(routes!(volumes))
}

fn rejected(status: StatusCode, code: &'static str, detail: Option<String>) -> ApiError {
    ApiError::Rejected { status, code, detail }
}

impl From<StorageError> for ApiError {
    fn from(error: StorageError) -> Self {
        use storage::PlanError as P;
        let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
        match error {
            StorageError::DiskNotFound | StorageError::PoolNotFound | StorageError::Plan(P::PoolNotFound) => {
                ApiError::NotFound
            }
            StorageError::Plan(P::InvalidName(e)) => ApiError::InvalidInput(e.to_string()),
            StorageError::Plan(P::NameTaken) | StorageError::Conflict => {
                rejected(StatusCode::CONFLICT, "name_taken", None)
            }
            StorageError::VolumeTaken => rejected(StatusCode::CONFLICT, "volume_taken", None),
            StorageError::OtherHost => rejected(StatusCode::CONFLICT, "other_host", None),
            StorageError::Plan(e @ P::DiskCount { .. }) => {
                rejected(unprocessable, "disk_count", Some(e.to_string()))
            }
            StorageError::Plan(P::DiskNotFound(disk)) => {
                rejected(unprocessable, "disk_not_found", Some(disk))
            }
            StorageError::Plan(P::DiskUnusable { disk, reason }) => {
                let reason = match reason {
                    storage::Unusable::System => "system",
                    storage::Unusable::ArrayMember => "array_member",
                    storage::Unusable::PoolMember => "pool_member",
                    storage::Unusable::NoStableId => "no_stable_id",
                    storage::Unusable::ReadOnly => "read_only",
                    storage::Unusable::Removable => "removable",
                };
                rejected(unprocessable, "disk_unusable", Some(format!("{disk}: {reason}")))
            }
            StorageError::Plan(P::DuplicateDisk(disk)) => {
                rejected(unprocessable, "duplicate_disk", Some(disk))
            }
            StorageError::Plan(P::NoVolumeNumber) => rejected(StatusCode::CONFLICT, "no_volume_number", None),
            StorageError::Plan(P::UnsupportedLayout) => rejected(unprocessable, "unsupported_layout", None),
            StorageError::Plan(P::PoolNotManaged) => rejected(StatusCode::CONFLICT, "pool_not_managed", None),
            StorageError::Plan(P::DeviceNotFound) => rejected(unprocessable, "device_not_found", None),
            StorageError::Plan(P::DiskTooSmall) => rejected(unprocessable, "disk_too_small", None),
            StorageError::PlanExpired => rejected(StatusCode::CONFLICT, "plan_expired", None),
            StorageError::ConfirmationMismatch => rejected(unprocessable, "confirmation_mismatch", None),
            StorageError::PlanChanged => rejected(StatusCode::CONFLICT, "plan_changed", None),
            StorageError::Refused(reason) => rejected(StatusCode::CONFLICT, "refused", Some(reason)),
            StorageError::NotScrubbing => rejected(StatusCode::CONFLICT, "not_scrubbing", None),
            StorageError::SelfTestUnsupported => {
                rejected(StatusCode::CONFLICT, "self_test_unsupported", None)
            }
            StorageError::SelfTestRunning => rejected(StatusCode::CONFLICT, "self_test_running", None),
            StorageError::NotTesting => rejected(StatusCode::CONFLICT, "not_testing", None),
            StorageError::PoolInUse(occupants) => {
                let named: Vec<String> = occupants
                    .iter()
                    .map(|occupant| match occupant {
                        storage::Occupant::Share(name) => format!("share {name}"),
                        storage::Occupant::App(name) => format!("app {name}"),
                        storage::Occupant::Homes => "the personal folders".to_owned(),
                        storage::Occupant::Docker => "Docker's data".to_owned(),
                        storage::Occupant::VirtualMachines => "the virtual machines' storage".to_owned(),
                        storage::Occupant::Sandboxes => "the sandboxes' storage".to_owned(),
                    })
                    .collect();
                rejected(StatusCode::CONFLICT, "pool_in_use", Some(named.join(", ")))
            }
            StorageError::InvalidSelfTestPlan(e) => ApiError::InvalidInput(e.to_string()),
            StorageError::RemovableNotFound => ApiError::NotFound,
            StorageError::DriveBusy => rejected(StatusCode::CONFLICT, "drive_in_use", None),
            StorageError::DriveUsed(users) => {
                rejected(StatusCode::CONFLICT, "drive_in_use", Some(users.join(", ")))
            }
            StorageError::InvalidEnclosure(e) => ApiError::InvalidInput(e.to_string()),
            StorageError::InvalidInventory(e) => ApiError::InvalidInput(e.to_string()),
            e @ StorageError::LocateTime => ApiError::InvalidInput(e.to_string()),
            StorageError::NotLocating => rejected(StatusCode::CONFLICT, "not_locating", None),
            StorageError::InventoryNotFound => ApiError::NotFound,
            StorageError::DiskPresent => rejected(StatusCode::CONFLICT, "disk_present", None),
            StorageError::Port(e) => ApiError::internal(e),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Sata,
    Sas,
    Nvme,
    Usb,
    Virtio,
    /// eMMC or an SD card.
    Mmc,
    Other,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Media {
    Rotational,
    SolidState,
}

/// What a disk is used for.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiskUsage {
    /// Holds the operating system.
    System,
    /// Belongs to the RAID array named in `array`.
    ArrayMember,
    /// Holds a device of the ZFS pool named in `pool`.
    PoolMember,
    /// Carries a data volume directly.
    Volume,
    /// Mounted as a removable drive; ejected first, it may be used.
    Removable,
    /// Has partitions or data zendiloOS does not manage.
    Foreign,
    Unused,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Disk {
    /// Kernel name, e.g. `sda`; identifies the disk in this API.
    pub name: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub size_bytes: u64,
    pub transport: Transport,
    pub media: Media,
    pub removable: bool,
    pub read_only: bool,
    pub usage: DiskUsage,
    /// The array, if `usage` is `array_member`.
    pub array: Option<String>,
    /// The pool, if `usage` is `pool_member`.
    pub pool: Option<String>,
    /// Name of the disk's `/dev/disk/by-id` link; disks without one cannot
    /// be used for pools.
    pub id_link: Option<String>,
    /// Where it is plugged in: udev's `ID_PATH`, its `/dev/disk/by-path`
    /// name, e.g. `pci-0000:05:00.0-ata-1.0`; what a slot of the enclosure
    /// is bound to.
    pub id_path: Option<String>,
    pub partitions: Vec<Partition>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Partition {
    pub name: String,
    pub size_bytes: u64,
    pub filesystem: Option<String>,
    pub label: Option<String>,
    pub mount_points: Vec<String>,
}

impl From<storage::Disk> for Disk {
    fn from(disk: storage::Disk) -> Self {
        let (usage, array, pool) = match disk.usage {
            storage::DiskUsage::System => (DiskUsage::System, None, None),
            storage::DiskUsage::ArrayMember { array } => (DiskUsage::ArrayMember, Some(array), None),
            storage::DiskUsage::PoolMember { pool } => (DiskUsage::PoolMember, None, Some(pool)),
            storage::DiskUsage::Volume => (DiskUsage::Volume, None, None),
            storage::DiskUsage::Removable => (DiskUsage::Removable, None, None),
            storage::DiskUsage::Foreign => (DiskUsage::Foreign, None, None),
            storage::DiskUsage::Unused => (DiskUsage::Unused, None, None),
        };
        Self {
            name: disk.name,
            model: disk.model,
            serial: disk.serial,
            wwn: disk.wwn,
            size_bytes: disk.size_bytes,
            transport: match disk.transport {
                storage::Transport::Sata => Transport::Sata,
                storage::Transport::Sas => Transport::Sas,
                storage::Transport::Nvme => Transport::Nvme,
                storage::Transport::Usb => Transport::Usb,
                storage::Transport::Virtio => Transport::Virtio,
                storage::Transport::Mmc => Transport::Mmc,
                storage::Transport::Other => Transport::Other,
            },
            media: match disk.media {
                storage::Media::Rotational => Media::Rotational,
                storage::Media::SolidState => Media::SolidState,
            },
            removable: disk.removable,
            read_only: disk.read_only,
            usage,
            array,
            pool,
            id_link: disk.id_link,
            id_path: disk.id_path,
            partitions: disk
                .partitions
                .into_iter()
                .map(|p| Partition {
                    name: p.name,
                    size_bytes: p.size_bytes,
                    filesystem: p.filesystem,
                    label: p.label,
                    mount_points: p.mount_points,
                })
                .collect(),
        }
    }
}

/// All disks of the host. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/disks",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = Vec<Disk>),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn disks(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<Vec<Disk>>, ApiError> {
    auth.require(Permission::StorageView)?;
    let disks = state.storage.list_disks.execute(&client).await?;
    Ok(Json(disks.into_iter().map(Disk::from).collect()))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SmartStatus {
    /// The report below is complete.
    Available,
    /// The disk is spun down and was not woken to read it.
    Standby,
    /// The device has no SMART; `reason` says why.
    Unsupported,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SmartProtocol {
    Ata,
    Nvme,
    Scsi,
    /// Not SMART: what an eMMC device reports of its wear, in `emmc`.
    Emmc,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiskHealth {
    Good,
    /// Signs of wear or past errors.
    Warning,
    /// The disk should be replaced.
    Failing,
}

impl From<storage::Health> for DiskHealth {
    fn from(health: storage::Health) -> Self {
        match health {
            storage::Health::Good => DiskHealth::Good,
            storage::Health::Warning => DiskHealth::Warning,
            storage::Health::Failing => DiskHealth::Failing,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    OverallFailed,
    AttributeFailing,
    AttributeFailedInPast,
    ReallocatedSectors,
    PendingSectors,
    UncorrectableSectors,
    ErrorLogEntries,
    SelfTestFailed,
    NvmeCriticalWarning,
    NvmeSpareLow,
    NvmeWornOut,
    NvmeMediaErrors,
    /// An eMMC device used `value` percent of its life or more.
    EmmcWornOut,
    /// An eMMC device is past the life it was made for.
    EmmcPastLife,
    /// An eMMC device used `value` percent of its reserved blocks (80 or 90).
    EmmcReserveLow,
}

/// A reason behind the health verdict.
#[derive(Debug, Serialize, ToSchema)]
pub struct Finding {
    pub code: FindingCode,
    pub severity: DiskHealth,
    /// The ATA attribute concerned, for `attribute_*`.
    pub attribute_id: Option<u8>,
    pub attribute_name: Option<String>,
    /// The count or percentage the finding is about.
    pub value: Option<u64>,
    /// The limit `value` is compared with, for `nvme_spare_low`.
    pub threshold: Option<u64>,
}

impl From<storage::Finding> for Finding {
    fn from(finding: storage::Finding) -> Self {
        use storage::Finding as F;
        let severity = finding.health().into();
        let (code, attribute, value, threshold) = match finding {
            F::OverallFailed => (FindingCode::OverallFailed, None, None, None),
            F::AttributeFailing { id, name } => (FindingCode::AttributeFailing, Some((id, name)), None, None),
            F::AttributeFailedInPast { id, name } => {
                (FindingCode::AttributeFailedInPast, Some((id, name)), None, None)
            }
            F::ReallocatedSectors(count) => (FindingCode::ReallocatedSectors, None, Some(count), None),
            F::PendingSectors(count) => (FindingCode::PendingSectors, None, Some(count), None),
            F::UncorrectableSectors(count) => (FindingCode::UncorrectableSectors, None, Some(count), None),
            F::ErrorLogEntries(count) => (FindingCode::ErrorLogEntries, None, Some(count), None),
            F::SelfTestFailed => (FindingCode::SelfTestFailed, None, None, None),
            F::NvmeCriticalWarning(bits) => (FindingCode::NvmeCriticalWarning, None, Some(bits.into()), None),
            F::NvmeSpareLow { available, threshold } => {
                (FindingCode::NvmeSpareLow, None, Some(available.into()), Some(threshold.into()))
            }
            F::NvmeWornOut(percent) => (FindingCode::NvmeWornOut, None, Some(percent.into()), None),
            F::NvmeMediaErrors(count) => (FindingCode::NvmeMediaErrors, None, Some(count), None),
            F::EmmcWornOut(percent) => (FindingCode::EmmcWornOut, None, Some(percent.into()), None),
            F::EmmcPastLife => (FindingCode::EmmcPastLife, None, None, None),
            F::EmmcReserveLow(pre_eol) => {
                let percent = if pre_eol == storage::PreEol::Urgent { 90 } else { 80 };
                (FindingCode::EmmcReserveLow, None, Some(percent), None)
            }
        };
        let (attribute_id, attribute_name) = attribute.unzip();
        Self { code, severity, attribute_id, attribute_name, value, threshold }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SmartAttribute {
    pub id: u8,
    pub name: String,
    pub value: u16,
    pub worst: u16,
    pub threshold: u16,
    pub raw: u64,
    /// The raw value as smartctl formats it.
    pub raw_text: String,
    pub prefailure: bool,
    /// `now`, `past` or absent.
    pub failed: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NvmeHealth {
    pub critical_warning: u8,
    pub available_spare_percent: u8,
    pub available_spare_threshold_percent: u8,
    pub percentage_used: u8,
    pub media_errors: u64,
    pub unsafe_shutdowns: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
}

/// How far an eMMC device's reserved blocks, which replace worn ones, are
/// used.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmmcReserve {
    Normal,
    /// 80 % of them used.
    Warning,
    /// 90 % of them used.
    Urgent,
}

/// What an eMMC device of version 5.0 or later reports of its wear.
#[derive(Debug, Serialize, ToSchema)]
pub struct EmmcWear {
    /// The device's estimate of the share of its life used for its memory
    /// of type A, in steps of ten percent: 1 is 0 to 10 % used, 10 is 90
    /// to 100 %, 11 past its life; absent if it gives none.
    pub life_used_a: Option<u8>,
    /// The same for its memory of type B.
    pub life_used_b: Option<u8>,
    pub reserve: Option<EmmcReserve>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SelfTest {
    pub passed: bool,
    pub description: String,
    pub power_on_hours: Option<u64>,
}

/// SMART data of one disk with zendiloOS's assessment.
#[derive(Debug, Serialize, ToSchema)]
pub struct SmartReport {
    pub status: SmartStatus,
    /// Why there is no data, for `unsupported`.
    pub reason: Option<String>,
    /// Absent unless `status` is `available`.
    pub health: Option<DiskHealth>,
    pub findings: Vec<Finding>,
    pub protocol: Option<SmartProtocol>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    /// The drive's own verdict.
    pub passed: Option<bool>,
    pub temperature_celsius: Option<i64>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    /// ATA only.
    pub attributes: Vec<SmartAttribute>,
    /// NVMe only.
    pub nvme: Option<NvmeHealth>,
    /// eMMC only.
    pub emmc: Option<EmmcWear>,
    pub error_log_count: Option<u64>,
    pub last_self_test: Option<SelfTest>,
    /// A self-test the drive runs now.
    pub running_self_test: Option<RunningSelfTest>,
    /// How long the drive says its short test takes, in minutes.
    pub short_test_minutes: Option<u32>,
    /// The same for the long test.
    pub long_test_minutes: Option<u32>,
    /// Whether the drive can test itself at all.
    pub self_tests_supported: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RunningSelfTest {
    /// What is left, 0 to 100, if the drive says.
    pub remaining_percent: Option<u8>,
}

impl SmartReport {
    fn without_data(status: SmartStatus, reason: Option<String>) -> Self {
        Self {
            status,
            reason,
            health: None,
            findings: Vec::new(),
            protocol: None,
            model: None,
            serial: None,
            firmware: None,
            passed: None,
            temperature_celsius: None,
            power_on_hours: None,
            power_cycles: None,
            attributes: Vec::new(),
            nvme: None,
            emmc: None,
            error_log_count: None,
            last_self_test: None,
            running_self_test: None,
            short_test_minutes: None,
            long_test_minutes: None,
            self_tests_supported: false,
        }
    }
}

/// NVMe data units are 1000 blocks of 512 bytes.
const NVME_DATA_UNIT: u64 = 512_000;

impl From<storage::SmartReport> for SmartReport {
    fn from(report: storage::SmartReport) -> Self {
        let data = match report {
            storage::SmartReport::Standby => return Self::without_data(SmartStatus::Standby, None),
            storage::SmartReport::Unsupported { reason } => {
                return Self::without_data(SmartStatus::Unsupported, Some(reason));
            }
            storage::SmartReport::Available(data) => *data,
        };
        let assessment = data.assess();
        Self {
            status: SmartStatus::Available,
            reason: None,
            health: Some(assessment.health.into()),
            findings: assessment.findings.into_iter().map(Finding::from).collect(),
            protocol: Some(match data.protocol {
                storage::SmartProtocol::Ata => SmartProtocol::Ata,
                storage::SmartProtocol::Nvme => SmartProtocol::Nvme,
                storage::SmartProtocol::Scsi => SmartProtocol::Scsi,
                storage::SmartProtocol::Emmc => SmartProtocol::Emmc,
            }),
            model: data.model,
            serial: data.serial,
            firmware: data.firmware,
            passed: data.passed,
            temperature_celsius: data.temperature_celsius,
            power_on_hours: data.power_on_hours,
            power_cycles: data.power_cycles,
            attributes: data
                .attributes
                .into_iter()
                .map(|a| SmartAttribute {
                    id: a.id,
                    name: a.name,
                    value: a.value,
                    worst: a.worst,
                    threshold: a.threshold,
                    raw: a.raw,
                    raw_text: a.raw_text,
                    prefailure: a.prefailure,
                    failed: match a.failure {
                        storage::AttributeFailure::None => None,
                        storage::AttributeFailure::Now => Some("now".to_owned()),
                        storage::AttributeFailure::Past => Some("past".to_owned()),
                    },
                })
                .collect(),
            nvme: data.nvme.map(|n| NvmeHealth {
                critical_warning: n.critical_warning,
                available_spare_percent: n.available_spare,
                available_spare_threshold_percent: n.available_spare_threshold,
                percentage_used: n.percentage_used,
                media_errors: n.media_errors,
                unsafe_shutdowns: n.unsafe_shutdowns,
                bytes_read: n.data_units_read.saturating_mul(NVME_DATA_UNIT),
                bytes_written: n.data_units_written.saturating_mul(NVME_DATA_UNIT),
            }),
            emmc: data.emmc.map(|wear| EmmcWear {
                life_used_a: wear.life_used_a,
                life_used_b: wear.life_used_b,
                reserve: wear.pre_eol.map(|pre_eol| match pre_eol {
                    storage::PreEol::Normal => EmmcReserve::Normal,
                    storage::PreEol::Warning => EmmcReserve::Warning,
                    storage::PreEol::Urgent => EmmcReserve::Urgent,
                }),
            }),
            error_log_count: data.error_log_count,
            last_self_test: data.last_self_test.map(|t| SelfTest {
                passed: t.passed,
                description: t.description,
                power_on_hours: t.power_on_hours,
            }),
            running_self_test: data
                .running_self_test
                .map(|t| RunningSelfTest { remaining_percent: t.remaining_percent }),
            short_test_minutes: data.self_test_minutes.map(|(short, _)| short),
            long_test_minutes: data.self_test_minutes.map(|(_, long)| long),
            self_tests_supported: data.self_tests_supported,
        }
    }
}

/// SMART data of one disk. Sleeping disks are not woken: their report has
/// status `standby`. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/disks/{name}/smart",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path, description = "Kernel name of the disk, e.g. `sda`")),
    responses(
        (status = OK, body = SmartReport),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such disk"),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn smart(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
) -> Result<Json<SmartReport>, ApiError> {
    auth.require(Permission::StorageView)?;
    let report = state.storage.get_smart_report.execute(&name, &client).await?;
    Ok(Json(report.into()))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArrayHealth {
    Healthy,
    /// Redundancy is reduced and nothing is rebuilding it.
    Degraded,
    /// Redundancy is reduced and being rebuilt.
    Rebuilding,
    /// Not running; the data is unavailable.
    Inactive,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Active,
    Spare,
    Faulty,
    Replacement,
    Journal,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrayMember {
    /// Kernel name of the disk or partition.
    pub device: String,
    pub index: u32,
    pub state: MemberState,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncOperation {
    Resync,
    Recovery,
    Check,
    Repair,
    Reshape,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SyncProgress {
    pub operation: SyncOperation,
    /// 0 to 100; absent while waiting for another array.
    pub percent: Option<f32>,
    pub remaining_seconds: Option<u64>,
    pub speed_bytes_per_second: Option<u64>,
}

/// A software RAID array.
#[derive(Debug, Serialize, ToSchema)]
pub struct RaidArray {
    pub name: String,
    /// `raid1`, `raid5`, …; unknown while inactive.
    pub level: Option<String>,
    pub health: ArrayHealth,
    pub read_only: bool,
    pub size_bytes: Option<u64>,
    /// Devices the array is made for; absent without redundancy.
    pub devices_total: Option<u32>,
    pub devices_working: Option<u32>,
    pub members: Vec<ArrayMember>,
    pub sync: Option<SyncProgress>,
}

impl From<storage::Array> for RaidArray {
    fn from(array: storage::Array) -> Self {
        let health = match array.health() {
            storage::ArrayHealth::Healthy => ArrayHealth::Healthy,
            storage::ArrayHealth::Degraded => ArrayHealth::Degraded,
            storage::ArrayHealth::Rebuilding => ArrayHealth::Rebuilding,
            storage::ArrayHealth::Inactive => ArrayHealth::Inactive,
        };
        Self {
            name: array.name,
            level: array.level,
            health,
            read_only: array.read_only,
            size_bytes: array.size_bytes,
            devices_total: array.slots.map(|s| s.total),
            devices_working: array.slots.map(|s| s.working),
            members: array
                .members
                .into_iter()
                .map(|m| ArrayMember {
                    device: m.device,
                    index: m.index,
                    state: match m.state {
                        storage::MemberState::Active => MemberState::Active,
                        storage::MemberState::Spare => MemberState::Spare,
                        storage::MemberState::Faulty => MemberState::Faulty,
                        storage::MemberState::Replacement => MemberState::Replacement,
                        storage::MemberState::Journal => MemberState::Journal,
                    },
                })
                .collect(),
            sync: array.sync.map(|s| SyncProgress {
                operation: match s.operation {
                    storage::SyncOperation::Resync => SyncOperation::Resync,
                    storage::SyncOperation::Recovery => SyncOperation::Recovery,
                    storage::SyncOperation::Check => SyncOperation::Check,
                    storage::SyncOperation::Repair => SyncOperation::Repair,
                    storage::SyncOperation::Reshape => SyncOperation::Reshape,
                },
                percent: s.percent,
                remaining_seconds: s.remaining_seconds,
                speed_bytes_per_second: s.speed_bytes_per_second,
            }),
        }
    }
}

/// The software RAID arrays. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/arrays",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = Vec<RaidArray>),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn arrays(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<Vec<RaidArray>>, ApiError> {
    auth.require(Permission::StorageView)?;
    let arrays = state.storage.list_arrays.execute(&client).await?;
    Ok(Json(arrays.into_iter().map(RaidArray::from).collect()))
}

/// A data filesystem.
#[derive(Debug, Serialize, ToSchema)]
pub struct Volume {
    /// Filesystem UUID, or the device name if there is none.
    pub id: String,
    pub label: Option<String>,
    /// `zfs`, `btrfs`, `ext4` or `xfs`.
    pub filesystem: String,
    /// Block devices carrying it.
    pub devices: Vec<String>,
    /// The RAID array it lives on, if any.
    pub array: Option<String>,
    /// The ZFS pool it is, if any.
    pub pool: Option<String>,
    /// The disks underneath.
    pub disks: Vec<String>,
    pub mount_points: Vec<String>,
    /// Only known while mounted.
    pub size_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

impl From<storage::Volume> for Volume {
    fn from(volume: storage::Volume) -> Self {
        Self {
            id: volume.id,
            label: volume.label,
            filesystem: volume.filesystem,
            devices: volume.devices,
            array: volume.array,
            pool: volume.pool,
            disks: volume.disks,
            mount_points: volume.mount_points,
            size_bytes: volume.space.map(|s| s.size_bytes),
            used_bytes: volume.space.map(|s| s.used_bytes),
            available_bytes: volume.space.map(|s| s.available_bytes),
        }
    }
}

/// The data volumes. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/volumes",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = Vec<Volume>),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn volumes(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<Vec<Volume>>, ApiError> {
    auth.require(Permission::StorageView)?;
    let volumes = state.storage.list_volumes.execute(&client).await?;
    Ok(Json(volumes.into_iter().map(Volume::from).collect()))
}

/// State of a pool or one of its devices.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VdevState {
    Online,
    /// Working with less redundancy than intended.
    Degraded,
    Faulted,
    Offline,
    /// Gone from the system.
    Removed,
    Unavailable,
    /// All I/O stopped after failures.
    Suspended,
    Unknown,
}

impl From<storage::VdevState> for VdevState {
    fn from(state: storage::VdevState) -> Self {
        match state {
            storage::VdevState::Online => VdevState::Online,
            storage::VdevState::Degraded => VdevState::Degraded,
            storage::VdevState::Faulted => VdevState::Faulted,
            storage::VdevState::Offline => VdevState::Offline,
            storage::VdevState::Removed => VdevState::Removed,
            storage::VdevState::Unavailable => VdevState::Unavailable,
            storage::VdevState::Suspended => VdevState::Suspended,
            storage::VdevState::Unknown => VdevState::Unknown,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolLayout {
    Single,
    Mirror,
    Raidz,
    /// Not a layout zendiloOS creates; see `layout_name`.
    Other,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplacingRole {
    /// Being replaced.
    Old,
    /// Resilvering in as the replacement.
    New,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoolDevice {
    /// As ZFS shows it, e.g. `ata-WDC_WD40EFRX_WD-1234-part1`.
    pub name: String,
    /// Identifies the device even after it disappeared.
    pub guid: String,
    /// Kernel name of its disk, if present.
    pub disk: Option<String>,
    pub state: VdevState,
    pub read_errors: u64,
    pub write_errors: u64,
    pub checksum_errors: u64,
    pub replacing: Option<ReplacingRole>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanKind {
    /// Verifies all data, repairing from redundancy.
    Scrub,
    /// Rebuilds redundancy onto a new device.
    Resilver,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanState {
    Running,
    Finished,
    Canceled,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoolScan {
    pub kind: ScanKind,
    pub state: ScanState,
    /// 0 to 100.
    pub percent: f32,
    /// Unix seconds.
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub errors: u64,
    /// While it runs: how fast the current pass goes, as `zpool status`
    /// estimates it.
    pub bytes_per_second: Option<u64>,
    /// While it runs: the estimated time until it is done.
    pub seconds_left: Option<u64>,
    /// A scrub that was paused.
    pub paused: bool,
}

/// A ZFS pool; for pools zendiloOS created, also a volume.
#[derive(Debug, Serialize, ToSchema)]
pub struct Pool {
    pub name: String,
    pub guid: String,
    pub state: VdevState,
    pub layout: PoolLayout,
    /// For `raidz`.
    pub parity: Option<u8>,
    /// For `other`, e.g. `stripe`.
    pub layout_name: Option<String>,
    /// Disks that may fail without losing data.
    pub redundancy: usize,
    /// Raw capacity and allocation, including redundancy.
    pub size_bytes: u64,
    pub allocated_bytes: u64,
    /// Space as files see it.
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    /// The `N` of `/volume<N>`; only for pools zendiloOS created.
    pub volume: Option<u16>,
    /// Where it is mounted, if it is.
    pub mount_point: Option<String>,
    pub devices: Vec<PoolDevice>,
    pub scan: Option<PoolScan>,
    /// Files with permanent errors.
    pub data_errors: u64,
}

impl Pool {
    /// `pool` as read at `read_at`, which running scans are estimated from.
    fn new(pool: storage::Pool, read_at: zendiloos_kernel::Timestamp) -> Self {
        let disks = pool.devices.iter().filter(|d| d.replacing != Some(storage::Replacing::New)).count();
        let redundancy = pool.layout.redundancy(disks);
        let (layout, parity, layout_name) = match pool.layout {
            storage::PoolLayout::Single => (PoolLayout::Single, None, None),
            storage::PoolLayout::Mirror => (PoolLayout::Mirror, None, None),
            storage::PoolLayout::Raidz { parity } => (PoolLayout::Raidz, Some(parity), None),
            storage::PoolLayout::Other(name) => (PoolLayout::Other, None, Some(name)),
        };
        let mounted = pool.space.is_some_and(|space| space.mounted);
        Self {
            name: pool.name,
            guid: pool.guid,
            state: pool.state.into(),
            layout,
            parity,
            layout_name,
            redundancy,
            size_bytes: pool.size_bytes,
            allocated_bytes: pool.allocated_bytes,
            used_bytes: pool.space.map(|s| s.used_bytes),
            available_bytes: pool.space.map(|s| s.available_bytes),
            volume: pool.volume.map(storage::VolumeNumber::get),
            mount_point: pool.volume.filter(|_| mounted).map(storage::VolumeNumber::mount_point),
            devices: pool
                .devices
                .into_iter()
                .map(|d| PoolDevice {
                    name: d.name,
                    guid: d.guid,
                    disk: d.disk,
                    state: d.state.into(),
                    read_errors: d.read_errors,
                    write_errors: d.write_errors,
                    checksum_errors: d.checksum_errors,
                    replacing: d.replacing.map(|role| match role {
                        storage::Replacing::Old => ReplacingRole::Old,
                        storage::Replacing::New => ReplacingRole::New,
                    }),
                })
                .collect(),
            scan: pool.scan.map(|scan| PoolScan {
                bytes_per_second: scan.estimate(read_at).map(|e| e.bytes_per_second),
                seconds_left: scan.estimate(read_at).map(|e| e.seconds_left),
                paused: scan.pass.is_some_and(|pass| pass.paused),
                percent: scan.percent(),
                kind: match scan.kind {
                    storage::ScanKind::Scrub => ScanKind::Scrub,
                    storage::ScanKind::Resilver => ScanKind::Resilver,
                },
                state: match scan.state {
                    storage::ScanState::Running => ScanState::Running,
                    storage::ScanState::Finished => ScanState::Finished,
                    storage::ScanState::Canceled => ScanState::Canceled,
                },
                started_at: scan.started_at.unix_seconds(),
                finished_at: scan.finished_at.map(|t| t.unix_seconds()),
                errors: scan.errors,
            }),
            data_errors: pool.data_errors,
        }
    }
}

/// The ZFS pools. Fails if ZFS is unavailable, e.g. when its kernel module
/// could not be built for a new kernel. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/pools",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = Vec<Pool>),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn pools(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<Vec<Pool>>, ApiError> {
    auth.require(Permission::StorageView)?;
    let pools = state.storage.list_pools.execute(&client).await?;
    Ok(Json(pools.pools.into_iter().map(|pool| Pool::new(pool, pools.read_at)).collect()))
}

#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NewPoolLayout {
    Single,
    Mirror,
    Raidz1,
    Raidz2,
    Raidz3,
}

impl From<NewPoolLayout> for storage::PoolLayout {
    fn from(layout: NewPoolLayout) -> Self {
        match layout {
            NewPoolLayout::Single => storage::PoolLayout::Single,
            NewPoolLayout::Mirror => storage::PoolLayout::Mirror,
            NewPoolLayout::Raidz1 => storage::PoolLayout::Raidz { parity: 1 },
            NewPoolLayout::Raidz2 => storage::PoolLayout::Raidz { parity: 2 },
            NewPoolLayout::Raidz3 => storage::PoolLayout::Raidz { parity: 3 },
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PoolPlanRequest {
    pub name: String,
    pub layout: NewPoolLayout,
    /// Kernel names, e.g. `sdb`.
    pub disks: Vec<String>,
}

/// A disk a plan will erase.
#[derive(Debug, Serialize, ToSchema)]
pub struct PlannedDisk {
    pub name: String,
    pub id_link: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub size_bytes: u64,
    /// What is on it now and will be lost, e.g. `ntfs "Backup"`.
    pub erases: Vec<String>,
}

impl From<storage::PlannedDisk> for PlannedDisk {
    fn from(disk: storage::PlannedDisk) -> Self {
        Self {
            name: disk.name,
            id_link: disk.id_link,
            model: disk.model,
            serial: disk.serial,
            size_bytes: disk.size_bytes,
            erases: disk.erases,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanWarningCode {
    /// Disks of different sizes: each is used only up to the smallest.
    MixedSizes,
    /// One disk failure loses all data.
    NoRedundancy,
    /// At least one disk has data on it.
    ErasesData,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlanWarning {
    pub code: PlanWarningCode,
    /// For `mixed_sizes`.
    pub unused_bytes: Option<u64>,
}

fn warnings(warnings: Vec<storage::PlanWarning>) -> Vec<PlanWarning> {
    warnings
        .into_iter()
        .map(|warning| match warning {
            storage::PlanWarning::MixedSizes { unused_bytes } => {
                PlanWarning { code: PlanWarningCode::MixedSizes, unused_bytes: Some(unused_bytes) }
            }
            storage::PlanWarning::NoRedundancy => {
                PlanWarning { code: PlanWarningCode::NoRedundancy, unused_bytes: None }
            }
            storage::PlanWarning::ErasesData => {
                PlanWarning { code: PlanWarningCode::ErasesData, unused_bytes: None }
            }
        })
        .collect()
}

/// What creating the pool would do. Confirm it with `token` within the
/// time given.
#[derive(Debug, Serialize, ToSchema)]
pub struct PoolPlan {
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub name: String,
    pub layout: PoolLayout,
    pub parity: Option<u8>,
    pub volume: u16,
    pub mount_point: String,
    /// Usable bytes before ZFS overhead.
    pub capacity_bytes: u64,
    pub redundancy: usize,
    /// All of them will be erased.
    pub disks: Vec<PlannedDisk>,
    pub warnings: Vec<PlanWarning>,
}

/// Plans a new pool: which disks would be erased and what the pool would
/// offer. Erases nothing. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/plan",
    tag = "storage",
    security(("session" = [])),
    request_body = PoolPlanRequest,
    responses(
        (status = OK, body = PoolPlan),
        (status = CONFLICT, body = Problem, description = "`name_taken`, `no_volume_number`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`, `disk_count`, `disk_not_found`, `disk_unusable`, `duplicate_disk`, `unsupported_layout`"),
    )
)]
async fn plan_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<PoolPlanRequest>,
) -> Result<Json<PoolPlan>, ApiError> {
    auth.require(Permission::StorageManage)?;
    let actor = auth.0.actor();
    let planned = state
        .storage
        .plan_pool
        .execute(&request.name, request.layout.into(), request.disks, &actor, &client)
        .await?;
    let plan = planned.plan;
    let (layout, parity) = match plan.layout {
        storage::PoolLayout::Raidz { parity } => (PoolLayout::Raidz, Some(parity)),
        storage::PoolLayout::Mirror => (PoolLayout::Mirror, None),
        _ => (PoolLayout::Single, None),
    };
    Ok(Json(PoolPlan {
        token: planned.token,
        expires_at: planned.expires_at.unix_seconds(),
        name: plan.name.to_string(),
        layout,
        parity,
        volume: plan.volume.get(),
        mount_point: plan.volume.mount_point(),
        capacity_bytes: plan.capacity_bytes,
        redundancy: plan.redundancy,
        disks: plan.disks.into_iter().map(PlannedDisk::from).collect(),
        warnings: warnings(plan.warnings),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePoolRequest {
    /// From the plan.
    pub token: String,
    /// The pool's name, typed again.
    pub confirm: String,
}

/// Creates the pool of a plan, erasing its disks. The disks are checked
/// again first: if anything changed since the plan, nothing happens.
/// Answers with the job. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools",
    tag = "storage",
    security(("session" = [])),
    request_body = CreatePoolRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = CONFLICT, body = Problem, description = "`plan_expired`, `plan_changed`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn create_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<CreatePoolRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::StorageManage)?;
    let job =
        state.storage.create_pool.execute(&request.token, &request.confirm, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DestroyPoolRequest {
    /// The pool's name, typed again.
    pub confirm: String,
}

/// Destroys a pool zendiloOS created and erases its disks. All its data is
/// lost. Refused while shares, apps, the personal folders or Docker's data
/// live on it (`pool_in_use`, the detail names them). Answers with the job.
/// Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/{name}/destroy",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = DestroyPoolRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`pool_not_managed`; `pool_in_use`: the detail names what lives on it"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn destroy_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
    ApiJson(request): ApiJson<DestroyPoolRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::StorageManage)?;
    let job = state.storage.destroy_pool.execute(&name, &request.confirm, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// A pool `zpool import` finds on the disks that is not imported.
#[derive(Debug, Serialize, ToSchema)]
pub struct FoundPool {
    pub name: String,
    /// Its numeric identifier, decimal: it does not survive JavaScript's
    /// numbers.
    pub id: String,
    /// As ZFS names it: `ONLINE`, `DEGRADED`, `UNAVAIL`, …
    pub state: String,
    /// Another machine used it last and did not export it: ZFS imports it
    /// only by force (`zpool import -f`). A configuration backup restored
    /// brings back this machine's host id, so a pool of the machine backed
    /// up is not another's.
    pub other_host: bool,
    /// ZFS can import it: enough of its devices are there.
    pub can_import: bool,
    /// What ZFS says of it, in its words.
    pub status: Option<String>,
    /// What ZFS says can be done, in its words.
    pub action: Option<String>,
    pub devices: Vec<FoundDevice>,
    /// A pool here or one the configuration names has its name: adopted,
    /// it is imported under a name of its own (`rename`).
    pub name_taken: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FoundDevice {
    pub name: String,
    pub state: String,
}

impl From<storage::ImportablePool> for FoundPool {
    fn from(pool: storage::ImportablePool) -> Self {
        Self {
            name: pool.name,
            id: pool.id.to_string(),
            state: pool.state,
            other_host: pool.other_host,
            can_import: pool.can_import,
            status: pool.status,
            action: pool.action,
            devices: pool.devices.into_iter().map(|(name, state)| FoundDevice { name, state }).collect(),
            name_taken: false,
        }
    }
}

/// A pool the configuration names: shares, apps, the personal folders or
/// the virtual machines' storage are on it.
#[derive(Debug, Serialize, ToSchema)]
pub struct NamedPool {
    pub name: String,
    pub volume: u16,
    pub mount_point: String,
    pub shares: Vec<String>,
    /// Docker's data is on it.
    pub docker: bool,
}

impl From<storage::KnownPool> for NamedPool {
    fn from(pool: storage::KnownPool) -> Self {
        Self {
            name: pool.name,
            volume: pool.volume.get(),
            mount_point: pool.volume.mount_point(),
            shares: pool.shares,
            docker: pool.docker,
        }
    }
}

/// A pool the configuration names that is not imported, found on the disks.
#[derive(Debug, Serialize, ToSchema)]
pub struct KnownFoundPool {
    pub pool: NamedPool,
    pub found: FoundPool,
}

/// A pool imported under the name of one the configuration names, but not
/// that one by its GUID (made or imported here before the configuration
/// was restored): it gets no mounts until taken as the configuration's.
#[derive(Debug, Serialize, ToSchema)]
pub struct OtherPool {
    /// The configuration's pool of that name.
    pub pool: NamedPool,
    /// The GUID of the pool imported, decimal.
    pub guid: String,
}

/// The pools the configuration names that are not imported, and the others
/// on the disks.
#[derive(Debug, Serialize, ToSchema)]
pub struct AbsentPools {
    /// Found on the disks: imported as the volume the configuration names.
    pub known: Vec<KnownFoundPool>,
    /// On no disk here.
    pub missing: Vec<NamedPool>,
    /// Pools the configuration does not name: adopted with a volume
    /// number, if zendiloOS made them.
    pub foreign: Vec<FoundPool>,
    /// The lowest volume number free to adopt one with.
    pub free_volume: Option<u16>,
    /// Imported under the name of one the configuration names, but another
    /// pool than the one it knows (`POST /storage/pools/claim`).
    pub not_the_configurations: Vec<OtherPool>,
}

/// The pools the configuration names that are not imported (after a
/// configuration backup was restored on a machine installed afresh, say),
/// found on the disks or missing, and the other pools `zpool import` finds.
/// Imports nothing. Needs `storage.manage`.
#[utoipa::path(
    get,
    path = "/storage/pools/absent",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = AbsentPools),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn absent_pools(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<AbsentPools>, ApiError> {
    auth.require(Permission::StorageManage)?;
    let absent = state.storage.imports.absent(&client).await?;
    Ok(Json(AbsentPools {
        known: absent
            .known
            .into_iter()
            .map(|known| KnownFoundPool { pool: known.known.into(), found: known.found.into() })
            .collect(),
        missing: absent.missing.into_iter().map(NamedPool::from).collect(),
        foreign: absent
            .foreign
            .into_iter()
            .map(|found| {
                let name_taken = absent.names_taken.contains(&found.name);
                FoundPool { name_taken, ..FoundPool::from(found) }
            })
            .collect(),
        free_volume: absent.free_volume.map(storage::VolumeNumber::get),
        not_the_configurations: absent
            .not_the_configurations
            .into_iter()
            .map(|other| OtherPool { pool: other.known.into(), guid: other.guid })
            .collect(),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimPoolRequest {
    pub name: String,
    /// The pool's name, typed again.
    pub confirm: String,
}

/// Takes a pool imported under the name of one the configuration names, but
/// another pool than the one it knows by its GUID, as the configuration's:
/// its GUID is kept anew, and its volume's mounts, with the configuration's
/// shares, are made, as for a pool imported. Only one that is the volume the
/// configuration names. Audited as `storage.claim_pool`. Needs
/// `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/claim",
    tag = "storage",
    security(("session" = [])),
    request_body = ClaimPoolRequest,
    responses(
        (status = NO_CONTENT, description = "Taken as the configuration's."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such pool"),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
        (status = CONFLICT, body = Problem, description = "`refused`: it is another volume"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn claim_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<ClaimPoolRequest>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    state.storage.imports.claim(&request.name, &request.confirm, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgetPoolRequest {
    pub name: String,
    /// The pool's name, typed again.
    pub confirm: String,
    /// Docker's data was on it and goes with it (`docker` in the absent
    /// pools): the containers, images and volumes kept there. Docker stays
    /// off until its data is put on another pool.
    #[serde(default)]
    pub docker: bool,
}

/// Forgets a pool gone for good: one the configuration names that is not
/// imported and that no disk here holds (`missing` in the absent pools).
/// Its mount units go, then the records of its shares and of the virtual
/// machines' storage on it, and its GUID; no ZFS command touches it, and
/// nothing is deleted on any disk. Its name, its volume number and its
/// shares' names are free again. Refused while apps, the personal folders
/// or the sandboxes' storage are on it, Docker's data without `docker`, a
/// virtual machine with a disk or an image of their library, or something
/// uses one of its shares. Audited as `storage.forget_pool`. Needs
/// `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/forget",
    tag = "storage",
    security(("session" = [])),
    request_body = ForgetPoolRequest,
    responses(
        (status = NO_CONTENT, description = "Forgotten."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no pool of the name is missing"),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
        (status = CONFLICT, body = Problem, description = "`pool_in_use`: the detail names what else is on it; `refused`: something uses one of its shares, or a virtual machine or an image is on it"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`confirmation_mismatch`"),
    )
)]
async fn forget_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<ForgetPoolRequest>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    let imports = &state.storage.imports;
    imports.forget(&request.name, &request.confirm, request.docker, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportPoolRequest {
    pub name: String,
    /// The pool's numeric identifier, as listed.
    pub id: String,
    /// For a pool the configuration does not name: the volume number it
    /// becomes; none, the lowest free. Ignored for one it names.
    #[serde(default)]
    pub volume: Option<u16>,
    /// Import it though another machine used it last (`zpool import -f`).
    #[serde(default)]
    pub force: bool,
    /// The pool's name, typed again, when forced.
    #[serde(default)]
    pub confirm: Option<String>,
    /// For a pool the configuration does not name: the name it is imported
    /// under; needed where its own is taken (`name_taken`), and free.
    #[serde(default)]
    pub rename: Option<String>,
}

/// Imports a pool zendiloOS made, as a job, and mounts it: one the
/// configuration names as its volume, with its shares, personal folders,
/// Docker's data and the virtual machines' storage, another (adopted) as
/// the volume asked for. Samba and NFS follow. A pool another machine used
/// last is imported only with `force` and its name typed: importing a pool
/// that machine still uses would corrupt it. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/import",
    tag = "storage",
    security(("session" = [])),
    request_body = ImportPoolRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = NOT_FOUND, body = Problem, description = "`not_found`: no such pool to import"),
        (status = CONFLICT, body = Problem, description = "`other_host`: another machine used it last, `volume_taken`, `no_volume_number`, `name_taken`: a pool adopted needs a name of its own (`rename`), `refused`: ZFS cannot import it"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`, `confirmation_mismatch`"),
    )
)]
async fn import_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<ImportPoolRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::StorageManage)?;
    let id = request.id.parse().map_err(|_| ApiError::InvalidInput("id: not a pool's identifier".into()))?;
    let asked = zendiloos_storage::application::imports::ImportRequest {
        name: request.name,
        id,
        volume: request.volume,
        force: request.force,
        confirm: request.confirm,
        rename: request.rename,
    };
    let job = state.storage.imports.import(asked, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplacePlanRequest {
    /// GUID of the device to replace.
    pub device: String,
    /// Kernel name of the new disk.
    pub disk: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReplacePlan {
    pub token: String,
    pub expires_at: i64,
    pub pool: String,
    pub device: String,
    pub device_name: String,
    /// Will be erased.
    pub disk: PlannedDisk,
    pub warnings: Vec<PlanWarning>,
}

/// Plans replacing a device of a pool with another disk. Erases nothing.
/// Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/{name}/replace/plan",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = ReplacePlanRequest,
    responses(
        (status = OK, body = ReplacePlan),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`device_not_found`, `disk_unusable`, `disk_too_small`"),
    )
)]
async fn plan_replace(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
    ApiJson(request): ApiJson<ReplacePlanRequest>,
) -> Result<Json<ReplacePlan>, ApiError> {
    auth.require(Permission::StorageManage)?;
    let planned = state
        .storage
        .plan_replace
        .execute(&name, &request.device, &request.disk, &auth.0.actor(), &client)
        .await?;
    let plan = planned.plan;
    Ok(Json(ReplacePlan {
        token: planned.token,
        expires_at: planned.expires_at.unix_seconds(),
        pool: plan.pool.to_string(),
        device: plan.device,
        device_name: plan.device_name,
        disk: plan.disk.into(),
        warnings: warnings(plan.warnings),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaceDiskRequest {
    pub token: String,
}

/// Carries out a planned replacement; ZFS then resilvers onto the new disk.
/// Answers with the job. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/{name}/replace",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = ReplaceDiskRequest,
    responses(
        (status = ACCEPTED, body = Job),
        (status = CONFLICT, body = Problem, description = "`plan_expired`, `plan_changed`"),
    )
)]
async fn replace_disk(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(_name): Path<String>,
    ApiJson(request): ApiJson<ReplaceDiskRequest>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    auth.require(Permission::StorageManage)?;
    let job = state.storage.replace_disk.execute(&request.token, &auth.0.actor(), &client).await?;
    Ok((StatusCode::ACCEPTED, Json(job.into())))
}

/// Starts checking all data of the pool; progress shows in the pool.
/// Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/{name}/scrub",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = NO_CONTENT, description = "Started."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
    )
)]
async fn scrub_pool(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    state.storage.scrub_pool.execute(&name, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How bad a concern is; the worst one is the verdict.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Notice,
    Warning,
    Critical,
}

impl From<storage::Severity> for Severity {
    fn from(severity: storage::Severity) -> Self {
        match severity {
            storage::Severity::Notice => Severity::Notice,
            storage::Severity::Warning => Severity::Warning,
            storage::Severity::Critical => Severity::Critical,
        }
    }
}

/// Something wrong with a pool or disk, as a code with parameters for the
/// interface to word, e.g. `pool_degraded` with `pool` and `state`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Concern {
    pub severity: Severity,
    /// `pool_unavailable`, `pool_degraded` (`pool`, `state`);
    /// `pool_data_errors` (`pool`, `files`); `device_errors` (`pool`,
    /// `device` as ZFS names it, `errors`, and for the disk it is on
    /// `disk`, its kernel name, with `model` and `serial` as far as known);
    /// `volume_filling` (`pool`, `percent`); `disk_failing`, `disk_worn`
    /// (`disk`, `model`); `no_redundancy` (`pool`); `scrub_overdue`
    /// (`pool`, `days`). A disk the enclosure places also has `slot` (its
    /// label) and `group` (the name of the slot's group).
    pub code: String,
    pub params: std::collections::BTreeMap<String, String>,
}

fn state_name(state: storage::VdevState) -> &'static str {
    match state {
        storage::VdevState::Online => "online",
        storage::VdevState::Degraded => "degraded",
        storage::VdevState::Faulted => "faulted",
        storage::VdevState::Offline => "offline",
        storage::VdevState::Removed => "removed",
        storage::VdevState::Unavailable => "unavailable",
        storage::VdevState::Suspended => "suspended",
        storage::VdevState::Unknown => "unknown",
    }
}

/// Where the enclosure places a disk, as parameters.
fn slot_params(slot: Option<storage::SlotName>) -> Vec<(&'static str, String)> {
    slot.map(|slot| vec![("slot", slot.label), ("group", slot.group)]).unwrap_or_default()
}

impl From<storage::Concern> for Concern {
    fn from(concern: storage::Concern) -> Self {
        use storage::Concern as C;
        let severity = concern.severity().into();
        let (code, params): (&str, Vec<(&str, String)>) = match concern {
            C::PoolUnavailable { pool, state } => {
                ("pool_unavailable", vec![("pool", pool), ("state", state_name(state).into())])
            }
            C::PoolDegraded { pool, state } => {
                ("pool_degraded", vec![("pool", pool), ("state", state_name(state).into())])
            }
            C::PoolDataErrors { pool, files } => {
                ("pool_data_errors", vec![("pool", pool), ("files", files.to_string())])
            }
            C::DeviceErrors { pool, device, disk, errors } => {
                let mut params = vec![("pool", pool), ("device", device), ("errors", errors.to_string())];
                if let Some(disk) = disk {
                    params.push(("disk", disk.name));
                    params.extend(disk.model.map(|model| ("model", model)));
                    params.extend(disk.serial.map(|serial| ("serial", serial)));
                    params.extend(slot_params(disk.slot));
                }
                ("device_errors", params)
            }
            C::VolumeFilling { pool, percent } => {
                ("volume_filling", vec![("pool", pool), ("percent", percent.to_string())])
            }
            C::DiskFailing { disk, model, slot } => {
                let mut params = vec![("disk", disk), ("model", model.unwrap_or_default())];
                params.extend(slot_params(slot));
                ("disk_failing", params)
            }
            C::DiskWorn { disk, model, slot } => {
                let mut params = vec![("disk", disk), ("model", model.unwrap_or_default())];
                params.extend(slot_params(slot));
                ("disk_worn", params)
            }
            C::NoRedundancy { pool } => ("no_redundancy", vec![("pool", pool)]),
            C::ScrubOverdue { pool, days } => {
                ("scrub_overdue", vec![("pool", pool), ("days", days.to_string())])
            }
        };
        Self {
            severity,
            code: code.to_owned(),
            params: params.into_iter().map(|(key, value)| (key.to_owned(), value)).collect(),
        }
    }
}

/// What the storage is and what is wrong with it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct StorageOverview {
    /// The worst concern's severity; `null` when all is well.
    pub verdict: Option<Severity>,
    /// The worst first.
    pub concerns: Vec<Concern>,
    pub pools: usize,
    /// Disks other than the system's own.
    pub disks: usize,
    /// Across all volumes, as files see it.
    pub used_bytes: u64,
    pub available_bytes: u64,
}

/// Every concern about pools and disks in one place, the worst first.
/// SMART verdicts are the monitor's last ones (read every six hours), so
/// this reads no disk. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/overview",
    tag = "storage",
    security(("session" = [])),
    responses(
        (status = OK, body = StorageOverview),
        (status = FORBIDDEN, body = Problem, description = "`forbidden`"),
    )
)]
async fn overview(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
) -> Result<Json<StorageOverview>, ApiError> {
    auth.require(Permission::StorageView)?;
    let summary = state.storage.overview.execute(&client).await?;
    let spaces = summary.pools.iter().filter_map(|pool| pool.space);
    let (used_bytes, available_bytes) =
        spaces.fold((0, 0), |(used, free), space| (used + space.used_bytes, free + space.available_bytes));
    Ok(Json(StorageOverview {
        verdict: summary.overview.verdict().map(Severity::from),
        concerns: summary.overview.concerns.into_iter().map(Concern::from).collect(),
        pools: summary.pools.len(),
        disks: summary.disks.iter().filter(|disk| disk.usage != storage::DiskUsage::System).count(),
        used_bytes,
        available_bytes,
    }))
}

/// Stops the pool's scrub; what it checked so far stays checked. A resilver
/// cannot be stopped. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/pools/{name}/scrub/stop",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = NO_CONTENT, description = "Stopped."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`not_scrubbing`"),
    )
)]
async fn stop_scrub(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    state.storage.stop_scrub.execute(&name, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A drive's self-test.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfTestKind {
    /// A few minutes.
    Short,
    /// Every sector; hours. The drive works on meanwhile, a little slower.
    Long,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartSelfTestRequest {
    pub kind: SelfTestKind,
}

/// Has the disk test itself; its SMART report shows the progress and then
/// the result. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/disks/{name}/self-test",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = StartSelfTestRequest,
    responses(
        (status = NO_CONTENT, description = "Started."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
        (status = CONFLICT, body = Problem, description = "`refused`: no SMART, or the disk sleeps"),
    )
)]
async fn start_self_test(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
    ApiJson(request): ApiJson<StartSelfTestRequest>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    state.storage.self_test.execute(&name, Some(request.kind.into()), &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Stops the disk's running self-test. Needs `storage.manage`.
#[utoipa::path(
    post,
    path = "/storage/disks/{name}/self-test/abort",
    tag = "storage",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = NO_CONTENT, description = "Stopped."),
        (status = NOT_FOUND, body = Problem, description = "`not_found`"),
    )
)]
async fn abort_self_test(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require(Permission::StorageManage)?;
    state.storage.self_test.execute(&name, None, &auth.0.actor(), &client).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl From<SelfTestKind> for storage::SelfTestKind {
    fn from(kind: SelfTestKind) -> Self {
        match kind {
            SelfTestKind::Short => Self::Short,
            SelfTestKind::Long => Self::Long,
        }
    }
}

impl From<storage::SelfTestKind> for SelfTestKind {
    fn from(kind: storage::SelfTestKind) -> Self {
        match kind {
            storage::SelfTestKind::Short => Self::Short,
            storage::SelfTestKind::Long => Self::Long,
        }
    }
}

/// How often a plan has the disks test themselves.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfTestFrequency {
    Daily,
    /// The long test at most this often.
    Weekly,
    Monthly,
}

impl From<SelfTestFrequency> for storage::SelfTestFrequency {
    fn from(frequency: SelfTestFrequency) -> Self {
        match frequency {
            SelfTestFrequency::Daily => Self::Daily,
            SelfTestFrequency::Weekly => Self::Weekly,
            SelfTestFrequency::Monthly => Self::Monthly,
        }
    }
}

impl From<storage::SelfTestFrequency> for SelfTestFrequency {
    fn from(frequency: storage::SelfTestFrequency) -> Self {
        match frequency {
            storage::SelfTestFrequency::Daily => Self::Daily,
            storage::SelfTestFrequency::Weekly => Self::Weekly,
            storage::SelfTestFrequency::Monthly => Self::Monthly,
        }
    }
}

/// A plan for one kind of self-test.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SelfTestPlan {
    pub kind: SelfTestKind,
    pub frequency: SelfTestFrequency,
    /// The hour it starts from, 0 to 23, in the NAS's time zone; it may
    /// start up to four hours later, if the NAS was off.
    pub hour: u8,
    /// The disks by serial number; empty: every disk that can test itself.
    #[serde(default)]
    pub disks: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScheduledSelfTest {
    #[serde(flatten)]
    pub plan: SelfTestPlan,
    /// When it last started its tests, in Unix seconds.
    pub last_run_at: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SelfTestPlans {
    /// At most one per kind, the short test first.
    pub plans: Vec<ScheduledSelfTest>,
    /// How far the NAS's clock is ahead of UTC now, in seconds: the plans'
    /// hours are in its time.
    pub utc_offset_seconds: i32,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetSelfTestPlans {
    pub plans: Vec<SelfTestPlan>,
}

fn plans_dto(plans: zendiloos_storage::application::self_tests::SelfTestPlans) -> SelfTestPlans {
    SelfTestPlans {
        plans: plans
            .plans
            .into_iter()
            .map(|scheduled| ScheduledSelfTest {
                plan: SelfTestPlan {
                    kind: scheduled.plan.kind.into(),
                    frequency: scheduled.plan.frequency.into(),
                    hour: scheduled.plan.hour,
                    disks: scheduled.plan.disks,
                },
                last_run_at: scheduled.last_run.map(|at| at.unix_seconds()),
            })
            .collect(),
        utc_offset_seconds: plans.utc_offset,
    }
}

/// When the disks test themselves. Needs `storage.view`.
#[utoipa::path(
    get,
    path = "/storage/self-test-plans",
    tag = "storage",
    security(("session" = [])),
    responses((status = OK, body = SelfTestPlans))
)]
async fn self_test_plans(auth: Auth, State(state): State<ApiState>) -> Result<Json<SelfTestPlans>, ApiError> {
    auth.require(Permission::StorageView)?;
    Ok(Json(plans_dto(state.storage.self_test_schedule.plans().await?)))
}

/// Replaces the self-test plans; a kind without a plan is not tested on a
/// schedule. A long test runs weekly at most. Needs `storage.manage`.
#[utoipa::path(
    put,
    path = "/storage/self-test-plans",
    tag = "storage",
    security(("session" = [])),
    request_body = SetSelfTestPlans,
    responses(
        (status = OK, body = SelfTestPlans),
        (status = UNPROCESSABLE_ENTITY, body = Problem, description = "`invalid_input`"),
    )
)]
async fn set_self_test_plans(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    ApiJson(request): ApiJson<SetSelfTestPlans>,
) -> Result<Json<SelfTestPlans>, ApiError> {
    auth.require(Permission::StorageManage)?;
    let plans = request
        .plans
        .into_iter()
        .map(|plan| storage::SelfTestPlan {
            kind: plan.kind.into(),
            frequency: plan.frequency.into(),
            hour: plan.hour,
            disks: plan.disks,
        })
        .collect();
    let saved = state.storage.self_test_schedule.set_plans(plans, &auth.0.actor(), &client).await?;
    Ok(Json(plans_dto(saved)))
}

/// How the storage context's values read in the API, kind by kind.
#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn to(value: impl Serialize) -> Value {
        serde_json::to_value(value).unwrap()
    }

    #[test]
    fn every_finding_says_its_code_and_numbers() {
        use storage::Finding as F;
        let findings = [
            (F::OverallFailed, "overall_failed"),
            (F::AttributeFailing { id: 5, name: "Reallocated".into() }, "attribute_failing"),
            (F::AttributeFailedInPast { id: 5, name: "Reallocated".into() }, "attribute_failed_in_past"),
            (F::ReallocatedSectors(3), "reallocated_sectors"),
            (F::PendingSectors(3), "pending_sectors"),
            (F::UncorrectableSectors(3), "uncorrectable_sectors"),
            (F::ErrorLogEntries(3), "error_log_entries"),
            (F::SelfTestFailed, "self_test_failed"),
            (F::NvmeCriticalWarning(1), "nvme_critical_warning"),
            (F::NvmeSpareLow { available: 5, threshold: 10 }, "nvme_spare_low"),
            (F::NvmeWornOut(100), "nvme_worn_out"),
            (F::NvmeMediaErrors(2), "nvme_media_errors"),
        ];
        for (finding, code) in findings {
            let shown = to(Finding::from(finding));
            assert_eq!(shown["code"], code);
            assert!(["good", "warning", "failing"].contains(&shown["severity"].as_str().unwrap()), "{shown}");
        }
        let spare = to(Finding::from(F::NvmeSpareLow { available: 5, threshold: 10 }));
        assert_eq!((spare["value"].clone(), spare["threshold"].clone()), (json!(5), json!(10)));
        let attribute = to(Finding::from(F::AttributeFailing { id: 5, name: "Reallocated".into() }));
        assert_eq!(
            (attribute["attribute_id"].clone(), attribute["attribute_name"].clone()),
            (json!(5), json!("Reallocated"))
        );
    }

    #[test]
    fn states_concerns_and_warnings_read_as_words() {
        use storage::VdevState as S;
        let states = [
            (S::Online, "online"),
            (S::Degraded, "degraded"),
            (S::Faulted, "faulted"),
            (S::Offline, "offline"),
            (S::Removed, "removed"),
            (S::Unavailable, "unavailable"),
            (S::Suspended, "suspended"),
            (S::Unknown, "unknown"),
        ];
        for (state, word) in states {
            assert_eq!(to(VdevState::from(state)), json!(word));
            assert_eq!(state_name(state), word);
        }
        use storage::Concern as C;
        let concerns = [
            (
                C::PoolUnavailable { pool: "tank".into(), state: S::Faulted },
                "pool_unavailable",
                "state",
                "faulted",
            ),
            (
                C::PoolDegraded { pool: "tank".into(), state: S::Degraded },
                "pool_degraded",
                "state",
                "degraded",
            ),
            (C::PoolDataErrors { pool: "tank".into(), files: 2 }, "pool_data_errors", "files", "2"),
            (
                C::DeviceErrors { pool: "tank".into(), device: "sda".into(), disk: None, errors: 7 },
                "device_errors",
                "errors",
                "7",
            ),
            (C::VolumeFilling { pool: "tank".into(), percent: 91 }, "volume_filling", "percent", "91"),
            (
                C::DiskFailing { disk: "sda".into(), model: Some("WD".into()), slot: None },
                "disk_failing",
                "model",
                "WD",
            ),
            (
                C::DiskWorn {
                    disk: "nvme0n1".into(),
                    model: None,
                    slot: Some(storage::SlotName::new("M.2 1", "Underneath")),
                },
                "disk_worn",
                "slot",
                "M.2 1",
            ),
            (C::NoRedundancy { pool: "tank".into() }, "no_redundancy", "pool", "tank"),
            (C::ScrubOverdue { pool: "tank".into(), days: 40 }, "scrub_overdue", "days", "40"),
        ];
        for (concern, code, key, value) in concerns {
            let shown = to(Concern::from(concern));
            assert_eq!(
                (shown["code"].as_str().unwrap(), shown["params"][key].as_str().unwrap()),
                (code, value)
            );
            assert!(
                ["notice", "warning", "critical"].contains(&shown["severity"].as_str().unwrap()),
                "{shown}"
            );
        }
        // The disk behind a device, as the pages name it; the device as ZFS does.
        let errors = to(Concern::from(C::DeviceErrors {
            pool: "test".into(),
            device: "wwn-0x5002538d4130f2e7-part1".into(),
            disk: Some(storage::DiskLabel {
                name: "sda".into(),
                slot: Some(storage::SlotName::new("Bay 1", "Front bays")),
                model: Some("SAMSUNG MZ7LN256HCHP".into()),
                serial: Some("S1ZENX0H802190".into()),
            }),
            errors: 3,
        }));
        assert_eq!(
            errors["params"],
            json!({
                "pool": "test", "device": "wwn-0x5002538d4130f2e7-part1", "errors": "3", "disk": "sda",
                "model": "SAMSUNG MZ7LN256HCHP", "serial": "S1ZENX0H802190", "slot": "Bay 1",
                "group": "Front bays",
            })
        );
        let shown = to(warnings(vec![
            storage::PlanWarning::MixedSizes { unused_bytes: 10 },
            storage::PlanWarning::NoRedundancy,
            storage::PlanWarning::ErasesData,
        ]));
        assert_eq!(shown[0], json!({ "code": "mixed_sizes", "unused_bytes": 10 }));
        assert_eq!(
            (shown[1]["code"].clone(), shown[2]["code"].clone()),
            (json!("no_redundancy"), json!("erases_data"))
        );
        for (severity, word) in [
            (storage::Severity::Notice, "notice"),
            (storage::Severity::Warning, "warning"),
            (storage::Severity::Critical, "critical"),
        ] {
            assert_eq!(to(Severity::from(severity)), json!(word));
        }
        for frequency in [SelfTestFrequency::Daily, SelfTestFrequency::Weekly, SelfTestFrequency::Monthly] {
            let word = to(frequency);
            let domain: storage::SelfTestFrequency = frequency.into();
            assert_eq!(to(SelfTestFrequency::from(domain)), word, "both ways");
        }
    }

    #[test]
    fn raid_arrays_say_how_they_are_and_what_runs() {
        let member = |device: &str, state| storage::ArrayMember { device: device.into(), index: 0, state };
        let array = |active, working, sync: Option<storage::SyncOperation>| storage::Array {
            name: "md0".into(),
            level: Some("raid1".into()),
            active,
            read_only: false,
            size_bytes: Some(1 << 30),
            slots: Some(storage::Slots { total: 2, working }),
            members: vec![
                member("sda1", storage::MemberState::Active),
                member("sdb1", storage::MemberState::Spare),
                member("sdc1", storage::MemberState::Faulty),
                member("sdd1", storage::MemberState::Replacement),
                member("sde1", storage::MemberState::Journal),
            ],
            sync: sync.map(|operation| storage::SyncProgress {
                operation,
                percent: Some(50.0),
                remaining_seconds: Some(60),
                speed_bytes_per_second: Some(1000),
            }),
        };
        let shown = to(RaidArray::from(array(true, 2, None)));
        assert_eq!(shown["health"], "healthy");
        let states: Vec<&str> =
            shown["members"].as_array().unwrap().iter().map(|m| m["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["active", "spare", "faulty", "replacement", "journal"]);
        assert_eq!(to(RaidArray::from(array(true, 1, None)))["health"], "degraded");
        assert_eq!(to(RaidArray::from(array(false, 2, None)))["health"], "inactive");
        for (operation, word) in [
            (storage::SyncOperation::Resync, "resync"),
            (storage::SyncOperation::Recovery, "recovery"),
            (storage::SyncOperation::Check, "check"),
            (storage::SyncOperation::Repair, "repair"),
            (storage::SyncOperation::Reshape, "reshape"),
        ] {
            let shown = to(RaidArray::from(array(true, 1, Some(operation))));
            assert_eq!(shown["sync"]["operation"], word);
        }
        assert_eq!(
            to(RaidArray::from(array(true, 1, Some(storage::SyncOperation::Recovery))))["health"],
            "rebuilding"
        );
    }

    #[test]
    fn an_emmc_device_shows_its_wear_and_what_it_means() {
        let wear = storage::EmmcWear {
            life_used_a: Some(9),
            life_used_b: Some(2),
            pre_eol: Some(storage::PreEol::Urgent),
        };
        let data = storage::SmartData {
            protocol: storage::SmartProtocol::Emmc,
            model: Some("DV4032".into()),
            serial: None,
            firmware: None,
            passed: None,
            temperature_celsius: None,
            power_on_hours: None,
            power_cycles: None,
            attributes: vec![],
            nvme: None,
            emmc: Some(wear),
            error_log_count: None,
            last_self_test: None,
            running_self_test: None,
            self_test_minutes: None,
            self_tests_supported: false,
        };
        let shown = to(SmartReport::from(storage::SmartReport::Available(Box::new(data))));
        assert_eq!((shown["protocol"].clone(), shown["health"].clone()), (json!("emmc"), json!("failing")));
        assert_eq!(shown["emmc"], json!({ "life_used_a": 9, "life_used_b": 2, "reserve": "urgent" }));
        let findings: Vec<(Value, Value)> = shown["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|finding| (finding["code"].clone(), finding["value"].clone()))
            .collect();
        assert_eq!(findings, [(json!("emmc_worn_out"), json!(80)), (json!("emmc_reserve_low"), json!(90))]);
    }

    #[test]
    fn disks_without_smart_data_say_why() {
        let standby = to(SmartReport::from(storage::SmartReport::Standby));
        assert_eq!(standby["status"], "standby");
        let unsupported =
            to(SmartReport::from(storage::SmartReport::Unsupported { reason: "USB bridge".into() }));
        assert_eq!(
            (unsupported["status"].clone(), unsupported["reason"].clone()),
            (json!("unsupported"), json!("USB bridge"))
        );
    }
}
