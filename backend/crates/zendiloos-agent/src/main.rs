use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Parser;
use listenfd::ListenFd;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use zendiloos_agent::config::Config;
use zendiloos_agent::{
    HostPaths, NotUndone, Operations, PreparedUndo, Server, VmBackupWork, VolumeJob, choose_boot_kernel,
    docker_bridges, lower_file_overrides, passwd, pin_project, pin_shares, power_off_drive,
    prepare_sandbox_undo, report_sandbox_unit, run_backup_unit, run_base_job, run_iso_job, run_packages,
    run_put_etc_file, run_put_files, run_upload_job, run_vm_backup_job, run_volume_job, sandbox_down,
    sandbox_files, sandbox_undo, sandbox_up, serve, unpin_project, unpin_shares,
};
use zendiloos_agent_proto::{AppName, DiskName, ProjectName, Role};

#[derive(Parser)]
#[command(version, about = "The privileged zendiloos agent")]
struct Cli {
    /// Configuration file [default: /etc/zendiloos/agent.toml if it exists]
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Which requests to serve: `system` (disks, ZFS, accounts, server
    /// configuration) or `files` (the contents of volumes)
    #[arg(long, default_value = "system")]
    role: RoleArg,
    #[command(subcommand)]
    command: Option<Command>,
}

/// Run once instead of serving, by an app's or a project's unit
/// (`zendiloos-app-<app>-shares.service`,
/// `zendiloos-project-<project>-shares.service`), outside the agent's
/// sandbox.
#[derive(clap::Subcommand)]
enum Command {
    /// Mount the folders of shares the app was given at their places
    PinShares { app: String },
    /// Unmount them again
    UnpinShares { app: String },
    /// Mount the folders and files in shares an administrator's project binds
    PinProject { project: String },
    /// Unmount them again
    UnpinProject { project: String },
    /// Run apt on a task (in zendiloos-packages.service), recording each step;
    /// an update installs the release given if the channel given takes it
    RunPackages { id: String, task: String, release: Option<String>, channel: Option<String> },
    /// Take an ejected removable drive's disk off the bus, so it can be pulled out
    PowerOffDrive { disk: String },
    /// Back up a Docker volume into a share (a job of the system agent's, in a unit of its own)
    BackupVolume { job: String },
    /// Extract an archive in a share beside a Docker volume's data, to restore it (likewise)
    RestoreVolume { job: String },
    /// Swap what a restore extracted in for the volume's data (likewise)
    SwapVolume { job: String },
    /// Remove a file a backup of a volume wrote (likewise)
    RemoveVolumeBackup { job: String },
    /// Remove what restores left beside the volumes' data (likewise, as the agent starts)
    SweepVolumes { job: String },
    /// Look for backups of Docker volumes in a folder of a share, to record them again (likewise)
    ScanVolumeBackups { job: String },
    /// Copy an ISO from a share into the library of virtual machines (likewise)
    CopyVmIso { job: String },
    /// Receive an image uploaded into the library of virtual machines from
    /// standard input, a pipe zendiloosd writes (likewise)
    ReceiveVmImage { job: String },
    /// Build a base image of sandboxes: Debian fetched with mmdebstrap and
    /// written onto its zvol (likewise, with the network)
    BuildSandboxBase { job: String },
    /// Make a sandbox's run directory and pin its folder there (its run
    /// unit's start, `zendiloos-sandbox-<id>.service`)
    SandboxUp { job: String },
    /// Unpin a sandbox's folder and remove its run directory (that unit's stop)
    SandboxDown { id: String },
    /// Copy a sandbox's kernel, or make the guest tools' disk (a job of the
    /// system agent's, in a unit of its own)
    SandboxFiles { job: String },
    /// Copy a stopped sandbox's folder back from one of its checkpoints (a
    /// job of the system agent's, in a unit of its own)
    SandboxUndo { job: String },
    /// Back up a virtual machine's disks, UEFI variables and TPM into a
    /// share or onto a drive (likewise)
    BackUpVm { job: String },
    /// Restore a virtual machine's backup onto its zvols (likewise)
    RestoreVm { job: String },
    /// Remove a virtual machine's backup (likewise)
    RemoveVmBackup { job: String },
    /// A backup task's work: rsync between its places (a job of the system
    /// agent's, in a unit of its own), its secrets read from standard input
    BackupUnit { job: String },
    /// Make one of the files directly in /etc the system agent changes
    /// (hosts, hostid, resolv.conf) a file of what comes on standard input,
    /// a link or nothing (a job of the system agent's, in a unit of its own)
    PutEtcFile { job: String },
    /// Let frames within the bridges zendiloOS made pass Docker's FORWARD
    /// chain, and nothing more (zendiloos-docker-bridges.service)
    DockerBridges,
    /// Set GRUB to start the newest kernel that has its ZFS module (from
    /// the package's kernel hooks and maintainer scripts)
    ChooseBootKernel,
    /// Write the files of a configuration backup read from standard input
    /// below a folder the agent may not write (in a unit of its own, as the
    /// folder's owner)
    PutFiles { base: PathBuf },
}

impl Command {
    /// Whether it is a unit's work, all of it in this process, that runs as
    /// the first process of a PID namespace of its own (`PrivatePIDs=`):
    /// the volumes' units, the VMs' backups, ISOs and uploads, the files
    /// directly in /etc and those a configuration backup puts back.
    fn in_own_pid_namespace(&self) -> bool {
        matches!(
            self,
            Command::BackupVolume { .. }
                | Command::RestoreVolume { .. }
                | Command::SwapVolume { .. }
                | Command::RemoveVolumeBackup { .. }
                | Command::SweepVolumes { .. }
                | Command::ScanVolumeBackups { .. }
                | Command::CopyVmIso { .. }
                | Command::ReceiveVmImage { .. }
                | Command::BackUpVm { .. }
                | Command::RestoreVm { .. }
                | Command::RemoveVmBackup { .. }
                | Command::PutEtcFile { .. }
                | Command::PutFiles { .. }
                | Command::SandboxUndo { .. }
        )
    }
}

/// A backup's unit notes SIGTERM and goes on until rsync or rclone, which
/// get it too, ended ([`zendiloos_agent::note_backup_unit_stopped`]): as
/// the first process of its PID namespace, its end would kill them before
/// they removed what they were writing.
fn note_terminate() -> anyhow::Result<()> {
    let mut terminate = signal(SignalKind::terminate()).context("cannot handle SIGTERM")?;
    tokio::spawn(async move {
        while terminate.recv().await.is_some() {
            zendiloos_agent::note_backup_unit_stopped();
        }
    });
    Ok(())
}

/// Ends the process at SIGTERM, as the signal does by default. The kernel
/// delivers to the first process of a PID namespace only the signals it
/// handles (its units are stopped with SIGKILL, which it always takes; a
/// SIGTERM sent by hand ends it too).
fn end_at_terminate() -> anyhow::Result<()> {
    let mut terminate = signal(SignalKind::terminate()).context("cannot handle SIGTERM")?;
    tokio::spawn(async move {
        terminate.recv().await;
        std::process::exit(128 + 15);
    });
    Ok(())
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    System,
    Files,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // The files agent overrides file permissions only on removable drives,
    // on threads of their own: every other thread, this one and each the
    // runtime starts, works without.
    let files = matches!(cli.role, RoleArg::Files) && cli.command.is_none();
    let lower = move || {
        if files && let Err(error) = lower_file_overrides() {
            // Before logging is set up; stderr reaches the journal.
            eprintln!("cannot lower the file permission override: {error}");
            std::process::exit(1);
        }
    };
    lower();
    // A copy back of a sandbox's folder mounts its checkpoint and gives up
    // mounting while the process is this one thread: every thread the
    // runtime starts afterwards has none of it.
    let undo = match &cli.command {
        Some(Command::SandboxUndo { job }) => match prepare_sandbox_undo(job) {
            Ok(prepared) => Some(prepared),
            Err(error) => not_undone(error),
        },
        _ => None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().on_thread_start(lower).build()?;
    runtime.block_on(run(cli, undo))
}

/// Says why a folder was not copied back and ends with a status that tells
/// whether anything was changed.
fn not_undone(error: NotUndone) -> ! {
    let (why, status) = error.said();
    report_sandbox_unit(Err(why));
    std::process::exit(status)
}

async fn run(cli: Cli, undo: Option<PreparedUndo>) -> anyhow::Result<()> {
    if let Some(Command::RunPackages { id, task, release, channel }) = &cli.command {
        return run_packages(&HostPaths::default(), id, task, release.as_deref(), channel.as_deref())
            .map_err(|error| anyhow::anyhow!("{error}"));
    }
    if cli.command.as_ref().is_some_and(Command::in_own_pid_namespace) {
        end_at_terminate()?;
    }
    if let Some(Command::BackupUnit { .. }) = &cli.command {
        note_terminate()?;
    }
    let volume_job = match &cli.command {
        Some(Command::BackupVolume { job }) => Some((VolumeJob::BackUp, job)),
        Some(Command::RestoreVolume { job }) => Some((VolumeJob::Restore, job)),
        Some(Command::SwapVolume { job }) => Some((VolumeJob::Swap, job)),
        Some(Command::RemoveVolumeBackup { job }) => Some((VolumeJob::RemoveBackup, job)),
        Some(Command::SweepVolumes { job }) => Some((VolumeJob::Sweep, job)),
        Some(Command::ScanVolumeBackups { job }) => Some((VolumeJob::Scan, job)),
        _ => None,
    };
    if let Some((kind, job)) = volume_job {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
        let job = job.clone();
        let done = tokio::task::spawn_blocking(move || {
            run_volume_job(kind, &job, now, &mut std::io::stdin().lock(), &mut std::io::stdout())
        })
        .await?;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    let vm_job = match &cli.command {
        Some(Command::BackUpVm { job }) => Some((VmBackupWork::BackUp, job)),
        Some(Command::RestoreVm { job }) => Some((VmBackupWork::Restore, job)),
        Some(Command::RemoveVmBackup { job }) => Some((VmBackupWork::Remove, job)),
        _ => None,
    };
    if let Some((work, job)) = vm_job {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
        let job = job.clone();
        let done =
            tokio::task::spawn_blocking(move || run_vm_backup_job(work, &job, now, &mut std::io::stdout()))
                .await?;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Command::BuildSandboxBase { job }) = &cli.command {
        let job = job.clone();
        let done = tokio::task::spawn_blocking(move || run_base_job(&job, &mut std::io::stdout())).await?;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    match &cli.command {
        Some(Command::SandboxUp { job }) => {
            if !report_sandbox_unit(sandbox_up(job)) {
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Command::SandboxDown { id }) => {
            let run = Path::new(zendiloos_agent_proto::SANDBOX_RUN);
            if !report_sandbox_unit(sandbox_down(run, id)) {
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Command::SandboxFiles { job }) => {
            if !report_sandbox_unit(sandbox_files(job)) {
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Command::SandboxUndo { .. }) => {
            let prepared = undo.context("the copy back was not prepared")?;
            if let Err(error) = tokio::task::spawn_blocking(move || sandbox_undo(prepared)).await? {
                not_undone(error);
            }
            return Ok(());
        }
        _ => {}
    }
    if let Some(Command::CopyVmIso { job }) = &cli.command {
        let job = job.clone();
        let done = tokio::task::spawn_blocking(move || run_iso_job(&job, &mut std::io::stdout())).await?;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Command::ReceiveVmImage { job }) = &cli.command {
        let job = job.clone();
        let done = tokio::task::spawn_blocking(move || {
            run_upload_job(&job, &mut std::io::stdin().lock(), &mut std::io::stdout())
        })
        .await?;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Command::BackupUnit { job }) = &cli.command {
        let done = run_backup_unit(job, &mut std::io::stdin().lock(), &mut std::io::stdout()).await;
        if !done {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Command::PutEtcFile { job }) = &cli.command {
        return run_put_etc_file(job, &mut std::io::stdin().lock())
            .map_err(|error| anyhow::anyhow!("{error}"));
    }
    if let Some(Command::DockerBridges) = &cli.command {
        let directory = zendiloos_agent::NetworkPaths::default().directory;
        let report = docker_bridges::sync(&directory, &docker_bridges::Family::debian())
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        for line in report {
            println!("{line}");
        }
        return Ok(());
    }
    if let Some(Command::PutFiles { base }) = &cli.command {
        match run_put_files(base, &mut std::io::stdin().lock()) {
            Ok(count) => {
                println!("{count} files put back");
                return Ok(());
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    if let Some(Command::ChooseBootKernel) = &cli.command {
        let said = choose_boot_kernel().map_err(|error| anyhow::anyhow!("{error}"))?;
        println!("{said}");
        return Ok(());
    }
    if let Some(Command::PowerOffDrive { disk }) = &cli.command {
        let name = DiskName::parse(disk).map_err(|_| anyhow::anyhow!("{disk:?} is no disk"))?;
        power_off_drive(&HostPaths::default(), &name).map_err(|error| anyhow::anyhow!("{error}"))?;
        println!("{disk}: powered off");
        return Ok(());
    }
    if let Some(command) = cli.command {
        let paths = HostPaths::default();
        let app = |name: &str| AppName::parse(name).map_err(|_| anyhow::anyhow!("{name:?} is no app"));
        let project =
            |name: &str| ProjectName::parse(name).map_err(|_| anyhow::anyhow!("{name:?} is no project"));
        let (name, done, outcome) = match &command {
            Command::PinShares { app: name } => (name, "pinned", pin_shares(&paths, &app(name)?)),
            Command::UnpinShares { app: name } => (name, "unpinned", unpin_shares(&paths, &app(name)?)),
            Command::PinProject { project: name } => (name, "pinned", pin_project(&paths, &project(name)?)),
            Command::UnpinProject { project: name } => {
                (name, "unpinned", unpin_project(&paths, &project(name)?))
            }
            Command::RunPackages { .. }
            | Command::PowerOffDrive { .. }
            | Command::BackupVolume { .. }
            | Command::RestoreVolume { .. }
            | Command::SwapVolume { .. }
            | Command::RemoveVolumeBackup { .. }
            | Command::SweepVolumes { .. }
            | Command::ScanVolumeBackups { .. }
            | Command::CopyVmIso { .. }
            | Command::ReceiveVmImage { .. }
            | Command::BuildSandboxBase { .. }
            | Command::SandboxUp { .. }
            | Command::SandboxDown { .. }
            | Command::SandboxFiles { .. }
            | Command::SandboxUndo { .. }
            | Command::BackUpVm { .. }
            | Command::RestoreVm { .. }
            | Command::RemoveVmBackup { .. }
            | Command::BackupUnit { .. }
            | Command::PutEtcFile { .. }
            | Command::DockerBridges
            | Command::PutFiles { .. }
            | Command::ChooseBootKernel => unreachable!("handled above"),
        };
        outcome.map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
        println!("{name}: folders of shares {done}");
        return Ok(());
    }
    let config = Config::load(cli.config.as_deref())?;
    init_logging(&config.log_filter)?;

    let passwd = std::fs::read_to_string("/etc/passwd").context("cannot read /etc/passwd")?;
    let (client_uid, client_gid) = passwd::lookup(&passwd, &config.client_user)
        .with_context(|| format!("unknown client account {:?}", config.client_user))?;
    let role = match cli.role {
        RoleArg::System => Role::System,
        RoleArg::Files => Role::Files,
    };
    let operations = Operations::new(role, &config.tools, config.storage.erasable.clone())?;
    operations.recover().await;
    let listener = listener(&config.socket, client_gid)?;

    tracing::info!(
        client = config.client_user,
        client_uid,
        role = ?role,
        version = zendiloos_agent::VERSION,
        "agent started"
    );
    serve(listener, Server::new(operations, client_uid), shutdown_requested()).await;
    tracing::info!("agent stopped");
    Ok(())
}

/// The socket systemd passed (socket activation, the normal case), or one
/// created here for `root:<client group>` with mode 0660.
fn listener(socket: &Path, client_gid: u32) -> anyhow::Result<UnixListener> {
    if let Some(inherited) = ListenFd::from_env().take_unix_listener(0)? {
        inherited.set_nonblocking(true)?;
        tracing::debug!("using the socket passed by systemd");
        return Ok(UnixListener::from_std(inherited)?);
    }
    match std::fs::remove_file(socket) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("cannot remove stale {}", socket.display()));
        }
        _ => {}
    }
    let listener = UnixListener::bind(socket).with_context(|| format!("cannot bind {}", socket.display()))?;
    std::os::unix::fs::chown(socket, None, Some(client_gid))
        .with_context(|| format!("cannot hand {} to the client group", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

fn init_logging(filter: &str) -> anyhow::Result<()> {
    zendiloos_logging::init(filter, zendiloos_logging::Format::Text)
}

/// Resolves on SIGTERM (systemd stop) or SIGINT.
async fn shutdown_requested() {
    let terminate = async {
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
}
