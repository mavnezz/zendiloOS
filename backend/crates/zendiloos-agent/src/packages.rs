//! Debian packages through apt, and zendiloOS's own releases
//! (docs/architecture.md, 4.10).
//!
//! apt writes all over the system and fetches over the network; the agent
//! has neither. So it starts a unit of its own, `zendiloos-packages.service`
//! (one at a time), which runs this binary as `run-packages <id> <task>`
//! outside the sandbox. The runner records each step in
//! `/var/lib/zendiloos-packages/run.json`, which the agent reads back; a run
//! outlives a restart of the agent or of zendiloosd, which matters when it
//! installs zendiloOS itself. An update's record goes to `update.json` as
//! well, where the runs after it (a check, a plugin installed) leave it.
//!
//! A release of zendiloOS is installed only after the runner copied its
//! package, `SHA256SUMS` and `SHA256SUMS.minisig` out of the folder
//! zendiloosd downloaded them to, checked the signature with the release key
//! the package brought along (`/usr/share/zendiloos/release-signing.pub`,
//! or one in `/etc/zendiloos`), the package's checksum, name, architecture
//! and version, and only a newer version than the installed one: an old
//! signed release cannot be brought back. Every build is signed with the
//! same key, the development build of each commit too; what the signature
//! is for is its trusted comment, `zendiloos <version>`, which must name
//! the version installed, and a build is taken only on a channel that
//! takes its kind (a development build on the development channel, a test
//! release on the test channel too).

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use zendiloos_agent_proto::{
    BootKernel, BootReason, PackageReport, PackageRun, PackageRunState, PackageTask, ReleaseChannel,
    ReleaseInstall, ReleasePackage, Response, UpgradablePackage,
};
use zendiloos_exec::{Limits, Program};

use crate::boot::{Boot, has_zfs};
use crate::operations::OperationError;
use crate::pools::HostPaths;

mod tailscale_archive;

/// The unit a run of apt goes in.
const UNIT: &str = "zendiloos-packages.service";
const STATE_FILE: &str = "run.json";
/// Kept outside tmpfiles.d: tss exists only once the VM plugin is installed.
const SWTPM_LOCALCA_CONFIG: &str = "/usr/share/zendiloos/swtpm-localca.conf";
/// The last update's record, also once other runs came after it.
const UPDATE_FILE: &str = "update.json";
/// There while systemd-resolved, which a run brought, may have switched
/// name resolution to its stub, until that is taken back
/// ([`Debian::leave_resolution_as_it_was`]).
const RESOLUTION_MARK: &str = "resolution-to-take-back";
const LIMITS: Limits = Limits { timeout: Duration::from_secs(30), max_stdout: 64 * 1024 };
/// What virtual machines need, and nothing more (see the task): swtpm
/// and its tools for a VM's TPM (Windows 11), whose state libvirt sets up
/// with swtpm_setup, and virt-firmware, which adds Microsoft's
/// certificates of 2023 to the UEFI variables for Secure Boot.
const VMS_PACKAGES: [&str; 10] = [
    "libvirt-daemon",
    "libvirt-daemon-driver-qemu",
    "libvirt-clients",
    "qemu-system-x86",
    "qemu-utils",
    "ovmf",
    "passt",
    "swtpm",
    "swtpm-tools",
    "python3-virt-firmware",
];
/// What backup tasks need: rsync, and the SSH client with ssh-keygen and
/// ssh-keyscan (most systems have it already).
const BACKUP_PACKAGES: [&str; 3] = ["rsync", "openssh-client", "rclone"];
/// What sandboxes need besides QEMU for the machine's architecture: libvirt
/// with only its QEMU driver (as for VMs, not libvirt-daemon-system, whose
/// dependencies bring libvirt's own network), virtiofsd for a sandbox's
/// folder, and mmdebstrap and mkfs.ext4 for the base image.
const SANDBOX_PACKAGES: [&str; 6] = [
    "libvirt-daemon",
    "libvirt-daemon-driver-qemu",
    "libvirt-clients",
    "virtiofsd",
    "mmdebstrap",
    "e2fsprogs",
];
/// QEMU for sandboxes on amd64, with qboot (`qemu-system-data`), the
/// firmware a sandbox starts its kernel with.
const SANDBOX_QEMU_AMD64: [&str; 2] = ["qemu-system-x86", "qemu-system-data"];
/// QEMU for sandboxes on arm64, whose `virt` machine starts a kernel
/// without firmware.
const SANDBOX_QEMU_ARM64: [&str; 1] = ["qemu-system-arm"];
/// systemd's generator that binds an SSH server to vsock port 22 when the
/// machine itself runs in a VM with a vsock device: every sandbox would
/// reach the NAS's SSH server there. Masked by the plugin's installation.
const SSH_GENERATOR: &str = "systemd/system-generators/systemd-ssh-generator";
/// The socket it makes.
const SSH_VSOCK_SOCKET: &str = "sshd-vsock.socket";
/// The list of generators zendiloOS masked, which the purge unmasks
/// (debian/zendiloos.postinst names it too).
const MASKED_GENERATORS: &str = "zendiloos/masked-generators";
/// What following a UPS needs: NUT's drivers and server, its monitor, and
/// the SNMP driver for a UPS with a network card.
const UPS_PACKAGES: [&str; 3] = ["nut-server", "nut-client", "nut-snmp"];
/// Lines of apt's output kept for a failure.
const TAIL: usize = 15;
/// The files of a release beside its package.
const SUMS: &str = "SHA256SUMS";
const SIGNATURE: &str = "SHA256SUMS.minisig";
/// Largest files of a release taken in.
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;
const MAX_SMALL: u64 = 64 * 1024;

#[derive(Debug)]
pub(crate) struct Packages {
    systemctl: Program,
    systemd_run: Program,
    paths: HostPaths,
}

impl Packages {
    pub(crate) fn new(systemctl: Program, systemd_run: Program, paths: HostPaths) -> Self {
        Self { systemctl, systemd_run, paths }
    }

    pub(crate) async fn start(
        &self,
        task: PackageTask,
        release: Option<&ReleaseInstall>,
    ) -> Result<Response, OperationError> {
        if release.is_some() && task != PackageTask::Update {
            return Err(OperationError::Refused("only an update installs a release".into()));
        }
        if let Some(release) = release {
            // Checked here too, for a refusal before anything runs; the
            // runner checks its own copy again.
            let folder = tempfile_folder()?;
            let taken = take_release(&self.paths, release, &folder);
            let _ = fs::remove_dir_all(&folder);
            taken.map_err(OperationError::Refused)?;
        }
        if self.active().await {
            return Err(OperationError::Refused("apt is busy with another run".into()));
        }
        let mut bytes = [0u8; 8];
        rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty())
            .map_err(|e| OperationError::Failed(format!("no random id: {e}")))?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let agent = self.paths.agent.to_string_lossy().into_owned();
        let unit = format!("--unit={UNIT}");
        let description = format!("--description=zendiloOS: Debian packages ({})", task.as_str());
        let mut args = vec![
            unit.as_str(),
            description.as_str(),
            "--collect",
            "--quiet",
            "--property=Type=exec",
            agent.as_str(),
            "run-packages",
            id.as_str(),
            task.as_str(),
        ];
        if let Some(release) = release {
            args.extend([release.package.as_str(), release.channel.as_str()]);
        }
        let output = zendiloos_exec::run(&self.systemd_run, &args, LIMITS).await?;
        if !output.status.success() {
            let complaint = output.stderr.trim().to_owned();
            return Err(OperationError::Failed(format!("systemd-run: {complaint}")));
        }
        Ok(Response::PackagesStarted { id })
    }

    pub(crate) async fn state(&self) -> Result<Response, OperationError> {
        let mut run = self.recorded(STATE_FILE)?;
        // Unreadable, it takes nothing from the latest run's record, which
        // the plugins' installs follow too.
        let mut update = self.recorded(UPDATE_FILE).unwrap_or_else(|error| {
            tracing::warn!(%error, "packages: the last update's record cannot be read");
            None
        });
        let unseen = |run: &mut PackageRun| {
            run.state = PackageRunState::Failed;
            run.error = Some("the run stopped before it finished (was the NAS restarted?)".into());
        };
        let going =
            |run: &Option<PackageRun>| run.as_ref().is_some_and(|run| run.state == PackageRunState::Running);
        let active = (going(&run) || going(&update)) && self.active().await;
        if !active && (going(&run) || going(&update)) {
            // The run may have ended between its record being read and its
            // unit asked about: it writes its end before its unit stops, so
            // read now, the record says how it ended (a check takes only
            // seconds, and was told as cut off with its report lost).
            run = self.recorded(STATE_FILE)?;
            update = self.recorded(UPDATE_FILE).unwrap_or_else(|error| {
                tracing::warn!(%error, "packages: the last update's record cannot be read");
                None
            });
        }
        let latest = run.as_ref().map(|run| run.id.clone());
        if let Some(run) = run.as_mut().filter(|run| run.state == PackageRunState::Running && !active) {
            unseen(run);
        }
        // An update cut off before another run started is not that run.
        if let Some(update) = update
            .as_mut()
            .filter(|update| update.state == PackageRunState::Running)
            .filter(|update| !active || latest.as_deref() != Some(update.id.as_str()))
        {
            unseen(update);
        }
        let running_kernel = Some(rustix::system::uname().release().to_string_lossy().into_owned());
        Ok(Response::Packages { run, update: update.map(Box::new), running_kernel })
    }

    /// A run as the runner recorded it in `file`, if it did.
    fn recorded(&self, file: &str) -> Result<Option<PackageRun>, OperationError> {
        let path = self.paths.packages.join(file);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|_| OperationError::Refused(format!("{} cannot be read", path.display()))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(OperationError::Read(path, error)),
        }
    }

    /// Whether a run of apt goes on now.
    pub(crate) async fn running(&self) -> bool {
        self.active().await
    }

    async fn active(&self) -> bool {
        zendiloos_exec::run(&self.systemctl, ["is-active", "--quiet", UNIT], LIMITS)
            .await
            .is_ok_and(|output| output.status.success())
    }
}

/// A folder of the agent's own in its private `/tmp`, for a first look at a
/// release.
fn tempfile_folder() -> Result<PathBuf, OperationError> {
    let mut bytes = [0u8; 8];
    rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty())
        .map_err(|e| OperationError::Failed(format!("no random name: {e}")))?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(std::env::temp_dir().join(format!("zendiloos-release-{name}")))
}

/// Debian's package tools the runner calls, where the kernels' modules lie
/// and `/etc`, and GRUB: Debian's own, or stand-ins in tests.
#[derive(Debug, Clone)]
struct Debian {
    apt_get: PathBuf,
    dpkg: PathBuf,
    dpkg_statoverride: PathBuf,
    dpkg_deb: PathBuf,
    dpkg_query: PathBuf,
    systemctl: PathBuf,
    udevadm: PathBuf,
    systemd_tmpfiles: PathBuf,
    timeout: PathBuf,
    modules: PathBuf,
    etc: PathBuf,
    /// QEMU's folder of libvirt's, where each domain keeps its state.
    libvirt_qemu: PathBuf,
    /// The units packages bring: the relay's among them.
    units: PathBuf,
    /// Tailscale's own program, there once its plugin is installed.
    tailscale: PathBuf,
    /// Where tailscaled keeps the NAS's key.
    tailscale_state: PathBuf,
    /// The key of Tailscale's archive, as zendiloOS's package brings it.
    tailscale_key: PathBuf,
    boot: Boot,
}

impl Default for Debian {
    fn default() -> Self {
        Self {
            apt_get: "/usr/bin/apt-get".into(),
            dpkg: "/usr/bin/dpkg".into(),
            dpkg_statoverride: "/usr/bin/dpkg-statoverride".into(),
            dpkg_deb: "/usr/bin/dpkg-deb".into(),
            dpkg_query: "/usr/bin/dpkg-query".into(),
            systemctl: "/usr/bin/systemctl".into(),
            udevadm: "/usr/bin/udevadm".into(),
            systemd_tmpfiles: "/usr/bin/systemd-tmpfiles".into(),
            timeout: "/usr/bin/timeout".into(),
            modules: "/lib/modules".into(),
            etc: "/etc".into(),
            libvirt_qemu: "/var/lib/libvirt/qemu".into(),
            units: "/usr/lib/systemd/system".into(),
            tailscale: "/usr/bin/tailscale".into(),
            tailscale_state: "/var/lib/tailscale".into(),
            tailscale_key: "/usr/share/zendiloos/tailscale-archive-keyring.gpg".into(),
            boot: Boot::default(),
        }
    }
}

/// `run-packages <id> <task> [<release> <channel>]`, in
/// `zendiloos-packages.service`: does the task, each step recorded.
pub fn run_packages(
    paths: &HostPaths,
    id: &str,
    task: &str,
    release: Option<&str>,
    channel: Option<&str>,
) -> Result<(), String> {
    run_with(paths, &Debian::default(), id, task, release, channel)
}

fn run_with(
    paths: &HostPaths,
    debian: &Debian,
    id: &str,
    task: &str,
    release: Option<&str>,
    channel: Option<&str>,
) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{id:?} is no run id"));
    }
    let task = PackageTask::parse(task).ok_or_else(|| format!("{task:?} is no task"))?;
    let release = match (release, channel) {
        (None, None) => None,
        (Some(name), Some(channel)) => Some(ReleaseInstall {
            package: ReleasePackage::parse(name).map_err(|_| format!("{name:?} is no release"))?,
            channel: ReleaseChannel::parse(channel).ok_or_else(|| format!("{channel:?} is no channel"))?,
        }),
        (Some(_), None) => return Err("a release is installed only for a channel".into()),
        (None, Some(_)) => return Err("a channel comes only with a release".into()),
    };
    if release.is_some() && task != PackageTask::Update {
        return Err("only an update installs a release".into());
    }
    // A run started once is never run again under its id, should its unit
    // be started anew: its record stays as it is.
    if fs::read_to_string(paths.packages.join(STATE_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<PackageRun>(&text).ok())
        .is_some_and(|recorded| recorded.id == id)
    {
        return Err(format!("the run {id} was started before"));
    }
    let mut run = PackageRun {
        id: id.to_owned(),
        task,
        state: PackageRunState::Running,
        step: if task == PackageTask::Finish { "configure" } else { "lists" }.into(),
        started_at: now(),
        finished_at: None,
        error: None,
        release: release.as_ref().map(|release| release.package.version().to_owned()),
        report: None,
    };
    record(&paths.packages, &run)?;
    let mut report = None;
    let done = debian.steps(paths, task, release.as_ref(), &mut report, |step| {
        run.step = step.to_owned();
        record(&paths.packages, &run)
    });
    run.finished_at = Some(now());
    run.state = if done.is_ok() { PackageRunState::Succeeded } else { PackageRunState::Failed };
    run.error = done.as_ref().err().cloned();
    run.report = report;
    record(&paths.packages, &run)?;
    done
}

impl Debian {
    /// The steps of `task`; `step` records each as it begins.
    fn steps(
        &self,
        paths: &HostPaths,
        task: PackageTask,
        release: Option<&ReleaseInstall>,
        report: &mut Option<PackageReport>,
        mut step: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        // apt's lists, fetched anew; what an interrupted run left half done
        // is finished first, but for a check, which changes nothing.
        // Returns the archives beside Debian's it went without.
        let lists = |step: &mut dyn FnMut(&str) -> Result<(), String>| {
            step("lists")?;
            if task != PackageTask::Check {
                self.finish_interrupted()?;
            }
            self.fetch_lists()
        };
        match task {
            PackageTask::InstallDocker => {
                lists(&mut step)?;
                step("install")?;
                self.apt(&["install", "--yes", "docker.io", "docker-compose"])
            }
            PackageTask::InstallAcme => {
                lists(&mut step)?;
                step("install")?;
                self.apt(&["install", "--yes", "acme.sh"])
            }
            PackageTask::InstallVms => {
                // The domains zendiloOS writes are a PC's (q35, OVMF): QEMU
                // and its firmware for x86 only, on amd64 only.
                let arch = run_text(&self.dpkg, &["--print-architecture"])?;
                if arch != "amd64" {
                    return Err(format!("virtual machines are not offered on {arch} yet, only on amd64"));
                }
                lists(&mut step)?;
                step("install")?;
                // Not libvirt-daemon-system: it depends on the packages
                // that bring libvirt's default network (a bridge with
                // dnsmasq and firewall rules of its own) and its network
                // filters. zendiloOS has a firewall of its own (4.12); VMs
                // reach the network through passt or a bridge of the
                // machine's. Without recommended packages for the same
                // reason: the daemon recommends every driver.
                let mut args = vec!["install", "--yes", "--no-install-recommends"];
                args.extend(VMS_PACKAGES);
                self.apt(&args)?;
                // swtpm_setup runs as tss; its local CA must let tss
                // write its lock, keys and serial number on a fresh NAS
                // and where one of those was made by root before.
                debian(&self.systemd_tmpfiles, &["--create", SWTPM_LOCALCA_CONFIG])
            }
            PackageTask::InstallSandboxes => {
                // QEMU for the machine's own architecture: a sandbox is a
                // q35 machine on amd64 and a `virt` one on arm64.
                let arch = run_text(&self.dpkg, &["--print-architecture"])?;
                let qemu: &[&str] = match arch.as_str() {
                    "amd64" => &SANDBOX_QEMU_AMD64,
                    "arm64" => &SANDBOX_QEMU_ARM64,
                    other => {
                        return Err(format!("sandboxes are not offered on {other}, only on amd64 and arm64"));
                    }
                };
                lists(&mut step)?;
                step("install")?;
                // Without recommended packages, as for VMs: libvirt's daemon
                // recommends every driver, its network's among them.
                let mut args = vec!["install", "--yes", "--no-install-recommends"];
                args.extend(SANDBOX_PACKAGES);
                args.extend(qemu);
                self.apt(&args)?;
                step("host")?;
                self.prepare_for_sandboxes()
            }
            PackageTask::InstallBackup => {
                lists(&mut step)?;
                step("install")?;
                let mut args = vec!["install", "--yes", "--no-install-recommends"];
                args.extend(BACKUP_PACKAGES);
                self.apt(&args)
            }
            PackageTask::InstallUps => {
                lists(&mut step)?;
                step("install")?;
                // Debian installs NUT switched off (MODE=none in nut.conf):
                // nothing of it does anything until a UPS is set up.
                let mut args = vec!["install", "--yes", "--no-install-recommends"];
                args.extend(UPS_PACKAGES);
                self.apt(&args)?;
                // NUT's udev rules hand a UPS on USB to its group. They
                // count for what is plugged in from now on: a UPS that was
                // there before would stay root's until pulled out and put
                // back, and the driver, which is not root, could not open
                // it. Debian's package asks udev to look again only where
                // udev has an init script, which Debian 13 no longer has.
                // Asked here instead; if that fails, the packages are
                // installed all the same.
                if let Err(error) =
                    run_text(&self.udevadm, &["trigger", "--subsystem-match=usb", "--action=change"])
                {
                    println!("udev was not asked to look at the USB devices again: {error}");
                }
                Ok(())
            }
            PackageTask::InstallTailscale => self.install_tailscale(&mut step),
            PackageTask::RemoveTailscale => self.remove_tailscale(&mut step),
            PackageTask::InstallNetworkd => {
                lists(&mut step)?;
                step("install")?;
                // Its package switches name resolution to it as soon as it
                // is configured. Where a run brought it, that is taken back:
                // also when the run failed after that, or taking it back
                // did, and so at the next try, though the package is
                // installed by then. One there before is left as it is.
                let mark = paths.packages.join(RESOLUTION_MARK);
                if !self.installed("systemd-resolved") {
                    fs::write(&mark, b"").map_err(|e| format!("{}: {e}", mark.display()))?;
                }
                let installed = self.apt(&["install", "--yes", "systemd-resolved"]);
                let taken_back = if fs::symlink_metadata(&mark).is_ok() {
                    step("network")?;
                    self.leave_resolution_as_it_was()
                        .and_then(|()| fs::remove_file(&mark).map_err(|e| format!("{}: {e}", mark.display())))
                } else {
                    Ok(())
                };
                installed.and(taken_back)
            }
            PackageTask::Check => {
                let skipped_archives = lists(&mut step)?;
                *report = Some(PackageReport { skipped_archives, ..self.host_report()? });
                Ok(())
            }
            PackageTask::Update => {
                // A package for another machine is refused before anything
                // runs; install_release looks inside it too.
                if let Some(release) = release {
                    self.for_this_machine(&release.package)?;
                }
                let skipped_archives = lists(&mut step)?;
                step("debian")?;
                self.started_safely(self.apt(&["--with-new-pkgs", "--yes", "upgrade"]))?;
                if let Some(release) = release {
                    step("zendiloos")?;
                    self.install_release(paths, release)?;
                }
                step("modules")?;
                let checked = PackageReport { skipped_archives, ..self.host_report()? };
                *report = Some(checked.clone());
                zfs_checked(&checked)
            }
            PackageTask::Finish => {
                // Nothing fetched: what was unpacked is configured, and apt
                // completes what is missing from the lists it has.
                step("configure")?;
                self.started_safely(self.finish_interrupted())?;
                step("repair")?;
                self.started_safely(self.apt(&["--fix-broken", "--yes", "install"]))?;
                step("modules")?;
                let checked = self.host_report()?;
                *report = Some(checked.clone());
                if checked.interrupted {
                    return Err(
                        "dpkg still lists packages it did not finish (`dpkg --audit` names them)".into()
                    );
                }
                zfs_checked(&checked)
            }
        }
    }
}

impl Debian {
    /// What apt or dpkg did, after GRUB was set to start a kernel with its
    /// ZFS module should it have failed: a kernel's package fails to be
    /// configured when DKMS cannot build ZFS for it (its hooks, GRUB's and
    /// zendiloOS's, then never run), and GRUB's configuration may list the
    /// kernel all the same once something else writes it.
    fn started_safely(&self, done: Result<(), String>) -> Result<(), String> {
        if done.is_err() {
            println!("{}", crate::boot::said(&self.boot.choose()));
        }
        done
    }
}

/// Fails the run if the ZFS module is missing for the newest kernel,
/// saying whether the NAS keeps starting one that has it.
fn zfs_checked(report: &PackageReport) -> Result<(), String> {
    if report.zfs_ready {
        return Ok(());
    }
    let kernel = report.newest_kernel.clone().unwrap_or_default();
    let build = format!("`dkms autoinstall -k {kernel}` builds it (the kernel's headers are needed)");
    match &report.boot {
        Some(BootKernel { kernel: Some(started), reason: BootReason::NewestLacksZfs, .. }) => Err(format!(
            "the ZFS module is missing for kernel {kernel}: the NAS keeps starting {started}, which has it, \
             until it is built. {build}."
        )),
        _ => Err(format!(
            "the ZFS module is missing for kernel {kernel}: do not restart; the pools would not be found. {build}."
        )),
    }
}

impl Debian {
    /// What the host needs for sandboxes besides their packages
    /// (docs/architecture.md, 4.17), each step done again harmlessly:
    ///
    /// - QEMU's folder of libvirt's (`/var/lib/libvirt/qemu`, 0750 in
    ///   Debian) becomes 0751: each sandbox's QEMU runs as an account of its
    ///   own, which must pass through it to its domain's folder, without
    ///   listing the others. A `dpkg-statoverride` keeps the mode through
    ///   the package's upgrades; one an administrator set stays as it is.
    /// - systemd's SSH generator is masked (a link to `/dev/null`, unless
    ///   something is in its place), so only the relay listens on vsock,
    ///   and noted for the purge, as the package notes its own mask.
    /// - The relay's unit is enabled and started where the package brought
    ///   it: built and shipped apart from the plugin (4.18), it may be
    ///   missing from a package built before it.
    fn prepare_for_sandboxes(&self) -> Result<(), String> {
        let qemu = self.libvirt_qemu.to_string_lossy().into_owned();
        if run_text(&self.dpkg_statoverride, &["--list", &qemu]).is_err() {
            let folder = fs::metadata(&self.libvirt_qemu).map_err(|e| format!("{qemu}: {e}"))?;
            use std::os::unix::fs::MetadataExt;
            let (owner, group) = (format!("#{}", folder.uid()), format!("#{}", folder.gid()));
            debian(&self.dpkg_statoverride, &["--update", "--add", &owner, &group, "0751", &qemu])?;
        } else {
            println!("{qemu} keeps the mode a statoverride gives it");
        }

        let generator = self.etc.join(SSH_GENERATOR);
        if fs::symlink_metadata(&generator).is_err() {
            if let Some(folder) = generator.parent() {
                fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
            }
            std::os::unix::fs::symlink("/dev/null", &generator)
                .map_err(|e| format!("{}: {e}", generator.display()))?;
            let marker = self.etc.join(MASKED_GENERATORS);
            if let Some(folder) = marker.parent() {
                fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
            }
            let mut listed = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&marker)
                .map_err(|e| format!("{}: {e}", marker.display()))?;
            writeln!(listed, "/etc/{SSH_GENERATOR}").map_err(|e| format!("{}: {e}", marker.display()))?;
            debian(&self.systemctl, &["daemon-reload"])?;
            // What the generator made in this boot already goes too.
            if let Err(error) = run_text(&self.systemctl, &["stop", SSH_VSOCK_SOCKET]) {
                println!("{SSH_VSOCK_SOCKET} was not stopped: {error}");
            }
        }

        let relay = zendiloos_agent_proto::SANDBOX_RELAY_UNIT;
        if self.units.join(relay).exists() {
            debian(&self.systemctl, &["enable", "--now", relay])
        } else {
            println!("{relay} is not installed: this package does not bring the relay yet");
            Ok(())
        }
    }

    /// Whether dpkg has `package` installed.
    fn installed(&self, package: &str) -> bool {
        run_text(&self.dpkg_query, &["--show", "--showformat=${Status}", package])
            .is_ok_and(|status| status.ends_with(" installed"))
    }

    /// Installing systemd-resolved switches name resolution to it at once:
    /// its package enables and starts it and moves `/etc/resolv.conf` aside
    /// (`.resolv.conf.systemd-resolved.bak`) for a link to its stub. While
    /// ifupdown still manages the network nothing tells it the name
    /// servers (Debian's has none of its own), so it goes back to how it
    /// was, the file first, so that names resolve again whatever stopping
    /// it does; taking the network over switches it on. Where
    /// systemd-networkd manages the network by now, it tells
    /// systemd-resolved the name servers: left as it is.
    fn leave_resolution_as_it_was(&self) -> Result<(), String> {
        if run_text(&self.systemctl, &["is-enabled", "systemd-networkd.service"])
            .is_ok_and(|state| state == "enabled")
        {
            return Ok(());
        }
        let resolv_conf = self.etc.join("resolv.conf");
        let moved = self.etc.join(".resolv.conf.systemd-resolved.bak");
        let stub = fs::read_link(&resolv_conf)
            .is_ok_and(|target| target.ends_with("run/systemd/resolve/stub-resolv.conf"));
        let back = if stub && fs::symlink_metadata(&moved).is_ok() {
            fs::rename(&moved, &resolv_conf).map_err(|e| format!("{}: {e}", resolv_conf.display()))
        } else {
            Ok(())
        };
        let stopped = debian(&self.systemctl, &["disable", "--now", "systemd-resolved.service"]);
        back.and(stopped)
    }

    /// The machine's architecture, which the package's name must name.
    fn for_this_machine(&self, release: &ReleasePackage) -> Result<String, String> {
        let arch = run_text(&self.dpkg, &["--print-architecture"])?;
        if release.arch() != arch {
            return Err(format!("the release's package is for {}, this machine is {arch}", release.arch()));
        }
        Ok(arch)
    }

    /// Copies the release out of the download folder, checks it and
    /// installs it.
    fn install_release(&self, paths: &HostPaths, install: &ReleaseInstall) -> Result<(), String> {
        let folder = paths.packages.join("release");
        let package = take_release(paths, install, &folder)?;
        let release = &install.package;
        let field = |name: &str| -> Result<String, String> {
            let output = Command::new(&self.dpkg_deb)
                .args(["--field"])
                .arg(&package)
                .arg(name)
                .output()
                .map_err(|e| format!("dpkg-deb: {e}"))?;
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        };
        if field("Package")? != "zendiloos" {
            return Err("the release's package is not zendiloos".into());
        }
        if field("Version")? != release.version() {
            return Err("the release's package has another version than its name says".into());
        }
        // A release holds a package for each architecture, all of them in
        // the signed checksums: the one for this machine, by its name (what
        // the checksums list) and by what it says itself.
        let arch = self.for_this_machine(release)?;
        if field("Architecture")? != arch {
            return Err(format!("the release's package is not for {arch}"));
        }
        let installed = run_text(&self.dpkg_query, &["--show", "--showformat=${Version}", "zendiloos"])
            .unwrap_or_default();
        if !installed.is_empty() && !self.newer(release.version(), &installed)? {
            return Err(format!("{} is not newer than {installed}, which is installed", release.version()));
        }
        self.apt(&["install", "--yes", &package.to_string_lossy()])
    }
}

/// Copies the release's three files from the download folder into `folder`
/// (made anew, root's only), never through a link, and checks that the
/// channel takes the build, the signature, that it was made for this
/// version and the package's checksum. Returns the copied package.
fn take_release(paths: &HostPaths, install: &ReleaseInstall, folder: &Path) -> Result<PathBuf, String> {
    let release = &install.package;
    let (kind, channel) = (release.kind(), install.channel);
    if !channel.takes(kind) {
        let build = match kind {
            ReleaseChannel::Stable => "a release",
            ReleaseChannel::Test => "a test release",
            ReleaseChannel::Development => "a development build",
        };
        return Err(format!(
            "{} is {build}, which the {} channel does not take",
            release.version(),
            channel.as_str()
        ));
    }
    let key = release_key(paths)?;
    let _ = fs::remove_dir_all(folder);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(folder)
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    let spool = &paths.update_spool;
    let sums = copy_plain(&spool.join(SUMS), &folder.join(SUMS), MAX_SMALL)?;
    let signature = copy_plain(&spool.join(SIGNATURE), &folder.join(SIGNATURE), MAX_SMALL)?;
    let package = folder.join(release.as_str());
    copy_plain(&spool.join(release.as_str()), &package, MAX_PACKAGE)?;
    let signature = minisign_verify::Signature::decode(&String::from_utf8_lossy(&signature))
        .map_err(|_| "the release's signature cannot be read".to_owned())?;
    key.verify(&sums, &signature, false)
        .map_err(|_| "the release's signature does not match its key".to_owned())?;
    // Signed too: which build the signature was made for (CI signs with
    // `-t "zendiloos <version>"`); it must be the one installed.
    let meant = format!("zendiloos {}", release.version());
    if signature.trusted_comment() != meant {
        return Err(format!(
            "the release's signature is for {:?}, not for {meant:?}",
            signature.trusted_comment()
        ));
    }
    let expected = String::from_utf8_lossy(&sums)
        .lines()
        .find_map(|line| {
            let (sum, name) = line.split_once(char::is_whitespace)?;
            (name.trim_start().trim_start_matches('*') == release.as_str()).then(|| sum.to_ascii_lowercase())
        })
        .ok_or_else(|| format!("{SUMS} does not list {}", release.as_str()))?;
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(&package).map_err(|e| format!("{}: {e}", package.display()))?;
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = file.read(&mut buffer).map_err(|e| format!("{}: {e}", package.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected {
        return Err(format!("the checksum of {} does not match", release.as_str()));
    }
    Ok(package)
}

/// The key releases are signed with: one in `/etc/zendiloos` replaces the
/// one the package brought along.
fn release_key(paths: &HostPaths) -> Result<minisign_verify::PublicKey, String> {
    let file = paths
        .release_keys
        .iter()
        .find(|path| path.exists())
        .ok_or("there is no key to check releases with; this build of zendiloOS takes no updates")?;
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    minisign_verify::PublicKey::decode(&text)
        .or_else(|_| minisign_verify::PublicKey::from_base64(text.trim()))
        .map_err(|_| format!("{} holds no minisign key", file.display()))
}

/// Copies a regular file, never through a link, of at most `max` bytes;
/// returns the content of small ones.
fn copy_plain(from: &Path, to: &Path, max: u64) -> Result<Vec<u8>, String> {
    // Not through a link, and a FIFO put in the download folder opens at
    // once (and is refused below) rather than waiting for a writer.
    let mut source = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(from)
        .map_err(|e| format!("{}: {e}", from.display()))?;
    let metadata = source.metadata().map_err(|e| format!("{}: {e}", from.display()))?;
    if !metadata.is_file() || metadata.len() > max {
        return Err(format!("{} is no file of the release", from.display()));
    }
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    let mut kept = Vec::new();
    let copied = std::io::copy(&mut (&mut source).take(max + 1), &mut target)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    if copied > max {
        return Err(format!("{} is too large", from.display()));
    }
    if max <= MAX_SMALL {
        kept = fs::read(to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(kept)
}

impl Debian {
    /// What an upgrade would bring now, which kernel runs, which is newest,
    /// whether ZFS is built for it, and whether dpkg left packages half
    /// done.
    fn host_report(&self) -> Result<PackageReport, String> {
        let interrupted = self.interrupted()?;
        let output = Command::new(&self.apt_get)
            .args(["--simulate", "--quiet", "-o", "Debug::NoLocking=1", "--with-new-pkgs", "upgrade"])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("apt-get cannot be started: {e}"))?;
        // With packages half installed apt may see nothing to upgrade, or
        // refuse to plan: finishing the update comes first either way.
        let upgradable = if output.status.success() {
            String::from_utf8_lossy(&output.stdout).lines().filter_map(upgradable).collect()
        } else if interrupted {
            Vec::new()
        } else {
            return Err(format!("apt-get --simulate upgrade failed ({})", output.status));
        };
        let running_kernel = rustix::system::uname().release().to_string_lossy().into_owned();
        let newest_kernel = self.newest_kernel(&self.modules, &self.boot.boot)?;
        let zfs_ready = newest_kernel.as_deref().is_none_or(|kernel| has_zfs(&self.modules.join(kernel)));
        // Chosen at every look, a check's too: the kernels may have changed
        // since (installed by hand, a module built by hand), and the page
        // says which one starts.
        let boot = Some(self.boot.choose());
        Ok(PackageReport {
            upgradable,
            running_kernel,
            newest_kernel,
            zfs_ready,
            interrupted,
            boot,
            skipped_archives: Vec::new(),
        })
    }

    /// Whether dpkg left packages unpacked, half installed or half
    /// configured, or with triggers waiting: `dpkg --audit` lists them (an
    /// update cut off, by a power cut while DKMS built ZFS, say), and says
    /// nothing otherwise.
    fn interrupted(&self) -> Result<bool, String> {
        let output = Command::new(&self.dpkg)
            .arg("--audit")
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("dpkg cannot be started: {e}"))?;
        Ok(audit_lists_something(&output.stdout))
    }

    /// The newest kernel that can start, by dpkg's order of versions: with
    /// its modules, and its image in `boot` where GRUB's configuration finds
    /// it. A kernel's package removed can leave its modules behind (Debian's
    /// kernels from 7.x come as `linux-image`, `linux-binary` and
    /// `linux-modules`, and removing the first keeps the others), which
    /// start nothing and need no ZFS.
    fn newest_kernel(&self, modules: &Path, boot: &Path) -> Result<Option<String>, String> {
        let entries = match fs::read_dir(modules) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", modules.display())),
        };
        let mut newest: Option<String> = None;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.path().join("modules.dep").exists() && !entry.path().join("kernel").is_dir() {
                continue;
            }
            if !boot.join(format!("vmlinuz-{name}")).exists() {
                continue;
            }
            newest = match newest {
                Some(current) if !self.newer(&name, &current)? => Some(current),
                _ => Some(name),
            };
        }
        Ok(newest)
    }

    /// `a` is a newer version than `b`, as dpkg orders them.
    fn newer(&self, a: &str, b: &str) -> Result<bool, String> {
        crate::boot::newer(&self.dpkg, a, b)
    }

    /// Finishes what an interrupted apt or dpkg left half done (a restart
    /// in the middle of an update): until then every run of apt fails with
    /// "dpkg was interrupted". Nothing to do is quick.
    fn finish_interrupted(&self) -> Result<(), String> {
        debian(&self.dpkg, &["--force-confdef", "--force-confold", "--configure", "-a"])
    }

    /// `apt-get` without questions, keeping changed configuration files,
    /// waiting up to ten minutes for another apt to finish. Its output goes
    /// to the journal; the last lines of a failure into the error.
    ///
    /// needrestart (which `docker.io` recommends) stays out of it: it would
    /// restart this very unit once an update replaces this binary, and
    /// Docker with every app after a library's update. Services restart as
    /// their own packages say, as on a Debian without needrestart.
    fn apt(&self, args: &[&str]) -> Result<(), String> {
        let mut all = vec!["--quiet", "-o", "DPkg::Lock::Timeout=600"];
        all.extend(["-o", "Dpkg::Options::=--force-confdef", "-o", "Dpkg::Options::=--force-confold"]);
        all.extend_from_slice(args);
        debian(&self.apt_get, &all)
    }
}

/// What `dpkg --audit` printed names packages: it prints nothing when all
/// is well, whatever its exit status says.
fn audit_lists_something(printed: &[u8]) -> bool {
    !String::from_utf8_lossy(printed).trim().is_empty()
}

/// One line of `apt-get --simulate`: `Inst openssl [3.5.1-1] (3.5.4-1
/// Debian-Security:13/stable-security [amd64])`.
fn upgradable(line: &str) -> Option<UpgradablePackage> {
    let rest = line.strip_prefix("Inst ")?;
    let (name, rest) = rest.split_once(' ')?;
    let (from, rest) = match rest.strip_prefix('[') {
        Some(rest) => {
            let (from, rest) = rest.split_once("] ")?;
            (Some(from.to_owned()), rest)
        }
        None => (None, rest),
    };
    let inside = rest.strip_prefix('(')?;
    let to = inside.split_whitespace().next()?.to_owned();
    let security = inside.to_ascii_lowercase().contains("security");
    Some(UpgradablePackage { name: name.to_owned(), from, to, security })
}

fn run_text(program: &Path, args: &[&str]) -> Result<String, String> {
    let output =
        Command::new(program).args(args).output().map_err(|e| format!("{}: {e}", program.display()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(format!("{} failed ({})", program.display(), output.status))
    }
}

/// Runs apt-get or dpkg without asking anything; prints what it said.
fn debian(program: &Path, args: &[&str]) -> Result<(), String> {
    let name = program.file_name().map_or_else(|| program.to_string_lossy(), |name| name.to_string_lossy());
    // `apt-get upgrade`: the first word that is no option nor its value.
    let action =
        args.iter().find(|arg| !arg.starts_with('-') && !arg.contains('=')).map(|arg| format!(" {arg}"));
    let output = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("APT_LISTCHANGES_FRONTEND", "none")
        .env("NEEDRESTART_SUSPEND", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{name} cannot be started: {e}"))?;
    let text =
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    print!("{text}");
    if output.status.success() {
        return Ok(());
    }
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(TAIL)..].join("\n");
    Err(format!("{name}{} failed ({}):\n{tail}", action.unwrap_or_default(), output.status))
}

/// Writes the run's state, readable by everyone, replacing the last; an
/// update's also as the last update's.
fn record(folder: &Path, run: &PackageRun) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o755).create(folder) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{}: {error}", folder.display())),
    }
    let text = serde_json::to_string_pretty(run).map_err(|e| e.to_string())?;
    let files: &[&str] = if run.task.updates() { &[STATE_FILE, UPDATE_FILE] } else { &[STATE_FILE] };
    for name in files {
        let path = folder.join(name);
        let temporary = folder.join(format!("{name}.new"));
        let written = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o644)
                .open(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        })();
        written.map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs().try_into().unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(task: PackageTask) -> PackageRun {
        PackageRun {
            id: "ab12".into(),
            task,
            state: PackageRunState::Running,
            step: "install".into(),
            started_at: 1,
            finished_at: None,
            error: None,
            release: None,
            report: None,
        }
    }

    #[test]
    fn a_fifo_in_the_download_folder_is_refused_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let fifo = folder.path().join("zendiloos_9.9.9_amd64.deb");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let target = folder.path().join("copy");
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(copy_plain(&fifo, &target, 1024));
        });
        let copied = waited.recv_timeout(std::time::Duration::from_secs(5)).expect("it waited for a writer");
        assert!(copied.unwrap_err().contains("no file of the release"));
    }
    #[test]
    fn a_run_is_recorded_for_the_agent_to_read() {
        let folder = tempfile::tempdir().unwrap();
        let run = run(PackageTask::InstallDocker);
        record(folder.path(), &run).unwrap();
        let read: PackageRun =
            serde_json::from_str(&fs::read_to_string(folder.path().join(STATE_FILE)).unwrap()).unwrap();
        assert_eq!(read, run);
    }

    #[test]
    fn a_run_is_never_run_twice() {
        let folder = tempfile::tempdir().unwrap();
        let paths = HostPaths { packages: folder.path().to_owned(), ..HostPaths::default() };
        let mut recorded = run(PackageTask::Update);
        recorded.state = PackageRunState::Succeeded;
        record(folder.path(), &recorded).unwrap();
        let again = run_packages(&paths, "ab12", "update", None, None).unwrap_err();
        assert!(again.contains("started before"), "{again}");
        let kept: PackageRun =
            serde_json::from_str(&fs::read_to_string(folder.path().join(STATE_FILE)).unwrap()).unwrap();
        assert_eq!(kept.state, PackageRunState::Succeeded);
    }

    #[test]
    fn only_hex_ids_known_tasks_and_release_names_run() {
        let paths =
            HostPaths { packages: std::env::temp_dir().join("zendiloos-never"), ..HostPaths::default() };
        let run = |task, release, channel| run_packages(&paths, "ab12", task, release, channel).unwrap_err();
        let name = Some("zendiloos_1.0_amd64.deb");
        assert!(
            run_packages(&paths, "../x", "install-docker", None, None).unwrap_err().contains("no run id")
        );
        assert!(run("rm-rf", None, None).contains("no task"));
        assert!(run("update", Some("../etc/shadow"), Some("stable")).contains("no release"));
        assert!(run("install-docker", name, Some("stable")).contains("only an update"));
        assert!(run("update", name, Some("nightly")).contains("no channel"));
        assert!(run("update", name, None).contains("only for a channel"));
        assert!(run("update", None, Some("stable")).contains("only with a release"));
    }

    #[test]
    fn apt_tells_what_an_upgrade_brings() {
        let lines = "NOTE: This is only a simulation!\n\
            Inst openssl [3.5.1-1] (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])\n\
            Inst linux-image-6.12.57+deb13-amd64 (6.12.57-1 Debian:13.2/stable [amd64])\n\
            Conf openssl (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])\n";
        let found: Vec<UpgradablePackage> = lines.lines().filter_map(upgradable).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].from.as_deref(), Some("3.5.1-1"));
        assert_eq!(found[0].to, "3.5.4-1~deb13u1");
        assert!(found[0].security);
        assert_eq!(found[1].name, "linux-image-6.12.57+deb13-amd64");
        assert_eq!(found[1].from, None);
        assert!(!found[1].security);
    }

    #[test]
    fn dpkg_tells_of_an_update_it_did_not_finish() {
        let half = "The following packages are only half configured, probably due to problems\n\
            configuring them the first time.  The configuration should be retried using\n\
            dpkg --configure <package> or the configure menu option in dselect:\n \
            zfs-dkms             OpenZFS filesystem kernel modules for Linux\n";
        assert!(audit_lists_something(half.as_bytes()));
        assert!(!audit_lists_something(b""));
        assert!(!audit_lists_something(b"\n"));
        assert_eq!(
            fs::metadata("/usr/bin/dpkg").is_ok(),
            Debian::default().interrupted().is_ok(),
            "dpkg answers where it is"
        );
    }

    #[test]
    fn finishing_an_update_is_kept_as_the_last_update_and_installs_no_release() {
        let folder = tempfile::tempdir().unwrap();
        let finish = run(PackageTask::Finish);
        record(folder.path(), &finish).unwrap();
        let kept: PackageRun =
            serde_json::from_str(&fs::read_to_string(folder.path().join(UPDATE_FILE)).unwrap()).unwrap();
        assert_eq!(kept, finish);
        let paths = HostPaths { packages: folder.path().join("never"), ..HostPaths::default() };
        let release = run_packages(&paths, "ab12", "finish", Some("zendiloos_1.0_amd64.deb"), Some("stable"));
        assert!(release.unwrap_err().contains("only an update"));
    }

    /// Debian's tools as scripts in `root`, each writing its call to
    /// `debian.log`: `apt-get --simulate` brings openssl (and fails while
    /// `simulate-fails` is there), every other apt-get fails while
    /// `apt-fails` is there; `dpkg --audit` prints `audit` while it is
    /// there, `dpkg --configure -a` removes it (unless `stays` is there,
    /// or fails while `configure-fails` is); the machine is amd64, or what
    /// `arch` says; `dpkg-deb` reads a zendiloos 9.9.9 for amd64 (or what
    /// `package-arch` says), `dpkg-query` knows no zendiloos. One kernel, with
    /// ZFS built for it, which GRUB lists (`crate::boot`'s machine).
    fn fake_debian(root: &Path) -> Debian {
        let log = root.join("debian.log");
        let script = |name: &str, body: &str| {
            let path = root.join(name);
            fs::write(
                &path,
                format!("#!/bin/sh\necho \"{name} $*\" >> {}\nR={}\n{body}\n", log.display(), root.display()),
            )
            .unwrap();
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            path
        };
        let apt_get = script(
            "apt-get",
            "case \"$*\" in\n\
             *--simulate*) [ -e $R/simulate-fails ] && exit 100\n\
               echo 'Inst openssl [3.5.1-1] (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])' ;;\n\
             *install*systemd-resolved) [ -e $R/install-fails ] && { echo 'E: Sub-process /usr/bin/dpkg returned an error code (1)' >&2; exit 100; } ;;\n\
             *update) echo 'Hit:1 https://pkgs.tailscale.com/stable/debian trixie InRelease'\n\
               case \"$*\" in *Error-Mode=any*)\n\
               [ -e $R/tailscale-archive-fails ] && grep -qs 'Enabled: yes' $R/etc/apt/sources.list.d/*.sources \\\n\
               && { echo 'E: Failed to fetch https://pkgs.tailscale.com/stable/debian/dists/trixie/InRelease' >&2; exit 100; }\n\
               [ -e $R/mirror-lags ] && { echo 'E: Failed to fetch https://deb.debian.org/debian' >&2; exit 100; } ;;\n\
               esac\n\
               [ -e $R/apt-fails ] && { echo 'E: Unable to fetch some archives' >&2; exit 100; } ;;\n\
             *) [ -e $R/apt-fails ] && { echo 'E: Unable to fetch some archives' >&2; exit 100; } ;;\n\
             esac\nexit 0",
        );
        let dpkg = script(
            "dpkg",
            "case \"$*\" in\n\
             --audit) [ -e $R/audit ] && cat $R/audit ;;\n\
             *--configure*) [ -e $R/configure-fails ] && { echo 'dpkg: error processing package zfs-dkms' >&2; exit 1; }\n\
               [ -e $R/stays ] || rm -f $R/audit ;;\n\
             --print-architecture) cat $R/arch 2>/dev/null || echo amd64 ;;\n\
             --compare-versions*) [ \"$2\" != \"$4\" ] && \\\n\
               [ \"$(printf '%s\\n%s\\n' \"$2\" \"$4\" | sort -V | tail -n 1)\" = \"$2\" ] && exit 0; exit 1 ;;\n\
             esac\nexit 0",
        );
        let dpkg_deb = script(
            "dpkg-deb",
            "case \"$3\" in Package) echo zendiloos ;; Version) echo 9.9.9 ;;\n\
             Architecture) cat $R/package-arch 2>/dev/null || echo amd64 ;; esac",
        );
        let dpkg_query = script("dpkg-query", "[ -e $R/resolved-installed ] && echo 'install ok installed'");
        let systemctl = script(
            "systemctl",
            "case \"$*\" in\n\
             'is-enabled systemd-networkd.service') [ -e $R/networkd-enabled ] && { echo enabled; exit 0; }; echo disabled; exit 1 ;;\n\
             disable*) [ -e $R/disable-fails ] && exit 1 ;;\n\
             esac\nexit 0",
        );
        let udevadm = script("udevadm", "[ -e $R/udev-fails ] && exit 1; exit 0");
        // Knows of no statoverride, unless `statoverride` is there.
        let dpkg_statoverride = script(
            "dpkg-statoverride",
            "case \"$1\" in --list) [ -e $R/statoverride ] && { cat $R/statoverride; exit 0; }; exit 1 ;; esac\nexit 0",
        );
        let libvirt_qemu = root.join("libvirt-qemu");
        fs::create_dir_all(&libvirt_qemu).unwrap();
        let units = root.join("units");
        fs::create_dir_all(&units).unwrap();
        let systemd_tmpfiles = script(
            "systemd-tmpfiles",
            "[ -e $R/swtpm-permissions-fail ] && { echo 'cannot prepare the TPM CA' >&2; exit 1; }; exit 0",
        );
        let timeout = script("timeout", "shift; exec \"$@\"");
        let tailscale = script("tailscale", "[ -e $R/logout-fails ] && exit 1; exit 0");
        let tailscale_key = root.join("tailscale-archive-keyring.gpg");
        fs::write(&tailscale_key, "the archive's key").unwrap();
        let kernel = "6.12.57+deb13-amd64";
        let boot = crate::boot::tests::machine(root, &[kernel], &[kernel]);
        let modules = boot.modules.clone();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        Debian {
            apt_get,
            dpkg,
            dpkg_statoverride,
            dpkg_deb,
            dpkg_query,
            systemctl,
            udevadm,
            systemd_tmpfiles,
            modules,
            etc,
            libvirt_qemu,
            units,
            timeout,
            tailscale,
            tailscale_state: root.join("tailscale-state"),
            tailscale_key,
            boot,
        }
    }

    /// A NAS of fake tools in `root`, with the release 9.9.9 downloaded.
    pub(super) fn host(root: &Path) -> (HostPaths, Debian) {
        let spool = root.join("spool");
        fs::create_dir_all(&spool).unwrap();
        fs::write(root.join("release.pub"), KEY).unwrap();
        fs::write(spool.join("zendiloos_9.9.9_amd64.deb"), PACKAGE).unwrap();
        fs::write(spool.join(SUMS), SIGNED_SUMS).unwrap();
        fs::write(spool.join(SIGNATURE), SIGNED).unwrap();
        let paths = HostPaths {
            packages: root.join("state"),
            update_spool: spool,
            release_keys: vec![root.join("release.pub")],
            ..HostPaths::default()
        };
        (paths, fake_debian(root))
    }

    pub(super) fn called(root: &Path) -> Vec<String> {
        fs::read_to_string(root.join("debian.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    pub(super) fn recorded(paths: &HostPaths, file: &str) -> PackageRun {
        serde_json::from_str(&fs::read_to_string(paths.packages.join(file)).unwrap()).unwrap()
    }

    #[test]
    fn an_update_installs_debians_packages_then_the_signed_release_then_looks_at_zfs() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let release = Some("zendiloos_9.9.9_amd64.deb");
        run_with(&paths, &debian, "ab01", "update", release, Some("stable")).unwrap();

        let calls = called(root.path());
        let apt: Vec<&str> = calls
            .iter()
            .filter(|call| call.starts_with("apt-get"))
            .map(|call| call.rsplit(" -o ").next().unwrap())
            .collect();
        assert_eq!(apt.len(), 4, "{calls:?}");
        assert!(apt[0].ends_with("update") && apt[1].ends_with("--with-new-pkgs --yes upgrade"), "{apt:?}");
        assert!(apt[2].contains("install --yes") && apt[2].ends_with("release/zendiloos_9.9.9_amd64.deb"));
        assert!(apt[3].ends_with("Debug::NoLocking=1 --with-new-pkgs upgrade"), "a simulated one: {apt:?}");
        assert_eq!(calls[0], "dpkg --print-architecture", "the package is this machine's");
        assert!(
            calls[1].starts_with("dpkg") && calls[1].ends_with("--configure -a"),
            "what was cut off first"
        );
        let run = recorded(&paths, STATE_FILE);
        assert_eq!(
            (run.state, run.step.as_str(), run.release.as_deref()),
            (PackageRunState::Succeeded, "modules", Some("9.9.9"))
        );
        let report = run.report.clone().unwrap();
        assert_eq!(report.upgradable.len(), 1);
        assert!(report.zfs_ready && !report.interrupted);
        assert_eq!(report.newest_kernel.as_deref(), Some("6.12.57+deb13-amd64"));
        assert_eq!(recorded(&paths, UPDATE_FILE), run, "kept as the last update");

        // Without ZFS for the new kernel, it fails saying what to do.
        fs::remove_file(root.path().join("modules/6.12.57+deb13-amd64/updates/dkms/zfs.ko.xz")).unwrap();
        let missing = run_with(&paths, &debian, "ab02", "update", None, None).unwrap_err();
        assert!(missing.contains("ZFS module is missing for kernel 6.12.57+deb13-amd64"), "{missing}");
        assert_eq!(recorded(&paths, UPDATE_FILE).state, PackageRunState::Failed);
    }

    #[test]
    fn a_package_for_another_architecture_is_never_installed() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let release = Some("zendiloos_9.9.9_amd64.deb");
        let installed_it = || {
            called(root.path())
                .iter()
                .any(|call| call.starts_with("apt-get") && call.contains("release/zendiloos_"))
        };

        // On an arm64 NAS, the release's amd64 package, signed and listed
        // as it is, is not its own.
        fs::write(root.path().join("arch"), "arm64\n").unwrap();
        let refused = run_with(&paths, &debian, "ab01", "update", release, Some("stable")).unwrap_err();
        assert!(refused.contains("is for amd64, this machine is arm64"), "{refused}");
        assert!(!called(root.path()).iter().any(|call| call.starts_with("apt-get")), "before anything ran");

        // Named for amd64, but built for arm64.
        fs::remove_file(root.path().join("arch")).unwrap();
        fs::write(root.path().join("package-arch"), "arm64\n").unwrap();
        let refused = run_with(&paths, &debian, "ab02", "update", release, Some("stable")).unwrap_err();
        assert!(refused.contains("not for amd64"), "{refused}");
        assert!(!installed_it());
        assert_eq!(recorded(&paths, UPDATE_FILE).state, PackageRunState::Failed);
    }

    #[test]
    fn a_new_kernel_without_zfs_is_not_started_and_the_run_says_so() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let (old, new) = ("6.12.57+deb13-amd64", "6.12.63+deb13-amd64");
        // The upgrade brought a kernel DKMS could not build ZFS for; GRUB
        // lists it first.
        crate::boot::tests::machine(root.path(), &[new, old], &[old]);
        let failed = run_with(&paths, &debian, "ab01", "update", None, None).unwrap_err();
        assert!(
            failed.contains(&format!("missing for kernel {new}"))
                && failed.contains(&format!("keeps starting {old}")),
            "{failed}"
        );
        let report = recorded(&paths, UPDATE_FILE).report.unwrap();
        assert_eq!(report.newest_kernel.as_deref(), Some(new));
        assert_eq!(
            report.boot,
            Some(BootKernel { kernel: Some(old.into()), reason: BootReason::NewestLacksZfs, detail: None })
        );
        let saved = fs::read_to_string(root.path().join("boot/grub/grubenv")).unwrap();
        assert!(saved.contains(&crate::boot::tests::entry_of(old)), "{saved}");

        // A check sees it too.
        run_with(&paths, &debian, "ab02", "check", None, None).unwrap();
        assert_eq!(
            recorded(&paths, STATE_FILE).report.unwrap().boot.unwrap().reason,
            BootReason::NewestLacksZfs
        );
    }

    /// A kernel's package fails to be configured when DKMS cannot build
    /// ZFS for it; apt fails, and GRUB is set before the run ends.
    #[test]
    fn an_upgrade_that_fails_still_leaves_grub_on_a_kernel_with_zfs() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let (old, new) = ("6.12.57+deb13-amd64", "6.12.63+deb13-amd64");
        crate::boot::tests::machine(root.path(), &[new, old], &[old]);
        fs::write(root.path().join("boot/grub/grubenv"), "# GRUB Environment Block\n").unwrap();
        // apt update succeeds, the upgrade fails.
        let apt_get = root.path().join("apt-get");
        let script = fs::read_to_string(&apt_get).unwrap();
        fs::write(
            &apt_get,
            script.replace(
                "*) [ -e $R/apt-fails ]",
                "*upgrade*) exit 100 ;;\n             *) [ -e $R/apt-fails ]",
            ),
        )
        .unwrap();
        let failed = run_with(&paths, &debian, "ab01", "update", None, None).unwrap_err();
        assert!(failed.contains("apt-get upgrade failed"), "{failed}");
        let saved = fs::read_to_string(root.path().join("boot/grub/grubenv")).unwrap();
        assert!(saved.contains(&crate::boot::tests::entry_of(old)), "{saved}");
        // So does finishing it, when dpkg cannot configure the kernel.
        fs::write(root.path().join("boot/grub/grubenv"), "# GRUB Environment Block\n").unwrap();
        fs::write(root.path().join("configure-fails"), "").unwrap();
        run_with(&paths, &debian, "ab02", "finish", None, None).unwrap_err();
        let saved = fs::read_to_string(root.path().join("boot/grub/grubenv")).unwrap();
        assert!(saved.contains(&crate::boot::tests::entry_of(old)), "{saved}");
    }

    #[test]
    fn finishing_configures_what_was_unpacked_and_completes_what_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let audit = root.path().join("audit");
        fs::write(&audit, "The following packages are only half configured:\n zfs-dkms\n").unwrap();

        run_with(&paths, &debian, "ab01", "finish", None, None).unwrap();
        let calls = called(root.path());
        assert!(calls[0].ends_with("--configure -a"), "{calls:?}");
        assert!(
            calls[1].starts_with("apt-get") && calls[1].ends_with("--fix-broken --yes install"),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|call| call.ends_with(" update")), "nothing fetched: {calls:?}");
        let run = recorded(&paths, UPDATE_FILE);
        assert_eq!((run.task, run.state), (PackageTask::Finish, PackageRunState::Succeeded));
        assert!(!run.report.unwrap().interrupted);

        // dpkg still lists what it did not finish.
        fs::write(&audit, "half configured: zfs-dkms\n").unwrap();
        fs::write(root.path().join("stays"), "").unwrap();
        let left = run_with(&paths, &debian, "ab02", "finish", None, None).unwrap_err();
        assert!(left.contains("still lists"), "{left}");
        assert!(recorded(&paths, STATE_FILE).report.unwrap().interrupted);
        // dpkg fails: its last lines say why.
        fs::write(root.path().join("configure-fails"), "").unwrap();
        let failed = run_with(&paths, &debian, "ab03", "finish", None, None).unwrap_err();
        assert!(failed.contains("dpkg failed") && failed.contains("zfs-dkms"), "{failed}");
        assert_eq!(recorded(&paths, STATE_FILE).step, "configure");
    }

    #[test]
    fn a_check_says_what_apt_would_bring_and_whether_dpkg_was_cut_off() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "check", None, None).unwrap();
        let report = recorded(&paths, STATE_FILE).report.unwrap();
        assert_eq!((report.upgradable.len(), report.interrupted), (1, false));
        assert!(
            !called(root.path()).iter().any(|call| call.contains("--configure")),
            "a check changes nothing"
        );
        assert!(!paths.packages.join(UPDATE_FILE).exists(), "no update");

        // Half configured, apt refuses to plan: the check says so.
        fs::write(root.path().join("audit"), "half configured: zfs-dkms\n").unwrap();
        fs::write(root.path().join("simulate-fails"), "").unwrap();
        run_with(&paths, &debian, "ab02", "check", None, None).unwrap();
        let report = recorded(&paths, STATE_FILE).report.unwrap();
        assert_eq!((report.upgradable.len(), report.interrupted), (0, true));
        // Otherwise apt failing fails the check.
        fs::remove_file(root.path().join("audit")).unwrap();
        let failed = run_with(&paths, &debian, "ab03", "check", None, None).unwrap_err();
        assert!(failed.contains("apt-get --simulate upgrade failed"), "{failed}");
    }

    #[test]
    fn nut_comes_from_debian_and_udev_looks_at_a_ups_plugged_in_before() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-ups", None, None).unwrap();
        let calls = called(root.path());
        let install = calls.iter().position(|call| call.contains(" install ")).unwrap();
        assert!(
            calls[install].ends_with("install --yes --no-install-recommends nut-server nut-client nut-snmp"),
            "{calls:?}"
        );
        assert_eq!(calls[install + 1], "udevadm trigger --subsystem-match=usb --action=change", "{calls:?}");
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Succeeded);

        // udev not answering does not undo an installation.
        fs::write(root.path().join("udev-fails"), "").unwrap();
        run_with(&paths, &debian, "ab02", "install-ups", None, None).unwrap();
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Succeeded);
        // Not installed: udev is not asked.
        fs::write(root.path().join("apt-fails"), "").unwrap();
        let before = called(root.path()).iter().filter(|call| call.starts_with("udevadm")).count();
        run_with(&paths, &debian, "ab03", "install-ups", None, None).unwrap_err();
        let after = called(root.path()).iter().filter(|call| call.starts_with("udevadm")).count();
        assert_eq!(before, after);
    }

    #[test]
    fn vm_installation_prepares_the_tpm_ca_and_reports_a_failure() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-vms", None, None).unwrap();
        let calls = called(root.path());
        let install = calls.iter().position(|call| call.contains(" install --yes ")).unwrap();
        let prepare = format!("systemd-tmpfiles --create {SWTPM_LOCALCA_CONFIG}");
        assert_eq!(calls[install + 1], prepare, "{calls:?}");

        fs::write(root.path().join("swtpm-permissions-fail"), "").unwrap();
        let error = run_with(&paths, &debian, "ab02", "install-vms", None, None).unwrap_err();
        assert!(error.contains("cannot prepare the TPM CA"), "{error}");
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Failed);

        // A failed package installation never runs the permission repair.
        fs::write(root.path().join("apt-fails"), "").unwrap();
        let before = called(root.path()).iter().filter(|call| **call == prepare).count();
        run_with(&paths, &debian, "ab03", "install-vms", None, None).unwrap_err();
        let after = called(root.path()).iter().filter(|call| **call == prepare).count();
        assert_eq!(before, after);
    }

    #[test]
    fn the_plugins_come_from_debian() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-docker", None, None).unwrap();
        run_with(&paths, &debian, "ab02", "install-acme", None, None).unwrap();
        run_with(&paths, &debian, "ab04", "install-vms", None, None).unwrap();
        run_with(&paths, &debian, "ab05", "install-backup", None, None).unwrap();
        let installs: Vec<String> =
            called(root.path()).into_iter().filter(|call| call.contains(" install ")).collect();
        assert!(installs[0].ends_with("install --yes docker.io docker-compose"), "{installs:?}");
        assert!(installs[1].ends_with("install --yes acme.sh"), "{installs:?}");
        assert!(
            installs[2].ends_with(
                "install --yes --no-install-recommends libvirt-daemon libvirt-daemon-driver-qemu \
                 libvirt-clients qemu-system-x86 qemu-utils ovmf passt swtpm swtpm-tools python3-virt-firmware"
            ),
            "{installs:?}"
        );
        assert!(
            installs[3].ends_with("install --yes --no-install-recommends rsync openssh-client rclone"),
            "{installs:?}"
        );
        // Never what brings libvirt's own network and filters along.
        for unwanted in ["libvirt-daemon-system", "config-network", "driver-network", "nwfilter", "dnsmasq"] {
            assert!(!installs[2].contains(unwanted), "{unwanted}: {installs:?}");
        }
        // Nor QEMU for x86 on arm64, where zendiloOS offers no VMs yet.
        fs::write(root.path().join("arch"), "arm64\n").unwrap();
        let refused = run_with(&paths, &debian, "ab06", "install-vms", None, None).unwrap_err();
        assert!(refused.contains("not offered on arm64"), "{refused}");
        let after: Vec<String> =
            called(root.path()).into_iter().filter(|call| call.contains(" install ")).collect();
        assert_eq!(after.len(), installs.len(), "{after:?}");
        fs::remove_file(root.path().join("arch")).unwrap();
        assert!(!paths.packages.join(UPDATE_FILE).exists(), "no update");

        fs::write(root.path().join("apt-fails"), "").unwrap();
        let failed = run_with(&paths, &debian, "ab03", "install-acme", None, None).unwrap_err();
        assert!(failed.contains("apt-get update failed") && failed.contains("Unable to fetch"), "{failed}");
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Failed);
    }

    #[test]
    fn sandboxes_get_qemu_for_the_machine_and_a_host_prepared_for_them() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let relay = root.path().join("units").join(zendiloos_agent_proto::SANDBOX_RELAY_UNIT);
        fs::write(&relay, "[Service]\n").unwrap();
        run_with(&paths, &debian, "ab01", "install-sandboxes", None, None).unwrap();
        let calls = called(root.path());
        let installs: Vec<&String> = calls.iter().filter(|call| call.contains(" install ")).collect();
        assert!(
            installs[0].ends_with(
                "install --yes --no-install-recommends libvirt-daemon libvirt-daemon-driver-qemu \
                 libvirt-clients virtiofsd mmdebstrap e2fsprogs qemu-system-x86 qemu-system-data"
            ),
            "{installs:?}"
        );
        // Never what brings libvirt's own network along, nor VMs' firmware.
        for unwanted in ["libvirt-daemon-system", "config-network", "nwfilter", "dnsmasq", "ovmf", "passt"] {
            assert!(!installs[0].contains(unwanted), "{unwanted}: {installs:?}");
        }
        // QEMU's folder passed through by each sandbox's account, for good.
        let folder = fs::metadata(root.path().join("libvirt-qemu")).unwrap();
        let qemu = root.path().join("libvirt-qemu").display().to_string();
        let override_ =
            format!("dpkg-statoverride --update --add #{} #{} 0751 {qemu}", folder.uid(), folder.gid());
        assert!(calls.contains(&override_), "{calls:?}");
        // Only the relay listens on vsock: the SSH generator masked and noted.
        let generator = root.path().join("etc").join(SSH_GENERATOR);
        assert_eq!(fs::read_link(&generator).unwrap(), Path::new("/dev/null"));
        let marker = fs::read_to_string(root.path().join("etc").join(MASKED_GENERATORS)).unwrap();
        assert_eq!(marker, format!("/etc/{SSH_GENERATOR}\n"));
        assert!(calls.contains(&format!("systemctl stop {SSH_VSOCK_SOCKET}")), "{calls:?}");
        assert!(
            calls.contains(&"systemctl enable --now zendiloos-sandbox-relay.service".to_owned()),
            "{calls:?}"
        );
        assert_eq!(recorded(&paths, STATE_FILE).step, "host");

        // Again: what is there stays, a statoverride of the administrator's
        // too, and the mask is noted once.
        fs::write(root.path().join("statoverride"), "root root 0755 /var/lib/libvirt/qemu\n").unwrap();
        fs::remove_file(&relay).unwrap();
        fs::write(root.path().join("debian.log"), "").unwrap();
        run_with(&paths, &debian, "ab02", "install-sandboxes", None, None).unwrap();
        let again = called(root.path());
        assert!(!again.iter().any(|call| call.contains("--add")), "{again:?}");
        assert!(!again.iter().any(|call| call.contains("enable")), "no relay, nothing enabled: {again:?}");
        assert!(!again.iter().any(|call| call.contains("daemon-reload")), "{again:?}");
        let marker = fs::read_to_string(root.path().join("etc").join(MASKED_GENERATORS)).unwrap();
        assert_eq!(marker.lines().count(), 1);

        // QEMU for ARM on arm64; nothing on another architecture.
        fs::write(root.path().join("arch"), "arm64\n").unwrap();
        run_with(&paths, &debian, "ab03", "install-sandboxes", None, None).unwrap();
        let arm = called(root.path());
        assert!(
            arm.iter().any(|call| call.ends_with("mkfs.ext4 e2fsprogs qemu-system-arm")
                || call.ends_with("e2fsprogs qemu-system-arm")),
            "{arm:?}"
        );
        fs::write(root.path().join("arch"), "riscv64\n").unwrap();
        let refused = run_with(&paths, &debian, "ab04", "install-sandboxes", None, None).unwrap_err();
        assert!(refused.contains("not offered on riscv64"), "{refused}");
    }

    /// systemd-resolved comes for a takeover, and leaves name resolution as
    /// it was: its package's switch to it (here as if done) is taken back.
    #[test]
    fn systemd_resolved_is_installed_and_leaves_the_network_as_it_was() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let etc = root.path().join("etc");
        fs::write(etc.join(".resolv.conf.systemd-resolved.bak"), "nameserver 192.168.1.1\n").unwrap();
        std::os::unix::fs::symlink("../run/systemd/resolve/stub-resolv.conf", etc.join("resolv.conf"))
            .unwrap();
        run_with(&paths, &debian, "ab04", "install-networkd", None, None).unwrap();
        let calls = called(root.path());
        assert!(calls.iter().any(|c| c.ends_with("install --yes systemd-resolved")), "{calls:?}");
        assert!(calls.contains(&"systemctl disable --now systemd-resolved.service".to_owned()), "{calls:?}");
        assert_eq!(fs::read_to_string(etc.join("resolv.conf")).unwrap(), "nameserver 192.168.1.1\n");
        assert!(fs::symlink_metadata(etc.join(".resolv.conf.systemd-resolved.bak")).is_err());
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Succeeded);

        // Installed before, it is left as it is: it may be in use.
        fs::write(root.path().join("resolved-installed"), "").unwrap();
        fs::remove_file(root.path().join("debian.log")).unwrap();
        run_with(&paths, &debian, "ab05", "install-networkd", None, None).unwrap();
        assert!(!called(root.path()).iter().any(|c| c.starts_with("systemctl")), "{:?}", called(root.path()));
    }

    /// What systemd-resolved's package does when it is configured: it
    /// moves `/etc/resolv.conf` aside for a link to its stub.
    fn switched_to_the_stub(etc: &Path) {
        let _ = fs::remove_file(etc.join("resolv.conf"));
        fs::write(etc.join(".resolv.conf.systemd-resolved.bak"), "nameserver 192.168.1.1\n").unwrap();
        std::os::unix::fs::symlink("../run/systemd/resolve/stub-resolv.conf", etc.join("resolv.conf"))
            .unwrap();
    }

    /// systemd-resolved's package switched name resolution to its stub,
    /// and then the run failed (another package's postinst or a trigger in
    /// the same run), or stopping it again did: name resolution goes back
    /// all the same, and trying again finishes what is left, though the
    /// package is installed by then. Nothing tells it name servers while
    /// ifupdown manages the network, and Debian's has none of its own.
    #[test]
    fn name_resolution_goes_back_after_a_failed_run_and_at_the_next_try() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let etc = root.path().join("etc");
        let resolv_conf = || fs::read_to_string(etc.join("resolv.conf")).unwrap();
        switched_to_the_stub(&etc);
        fs::write(root.path().join("install-fails"), "").unwrap();
        let failed = run_with(&paths, &debian, "ab06", "install-networkd", None, None).unwrap_err();
        assert!(failed.contains("apt-get install failed"), "{failed}");
        assert_eq!(resolv_conf(), "nameserver 192.168.1.1\n", "back from the stub");
        assert_eq!(recorded(&paths, STATE_FILE).state, PackageRunState::Failed);

        // Installed this time, but stopping it fails: the file comes back
        // first all the same, and the next try, with the package installed
        // by then, stops it.
        fs::remove_file(root.path().join("install-fails")).unwrap();
        fs::write(root.path().join("disable-fails"), "").unwrap();
        switched_to_the_stub(&etc);
        assert!(run_with(&paths, &debian, "ab07", "install-networkd", None, None).is_err());
        assert_eq!(resolv_conf(), "nameserver 192.168.1.1\n");
        fs::write(root.path().join("resolved-installed"), "").unwrap();
        fs::remove_file(root.path().join("disable-fails")).unwrap();
        fs::remove_file(root.path().join("debian.log")).unwrap();
        run_with(&paths, &debian, "ab08", "install-networkd", None, None).unwrap();
        assert!(
            called(root.path()).contains(&"systemctl disable --now systemd-resolved.service".to_owned()),
            "{:?}",
            called(root.path())
        );

        // Done: from now on it is left as it is.
        fs::remove_file(root.path().join("debian.log")).unwrap();
        run_with(&paths, &debian, "ab09", "install-networkd", None, None).unwrap();
        assert!(!called(root.path()).iter().any(|c| c.starts_with("systemctl")), "{:?}", called(root.path()));
    }

    /// Where systemd-networkd manages the network (taken over meanwhile),
    /// it tells systemd-resolved the name servers: its stub stays.
    #[test]
    fn name_resolution_stays_with_systemd_resolved_under_systemd_networkd() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        let etc = root.path().join("etc");
        switched_to_the_stub(&etc);
        fs::write(root.path().join("networkd-enabled"), "").unwrap();
        run_with(&paths, &debian, "ab0a", "install-networkd", None, None).unwrap();
        assert!(fs::read_link(etc.join("resolv.conf")).is_ok(), "still the stub");
        assert!(
            !called(root.path()).iter().any(|c| c.starts_with("systemctl disable")),
            "{:?}",
            called(root.path())
        );
    }

    /// A key made with `minisign -G -W` (its secret one is gone), and
    /// `SHA256SUMS` of a "package" signed with it.
    const KEY: &str = "untrusted comment: minisign public key DF2398FD1421641E\n\
        RWQeZCEU/Zgj30ypMHVOUazGHOS4zrR2comO1Cr6nNACcycOZJl0Qv3z\n";
    const PACKAGE: &str = "test package\n";
    const SIGNED_SUMS: &str =
        "d400a577a056c0530d6acfc0e0a2f937be15323bffe02dfc81a8ca66b332a907  zendiloos_9.9.9_amd64.deb\n";
    const SIGNED: &str = "untrusted comment: signature from minisign secret key\n\
        RUQeZCEU/Zgj3w/shOlDbRzCkd75l/5mJ9ZiScpj4yMyq5thsyekWQS5toBgDunkEebNhxIsqz0ubaxSW+AdqscpXf13Q3Q6oAI=\n\
        trusted comment: zendiloos 9.9.9\n\
        xRAvEXYdiCSNSWJHQ2JmtSHjKY61Uz+J7Bn22qhUpJXTEAKzlSUEBlv/lwtADWtkFb5kPh2dk+6Xo2IKSl13BQ==\n";

    /// Another key whose secret one is gone, made for signatures with other
    /// trusted comments: `SIGNED_SUMS` signed for 9.9.8, and the checksums
    /// of a development build signed for that build.
    const OTHER_KEY: &str = "untrusted comment: minisign public key 64334BBC6AD71F0D\n\
        RWQNH9dqvEszZBP8zLvEJaXEL3AzndjV/5wJLCtU4Vj2UFjaa1O4/Ijf\n";
    const SIGNED_FOR_ANOTHER: &str = "untrusted comment: signature from minisign secret key\n\
        RUQNH9dqvEszZE28tIZ5pPGptSWi2crgbDvT7WB7Thh69qZIOVhs/ObxnBOPBQDb1tdVxSKJ3tEmRIOMDVZbbw8VrDN1osBgTgY=\n\
        trusted comment: zendiloos 9.9.8\n\
        YbW99j5ug79YvQtA1AW2G/TQbQed51Ds7DtPqOjG2xqJSoF7CE3gmmL7htem2+RVGJvMANrEtQ+jjGzn8tTKAA==\n";
    const DEVELOPMENT: &str = "zendiloos_9.9.9+dev.20261109120000.gabc1234_amd64.deb";
    const DEVELOPMENT_SUMS: &str = "d400a577a056c0530d6acfc0e0a2f937be15323bffe02dfc81a8ca66b332a907  \
        zendiloos_9.9.9+dev.20261109120000.gabc1234_amd64.deb\n";
    const DEVELOPMENT_SIGNED: &str = "untrusted comment: signature from minisign secret key\n\
        RUQNH9dqvEszZK9ejYeLNlNRnqqEZ1yc0ckau96IKa9JSiTMaDej4eANdET8QVDZZaL7FQRSy00nu51qlL0O8Ha929tiD0ZJgAs=\n\
        trusted comment: zendiloos 9.9.9+dev.20261109120000.gabc1234\n\
        lalLpd3mpRs+QBDw828tI7T7nNDkJI4ZNpfRG2Onmx4fKZRJ9G79/H00JUf5X+YoylMs2mTcvXSJs9e46NPvCw==\n";

    fn install(name: &str, channel: ReleaseChannel) -> ReleaseInstall {
        ReleaseInstall { package: ReleasePackage::parse(name).unwrap(), channel }
    }

    fn stable(name: &str) -> ReleaseInstall {
        install(name, ReleaseChannel::Stable)
    }

    #[test]
    fn a_signature_counts_only_for_the_build_it_names_on_a_channel_that_takes_it() {
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("spool");
        fs::create_dir_all(&spool).unwrap();
        let key = root.path().join("release.pub");
        fs::write(&key, OTHER_KEY).unwrap();
        let paths =
            HostPaths { update_spool: spool.clone(), release_keys: vec![key], ..HostPaths::default() };
        let taken = root.path().join("taken");
        let put = |name: &str, content: &str| {
            let _ = fs::remove_file(spool.join(name));
            fs::write(spool.join(name), content).unwrap();
        };

        // A good signature of checksums that list 9.9.9, made for 9.9.8.
        let release = stable("zendiloos_9.9.9_amd64.deb");
        put(release.package.as_str(), PACKAGE);
        put(SUMS, SIGNED_SUMS);
        put(SIGNATURE, SIGNED_FOR_ANOTHER);
        let refused = take_release(&paths, &release, &taken).unwrap_err();
        assert!(refused.contains("is for \"zendiloos 9.9.8\""), "{refused}");
        // Nor does it make 9.9.8 of what they list.
        let named = stable("zendiloos_9.9.8_amd64.deb");
        put(named.package.as_str(), PACKAGE);
        assert!(take_release(&paths, &named, &taken).unwrap_err().contains("does not list"));

        // The build of a commit, signed for itself: on the development
        // channel only.
        put(DEVELOPMENT, PACKAGE);
        put(SUMS, DEVELOPMENT_SUMS);
        put(SIGNATURE, DEVELOPMENT_SIGNED);
        for channel in [ReleaseChannel::Stable, ReleaseChannel::Test] {
            let refused = take_release(&paths, &install(DEVELOPMENT, channel), &taken).unwrap_err();
            let says = format!("a development build, which the {} channel does not take", channel.as_str());
            assert!(refused.contains(&says), "{refused}");
        }
        assert!(take_release(&paths, &install(DEVELOPMENT, ReleaseChannel::Development), &taken).is_ok());

        // A test release, refused before anything is read.
        let candidate = take_release(&paths, &stable("zendiloos_9.9.9~rc.1_amd64.deb"), &taken).unwrap_err();
        assert!(candidate.contains("9.9.9~rc.1 is a test release"), "{candidate}");
    }

    #[test]
    fn a_release_is_taken_only_with_its_signature_and_checksum() {
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("spool");
        fs::create_dir_all(&spool).unwrap();
        let key = root.path().join("release.pub");
        fs::write(&key, KEY).unwrap();
        let paths = HostPaths {
            update_spool: spool.clone(),
            release_keys: vec![root.path().join("not-there.pub"), key],
            packages: root.path().join("packages"),
            ..HostPaths::default()
        };
        let release = stable("zendiloos_9.9.9_amd64.deb");
        let taken = root.path().join("taken");
        let put = |name: &str, content: &str| {
            let _ = fs::remove_file(spool.join(name));
            fs::write(spool.join(name), content).unwrap();
        };
        put(release.package.as_str(), PACKAGE);
        put(SUMS, SIGNED_SUMS);
        put(SIGNATURE, SIGNED);
        let package = take_release(&paths, &release, &taken).unwrap();
        assert_eq!(fs::read_to_string(package).unwrap(), PACKAGE);

        put(release.package.as_str(), "another package\n");
        let refused = take_release(&paths, &release, &taken).unwrap_err();
        assert!(refused.contains("checksum"), "{refused}");

        put(release.package.as_str(), PACKAGE);
        put(SUMS, &SIGNED_SUMS.replace("d400", "0000"));
        let refused = take_release(&paths, &release, &taken).unwrap_err();
        assert!(refused.contains("signature does not match"), "{refused}");

        // A link in the download folder is never followed.
        fs::remove_file(spool.join(SUMS)).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", spool.join(SUMS)).unwrap();
        let refused = take_release(&paths, &release, &taken).unwrap_err();
        assert!(refused.contains(SUMS), "{refused}");

        let without_key = HostPaths { release_keys: vec![root.path().join("none")], ..paths };
        let refused = take_release(&without_key, &release, &taken).unwrap_err();
        assert!(refused.contains("no key"), "{refused}");
    }

    #[test]
    fn a_release_needs_a_readable_signature_listing_it_and_a_key() {
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("spool");
        fs::create_dir_all(&spool).unwrap();
        let key = root.path().join("release.pub");
        let paths = HostPaths {
            update_spool: spool.clone(),
            release_keys: vec![key.clone()],
            ..HostPaths::default()
        };
        let release = stable("zendiloos_9.9.9_amd64.deb");
        let taken = root.path().join("taken");
        fs::write(spool.join(release.package.as_str()), PACKAGE).unwrap();
        fs::write(spool.join(SUMS), SIGNED_SUMS).unwrap();

        fs::write(&key, "no key at all").unwrap();
        assert!(take_release(&paths, &release, &taken).unwrap_err().contains("holds no minisign key"));
        // The key's second line alone is a key too.
        fs::write(&key, KEY.lines().nth(1).unwrap()).unwrap();
        fs::write(spool.join(SIGNATURE), "garbage").unwrap();
        assert!(take_release(&paths, &release, &taken).unwrap_err().contains("cannot be read"));
        fs::write(spool.join(SIGNATURE), SIGNED).unwrap();
        assert!(take_release(&paths, &release, &taken).is_ok());
    }

    #[test]
    fn a_signed_release_that_is_no_zendiloos_package_is_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("spool");
        fs::create_dir_all(&spool).unwrap();
        let key = root.path().join("release.pub");
        fs::write(&key, KEY).unwrap();
        let paths = HostPaths {
            update_spool: spool.clone(),
            release_keys: vec![key],
            packages: root.path().join("packages"),
            ..HostPaths::default()
        };
        let release = stable("zendiloos_9.9.9_amd64.deb");
        fs::write(spool.join(release.package.as_str()), PACKAGE).unwrap();
        fs::write(spool.join(SUMS), SIGNED_SUMS).unwrap();
        fs::write(spool.join(SIGNATURE), SIGNED).unwrap();

        // Signed and listed, but no Debian package at all: dpkg-deb finds no
        // name in it (or is not there to ask), and apt is never run.
        let refused = Debian::default().install_release(&paths, &release).unwrap_err();
        assert!(refused.contains("not zendiloos") || refused.contains("dpkg-deb"), "{refused}");
    }

    #[test]
    fn a_copy_is_bounded_and_never_replaces_anything() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        fs::write(&from, "0123456789").unwrap();
        assert!(
            copy_plain(&from, &root.path().join("small"), 4).unwrap_err().contains("no file of the release")
        );
        assert_eq!(copy_plain(&from, &root.path().join("ok"), 64).unwrap(), b"0123456789");
        assert!(copy_plain(&from, &root.path().join("ok"), 64).is_err(), "the target is there already");
        assert!(copy_plain(&root.path().join("missing"), &root.path().join("x"), 64).is_err());
        let big = copy_plain(&from, &root.path().join("big"), MAX_SMALL + 1).unwrap();
        assert!(big.is_empty(), "a package's content is not kept in memory");
    }

    #[test]
    fn the_newest_kernel_with_modules_counts() {
        if !Path::new("/usr/bin/dpkg").exists() {
            eprintln!("skipped: dpkg orders the versions, and it is not here");
            return;
        }
        let (modules, boot) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let newest = |modules: &Path| Debian::default().newest_kernel(modules, boot.path()).unwrap();
        assert_eq!(newest(&modules.path().join("missing")), None);
        // The last: modules a removed kernel's package left behind, without
        // an image to start.
        for (kernel, modules_dep, image) in [
            ("6.12.38+deb13-amd64", true, true),
            ("6.12.57+deb13-amd64", true, true),
            ("6.99.0-unpacked", false, true),
            ("7.2.12+deb13-cloud-amd64", true, false),
        ] {
            fs::create_dir_all(modules.path().join(kernel)).unwrap();
            if modules_dep {
                fs::write(modules.path().join(kernel).join("modules.dep"), "").unwrap();
            }
            if image {
                fs::write(boot.path().join(format!("vmlinuz-{kernel}")), "").unwrap();
            }
        }
        assert_eq!(newest(modules.path()).as_deref(), Some("6.12.57+deb13-amd64"));
        assert!(Debian::default().newer("1.10", "1.9").unwrap());
        assert!(!Debian::default().newer("1.0~rc1", "1.0").unwrap());
    }

    /// The agent's side, with systemctl and systemd-run as scripts: a file
    /// `active` makes the runner's unit active, `refuse` makes systemd-run
    /// fail.
    fn packages(root: &Path) -> Packages {
        let script = |name: &str, body: &str| {
            let path = root.join(name);
            fs::write(
                &path,
                format!(
                    "#!/bin/sh\necho \"$@\" >> {}\n{body}\n",
                    root.join(name).with_extension("log").display()
                ),
            )
            .unwrap();
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            Program::new(&path).unwrap()
        };
        let systemctl = script("systemctl", &format!("[ -f {} ]", root.join("active").display()));
        let systemd_run = script(
            "systemd-run",
            &format!(
                "[ -f {} ] && {{ echo 'unit exists' >&2; exit 1; }}; exit 0",
                root.join("refuse").display()
            ),
        );
        let paths = HostPaths {
            packages: root.join("state"),
            update_spool: root.join("spool"),
            release_keys: vec![root.join("release.pub")],
            ..HostPaths::default()
        };
        Packages::new(systemctl, systemd_run, paths)
    }

    #[tokio::test]
    async fn a_run_starts_in_a_unit_of_its_own_once_at_a_time() {
        let root = tempfile::tempdir().unwrap();
        let packages = packages(root.path());

        let Response::PackagesStarted { id } = packages.start(PackageTask::Check, None).await.unwrap() else {
            panic!()
        };
        assert!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()), "{id}");
        let asked = fs::read_to_string(root.path().join("systemd-run.log")).unwrap();
        assert!(
            asked.contains(&format!("--unit={UNIT}")) && asked.contains(&format!("run-packages {id} check"))
        );

        fs::write(root.path().join("active"), "").unwrap();
        assert!(packages.running().await);
        let busy = packages.start(PackageTask::Update, None).await.unwrap_err();
        assert!(busy.to_string().contains("busy"), "{busy}");
        fs::remove_file(root.path().join("active")).unwrap();

        fs::write(root.path().join("refuse"), "").unwrap();
        let failed = packages.start(PackageTask::Update, None).await.unwrap_err();
        assert!(failed.to_string().contains("unit exists"), "{failed}");

        let release = stable("zendiloos_9.9.9_amd64.deb");
        let docker = packages.start(PackageTask::InstallDocker, Some(&release)).await.unwrap_err();
        assert!(docker.to_string().contains("only an update"));
        // No key here: the release is refused before anything runs.
        let unchecked = packages.start(PackageTask::Update, Some(&release)).await.unwrap_err();
        assert!(unchecked.to_string().contains("no key"), "{unchecked}");
    }

    #[tokio::test]
    async fn the_runner_is_told_the_channel_it_checks_the_release_against() {
        let root = tempfile::tempdir().unwrap();
        let packages = packages(root.path());
        let spool = root.path().join("spool");
        fs::create_dir_all(&spool).unwrap();
        fs::write(root.path().join("release.pub"), KEY).unwrap();
        fs::write(spool.join("zendiloos_9.9.9_amd64.deb"), PACKAGE).unwrap();
        fs::write(spool.join(SUMS), SIGNED_SUMS).unwrap();
        fs::write(spool.join(SIGNATURE), SIGNED).unwrap();

        let release = install("zendiloos_9.9.9_amd64.deb", ReleaseChannel::Test);
        let Response::PackagesStarted { id } =
            packages.start(PackageTask::Update, Some(&release)).await.unwrap()
        else {
            panic!()
        };
        let asked = fs::read_to_string(root.path().join("systemd-run.log")).unwrap();
        assert!(
            asked.contains(&format!("run-packages {id} update zendiloos_9.9.9_amd64.deb test")),
            "{asked}"
        );
    }

    #[tokio::test]
    async fn a_run_that_stopped_unseen_is_reported_as_failed() {
        let root = tempfile::tempdir().unwrap();
        let packages = packages(root.path());
        // The kernel that runs is told with the runs: a run's report names
        // the one that ran then.
        let running = Some(rustix::system::uname().release().to_string_lossy().into_owned());
        assert_eq!(
            packages.state().await.unwrap(),
            Response::Packages { run: None, update: None, running_kernel: running }
        );

        record(&root.path().join("state"), &run(PackageTask::Update)).unwrap();
        fs::write(root.path().join("active"), "").unwrap();
        let Response::Packages { run: Some(going), update: Some(update), .. } =
            packages.state().await.unwrap()
        else {
            panic!()
        };
        assert_eq!((going.state, update.state), (PackageRunState::Running, PackageRunState::Running));
        fs::remove_file(root.path().join("active")).unwrap();
        let Response::Packages { run: Some(stopped), update: Some(update), .. } =
            packages.state().await.unwrap()
        else {
            panic!()
        };
        assert_eq!((stopped.state, update.state), (PackageRunState::Failed, PackageRunState::Failed));
        assert!(stopped.error.unwrap().contains("restarted"));

        fs::write(root.path().join("state").join(STATE_FILE), "{").unwrap();
        assert!(packages.state().await.unwrap_err().to_string().contains("cannot be read"));
    }

    /// A run that ends between its record being read and its unit asked
    /// about wrote its end first: it ended as it says, not unseen.
    #[tokio::test]
    async fn a_run_that_ends_while_it_is_looked_at_ends_as_it_says() {
        let root = tempfile::tempdir().unwrap();
        let packages = packages(root.path());
        let mut check = run(PackageTask::Check);
        record(&root.path().join("state"), &check).unwrap();
        (check.state, check.finished_at) = (PackageRunState::Succeeded, Some(2));
        record(&root.path().join("ended"), &check).unwrap();
        // Asked about once the record was read, the unit has stopped and the
        // run has written its end meanwhile.
        fs::write(
            root.path().join("systemctl"),
            format!(
                "#!/bin/sh\ncp {} {}\nexit 3\n",
                root.path().join("ended").join(STATE_FILE).display(),
                root.path().join("state").join(STATE_FILE).display()
            ),
        )
        .unwrap();
        let Response::Packages { run: Some(ended), .. } = packages.state().await.unwrap() else { panic!() };
        assert_eq!((ended.state, ended.error), (PackageRunState::Succeeded, None));
    }

    #[tokio::test]
    async fn an_update_is_still_told_after_a_plugin_was_installed() {
        let root = tempfile::tempdir().unwrap();
        let packages = packages(root.path());
        let state = root.path().join("state");
        let mut update = run(PackageTask::Update);
        update.id = "aa01".into();
        update.state = PackageRunState::Failed;
        update.error = Some("dpkg was interrupted".into());
        record(&state, &update).unwrap();

        // Right after it, Docker is installed, and a check follows.
        let mut docker = run(PackageTask::InstallDocker);
        docker.id = "aa02".into();
        record(&state, &docker).unwrap();
        fs::write(root.path().join("active"), "").unwrap();
        let Response::Packages { run: Some(latest), update: Some(kept), .. } =
            packages.state().await.unwrap()
        else {
            panic!()
        };
        assert_eq!((latest.id.as_str(), latest.state), ("aa02", PackageRunState::Running));
        assert_eq!(*kept, update, "the update's record is kept as it was");
        let mut check = run(PackageTask::Check);
        check.id = "aa03".into();
        check.state = PackageRunState::Succeeded;
        record(&state, &check).unwrap();
        let Response::Packages { update: Some(kept), .. } = packages.state().await.unwrap() else { panic!() };
        assert_eq!(kept.id, "aa01");

        // An update cut off unseen, then another run: not the one going on.
        let mut cut_off = run(PackageTask::Update);
        cut_off.id = "aa04".into();
        record(&state, &cut_off).unwrap();
        record(&state, &docker).unwrap();
        let Response::Packages { run: Some(latest), update: Some(kept), .. } =
            packages.state().await.unwrap()
        else {
            panic!()
        };
        assert_eq!(latest.state, PackageRunState::Running, "Docker's install goes on");
        assert_eq!((kept.id.as_str(), kept.state), ("aa04", PackageRunState::Failed));

        // A broken record of the update keeps nobody from following a run.
        fs::write(state.join(UPDATE_FILE), "{").unwrap();
        let Response::Packages { run: Some(latest), update: None, .. } = packages.state().await.unwrap()
        else {
            panic!()
        };
        assert_eq!(latest.id, "aa02");
    }
}
