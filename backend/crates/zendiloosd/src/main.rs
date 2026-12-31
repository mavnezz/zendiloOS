mod config;
mod logging;
mod systemd;

use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinHandle;
use zendiloos_agent_proto::{
    AgentTransport, ConsoleSetupCode, DOCKER_PATIENCE, Request, Response, UnixTransport, VM_BACKUP_PATIENCE,
};
use zendiloos_api::{ApiState, UseCases};
use zendiloos_apps::application::{Catalogs, Docker, InstallPorts, Installs, TemplatePorts, Templates};
use zendiloos_backup::application::{BackupPorts, Backups};
use zendiloos_certificates::application::{Certificates, CertificatesError, CertificatesPorts, InStep};
use zendiloos_containers::application::{Containers, ContainersPorts};
use zendiloos_firewall::application::{Firewall, FirewallPorts};
use zendiloos_identity::application::commands::{FollowSmb, PendingSetup, PurgeExpiredSessions};
use zendiloos_identity::application::{IdentityConfig, IdentityPorts, IdentityUseCases};
use zendiloos_infra::SystemClock;
use zendiloos_infra::agent::{
    AgentAcme, AgentApps, AgentBackup, AgentCheckpoints, AgentDockerData, AgentDockerEngine, AgentFiles,
    AgentFirewall, AgentHostName, AgentNetwork, AgentPowerControl, AgentSandboxRuntime, AgentSandboxes,
    AgentSharing, AgentSmbSignIns, AgentSsh, AgentStorage, AgentSystemAccounts, AgentTailscale, AgentTime,
    AgentUpdates, AgentUps, AgentVms, AgentVolumeArchiver, AgentWebTls, ChannelsFollowHostName,
    RandomPlanTokens, RandomVmIds, agent_version,
};
use zendiloos_infra::apps::{
    CatalogPolicy, ContainersForApps, FilesForApps, HttpsCatalogs, RandomSecrets, SharingForApps, YamlFiller,
};
use zendiloos_infra::backup::{DrivesForBackup, SharesForBackupTasks};
use zendiloos_infra::containers::{HttpsRegistries, SharesForBackups, SharesForProjects};
use zendiloos_infra::enclosure::BuiltInCatalog;
use zendiloos_infra::firewall::ServicesForFirewall;
use zendiloos_infra::host::{HostSystemInfo, IpNetworkReader, JournalctlReader, MetricsHub, ProcListening};
use zendiloos_infra::identity::{
    Argon2PasswordHasher, BlocksNotified, FileSetupCodes, ProcLocalNetworks, RandomSessionTokens,
    SharingFollowsAccounts, SharingFollowsGroups, TotpCodes,
};
use zendiloos_infra::notify::NetworkChannels;
use zendiloos_infra::recovery::{
    AgentBackupFolders, ConfigurationRestorer, ConfigurationSnapshots, ProcessRestart,
};
use zendiloos_infra::removable::DriveUsersElsewhere;
use zendiloos_infra::sandboxes::{
    CONTROL_SOCKET as SANDBOX_RELAY_CONTROL, RandomSandboxIds, RelayClient, ServicesForSandboxes,
    SimulatedRelay, TerminalHub,
};
use zendiloos_infra::sharing::{DrivesForFiles, SharingFollowsVolumes};
use zendiloos_infra::sqlite::{
    Database, Occupants, SqliteAccountAddresses, SqliteAccounts, SqliteAppSources, SqliteAuditLog,
    SqliteBackupAccounts, SqliteBackupRuns, SqliteBackupSettings, SqliteBackupTasks, SqliteCertificates,
    SqliteChannels, SqliteConfigurationPlans, SqliteDiskInventory, SqliteEjectedDrives, SqliteEnclosure,
    SqliteFirewall, SqliteGroups, SqliteInstalledApps, SqliteJobs, SqliteNetworkSettings,
    SqliteNotifications, SqliteOperators, SqlitePoolErrorsTold, SqlitePreferences, SqliteProjects,
    SqliteSandboxBases, SqliteSandboxConnections, SqliteSandboxKeys, SqliteSandboxPlaces,
    SqliteSandboxSettings, SqliteSandboxes, SqliteSecurity, SqliteSelfTestPlans, SqliteSessions,
    SqliteShareProjects, SqliteShares, SqliteSystemUpdates, SqliteTailscaleKey, SqliteTwoFactor,
    SqliteUpdateSettings, SqliteUpsSettings, SqliteVmBackups, SqliteVmImages, SqliteVmLocations,
    SqliteVmSchedules, SqliteVms, SqliteVolumeBackups,
};
use zendiloos_infra::updates::{GitHubReleases, installed_notes};
use zendiloos_jobs::Jobs;
use zendiloos_kernel::{AllWork, AnyHold, AuditLog, Clock, RequestContext};
use zendiloos_network::application::{ConfigureNetwork, Looked, NetworkPorts, NetworkUseCases};
use zendiloos_notify::channels::{ChannelPorts, Channels};
use zendiloos_notify::{Level, NewNotification, Notifier};
use zendiloos_recovery::application::{Recovery, RecoveryPorts, Restoring};
use zendiloos_sandboxes::application::{NothingWithIt, RelayControl, Sandboxes, SandboxesPorts};
use zendiloos_sharing::application::{FilesUseCases, SharingPorts, SharingUseCases};
use zendiloos_sim::SimulatedAgent;
use zendiloos_storage::application::inventory::DiskInventory;
use zendiloos_storage::application::monitor::StorageMonitor;
use zendiloos_storage::application::removable::RemovableDrives;
use zendiloos_storage::application::self_tests::SelfTestSchedule;
use zendiloos_storage::application::{StoragePorts, StorageUseCases};
use zendiloos_system::application::{SystemPorts, SystemUseCases};
use zendiloos_tailscale::application::{Tailscale, TailscalePorts};
use zendiloos_updates::application::{Updates, UpdatesPorts};
use zendiloos_ups::application::{Ups, UpsPorts};
use zendiloos_vms::application::{Vms, VmsPorts};

use crate::config::{AgentConfig, AgentTransportKind, Config, Source};

#[derive(Parser)]
#[command(version, about = "The Zendiloos API server")]
struct Cli {
    /// Configuration file [default: /etc/zendiloos/zendiloosd.toml if it exists]
    #[arg(short, long, value_name = "FILE", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the API server (default)
    Serve,
    /// Print the OpenAPI document as JSON and exit
    Openapi,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Serve) {
        Command::Openapi => {
            println!("{}", zendiloos_api::openapi().to_pretty_json()?);
            Ok(())
        }
        Command::Serve => {
            let (config, source) = Config::load(cli.config.as_deref())?;
            logging::init(&config.log)?;
            match source {
                Source::File(path) => tracing::info!(path = %path.display(), "configuration loaded"),
                Source::Defaults => {
                    tracing::info!(path = config::DEFAULT_PATH, "no configuration file, using defaults")
                }
            }
            serve(config).await
        }
    }
}

async fn serve(config: Config) -> anyhow::Result<()> {
    // The recovery mode (docs/architecture.md, 4.15): an empty database of
    // its own, nothing done to the machine in the background (no mounts,
    // no Samba or NFS written, no firewall, certificates or network put in
    // force from that empty database); only the setup's restore, staged
    // for the machine's own database, after which the machine restarts.
    let recovery_mode = kernel_asks_for_recovery();
    let live_state = config.state_dir.clone();
    // In the recovery mode too: its restore is staged there as well.
    zendiloos_infra::recovery::forget_cut_off_restores(&live_state);
    let config = if recovery_mode { recovery_config(config)? } else { forget_recovery(config) };
    let background = !recovery_mode;
    let database = open_database(&config).await?;
    follow_up_restore(&config, &database).await?;
    let audit: Arc<dyn AuditLog> = Arc::new(SqliteAuditLog::new(database.clone()));
    let AgentTransports {
        system: agent,
        files: files_agent,
        walks: walk_agent,
        patient: patient_agent,
        moving: moving_agent,
        backups: backup_agent,
        vm_backups: vm_backup_agent,
    } = agent_transports(&config).await;
    let (metrics, sampler) = MetricsHub::spawn(Duration::from_secs(2), Arc::new(SystemClock));
    let journal = JournalctlReader::new(config.journal.journalctl.as_deref());
    match journal.path() {
        Some(path) => tracing::info!(path = %path.display(), "reading the journal with journalctl"),
        None => tracing::warn!("journalctl not found: the log viewer will not work"),
    }
    let jobs = Jobs::new(Arc::new(SqliteJobs::new(database.clone())), Arc::new(SystemClock));
    let interrupted = jobs.recover().await.context("cannot read the jobs")?;
    if interrupted > 0 {
        tracing::warn!(interrupted, "jobs of the previous run were interrupted");
    }
    // Each kind of notification is kept in zendiloOS or not as routed.
    let channel_store = SqliteChannels::new(database.clone());
    let notifier = Notifier::new(Arc::new(SqliteNotifications::new(database.clone())), Arc::new(SystemClock))
        .routed(Arc::new(channel_store.clone()));
    // A restore of the configuration, from the moment it is decided until
    // zendiloosd stops to start again with it (docs/architecture.md, 4.15).
    let restoring = Restoring::default();
    let updates = Updates::new(
        UpdatesPorts {
            releases: Arc::new(GitHubReleases::new(
                &config.updates.api,
                &config.updates.repository,
                config.update_dir(),
            )),
            host: Arc::new(AgentUpdates::new(agent.clone())),
            store: Arc::new(SqliteSystemUpdates::new(database.clone())),
            notifier: notifier.clone(),
            work: Arc::new(AllWork(vec![Arc::new(jobs.clone()), Arc::new(restoring.clone())])),
            audit: audit.clone(),
            clock: Arc::new(SystemClock),
        },
        zendiloos_kernel::VERSION,
    )
    .with_current_notes(installed_notes(&config.updates.notes));
    // An update starts only while no job runs, and no job starts while it
    // is started or installs (docs/architecture.md, 4.10), nor while a
    // configuration is restored.
    jobs.hold_while(Arc::new(AnyHold(vec![Arc::new(updates.clone()), Arc::new(restoring.clone())])));
    // Notifications also go out by email and to webhooks, named after the host.
    // The one /etc/hostname holds, which follows a rename (as Channels do).
    let host_name = zendiloos_infra::host::host_name().unwrap_or_else(|| "zendiloOS".to_owned());
    let channels = Channels::new(
        ChannelPorts {
            repository: Arc::new(channel_store.clone()),
            routes: Arc::new(channel_store.clone()),
            queue: Arc::new(channel_store),
            addresses: Arc::new(SqliteAccountAddresses::new(database.clone())),
            sender: Arc::new(NetworkChannels::new()),
            audit: audit.clone(),
            clock: Arc::new(SystemClock),
        },
        host_name,
    );
    let system = SystemUseCases::new(SystemPorts {
        info: Arc::new(HostSystemInfo),
        metrics: Arc::new(metrics),
        power: Arc::new(AgentPowerControl::new(agent.clone())),
        // A reboot waits for jobs, an update being installed and a restore.
        work: Arc::new(AllWork(vec![
            Arc::new(jobs.clone()),
            Arc::new(updates.clone()),
            Arc::new(restoring.clone()),
        ])),
        time: Arc::new(AgentTime::new(agent.clone())),
        host_name: Arc::new(AgentHostName::new(agent.clone())),
        host_name_observer: Arc::new(ChannelsFollowHostName(channels.clone())),
        ssh: Arc::new(AgentSsh::new(agent.clone())),
        listening: Arc::new(ProcListening::default()),
        tls: Arc::new(AgentWebTls::new(agent.clone())),
        journal: Arc::new(journal),
        audit: audit.clone(),
        audit_reader: Arc::new(SqliteAuditLog::new(database.clone())),
        clock: Arc::new(SystemClock),
    });
    let channel_delivery = channels.clone().spawn(&notifier);
    let apps = Catalogs::new(
        Arc::new(SqliteAppSources::new(database.clone())),
        Arc::new(HttpsCatalogs::new()),
        audit.clone(),
        Arc::new(SystemClock),
        zendiloos_agent_proto::ARCHITECTURE,
    );
    let catalog_refresh = if background { spawn_catalog_refresh(apps.clone()) } else { left_out() };
    let agent_for_sharing = agent.clone();
    let console_agent = agent.clone();
    let network_agent = agent.clone();
    // A pool's import may take hours, as moving Docker's data does.
    let agent_storage = Arc::new(AgentStorage::new(agent.clone()).importing(moving_agent.clone()));
    let agent_storage_for_sharing = agent_storage.clone();
    let docker = Docker::new(agent_storage.clone(), audit.clone(), Arc::new(SystemClock), jobs.clone());
    // Samba and NFS follow a volume whose mounts came back, and the VMs on
    // it are defined again where libvirt lacks them; Sharing and Vms are
    // made below.
    let volumes_followed = SharingFollowsVolumes::new();
    // A drive a backup or restore works on is not ejected; the backup
    // plugin and the VMs are made below.
    let drive_users = DriveUsersElsewhere::new();
    let vms_followed = zendiloos_infra::vms::VmsFollowVolumes::new();
    let sandboxes_followed = zendiloos_infra::sandboxes::SandboxesFollowVolumes::new();
    let storage = StorageUseCases::new(StoragePorts {
        devices: agent_storage.clone(),
        smart: agent_storage.clone(),
        arrays: agent_storage.clone(),
        zfs: agent_storage.clone(),
        occupants: Arc::new(Occupants::new(database.clone(), agent_storage.clone())),
        known: Arc::new(Occupants::new(database.clone(), agent_storage.clone())),
        volumes: Arc::new(zendiloos_storage::application::ports::VolumeObservers(vec![
            Arc::new(volumes_followed.clone()),
            Arc::new(vms_followed.clone()),
            Arc::new(sandboxes_followed.clone()),
        ])),
        removable: agent_storage.clone(),
        machine: agent_storage.clone(),
        locator: agent_storage.clone(),
        catalog: Arc::new(BuiltInCatalog::load()?),
        enclosure: Arc::new(SqliteEnclosure::new(database.clone())),
        inventory: Arc::new(SqliteDiskInventory::new(database.clone())),
        ejected: Arc::new(SqliteEjectedDrives::new(database.clone())),
        errors_told: Arc::new(SqlitePoolErrorsTold::new(database.clone())),
        drive_users: Arc::new(drive_users.clone()),
        admin: agent_storage,
        jobs: jobs.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
        tokens: Arc::new(RandomPlanTokens),
        notifier: notifier.clone(),
        self_test_plans: Arc::new(SqliteSelfTestPlans::new(database.clone())),
    });
    let monitor = if background {
        spawn_storage_monitor(
            Arc::clone(&storage.monitor),
            Arc::clone(&storage.removable),
            storage.inventory.clone(),
        )
    } else {
        left_out()
    };
    let sharing_store = Arc::new(SqliteShares::new(database.clone()));
    let sharing_ports = SharingPorts {
        shares: sharing_store.clone(),
        directory: sharing_store,
        volumes: agent_storage_for_sharing,
        projects: Arc::new(SqliteShareProjects::new(database.clone())),
        sandboxes: Arc::new(SqliteSandboxes::new(database.clone())),
        host: Arc::new(AgentSharing::new(agent_for_sharing, files_agent.clone()).with_walks(walk_agent)),
        files: Arc::new(AgentFiles::new(files_agent.clone())),
        removable: Arc::new(DrivesForFiles::new(Arc::clone(&storage.removable))),
        jobs: jobs.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
        notifier: notifier.clone(),
    };
    let sharing = SharingUseCases::new(sharing_ports.clone());
    volumes_followed.follow(sharing.clone());
    // The datasets of shares not noted yet (made before they were, or a
    // restore), from the configuration's pools only, then shares whose
    // data could not go before (busy, or zendiloosd stopped).
    let unfinished = sharing.clone();
    spawn_if(background, async move {
        match unfinished.note_datasets(&RequestContext::default()).await {
            Ok(0) => {}
            Ok(noted) => tracing::info!(noted, "the datasets of shares noted"),
            Err(error) => tracing::info!(%error, "the datasets of shares are noted at a later start"),
        }
        match unfinished.finish_deletions(&RequestContext::default()).await {
            Ok(0) => {}
            Ok(left) => tracing::warn!(
                left,
                "deleted shares wait, their data still there or their pool not imported or not the \
                 configuration's; tried again at the next start"
            ),
            Err(error) => tracing::error!(%error, "cannot finish deleting shares"),
        }
    });
    // After sharing: Samba's sections follow accounts and groups.
    let identity =
        identity(&config, &database, audit.clone(), agent.clone(), sharing.clone(), notifier.clone())?;
    let setup = announce_setup(&config, &identity).await?;
    let purge = spawn_session_purge(identity.purge_expired_sessions.clone());
    let smb_sign_ins = if background { spawn_smb_sign_ins(identity.follow_smb.clone()) } else { left_out() };
    let sharing_retry = if background { spawn_sharing_retry(sharing.clone()) } else { left_out() };
    let files = FilesUseCases::new(sharing_ports);
    // Uploads that began before now were cut off when zendiloosd stopped:
    // their hidden files go.
    let leftover = (files.clone(), zendiloos_kernel::Clock::now(&SystemClock));
    spawn_if(background, async move {
        match leftover.0.discard_leftover_uploads(leftover.1, &RequestContext::default()).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "files: removed what interrupted uploads left"),
            Err(error) => tracing::warn!(%error, "files: cannot remove what interrupted uploads left"),
        }
    });
    let installed_apps = Arc::new(SqliteInstalledApps::new(database.clone()));
    let agent_apps = Arc::new(AgentApps::new(patient_agent.clone()));
    let installs = Installs::new(InstallPorts {
        installed: installed_apps.clone(),
        host: agent_apps.clone(),
        shares: Arc::new(SharingForApps::new(sharing.clone())),
        jobs: jobs.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    match installs.recover().await {
        Ok(0) => {}
        Ok(failed) => {
            tracing::warn!(failed, "apps being installed or removed when zendiloosd stopped are failed")
        }
        Err(error) => tracing::warn!(error = %error_chain(&error), "cannot look at the installed apps"),
    }
    // The servers offer what the database says, whatever happened since.
    if background && let Err(error) = sharing.apply(&RequestContext::default()).await {
        tracing::warn!(error = %error_chain(&error), "cannot apply the sharing configuration");
    }
    // The mounts of every pool the configuration names, made where they
    // are missing (a restore on a machine installed afresh); pools not
    // imported are told, to be imported on the Storage page.
    let volumes_reconciled =
        if background { spawn_volume_reconcile(storage.imports.clone()) } else { left_out() };

    let ip = IpNetworkReader::new(config.network.ip.as_deref());
    match ip.path() {
        Some(path) => tracing::info!(path = %path.display(), "reading the network with ip"),
        None => tracing::warn!("ip not found: the network will not be shown"),
    }
    let network = NetworkUseCases::new(NetworkPorts {
        source: Arc::new(ip),
        configurator: Arc::new(AgentNetwork::new(network_agent)),
        // A bridge, internal network or card a VM is on stays: the VMs'
        // records say which.
        users: Arc::new(zendiloos_infra::vms::VmsOnBridges::new(Arc::new(SqliteVms::new(database.clone())))),
        store: Arc::new(SqliteNetworkSettings::new(database.clone())),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    if background {
        spawn_network_look(network.configure.clone());
    }

    let containers = Containers::new(ContainersPorts {
        engine: Arc::new(AgentDockerEngine::new(patient_agent)),
        projects: Arc::new(SqliteProjects::new(database.clone())),
        storage: Arc::new(SharesForProjects::new(files.clone())),
        registries: Arc::new(HttpsRegistries::default()),
        updates: Arc::new(SqliteUpdateSettings::new(database.clone())),
        data: Arc::new(AgentDockerData::new(AgentStorage::new(agent.clone()), moving_agent.clone())),
        // Backups and restores of volumes may take hours, as moving does.
        archiver: Arc::new(AgentVolumeArchiver::new(moving_agent)),
        backups: Arc::new(SqliteVolumeBackups::new(database.clone())),
        backup_shares: Arc::new(SharesForBackups::new(sharing.clone())),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    // Backups cut off when zendiloosd stopped: failed, and what backups and
    // restores had stopped runs again once the agent said their work ended
    // (should Docker not be up yet, the minute's look tries again).
    let cut_off = containers.clone();
    spawn_if(background, async move {
        let interrupted = cut_off.recover_backups().await;
        if interrupted > 0 {
            tracing::warn!(interrupted, "backups of volumes were cut off when zendiloosd stopped");
        }
    });
    let templates = Templates::new(TemplatePorts {
        catalogs: apps.clone(),
        installed: installed_apps,
        shares: Arc::new(FilesForApps::new(files.clone())),
        listening: Arc::new(ProcListening::default()),
        secrets: Arc::new(RandomSecrets),
        host: agent_apps,
        filler: Arc::new(YamlFiller),
        policy: Arc::new(CatalogPolicy::new(containers.clone())),
        projects: Arc::new(ContainersForApps::new(containers.clone())),
    });
    let container_sampler = if background { spawn_container_sampler(containers.clone()) } else { left_out() };
    let image_updates = if background { spawn_image_updates(containers.clone()) } else { left_out() };
    let update_checks = if background { spawn_update_checks(updates.clone()) } else { left_out() };

    let certificates = Certificates::new(CertificatesPorts {
        repository: Arc::new(SqliteCertificates::new(database.clone())),
        host: Arc::new(AgentAcme::new(agent.clone())),
        listening: Arc::new(ProcListening::default()),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    let certificate_renewal =
        if background { spawn_certificate_renewal(certificates.clone()) } else { left_out() };

    // A UPS: NUT watches it and shuts the machine down; zendiloOS keeps
    // the settings and tells what the UPS's state does.
    let ups = Ups::new(UpsPorts {
        store: Arc::new(SqliteUpsSettings::new(database.clone())),
        host: Arc::new(AgentUps::new(agent.clone())),
        link: Arc::new(zendiloos_infra::ups::NutLink),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    // Tailscale: tailscaled does the work; zendiloOS signs the NAS in and
    // out and tells when its key expires.
    let tailscale = Tailscale::new(TailscalePorts {
        store: Arc::new(SqliteTailscaleKey::new(database.clone())),
        host: Arc::new(AgentTailscale::new(agent.clone())),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    let tailscale_watch = if background { spawn_tailscale_watch(tailscale.clone()) } else { left_out() };
    let firewall = Firewall::new(FirewallPorts {
        repository: Arc::new(SqliteFirewall::new(database.clone())),
        facts: Arc::new(ServicesForFirewall::new(
            certificates.clone(),
            system.clone(),
            sharing.clone(),
            containers.clone(),
            network.clone(),
            ups.clone(),
        )),
        host: Arc::new(AgentFirewall::new(agent.clone())),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    let firewall_upkeep =
        if background { spawn_firewall_upkeep(firewall.clone(), jobs.clone()) } else { left_out() };

    // Virtual machines: the agent's patience for the long requests (an
    // ISO copied, a VM's disks destroyed) is the system transport's own;
    // backups and restores, which may take many hours, have their own.
    let vms = Vms::new(VmsPorts {
        repository: Arc::new(SqliteVms::new(database.clone())),
        images: Arc::new(SqliteVmImages::new(database.clone())),
        locations: Arc::new(SqliteVmLocations::new(database.clone())),
        schedules: Arc::new(SqliteVmSchedules::new(database.clone())),
        backups: Arc::new(SqliteVmBackups::new(database.clone())),
        shares: Arc::new(zendiloos_infra::vms::SharesForVmBackups::new(sharing.clone())),
        // The bridges, internal networks and cards VMs may go on, as
        // zendiloosd reads the host's network and zendiloOS's files.
        host: Arc::new(AgentVms::new(agent.clone(), network.clone()).with_backups(vm_backup_agent)),
        isos: Arc::new(zendiloos_infra::vms::SharesForVms::new(files.clone())),
        ids: Arc::new(RandomVmIds),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    // Sandboxes: a base image's build is a long request of the system
    // transport's (two hours at most), its lines going to the job.
    // The sandboxes themselves: the relay told which run (a simulated one
    // beside the simulated agent), their terminals' channels handed over
    // by the agent and kept here, one per running sandbox.
    let sandbox_records = Arc::new(SqliteSandboxes::new(database.clone()));
    let sandbox_places = Arc::new(SqliteSandboxPlaces::new(database.clone()));
    let sandbox_keys = Arc::new(SqliteSandboxKeys::new(database.clone()));
    // The relay's connection log kept as it comes (the simulated relay
    // says none).
    let (relay, relay_log): (Arc<dyn RelayControl>, _) = match config.agent.transport {
        AgentTransportKind::Unix => {
            let client = RelayClient::start(SANDBOX_RELAY_CONTROL);
            let log = client.subscribe();
            (Arc::new(client), Some(log))
        }
        AgentTransportKind::Simulated => (Arc::new(SimulatedRelay::default()), None),
    };
    let sandboxes = Sandboxes::new(SandboxesPorts {
        bases: Arc::new(SqliteSandboxBases::new(database.clone())),
        settings: Arc::new(SqliteSandboxSettings::new(database.clone())),
        users: sandbox_records.clone(),
        host: Arc::new(AgentSandboxes::new(agent.clone())),
        lost: Arc::new(zendiloos_infra::sandboxes::LostStoragePools::new(storage.imports.clone())),
        sandboxes: sandbox_records,
        runtime: Arc::new(AgentSandboxRuntime::new(
            agent.clone(),
            sandbox_places.clone(),
            sandbox_keys.clone(),
        )),
        relay,
        services: Arc::new(ServicesForSandboxes::new(certificates.clone(), system.clone())),
        terminals: Arc::new(TerminalHub::new(agent.clone())),
        shares: sandbox_places.clone(),
        accounts: sandbox_places,
        ids: Arc::new(RandomSandboxIds),
        removed: Arc::new(NothingWithIt),
        keys: sandbox_keys,
        connections: Arc::new(SqliteSandboxConnections::new(database.clone())),
        checkpoints: Arc::new(AgentCheckpoints::new(agent.clone())),
        jobs: jobs.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    sandboxes_followed.follow(sandboxes.clone());
    // The relay told the running set every half minute, sandboxes that
    // stopped by themselves tidied up after.
    let following = sandboxes.clone();
    spawn_if(background, async move { following.follow().await });
    if let Some(relay_log) = relay_log {
        let keeping = sandboxes.clone();
        spawn_if(
            background,
            zendiloos_infra::sandboxes::log::follow(relay_log, move |batch| {
                let keeping = keeping.clone();
                async move {
                    if let Err(error) = keeping.record_connections(&batch).await {
                        tracing::warn!(%error, entries = batch.len(), "sandboxes: the connection log is not kept");
                    }
                }
            }),
        );
    }
    drive_users.follow_vms(vms.clone());
    vms_followed.follow(vms.clone());
    // VMs libvirt has no domain for (a restore onto a system disk installed
    // afresh) are defined again once the volumes' mounts were looked at.
    let vm_domains = if background { spawn_vm_domains(volumes_reconciled, vms.clone()) } else { left_out() };
    // Then the sandboxes' (a configuration restored onto a NAS installed
    // afresh), and a base image the storage lacks built again.
    let restored = sandboxes.clone();
    spawn_if(background, async move {
        let _ = vm_domains.await;
        restored.define_missing_at_start().await;
    });
    // Images being copied or uploaded when zendiloosd stopped were cut off,
    // and so were VMs being made or restored as new ones: what of them is
    // on the host goes, with their records.
    let unfinished = vms.clone();
    spawn_if(background, async move {
        match unfinished.discard_unfinished_images(&RequestContext::default()).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "vms: removed images whose copy or upload was cut off"),
            Err(error) => {
                tracing::warn!(%error, "vms: cannot remove images whose copy or upload was cut off")
            }
        }
        match unfinished.discard_unfinished_vms(&RequestContext::default()).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "vms: removed virtual machines whose making was cut off"),
            Err(error) => {
                tracing::warn!(%error, "vms: cannot remove virtual machines whose making was cut off")
            }
        }
    });

    // Backup tasks: runs and restores may take a day, as their transport
    // waits.
    let backup = Backups::new(BackupPorts {
        tasks: Arc::new(SqliteBackupTasks::new(database.clone())),
        runs: Arc::new(SqliteBackupRuns::new(database.clone())),
        settings: Arc::new(SqliteBackupSettings::new(database.clone())),
        host: Arc::new(AgentBackup::new(backup_agent)),
        shares: Arc::new(SharesForBackupTasks::new(sharing.clone())),
        drives: Arc::new(DrivesForBackup::new(Arc::clone(&storage.removable))),
        accounts: Arc::new(SqliteBackupAccounts::new(database.clone())),
        sign_in: Arc::new(zendiloos_infra::backup_sign_in::OAuthSignIn::new(Arc::new(SystemClock))),
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    match backup.recover().await {
        0 => {}
        interrupted => tracing::warn!(interrupted, "backup: runs were cut off when zendiloosd stopped"),
    }
    drive_users.follow_backups(backup.clone());
    let backup_schedule = if background { spawn_backup_schedule(backup.clone()) } else { left_out() };

    // The machine follows the UPS's settings kept, as after a restored
    // configuration; where they are in force the agent changes nothing.
    let kept = ups.clone();
    spawn_if(background, async move {
        if let Err(error) = kept.apply_kept(&RequestContext::default()).await {
            tracing::warn!(error = %error_chain(&error), "ups: cannot put the settings in force");
        }
    });
    let ups_watch = if background { spawn_ups_watch(ups.clone()) } else { left_out() };
    let restart = ProcessRestart::new();
    let recovery = Recovery::new(RecoveryPorts {
        snapshots: Arc::new(ConfigurationSnapshots::new(
            database.clone(),
            agent.clone(),
            config.state_dir.clone(),
            zendiloos_kernel::VERSION,
            Arc::new(SystemClock),
        )),
        // Staged for the machine's own database, also in the recovery mode.
        restorer: Arc::new(ConfigurationRestorer::new(agent.clone(), live_state.clone())),
        plans: Arc::new(SqliteConfigurationPlans::new(database.clone())),
        folders: Arc::new(AgentBackupFolders::new(
            Arc::new(AgentFiles::new(files_agent.clone())),
            database.clone(),
        )),
        operators: Arc::new(SqliteOperators::new(database.clone())),
        restart: Arc::new(restart.clone()),
        // A restore restarts zendiloosd: not while jobs or an update run;
        // from then on it holds them back itself.
        work: Arc::new(AllWork(vec![Arc::new(jobs.clone()), Arc::new(updates.clone())])),
        restoring,
        jobs: jobs.clone(),
        notifier: notifier.clone(),
        audit: audit.clone(),
        clock: Arc::new(SystemClock),
    });
    let configuration_backups =
        if background { spawn_configuration_backups(recovery.clone()) } else { left_out() };

    let snapshots = if background { spawn_snapshot_schedules(sharing.clone()) } else { left_out() };
    let vm_snapshots = if background { spawn_vm_snapshot_schedules(vms.clone()) } else { left_out() };
    let vm_start_failures =
        if background { spawn_vm_start_failures(vms.clone(), notifier.clone()) } else { left_out() };
    let migrations = if background { spawn_permission_migrations(sharing.clone()) } else { left_out() };
    let self_tests =
        if background { spawn_self_test_schedule(storage.self_test_schedule.clone()) } else { left_out() };
    let use_cases = UseCases {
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
    };
    let state = ApiState::new(use_cases, config.secure_cookies);
    let state = if recovery_mode { state.in_recovery_mode() } else { state };
    let app = zendiloos_api::router(state);

    // The console shows where the interface is and, until the setup is done,
    // the setup code or that it is open; the agent writes it, zendiloosd only
    // names the code.
    let (code, open_setup) = match &setup {
        Announced::Code(code) => (ConsoleSetupCode::parse(code).ok(), false),
        Announced::Open => (None, true),
        Announced::Done => (None, false),
    };
    match console_agent.call(Request::ShowOnConsole { setup_code: code, open_setup }, None).await {
        Ok(Response::Done) => {}
        other => tracing::warn!(answer = ?other, "cannot show the address on the console"),
    }

    // Under systemd the socket comes from zendiloosd.socket and only nginx
    // can reach it; run by hand, zendiloosd listens on TCP.
    if let Some(listener) = systemd::inherited_unix_listener()? {
        tracing::info!(version = zendiloos_kernel::VERSION, "zendiloosd started on the socket from systemd");
        systemd::notify_ready();
        axum::serve(listener, app).with_graceful_shutdown(stop(restart.clone())).await?;
    } else {
        let listener = TcpListener::bind(config.listen)
            .await
            .with_context(|| format!("cannot listen on {}", config.listen))?;
        tracing::info!(address = %listener.local_addr()?, version = zendiloos_kernel::VERSION, "zendiloosd started");
        systemd::notify_ready();
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, app).with_graceful_shutdown(stop(restart.clone())).await?;
    }
    purge.abort();
    smb_sign_ins.abort();
    sharing_retry.abort();
    sampler.abort();
    container_sampler.abort();
    image_updates.abort();
    update_checks.abort();
    certificate_renewal.abort();
    firewall_upkeep.abort();
    monitor.abort();
    snapshots.abort();
    vm_snapshots.abort();
    vm_start_failures.abort();
    backup_schedule.abort();
    ups_watch.abort();
    tailscale_watch.abort();
    configuration_backups.abort();
    migrations.abort();
    self_tests.abort();
    channel_delivery.abort();
    catalog_refresh.abort();
    database.close().await;
    if restart.was_requested() && recovery_mode {
        // The machine starts normally, with the restored database staged.
        tracing::warn!("restored in the recovery mode: the machine restarts");
        match console_agent.call(Request::Reboot {}, None).await {
            Ok(Response::Done) => return Ok(()),
            other => anyhow::bail!("cannot restart the machine after the restore: {other:?}"),
        }
    }
    if restart.was_requested() {
        // systemd starts it again (Restart=on-failure), with the restored database.
        tracing::warn!("zendiloosd stopped to start again with the restored configuration");
        std::process::exit(RESTART_EXIT_CODE);
    }
    tracing::info!("zendiloosd stopped");
    Ok(())
}

/// The kernel was started with `zendiloos.recovery` (GRUB's entry
/// "zendiloOS (recovery)").
fn kernel_asks_for_recovery() -> bool {
    std::fs::read_to_string("/proc/cmdline").is_ok_and(|line| asks_for_recovery(&line))
}

/// Whether a kernel command line has the word `zendiloos.recovery`.
fn asks_for_recovery(command_line: &str) -> bool {
    command_line.split_whitespace().any(|word| word == "zendiloos.recovery")
}

/// The configuration of the recovery mode: its own state directory,
/// emptied, so that it starts with an empty database and a new setup code.
fn recovery_config(mut config: Config) -> anyhow::Result<Config> {
    let dir = config.recovery_dir();
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("cannot empty {}", dir.display())),
    }
    tracing::warn!(
        state = %dir.display(),
        "recovery mode: an empty database of its own; only a configuration backup can be restored"
    );
    config.state_dir = dir;
    Ok(config)
}

/// Out of the recovery mode, what it left (its database, its setup code)
/// goes.
fn forget_recovery(config: Config) -> Config {
    let dir = config.recovery_dir();
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, dir = %dir.display(), "cannot remove what the recovery mode left");
    }
    config
}

/// In place of a task the recovery mode leaves out.
fn left_out() -> JoinHandle<()> {
    tokio::spawn(async {})
}

/// Spawns `task` unless the recovery mode leaves it out.
fn spawn_if<F>(run: bool, task: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if run {
        tokio::spawn(task);
    }
}

/// The exit status after a restore: not a success, so that systemd starts
/// zendiloosd again (`Restart=on-failure`); EX_TEMPFAIL.
const RESTART_EXIT_CODE: i32 = 75;

/// Serving ends when systemd stops zendiloosd, or once a restore asked for
/// a start with the restored database.
async fn stop(restart: ProcessRestart) {
    tokio::select! {
        () = shutdown_requested() => {}
        () = restart.requested() => {}
    }
}

/// Every fifteen seconds: Samba and NFS are given the shares and who may
/// use them again, should that have failed after a change, so that nobody
/// goes on with an access taken away. Said once, until it works.
fn spawn_sharing_retry(sharing: SharingUseCases) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(15));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            every.tick().await;
            match sharing.apply_again(&RequestContext::default()).await {
                Ok(false) => failing = false,
                Ok(true) => {
                    tracing::info!("the sharing configuration is applied after all");
                    failing = false;
                }
                Err(error) if failing => {
                    tracing::debug!(error = %error_chain(&error), "the sharing configuration is not applied")
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error_chain(&error),
                        "the sharing configuration is not applied: who may do less since a change goes on as \
                         before over SMB; tried again"
                    );
                    failing = true;
                }
            }
        }
    })
}

/// Every three seconds: the wrong passwords given over SMB since, and whom
/// SMB is to refuse where that changed. What cannot be done is said once,
/// not every time, until it can again.
fn spawn_smb_sign_ins(follow: FollowSmb) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(3));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            every.tick().await;
            match follow.execute().await {
                Ok(()) if failing => {
                    tracing::info!("SMB: wrong passwords and blocked addresses are followed again");
                    failing = false;
                }
                Ok(()) => {}
                Err(error) if failing => tracing::debug!(error = %error_chain(&error), "SMB is not followed"),
                Err(error) => {
                    tracing::warn!(
                        error = %error_chain(&error),
                        "SMB: wrong passwords are not counted, or blocked addresses not refused"
                    );
                    failing = true;
                }
            }
        }
    })
}

/// Every ten seconds: a look at the UPS, and a notification when its state
/// changed (a power cut, its end, the shutdown, no answer). On battery
/// every three: NUT waits ten seconds between deciding to shut down and
/// doing it, and that is to be told before zendiloosd is stopped.
fn spawn_ups_watch(ups: Ups) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let pause = if ups.watch().await { 3 } else { 10 };
            tokio::time::sleep(Duration::from_secs(pause)).await;
        }
    })
}

/// Every hour, the first time a few minutes after the start: whether the
/// NAS's key for Tailscale is about to expire, or has.
fn spawn_tailscale_watch(tailscale: Tailscale) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(MADE_UP_AFTER).await;
        loop {
            tailscale.watch().await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    })
}

/// How long after the start backups and updates of images on schedule wait:
/// one missed while the NAS was off is made up on the first look, for which
/// the network, the pools and Docker are to be there.
const MADE_UP_AFTER: Duration = Duration::from_secs(3 * 60);

/// Every minute: the configuration's backup whose time came; first says
/// whether one was cut off when zendiloosd stopped.
fn spawn_configuration_backups(recovery: Recovery) -> JoinHandle<()> {
    tokio::spawn(async move {
        match recovery.recover().await {
            Ok(false) => {}
            Ok(true) => tracing::warn!("configuration: its backup was cut off when zendiloosd stopped"),
            Err(error) => {
                tracing::warn!(%error, "configuration: cannot look whether its backup was cut off");
            }
        }
        tokio::time::sleep(MADE_UP_AFTER).await;
        let mut every_minute = tokio::time::interval(Duration::from_secs(60));
        every_minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            every_minute.tick().await;
            if let Some(job) = recovery.run_due().await {
                tracing::info!(job = job.id.get(), "configuration: backing up on schedule");
            }
        }
    })
}

/// The ways to the privileged agent: the system and the files agent, and
/// each once more with the patience some of its work needs.
struct AgentTransports {
    system: Transport,
    files: Transport,
    /// The walks through whole shares' permissions.
    walks: Transport,
    /// Docker's work: fetching images, making containers, deploying.
    patient: Transport,
    /// Copying Docker's data to another pool.
    moving: Transport,
    /// The backup plugin's runs and restores.
    backups: Transport,
    /// A VM's backups and restores.
    vm_backups: Transport,
}

/// The agent's sockets, each waited on as its work needs.
struct UnixTransports {
    system: UnixTransport,
    files: UnixTransport,
    walks: UnixTransport,
    patient: UnixTransport,
    moving: UnixTransport,
    backups: UnixTransport,
    vm_backups: UnixTransport,
}

fn unix_transports(config: &AgentConfig) -> UnixTransports {
    UnixTransports {
        // Long enough for whatever the agent runs once it started (each
        // program it calls has a limit of two minutes at most, a pool's
        // operations several); a request still waiting for its turn when
        // the time is up is dropped by the agent.
        system: UnixTransport::new(&config.socket, Duration::from_secs(120))
            .with_long(Duration::from_secs(2 * 3600)),
        // Copies and moves of a whole share may take many hours;
        // everything else little.
        files: UnixTransport::new(&config.files_socket, Duration::from_secs(600))
            .with_long(Duration::from_secs(24 * 3600)),
        // A share's walk to share-level permissions: tens of millions of
        // entries on hard disks take more than a day, and a walk cut off
        // starts from the top again. Waited for until it ends; only
        // zendiloosd's stop cuts it off.
        walks: UnixTransport::new(&config.files_socket, Duration::from_secs(600)).without_long_limit(),
        // Docker's work: fetching images, making containers, a project's
        // deploy with its pull. The agent waits for a turn half of this at
        // most and works within the other half.
        patient: UnixTransport::new(&config.socket, DOCKER_PATIENCE),
        // Copying Docker's data to another pool, importing one; the agent
        // gives up after six hours.
        moving: UnixTransport::new(&config.socket, Duration::from_secs(6 * 3600 + 600)),
        // Backup tasks: a listing of a server's folder within minutes; a
        // run or restore within a day, the agent's unit ten minutes sooner.
        backups: UnixTransport::new(&config.socket, Duration::from_secs(600))
            .with_long(Duration::from_secs(24 * 3600 + 1200)),
        // A VM's backup or restore: its unit works up to half a day, and
        // the agent waits for its turn half of this at most.
        vm_backups: UnixTransport::new(&config.socket, Duration::from_secs(120))
            .with_long(VM_BACKUP_PATIENCE),
    }
}

/// The way to the privileged agent. An unreachable agent is not fatal:
/// systemd starts it on the first connection, and only privileged
/// operations need it. The simulation serves all.
async fn agent_transports(config: &Config) -> AgentTransports {
    let transports = match config.agent.transport {
        AgentTransportKind::Unix => {
            let unix = unix_transports(&config.agent);
            AgentTransports {
                system: Arc::new(unix.system),
                files: Arc::new(unix.files),
                walks: Arc::new(unix.walks),
                patient: Arc::new(unix.patient),
                moving: Arc::new(unix.moving),
                backups: Arc::new(unix.backups),
                vm_backups: Arc::new(unix.vm_backups),
            }
        }
        AgentTransportKind::Simulated => {
            tracing::warn!("using the simulated agent: privileged operations are not carried out");
            // Share contents are real files, kept with the state.
            let simulated: Transport =
                Arc::new(SimulatedAgent::new().with_files(config.state_dir.join("simulated-volumes")));
            AgentTransports {
                system: simulated.clone(),
                files: simulated.clone(),
                walks: simulated.clone(),
                patient: simulated.clone(),
                moving: simulated.clone(),
                backups: simulated.clone(),
                vm_backups: simulated,
            }
        }
    };
    for (role, transport) in [("system", &transports.system), ("files", &transports.files)] {
        match agent_version(transport.as_ref()).await {
            Ok(version) => tracing::info!(role, version, "agent reachable"),
            Err(error) => tracing::warn!(role, error = %error_chain(&error), "agent not reachable"),
        }
    }
    transports
}

type Transport = Arc<dyn AgentTransport>;

/// `outer: inner: innermost`, so the log shows the root cause.
fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        chain = format!("{chain}: {cause}");
        source = cause.source();
    }
    chain
}

/// Plugs the adapters into the ports of the Identity context.
fn identity(
    config: &Config,
    database: &Database,
    audit: Arc<dyn AuditLog>,
    agent: Arc<dyn AgentTransport>,
    sharing: SharingUseCases,
    notifier: Notifier,
) -> anyhow::Result<IdentityUseCases> {
    let ports = IdentityPorts {
        accounts: Arc::new(SqliteAccounts::new(database.clone())),
        groups: Arc::new(SqliteGroups::new(database.clone())),
        group_observer: Arc::new(SharingFollowsGroups::new(sharing.clone())),
        account_observer: Arc::new(SharingFollowsAccounts::new(sharing)),
        sandboxes: Arc::new(SqliteSandboxes::new(database.clone())),
        sessions: Arc::new(SqliteSessions::new(database.clone())),
        security: Arc::new(SqliteSecurity::new(database.clone())),
        preferences: Arc::new(SqlitePreferences::new(database.clone())),
        system: Arc::new(AgentSystemAccounts::new(agent.clone())),
        hasher: Arc::new(Argon2PasswordHasher::new()?),
        tokens: Arc::new(RandomSessionTokens),
        setup_codes: Arc::new(
            FileSetupCodes::new(config.setup_code_path()).with_open_marker(config.setup_open_path()),
        ),
        networks: Arc::new(ProcLocalNetworks::default()),
        smb: Arc::new(AgentSmbSignIns::new(agent)),
        block_observer: Arc::new(BlocksNotified::new(notifier, Arc::new(SystemClock))),
        two_factor: Arc::new(SqliteTwoFactor::new(database.clone())),
        codes: Arc::new(TotpCodes),
        audit,
        clock: Arc::new(SystemClock),
    };
    Ok(IdentityUseCases::new(ports, IdentityConfig::default()))
}

/// How the initial setup stands, for the console.
enum Announced {
    Done,
    Code(String),
    Open,
}

/// While no administrator exists, shows the setup code to whoever can read
/// this machine's logs; nobody else can complete the setup. An open setup
/// (installed from the ISO) has no code: it is said so instead.
async fn announce_setup(config: &Config, identity: &IdentityUseCases) -> anyhow::Result<Announced> {
    Ok(match identity.prepare_setup.execute().await? {
        PendingSetup::Done => Announced::Done,
        PendingSetup::Code(code) => {
            let code = code.reveal();
            tracing::warn!(
                setup_code = %code,
                file = %config.setup_code_path().display(),
                "initial setup required: open the web interface and enter the setup code"
            );
            Announced::Code(code)
        }
        PendingSetup::Open => {
            tracing::warn!(
                marker = %config.setup_open_path().display(),
                "initial setup open: whoever first opens the web interface from this network becomes its administrator"
            );
            Announced::Open
        }
    })
}

/// Makes sure of the mounts of the pools the configuration names, once
/// the agent answers; tried for a few minutes while it does not.
fn spawn_volume_reconcile(imports: zendiloos_storage::application::imports::PoolImports) -> JoinHandle<()> {
    tokio::spawn(async move {
        for _ in 0..20 {
            match imports.reconcile(&RequestContext::default()).await {
                Ok(_) => return,
                Err(error) => tracing::info!(%error, "storage: the volumes' mounts cannot be looked at yet"),
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        tracing::warn!("storage: the volumes' mounts were not looked at");
    })
}

/// Defines the VMs' domains libvirt lacks again, once the volumes' mounts
/// were made sure of; tried for a few minutes while the agent does not
/// answer.
fn spawn_vm_domains(volumes_reconciled: JoinHandle<()>, vms: Vms) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _ = volumes_reconciled.await;
        for _ in 0..20 {
            match vms.define_missing(&RequestContext::default()).await {
                Ok(done) => {
                    if !done.defined.is_empty() {
                        tracing::info!(
                            defined = done.defined.join(", "),
                            "vms: defined again from the records"
                        );
                    }
                    if done.missing > 0 {
                        tracing::warn!(missing = done.missing, "vms: virtual machines without a domain wait");
                    }
                    return;
                }
                Err(error) => tracing::info!(%error, "vms: the VMs' domains cannot be looked at yet"),
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        tracing::warn!("vms: the VMs' domains were not looked at");
    })
}

/// Looks at pools and disks every minute and notifies about changes;
/// mounts removable drives plugged in meanwhile and lets go of those
/// pulled out (the file explorer has them looked at more often while it
/// is open, by listing them).
fn spawn_storage_monitor(
    monitor: Arc<StorageMonitor>,
    removable: Arc<RemovableDrives>,
    inventory: DiskInventory,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every_minute = tokio::time::interval(Duration::from_secs(60));
        loop {
            every_minute.tick().await;
            monitor.check().await;
            removable.watch().await;
            // Every disk seen is remembered, also one never looked at.
            if let Err(error) = inventory.observe(&RequestContext::default()).await {
                tracing::warn!(%error, "cannot note the disks present");
            }
        }
    })
}

/// Starts backup tasks whose time came or whose drive was plugged in,
/// every minute (a missed one on the first look, some minutes after the
/// start), and forgets runs older than the log keeps once a day.
fn spawn_backup_schedule(backup: Backups) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(MADE_UP_AFTER).await;
        let mut every_minute = tokio::time::interval(Duration::from_secs(60));
        every_minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut minutes: u32 = 0;
        loop {
            every_minute.tick().await;
            for job in backup.run_due().await {
                tracing::info!(job = job.id.get(), "backup: a task backs up on its own");
            }
            if minutes % (24 * 60) == 5 {
                let forgotten = backup.purge_log().await;
                if forgotten > 0 {
                    tracing::info!(forgotten, "backup: forgot runs older than the log keeps");
                }
            }
            minutes = minutes.wrapping_add(1);
        }
    })
}

/// Takes scheduled snapshots of shares and lets go of old ones. Every five
/// minutes, so a schedule runs at most that late; a missed one (the machine
/// was off) is taken on the first look.
fn spawn_snapshot_schedules(sharing: SharingUseCases) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every_five_minutes = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            every_five_minutes.tick().await;
            sharing.take_due_snapshots().await;
        }
    })
}

/// Takes scheduled snapshots of VMs and lets go of old ones, as for shares:
/// every five minutes, a missed one on the first look.
fn spawn_vm_snapshot_schedules(vms: Vms) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(zendiloos_vms::application::SNAPSHOTS_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            vms.take_due_snapshots().await;
        }
    })
}

/// Tells of VMs that start with the NAS but stayed off: the agent tries
/// them for some minutes after the boot.
fn spawn_vm_start_failures(vms: Vms, notifier: Notifier) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(60));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            match vms.start_failures(&RequestContext::default()).await {
                Ok(names) if !names.is_empty() => {
                    let told = NewNotification::new(Level::Warning, "vms_not_started")
                        .with("count", names.len().to_string())
                        .with("names", names.join(", "));
                    notifier.notify(told).await;
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(%error, "vms: cannot ask which stayed off"),
            }
        }
    })
}

/// Walks the shares made before share-level access, once each, one after
/// another (docs/architecture.md, 4.4): at the start and every five
/// minutes, so a walk cut off or failed, or a share whose volume was not
/// mounted, is walked later.
fn spawn_permission_migrations(sharing: SharingUseCases) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every_five_minutes = tokio::time::interval(Duration::from_secs(5 * 60));
        every_five_minutes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every_five_minutes.tick().await;
            match sharing.migrate_permissions(&RequestContext::default()).await {
                Ok(0) => {}
                Ok(walked) => tracing::info!(walked, "shares given share-level access"),
                Err(error) => tracing::warn!(%error, "cannot walk the shares to share-level access"),
            }
        }
    })
}

/// Starts the disks' scheduled self-tests. Every five minutes, so a test
/// starts at most that late into its window.
fn spawn_self_test_schedule(schedule: SelfTestSchedule) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every_five_minutes = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            every_five_minutes.tick().await;
            schedule.run_due().await;
        }
    })
}

/// Compares zendiloOS's network files with its settings once the agent
/// answers and no change waits (one the agent's start undoes, say), and
/// says how they differ; see [`ConfigureNetwork::look_at_files`]. Tried for
/// half an hour at most.
fn spawn_network_look(network: ConfigureNetwork) -> JoinHandle<()> {
    tokio::spawn(async move {
        for _ in 0..60 {
            match network.look_at_files(&RequestContext::default()).await {
                Ok(Looked::Pending) => {}
                Ok(looked) => {
                    tracing::debug!(?looked, "network: zendiloOS's files looked at");
                    return;
                }
                Err(error) => tracing::info!(%error, "network: the files cannot be looked at yet"),
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        tracing::warn!("network: the files were not settled for half an hour; not compared");
    })
}

/// Reads due app catalogs at startup and every thirty seconds: successful
/// fetches wait six hours; failures retry with bounded backoff, keeping the
/// apps read before while the network is unavailable.
fn spawn_catalog_refresh(apps: Catalogs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(zendiloos_apps::application::CATALOG_REFRESH_TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            every.tick().await;
            if let Err(error) = apps.refresh_due().await {
                tracing::warn!(%error, "apps: cannot read the catalogs");
            }
        }
    })
}

/// Takes newer images when the schedule says so, checked every minute,
/// and asks the registries for them every six hours, the first time three
/// minutes after the start.
/// Says how a finished update went and looks for updates daily, as the
/// settings ask; the first time a few minutes after the start.
fn spawn_update_checks(updates: Updates) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        let mut every = tokio::time::interval(zendiloos_updates::application::TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            every.tick().await;
            if let Err(error) = updates.tick().await {
                tracing::info!(%error, "updates: cannot look for updates");
            }
        }
    })
}

/// First brings the web server in step with the settings saved (see
/// [`Certificates::bring_web_server_in_step`]); then renews certificates a
/// month before they end, looked at daily (the first time five minutes
/// after the start); acme.sh's own renewal is never set up. A year after
/// HSTS was turned off, the web interface stops telling browsers to forget
/// it, looked at daily too.
fn spawn_certificate_renewal(certificates: Certificates) -> JoinHandle<()> {
    tokio::spawn(async move {
        let started = tokio::time::Instant::now();
        bring_web_server_in_step(&certificates).await;
        tokio::time::sleep_until(started + Duration::from_secs(300)).await;
        let mut daily = tokio::time::interval(Duration::from_secs(24 * 3600));
        daily.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            daily.tick().await;
            match certificates.renew_due().await {
                Ok(jobs) if !jobs.is_empty() => tracing::info!(count = jobs.len(), "certificates: renewing"),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "certificates: cannot look for renewals"),
            }
            if let Err(error) = certificates.hsts_forgotten().await {
                tracing::warn!(%error, "certificates: cannot stop telling browsers to forget HSTS");
            }
        }
    })
}

/// Waits out a change waiting on the host (it goes back by itself, as
/// nobody can confirm it now), and tries again for a few minutes while the
/// agent does not answer. What the agent refuses, or nginx, stays refused:
/// that is logged.
async fn bring_web_server_in_step(certificates: &Certificates) {
    let context = RequestContext::default();
    let mut failures = 0;
    loop {
        match certificates.bring_web_server_in_step(&context).await {
            Ok(InStep::Done) => return,
            Ok(InStep::WaitUntil(until)) => {
                let left = until.unix_seconds().saturating_sub(SystemClock.now().unix_seconds());
                let wait = u64::try_from(left).unwrap_or(0).clamp(1, 120) + 2;
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            Err(error @ (CertificatesError::Refused(_) | CertificatesError::HostFailed(_))) => {
                tracing::warn!(%error, "certificates: the host does not take the web server's settings saved");
                return;
            }
            Err(error) if failures < 20 => {
                failures += 1;
                tracing::debug!(%error, "certificates: cannot bring the web server in step yet");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
            Err(error) => {
                tracing::warn!(%error, "certificates: cannot bring the web server in step with its settings");
                return;
            }
        }
    }
}

/// Keeps the firewall's rules in force with the ports the services use:
/// at the start, when a job ends (a project deployed, stopped or removed),
/// when asked (SSH, the file services or the web interface's ports
/// changed, a change not confirmed in time), and every 30 seconds.
fn spawn_firewall_upkeep(firewall: Firewall, jobs: Jobs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let context = RequestContext::default();
        let mut events = jobs.subscribe();
        let mut every = tokio::time::interval(Duration::from_secs(30));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = every.tick() => {}
                () = firewall.nudged() => {}
                event = events.recv() => match event {
                    Ok(job) if job.state == zendiloos_jobs::JobState::Running => continue,
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => events = jobs.subscribe(),
                },
            }
            if let Err(error) = firewall.refresh(&context).await {
                tracing::warn!(%error, "firewall: cannot bring the rules up to date");
            }
        }
    })
}

fn spawn_image_updates(containers: Containers) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every_minute = tokio::time::interval(Duration::from_secs(60));
        every_minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut minutes: u32 = 0;
        loop {
            every_minute.tick().await;
            // Containers a backup or restore stopped whose start failed.
            let started = containers.start_owed_containers().await;
            if started > 0 {
                tracing::info!(started, "containers: stopped for a backup or restore, running again");
            }
            if u64::from(minutes) * 60 < MADE_UP_AFTER.as_secs() {
                minutes += 1;
                continue;
            }
            // Backups of volumes whose time came; a missed one (the machine
            // was off) on the first look.
            for job in containers.run_due_backups().await {
                tracing::info!(job = job.id.get(), "containers: backing up a volume on schedule");
            }
            match containers.run_schedule().await {
                Ok(Some(job)) => {
                    tracing::info!(job = job.id.get(), "containers: updating images on schedule")
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "containers: cannot update images on schedule"),
            }
            if minutes % 360 == 3
                && let Err(error) = containers.check_if_wanted().await
            {
                tracing::info!(%error, "containers: cannot look for newer images");
            }
            minutes = minutes.wrapping_add(1);
        }
    })
}

/// Samples what the containers use, for the history. Says once when Docker
/// stops answering, and once when it answers again.
fn spawn_container_sampler(containers: Containers) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(zendiloos_containers::application::SAMPLE_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut answering = true;
        loop {
            every.tick().await;
            match containers.sample().await {
                Ok(()) if !answering => {
                    tracing::info!("containers: Docker answers again");
                    answering = true;
                }
                Ok(()) => {}
                Err(error) if answering => {
                    tracing::info!(%error, "containers: no samples while Docker does not answer");
                    answering = false;
                }
                Err(_) => {}
            }
        }
    })
}

fn spawn_session_purge(purge: PurgeExpiredSessions) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
        loop {
            hourly.tick().await;
            match purge.execute().await {
                Ok(0) => {}
                Ok(removed) => tracing::debug!(removed, "removed ended sessions"),
                Err(error) => tracing::warn!(%error, "cannot remove ended sessions"),
            }
        }
    })
}

async fn open_database(config: &Config) -> anyhow::Result<Database> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config.state_dir)
        .with_context(|| format!("cannot create state directory {}", config.state_dir.display()))?;

    let path = config.database_path();
    // A restore staged its database: it takes the place of the one there.
    let staged =
        zendiloos_infra::recovery::stage_restored_database(&config.state_dir, &path, &config.backup_dir())
            .context("cannot put the restored database in place")?;
    if let Some(before) = &staged {
        tracing::warn!(kept = %before.display(), "the restored configuration's database is in place");
    }
    let (database, report) = Database::open(&path, &config.backup_dir()).await?;
    if let Some(backup) = &report.backup {
        tracing::info!(path = %backup.display(), "database backed up before migrating");
    }
    tracing::info!(
        path = %path.display(),
        created = report.created,
        schema_before = report.schema_before,
        schema = report.schema_after,
        applied = ?report.applied,
        "database ready"
    );
    Ok(database)
}

/// At the first start after a restore, before anything acts on the
/// restored database: what the backed-up machine was in the middle of is
/// forgotten, never finished here (shares being deleted are offered again,
/// containers to start again, VMs and images being made), and so are its
/// sessions; the network's and the firewall's settings, the backed-up
/// machine's, are set aside, to be applied with confirmation on the Network
/// page and the Firewall tab (docs/architecture.md, 4.15). This machine
/// keeps its network files as they are and starts with the firewall's
/// defaults.
async fn follow_up_restore(config: &Config, database: &Database) -> anyhow::Result<()> {
    if !zendiloos_infra::recovery::restore_to_follow_up(&config.state_dir) {
        return Ok(());
    }
    let forgotten = zendiloos_infra::recovery::forget_unfinished_work(database)
        .await
        .context("cannot forget the backed-up machine's unfinished work")?;
    tracing::warn!(
        ?forgotten,
        "restore: the backed-up machine's unfinished work is forgotten, not finished here"
    );
    let now = SystemClock.now();
    let network = SqliteNetworkSettings::new(database.clone())
        .set_restored_aside(now)
        .await
        .context("cannot set the restored network settings aside")?;
    let firewall = SqliteFirewall::new(database.clone())
        .set_restored_aside(now)
        .await
        .context("cannot set the restored firewall settings aside")?;
    zendiloos_infra::recovery::restore_followed_up(&config.state_dir)
        .context("cannot note the restore followed up")?;
    tracing::warn!(
        network,
        firewall,
        "restore: the backup's network and firewall settings are set aside, to be applied with confirmation"
    );
    Ok(())
}

/// Resolves on SIGTERM (systemd stop) or SIGINT (Ctrl+C).
async fn shutdown_requested() {
    let terminate = async {
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot listen for SIGTERM, only Ctrl+C stops the server");
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use zendiloos_agent_proto::{
        BackupRoot, BackupStem, RemovableId, ShareName, SharePath, SnapshotLabel, VmBackupSettings, VmId,
        VolumeNumber,
    };

    use super::*;

    #[test]
    fn the_recovery_mode_is_asked_for_by_its_own_word_only() {
        assert!(asks_for_recovery(
            "BOOT_IMAGE=/boot/vmlinuz ro quiet systemd.unit=zendiloos-recovery.target zendiloos.recovery\n"
        ));
        assert!(!asks_for_recovery("BOOT_IMAGE=/boot/vmlinuz ro quiet"));
        assert!(!asks_for_recovery("ro zendiloos.recovery=0 xzendiloos.recovery"));
    }

    #[test]
    fn the_recovery_mode_starts_with_an_empty_state_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config { state_dir: dir.path().to_owned(), ..Config::default() };
        std::fs::create_dir_all(config.recovery_dir()).unwrap();
        std::fs::write(config.recovery_dir().join("zendiloos.db"), "left").unwrap();

        let recovery =
            recovery_config(Config { state_dir: dir.path().to_owned(), ..Config::default() }).unwrap();

        assert_eq!(recovery.state_dir, dir.path().join("recovery"));
        assert!(!recovery.state_dir.exists(), "emptied; opening the database makes it anew");
        std::fs::create_dir_all(config.recovery_dir()).unwrap();
        let normal = forget_recovery(config);
        assert_eq!(normal.state_dir, dir.path());
        assert!(!normal.recovery_dir().exists(), "what it left goes");
    }

    /// systemd's generator, which masks the pools' and services' units,
    /// reads the kernel's command line as zendiloosd does.
    #[test]
    fn the_generator_takes_the_recovery_mode_for_the_word_alone_too() {
        let script = include_str!("../../../../packaging/systemd/zendiloos-recovery-generator");
        assert!(script.contains(" /proc/cmdline "));
        for line in [
            "quiet zendiloos.recovery systemd.unit=zendiloos-recovery.target",
            "zendiloos.recovery",
            "quiet zendiloos.recovery=0",
            "systemd.unit=zendiloos-recovery.target",
            "quiet * splash",
            "",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (command_line, early) = (dir.path().join("cmdline"), dir.path().join("early"));
            std::fs::write(&command_line, format!("{line}\n")).unwrap();
            std::fs::create_dir(&early).unwrap();
            let generator = dir.path().join("generator");
            let here = format!(" {} ", command_line.display());
            std::fs::write(&generator, script.replace(" /proc/cmdline ", &here)).unwrap();
            let ran =
                std::process::Command::new("sh").args([&generator, dir.path(), &early]).status().unwrap();
            assert!(ran.success(), "{line:?}");
            let masked = early.join("zfs-import-cache.service").is_symlink();
            assert_eq!(masked, asks_for_recovery(line), "{line:?}");
        }
    }

    /// Each transport waits for its long work as long as the agent may
    /// take: a share's walk until it ends, a VM's backup as long as its
    /// unit works and its turn may be waited for.
    #[test]
    fn long_work_is_waited_for_as_long_as_the_agent_may_take() {
        let transports = unix_transports(&AgentConfig::default());
        let walk = Request::MigrateShare {
            volume: VolumeNumber::new(1).unwrap(),
            name: ShareName::parse("photos").unwrap(),
        };
        assert_eq!(transports.walks.limit(&walk), None);
        assert_eq!(transports.walks.limit(&Request::Hello {}), Some(Duration::from_secs(600)));

        let backup = Request::BackUpVm {
            id: VmId::parse("0a1b2c3d4e5f").unwrap(),
            root: BackupRoot::Drive { drive: RemovableId::parse("1A2B-3C4D").unwrap() },
            folder: SharePath::parse("vms").unwrap(),
            stem: BackupStem::parse("20261201-020000").unwrap(),
            label: SnapshotLabel::parse("zdl-2026-12-01_02.00.00").unwrap(),
            settings: VmBackupSettings::parse("{}").unwrap(),
            disks: Vec::new(),
        };
        assert_eq!(transports.vm_backups.limit(&backup), Some(VM_BACKUP_PATIENCE));
        assert_eq!(transports.system.limit(&backup), Some(Duration::from_secs(2 * 3600)));
    }
}
