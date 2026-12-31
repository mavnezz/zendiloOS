use zendiloos_apps::application::{Catalogs, Docker, Installs, Templates};
use zendiloos_backup::application::Backups;
use zendiloos_certificates::application::Certificates;
use zendiloos_containers::application::Containers;
use zendiloos_firewall::application::Firewall;
use zendiloos_identity::application::IdentityUseCases;
use zendiloos_jobs::Jobs;
use zendiloos_network::application::NetworkUseCases;
use zendiloos_notify::Notifier;
use zendiloos_notify::channels::Channels;
use zendiloos_recovery::application::Recovery;
use zendiloos_sandboxes::application::Sandboxes;
use zendiloos_sharing::application::{FilesUseCases, SharingUseCases};
use zendiloos_storage::application::StorageUseCases;
use zendiloos_system::application::SystemUseCases;
use zendiloos_tailscale::application::Tailscale;
use zendiloos_updates::application::Updates;
use zendiloos_ups::application::Ups;
use zendiloos_vms::application::Vms;

/// The use cases the handlers call, and how the API is exposed. Cheap to
/// clone.
#[derive(Clone)]
pub struct ApiState {
    pub(crate) system: SystemUseCases,
    pub(crate) identity: IdentityUseCases,
    pub(crate) storage: StorageUseCases,
    pub(crate) sharing: SharingUseCases,
    pub(crate) files: FilesUseCases,
    pub(crate) network: NetworkUseCases,
    pub(crate) jobs: Jobs,
    pub(crate) notifier: Notifier,
    pub(crate) channels: Channels,
    pub(crate) apps: Catalogs,
    pub(crate) docker: Docker,
    pub(crate) installs: Installs,
    pub(crate) templates: Templates,
    pub(crate) containers: Containers,
    pub(crate) updates: Updates,
    pub(crate) certificates: Certificates,
    pub(crate) firewall: Firewall,
    pub(crate) vms: Vms,
    pub(crate) sandboxes: Sandboxes,
    pub(crate) backup: Backups,
    pub(crate) recovery: Recovery,
    pub(crate) ups: Ups,
    pub(crate) tailscale: Tailscale,
    /// Session cookies get `Secure` and the `__Host-` prefix. Only turn
    /// this off where the interface is reached over plain HTTP.
    pub(crate) secure_cookies: bool,
    /// zendiloosd runs in the recovery mode (docs/architecture.md, 4.15):
    /// with an empty database of its own, its setup offers only a restore.
    pub(crate) recovery_mode: bool,
}

/// The use cases of all contexts.
pub struct UseCases {
    pub system: SystemUseCases,
    pub identity: IdentityUseCases,
    pub storage: StorageUseCases,
    pub sharing: SharingUseCases,
    pub files: FilesUseCases,
    pub network: NetworkUseCases,
    pub jobs: Jobs,
    pub notifier: Notifier,
    pub channels: Channels,
    pub apps: Catalogs,
    pub docker: Docker,
    pub installs: Installs,
    pub templates: Templates,
    pub containers: Containers,
    pub updates: Updates,
    pub certificates: Certificates,
    pub firewall: Firewall,
    pub vms: Vms,
    pub sandboxes: Sandboxes,
    pub backup: Backups,
    pub recovery: Recovery,
    pub ups: Ups,
    pub tailscale: Tailscale,
}

impl ApiState {
    pub fn new(use_cases: UseCases, secure_cookies: bool) -> Self {
        let UseCases {
            system,
            identity,
            storage,
            sharing,
            files,
            network,
            jobs,
            notifier,
            channels,
            apps,
            docker,
            installs,
            templates,
            containers,
            updates,
            certificates,
            firewall,
            vms,
            sandboxes,
            backup,
            recovery,
            ups,
            tailscale,
        } = use_cases;
        Self {
            system,
            identity,
            storage,
            sharing,
            files,
            network,
            jobs,
            notifier,
            channels,
            apps,
            docker,
            installs,
            templates,
            containers,
            updates,
            certificates,
            firewall,
            vms,
            sandboxes,
            backup,
            recovery,
            ups,
            tailscale,
            secure_cookies,
            recovery_mode: false,
        }
    }

    /// In the recovery mode: the setup offers only the restore of a
    /// configuration backup; no administrator is made.
    pub fn in_recovery_mode(mut self) -> Self {
        self.recovery_mode = true;
        self
    }
}
