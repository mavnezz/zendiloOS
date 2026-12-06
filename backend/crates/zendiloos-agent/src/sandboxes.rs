//! Sandboxes, small virtual machines for coding agents
//! (docs/architecture.md, 4.17): the plugin's facts, its storage and the
//! base images every sandbox's system disk is cloned from.
//!
//! The storage is one dataset, `<pool>/zendiloos.sandboxes` (`setuid`,
//! `devices` and `exec` off), mounted by its own unit at
//! `/volume<N>/@sandboxes`, which libvirt's daemon waits for through a
//! drop-in of its own beside the VMs' one. A base image is the sparse zvol
//! `base-<n>` below it with the snapshot `@ready`, and its kernel and
//! initramfs in `/volume<N>/@sandboxes/base-<n>/`.
//!
//! A base is built by `mmdebstrap` from Debian's signed archives in a unit
//! of its own (`build-sandbox-base`, see [`crate::sandbox_base`]): the
//! storage's folder its only writable place, the network allowed. Its tree
//! lies meanwhile on the dataset `<pool>/zendiloos.sandboxes/build`, the
//! only one of the sandboxes' that programs may run from, mounted only
//! inside that unit; it goes once the tree was written onto the zvol.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zendiloos_agent_proto::{
    PoolName, Response, SANDBOX_RELAY_UNIT, SANDBOXES_DATASET, SANDBOXES_DIRECTORY, SandboxBase,
    SandboxBaseBuilt, SandboxBaseFacts, SandboxStorage, VolumeNumber,
};
use zendiloos_exec::{ExecError, Limits, Program, Surroundings};

use crate::operations::OperationError;
use crate::pools::HostPaths;
use crate::sandbox_base::BaseJob;
use crate::volume_archive::{UnitLine, encode};

const QUICK: Limits = Limits { timeout: Duration::from_secs(60), max_stdout: 1024 * 1024 };
/// Destroying a base's zvol with its snapshots.
const SLOW: Limits = Limits { timeout: Duration::from_secs(5 * 60), max_stdout: 1024 * 1024 };
/// What a build may take: minutes on a NAS, on a slow line and disk more.
/// zendiloosd waits two hours for a long request.
const BUILD_FOR: Duration = Duration::from_secs(90 * 60);
/// The zvol a base is written onto: thin, so only what the tree holds is
/// taken; each sandbox's clone is grown to its own size.
const BASE_SIZE: &str = "4G";
/// The dataset a base's tree is made on while it is built.
const BUILD_DATASET: &str = "build";
/// The unit a base is built in; one at a time.
const BUILD_UNIT: &str = "zendiloos-sandbox-base.service";
/// Most of `/proc/cpuinfo` read: a line of flags per thread.
const MAX_CPUINFO: u64 = 8 * 1024 * 1024;
/// Most of an apt sources file read.
const MAX_SOURCES: u64 = 256 * 1024;
/// What a build's unit may do besides what any root process may: give files
/// their owners, modes and capabilities as dpkg does, run maintainer scripts
/// as other users (apt fetches as `_apt`), mount `/proc`, `/sys` and the
/// build's dataset, and `chroot`; `useradd` tells the audit log.
const BUILD_CAPABILITIES: &str = "CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID \
     CAP_SETUID CAP_SETGID CAP_SETFCAP CAP_MKNOD CAP_KILL CAP_SYS_ADMIN CAP_SYS_CHROOT CAP_AUDIT_WRITE";
/// Debian's own mirrors, where the NAS's sources name none.
const DEBIAN_MIRROR: &str = "http://deb.debian.org/debian";
const DEBIAN_SECURITY: &str = "http://security.debian.org/debian-security";
/// Debian 13, where `/etc/os-release` does not say.
const DEFAULT_SUITE: &str = "trixie";

/// Where the agent looks at the machine for sandboxes; other than the real
/// places only in tests.
#[derive(Debug, Clone)]
pub struct SandboxPaths {
    pub kvm: PathBuf,
    /// The device of the kernel's `vhost_vsock`, made at boot where the
    /// module is there (`kmod-static-nodes`), loaded on its first open.
    pub vsock: PathBuf,
    pub cpuinfo: PathBuf,
    pub meminfo: PathBuf,
    /// qboot, the firmware a sandbox starts its kernel with on amd64
    /// (`qemu-system-data`).
    pub qboot: PathBuf,
    /// The units packages bring, the relay's among them.
    pub system_units: PathBuf,
    /// The NAS's apt sources: `sources.list` and `sources.list.d`.
    pub apt_sources: PathBuf,
    pub apt_sources_parts: PathBuf,
    /// Which Debian the NAS runs: `VERSION_CODENAME`.
    pub os_release: PathBuf,
    /// Where the zvols' devices are: `/dev/zvol`.
    pub zvols: PathBuf,
}

impl Default for SandboxPaths {
    fn default() -> Self {
        Self {
            kvm: PathBuf::from("/dev/kvm"),
            vsock: PathBuf::from("/dev/vhost-vsock"),
            cpuinfo: PathBuf::from("/proc/cpuinfo"),
            meminfo: PathBuf::from("/proc/meminfo"),
            qboot: PathBuf::from("/usr/share/qemu/qboot.rom"),
            system_units: PathBuf::from("/usr/lib/systemd/system"),
            apt_sources: PathBuf::from("/etc/apt/sources.list"),
            apt_sources_parts: PathBuf::from("/etc/apt/sources.list.d"),
            os_release: PathBuf::from("/etc/os-release"),
            zvols: PathBuf::from("/dev/zvol"),
        }
    }
}

/// The programs sandboxes need, from the agent's tools.
#[derive(Debug, Clone)]
pub(crate) struct SandboxTools {
    pub zfs: Program,
    pub systemctl: Program,
    pub systemd_run: Program,
    pub udevadm: Program,
    /// Only looked for: libvirt's daemon and client, QEMU for the machine's
    /// architecture, virtiofsd, mmdebstrap and mkfs.ext4 (the last two run
    /// in a build's unit).
    pub libvirtd: PathBuf,
    pub virsh: PathBuf,
    pub qemu: PathBuf,
    pub virtiofsd: PathBuf,
    pub mmdebstrap: PathBuf,
    pub mkfs_ext4: PathBuf,
    /// Run in a base's unit, to remove what a base leaves.
    pub rm: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Sandboxes {
    tools: SandboxTools,
    paths: SandboxPaths,
    host: HostPaths,
    /// One build at a time; a second is refused, never queued.
    building: tokio::sync::Mutex<()>,
    /// A base removed waits for nothing else: one change at a time.
    serial: tokio::sync::Mutex<()>,
}

fn refused(reason: impl Into<String>) -> OperationError {
    OperationError::Refused(reason.into())
}

/// The sandboxes' mount unit on a volume: `volume<N>-\x40sandboxes.mount`.
pub(crate) fn sandboxes_unit_name(volume: VolumeNumber) -> String {
    format!("volume{}-\\x40sandboxes.mount", volume.get())
}

/// `/volume<N>/@sandboxes`.
pub(crate) fn sandboxes_root(host: &HostPaths, volume: VolumeNumber) -> PathBuf {
    host.volumes.join(format!("volume{}", volume.get())).join(SANDBOXES_DIRECTORY)
}

/// Where the sandboxes' storage is: the mount unit of a volume's
/// `@sandboxes` that names `<pool>/zendiloos.sandboxes`. Two such units (a
/// hand's work) count as none, so nothing goes to the wrong place.
pub(crate) fn sandboxes_storage(host: &HostPaths) -> Option<SandboxStorage> {
    let entries = fs::read_dir(&host.units).ok()?;
    let mut found: Vec<SandboxStorage> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) =
            name.strip_prefix("volume").and_then(|rest| rest.strip_suffix("-\\x40sandboxes.mount"))
        else {
            continue;
        };
        let Some(volume) = number.parse::<u16>().ok().and_then(|n| VolumeNumber::new(n).ok()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(entry.path()) else { continue };
        let pool = text
            .lines()
            .find_map(|line| line.strip_prefix("What="))
            .and_then(|what| what.strip_suffix(&format!("/{SANDBOXES_DATASET}")))
            .and_then(|pool| PoolName::parse(pool).ok());
        if let Some(pool) = pool {
            found.push(SandboxStorage { pool, volume });
        }
    }
    if found.len() == 1 { found.pop() } else { None }
}

/// `zfs list -H -p -r -t volume,snapshot -o name,referenced,clones` of the
/// sandboxes' dataset: each zvol `base-<n>` right below it, whether it has
/// `@ready`, and how many zvols are clones of that. Other lines are passed
/// by.
pub(crate) fn bases_listed(text: &str, dataset: &str) -> Vec<SandboxBaseFacts> {
    let mut bases: Vec<SandboxBaseFacts> = Vec::new();
    let prefix = format!("{dataset}/");
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, referenced, clones] = fields[..] else { continue };
        let Some(below) = name.strip_prefix(&prefix) else { continue };
        match below.split_once('@') {
            None => {
                let Some(base) = SandboxBase::of_name(below) else { continue };
                bases.push(SandboxBaseFacts {
                    base,
                    ready: false,
                    referenced_bytes: referenced.trim().parse().unwrap_or(0),
                    clones: 0,
                });
            }
            Some((zvol, "ready")) => {
                let Some(base) = SandboxBase::of_name(zvol) else { continue };
                if let Some(facts) = bases.iter_mut().find(|facts| facts.base == base) {
                    facts.ready = true;
                    let clones = clones.trim();
                    facts.clones = if clones.is_empty() || clones == "-" {
                        0
                    } else {
                        u32::try_from(clones.split(',').count()).unwrap_or(u32::MAX)
                    };
                }
            }
            Some(_) => {}
        }
    }
    bases.sort_by_key(|facts| facts.base);
    bases
}

/// The Debian release the NAS runs, from `/etc/os-release`: its codename
/// (`trixie`), lowercase letters only; Debian 13's where it says none.
pub(crate) fn suite_of(os_release: &str) -> String {
    os_release
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_CODENAME="))
        .map(|name| name.trim().trim_matches('"').to_owned())
        .filter(|name| !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase()))
        .unwrap_or_else(|| DEFAULT_SUITE.to_owned())
}

/// What a source of apt's names, for `deb` only.
struct Source {
    uri: String,
    suites: Vec<String>,
    components: Vec<String>,
}

/// The sources in a file of apt's, one-line or deb822.
fn sources_in(text: &str, deb822: bool) -> Vec<Source> {
    let mut found = Vec::new();
    if deb822 {
        for stanza in text.split("\n\n") {
            let field = |name: &str| {
                stanza.lines().find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
                })
            };
            let enabled = field("Enabled").is_none_or(|value| !value.eq_ignore_ascii_case("no"));
            let deb = field("Types").is_some_and(|types| types.split_whitespace().any(|kind| kind == "deb"));
            if !enabled || !deb {
                continue;
            }
            let words = |name: &str| -> Vec<String> {
                field(name).unwrap_or_default().split_whitespace().map(str::to_owned).collect()
            };
            let (suites, components) = (words("Suites"), words("Components"));
            for uri in words("URIs") {
                found.push(Source { uri, suites: suites.clone(), components: components.clone() });
            }
        }
    } else {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let Some(rest) = line.strip_prefix("deb ").or_else(|| line.strip_prefix("deb\t")) else {
                continue;
            };
            let rest = rest.trim_start();
            // Options in brackets come first: `[arch=amd64 signed-by=…]`.
            let rest = match rest.strip_prefix('[') {
                Some(options) => options.split_once(']').map_or("", |(_, rest)| rest),
                None => rest,
            };
            let mut words = rest.split_whitespace();
            if let (Some(uri), Some(suite)) = (words.next(), words.next()) {
                found.push(Source {
                    uri: uri.to_owned(),
                    suites: vec![suite.to_owned()],
                    components: words.map(str::to_owned).collect(),
                });
            }
        }
    }
    found
}

/// A mirror's URI fit for a line of apt's, if it is one of Debian's
/// archive `kind` (`debian` or `debian-security`, the last part of its
/// path, as every mirror of Debian's and apt's caches keep it): plain HTTP
/// or HTTPS, printable, no spaces; `/` at its end left out.
fn mirror_uri(uri: &str, kind: &str) -> Option<String> {
    let plain = uri.starts_with("http://") || uri.starts_with("https://");
    let fit = uri.len() <= 512 && uri.bytes().all(|b| b.is_ascii_graphic() && b != b'[' && b != b']');
    let uri = uri.trim_end_matches('/');
    let debian = uri.rsplit('/').next() == Some(kind);
    (plain && fit && debian).then(|| uri.to_owned())
}

/// The lines of apt's sources a base is built from: Debian's archive, its
/// updates and its security archive for `suite`, from the mirrors the NAS's
/// own sources use for them (the first of Debian's that names each suite
/// with `main`), Debian's own where they name none. Only Debian's: a base
/// never takes a third party's archive the NAS may have added, whose keys
/// the build has not. `sources` are each file's name and text.
pub(crate) fn debian_sources(sources: &[(String, String)], suite: &str) -> Vec<String> {
    let all: Vec<Source> =
        sources.iter().flat_map(|(name, text)| sources_in(text, name.ends_with(".sources"))).collect();
    let uri_for = |wanted: &str, kind: &str| {
        all.iter()
            .filter(|source| source.suites.iter().any(|suite| suite == wanted))
            .filter(|source| source.components.iter().any(|component| component == "main"))
            .find_map(|source| mirror_uri(&source.uri, kind))
    };
    let archive = uri_for(suite, "debian").unwrap_or_else(|| DEBIAN_MIRROR.to_owned());
    let security = uri_for(&format!("{suite}-security"), "debian-security")
        .unwrap_or_else(|| DEBIAN_SECURITY.to_owned());
    vec![
        format!("deb {archive} {suite} main"),
        format!("deb {archive} {suite}-updates main"),
        format!("deb {security} {suite}-security main"),
    ]
}

/// The packages of the machine's architecture a sandbox's QEMU comes in,
/// and where its program is.
fn qemu_package(architecture: &str) -> &'static str {
    if architecture == "arm64" { "qemu-system-arm" } else { "qemu-system-x86" }
}

impl Sandboxes {
    pub(crate) fn new(tools: SandboxTools, paths: SandboxPaths, host: HostPaths) -> Self {
        Self {
            tools,
            paths,
            host,
            building: tokio::sync::Mutex::new(()),
            serial: tokio::sync::Mutex::new(()),
        }
    }

    /// The plugin's packages whose programs are missing, by Debian's name.
    fn missing(&self) -> Vec<String> {
        let architecture = zendiloos_agent_proto::ARCHITECTURE;
        let mut wanted: Vec<(&Path, &str)> = vec![
            (&self.tools.libvirtd, "libvirt-daemon"),
            (self.tools.virsh.as_path(), "libvirt-clients"),
            (&self.tools.qemu, qemu_package(architecture)),
            (&self.tools.virtiofsd, "virtiofsd"),
            (&self.tools.mmdebstrap, "mmdebstrap"),
            (&self.tools.mkfs_ext4, "e2fsprogs"),
        ];
        if architecture == "amd64" {
            wanted.push((&self.paths.qboot, "qemu-system-data"));
        }
        let mut missing: Vec<String> = wanted
            .into_iter()
            .filter(|(path, _)| !path.exists())
            .map(|(_, package)| package.to_owned())
            .collect();
        missing.dedup();
        missing
    }

    /// Refused until the plugin is installed: libvirt, QEMU and the
    /// programs a base is built with.
    pub(crate) fn require_installed(&self) -> Result<(), OperationError> {
        let missing = self.missing();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(refused(format!(
                "the sandboxes' packages are not installed ({}): install the plugin first",
                missing.join(", ")
            )))
        }
    }

    /// What the machine offers sandboxes.
    pub(crate) async fn host_facts(&self) -> Result<Response, OperationError> {
        let mut cpuinfo = String::new();
        if let Ok(file) = fs::File::open(&self.paths.cpuinfo) {
            let _ = file.take(MAX_CPUINFO).read_to_string(&mut cpuinfo);
        }
        let (cores, cpu_virtualization) = crate::vms::cpu_facts(&cpuinfo);
        let meminfo = fs::read_to_string(&self.paths.meminfo).unwrap_or_default();
        let storage = sandboxes_storage(&self.host);
        let bases = match &storage {
            Some(storage) => self.bases(storage).await?,
            None => Vec::new(),
        };
        Ok(Response::SandboxHost {
            architecture: zendiloos_agent_proto::ARCHITECTURE.to_owned(),
            kvm: self.paths.kvm.exists(),
            cpu_virtualization,
            vsock: self.paths.vsock.exists(),
            cores,
            memory_bytes: crate::vms::memory_bytes(&meminfo),
            missing: self.missing(),
            relay: self.paths.system_units.join(SANDBOX_RELAY_UNIT).exists(),
            storage,
            bases,
        })
    }

    /// The base images on the storage: their zvols, whether each is ready
    /// (`@ready`, and its kernel and initramfs beside) and its clones.
    async fn bases(&self, storage: &SandboxStorage) -> Result<Vec<SandboxBaseFacts>, OperationError> {
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let args =
            ["list", "-H", "-p", "-r", "-t", "volume,snapshot", "-o", "name,referenced,clones", &dataset];
        let output = zendiloos_exec::run(&self.tools.zfs, args, QUICK).await?;
        if !output.status.success() {
            // Its dataset gone (the pool not imported): no bases there.
            tracing::warn!(stderr = output.stderr.trim(), "sandboxes: the bases cannot be listed");
            return Ok(Vec::new());
        }
        let root = sandboxes_root(&self.host, storage.volume);
        let mut bases = bases_listed(&String::from_utf8_lossy(&output.stdout), &dataset);
        for facts in &mut bases {
            let folder = root.join(facts.base.name());
            facts.ready &= folder.join("vmlinuz").is_file() && folder.join("initrd.img").is_file();
        }
        Ok(bases)
    }

    /// The storage, which must be on `pool` and `volume`.
    fn storage_is(&self, pool: &PoolName, volume: VolumeNumber) -> Result<SandboxStorage, OperationError> {
        let storage =
            sandboxes_storage(&self.host).ok_or_else(|| refused("the sandboxes' storage is not set up"))?;
        if &storage.pool != pool || storage.volume != volume {
            return Err(refused(format!(
                "the sandboxes' storage is on {} (volume {}), not on {} (volume {})",
                storage.pool.as_str(),
                storage.volume.get(),
                pool.as_str(),
                volume.get()
            )));
        }
        Ok(storage)
    }

    /// Before the storage goes on `pool`: one pool only.
    pub(crate) fn may_set_up(&self, pool: &PoolName, volume: VolumeNumber) -> Result<(), OperationError> {
        self.require_installed()?;
        match sandboxes_storage(&self.host) {
            Some(storage) if &storage.pool != pool || storage.volume != volume => {
                Err(refused(format!("the sandboxes' storage is on {} already", storage.pool.as_str())))
            }
            _ => Ok(()),
        }
    }

    /// Whether `zvol` is there.
    async fn exists(&self, name: &str) -> Result<bool, OperationError> {
        let output = zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", name], QUICK).await?;
        Ok(output.status.success())
    }

    /// Builds base image `base`: see [`crate::sandbox_base`] for what its
    /// unit does. The zvol is made first, so that the unit may write that
    /// one device alone; the snapshot `@ready` is taken once the unit wrote
    /// the tree onto it. What a failed build left goes.
    pub(crate) async fn build_base(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        base: SandboxBase,
    ) -> Result<Response, OperationError> {
        let Ok(_building) = self.building.try_lock() else {
            return Err(refused("a base image is being built already"));
        };
        self.require_installed()?;
        let storage = self.storage_is(pool, volume)?;
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let zvol = format!("{dataset}/{}", base.name());
        let build = format!("{dataset}/{BUILD_DATASET}");
        let root = sandboxes_root(&self.host, storage.volume);
        {
            let _serial = crate::waiting::lock(&self.serial).await?;
            let bases = self.bases(&storage).await?;
            if let Some(there) = bases.iter().find(|facts| facts.base == base) {
                if there.ready || there.clones > 0 {
                    return Err(refused(format!("{} is there already", base.name())));
                }
                // What a build cut off left.
                self.destroy(&zvol).await?;
            }
            if self.exists(&build).await? {
                self.destroy(&build).await?;
            }
            let options = [
                "create",
                "-o",
                "mountpoint=legacy",
                "-o",
                "exec=on",
                "-o",
                "setuid=off",
                "-o",
                "devices=off",
                "-o",
                "compression=lz4",
            ];
            run(&self.tools.zfs, &[&options[..], &[build.as_str()]].concat(), QUICK).await?;
            let made = run(
                &self.tools.zfs,
                &[
                    "create",
                    "-s",
                    "-V",
                    BASE_SIZE,
                    "-o",
                    "volblocksize=16k",
                    "-o",
                    "compression=lz4",
                    "-o",
                    "volmode=dev",
                    &zvol,
                ],
                QUICK,
            )
            .await;
            if let Err(error) = made {
                let _ = self.destroy(&build).await;
                return Err(error);
            }
        }
        let built = self.build_in_unit(&storage, base, &build, &zvol, &root).await;
        let _serial = crate::waiting::lock(&self.serial).await?;
        let built = match built {
            Ok(built) => {
                run(&self.tools.zfs, &["snapshot", &format!("{zvol}@ready")], QUICK).await.map(|()| built)
            }
            Err(error) => Err(error),
        };
        if let Err(error) = self.destroy(&build).await {
            tracing::warn!(%error, "sandboxes: the build's tree was not destroyed");
        }
        match built {
            Ok(mut built) => {
                built.referenced_bytes = self.referenced(&zvol).await.unwrap_or(0);
                Ok(Response::SandboxBaseBuilt { built })
            }
            Err(error) => {
                if let Err(again) = self.destroy(&zvol).await {
                    tracing::warn!(%again, "sandboxes: what a failed build left was not destroyed");
                }
                Err(error)
            }
        }
    }

    /// The build's unit, its lines passed on as the request's output.
    async fn build_in_unit(
        &self,
        storage: &SandboxStorage,
        base: SandboxBase,
        build: &str,
        zvol: &str,
        root: &Path,
    ) -> Result<SandboxBaseBuilt, OperationError> {
        let device = self.zvol_device(zvol).await?;
        let suite = suite_of(&fs::read_to_string(&self.paths.os_release).unwrap_or_default());
        let job = BaseJob {
            dataset: build.to_owned(),
            tree: root.join(BUILD_DATASET),
            out: root.join(base.name()),
            device: device.clone(),
            architecture: zendiloos_agent_proto::ARCHITECTURE.to_owned(),
            suite: suite.clone(),
            sources: debian_sources(&self.apt_sources(), &suite),
            mmdebstrap: self.tools.mmdebstrap.clone(),
            mkfs_ext4: self.tools.mkfs_ext4.clone(),
        };
        let args = build_unit_args(&root.to_string_lossy(), &device, &self.host.agent, &encode(&job));
        crate::progress::step("building_base", None);
        tracing::info!(base = base.get(), pool = storage.pool.as_str(), "sandboxes: building a base image");
        let until = Instant::now() + BUILD_FOR;
        let mut said: Option<UnitLine> = None;
        let surroundings = Surroundings::default();
        let ran = {
            let mut heard = |line: &str| match serde_json::from_str::<UnitLine>(line) {
                Ok(UnitLine::Progress { step, .. }) => crate::progress::line(&format!("== {step}")),
                Ok(other) => said = Some(other),
                Err(_) => crate::progress::line(line),
            };
            let limits =
                Limits { timeout: until.saturating_duration_since(Instant::now()), max_stdout: 1024 * 1024 };
            let running =
                zendiloos_exec::run_lines(&self.tools.systemd_run, &args, &surroundings, limits, &mut heard);
            tokio::select! {
                ran = running => Some(ran),
                () = crate::waiting::given_up() => None,
            }
        };
        let output = match ran {
            Some(Ok(output)) => output,
            Some(Err(ExecError::Timeout { .. })) | None => {
                let _ = run(&self.tools.systemctl, &["stop", BUILD_UNIT], SLOW).await;
                return Err(OperationError::Failed(format!(
                    "{BUILD_UNIT} was stopped before the base was built"
                )));
            }
            Some(Err(error)) => return Err(error.into()),
        };
        match said {
            Some(UnitLine::Done(value)) if output.status.success() => serde_json::from_value(value)
                .map_err(|e| OperationError::Failed(format!("the build's unit said something odd: {e}"))),
            Some(UnitLine::Failed { message, refused: true }) => Err(OperationError::Refused(message)),
            Some(UnitLine::Failed { message, .. }) => Err(OperationError::Failed(message)),
            _ => {
                let tail =
                    output.stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
                Err(OperationError::Failed(format!("the build's unit ended unexpectedly: {tail}")))
            }
        }
    }

    /// The NAS's apt sources, each file's name and text.
    fn apt_sources(&self) -> Vec<(String, String)> {
        let read = |path: &Path| {
            let mut text = String::new();
            fs::File::open(path).and_then(|file| file.take(MAX_SOURCES).read_to_string(&mut text)).ok()?;
            Some(text)
        };
        let mut found = Vec::new();
        if let Some(text) = read(&self.paths.apt_sources) {
            found.push(("sources.list".to_owned(), text));
        }
        let mut parts: Vec<PathBuf> = fs::read_dir(&self.paths.apt_sources_parts)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        parts.sort();
        for path in parts {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if (name.ends_with(".list") || name.ends_with(".sources"))
                && let Some(text) = read(&path)
            {
                found.push((name, text));
            }
        }
        found
    }

    /// The device node of a zvol (`/dev/zdN`), once udev made its link.
    async fn zvol_device(&self, zvol: &str) -> Result<PathBuf, OperationError> {
        let link = self.paths.zvols.join(zvol);
        let _ = zendiloos_exec::run(&self.tools.udevadm, ["settle", "--timeout=30"], QUICK).await;
        for _ in 0..50 {
            if let Ok(node) = fs::canonicalize(&link) {
                return Ok(node);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(OperationError::Failed(format!("{} did not show up", link.display())))
    }

    /// What a zvol holds, as ZFS counts it.
    async fn referenced(&self, zvol: &str) -> Option<u64> {
        let output = zendiloos_exec::run(
            &self.tools.zfs,
            ["get", "-H", "-p", "-o", "value", "referenced", zvol],
            QUICK,
        )
        .await
        .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    /// `zfs destroy -r`; one that is not there is no failure.
    async fn destroy(&self, name: &str) -> Result<(), OperationError> {
        if !self.exists(name).await? {
            return Ok(());
        }
        // Just unmounted by the build's unit, a dataset may be held a moment.
        let mut last = None;
        for _ in 0..5 {
            match run(&self.tools.zfs, &["destroy", "-r", name], SLOW).await {
                Ok(()) => return Ok(()),
                Err(error) => last = Some(error),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(last.unwrap_or_else(|| OperationError::Failed(format!("{name} was not destroyed"))))
    }

    /// Removes a base image no zvol is a clone of: its zvol with its
    /// snapshots, then its kernel and initramfs (`rm` in a unit that may
    /// write only the storage's folder).
    pub(crate) async fn remove_base(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        base: SandboxBase,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        let storage = self.storage_is(pool, volume)?;
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let zvol = format!("{dataset}/{}", base.name());
        let bases = self.bases(&storage).await?;
        if let Some(there) = bases.iter().find(|facts| facts.base == base) {
            if there.clones > 0 {
                return Err(refused(format!(
                    "{} is the system disk of {} sandboxes: they keep it until they are reset or removed",
                    base.name(),
                    there.clones
                )));
            }
            if !there.ready && self.building.try_lock().is_err() {
                return Err(refused(format!("{} is being built", base.name())));
            }
            self.destroy(&zvol).await?;
        }
        let root = sandboxes_root(&self.host, storage.volume);
        let folder = root.join(base.name());
        if fs::symlink_metadata(&folder).is_ok() {
            let rm = self.tools.rm.to_string_lossy().into_owned();
            let folder = folder.to_string_lossy().into_owned();
            let writable = format!("--property=ReadWritePaths={}", root.display());
            let mut args = vec![
                "--wait",
                "--pipe",
                "--collect",
                "--quiet",
                "--description=zendiloOS: remove a base image of sandboxes",
            ];
            args.extend(crate::volumes::SANDBOX);
            args.extend([
                writable.as_str(),
                "--property=CapabilityBoundingSet=",
                rm.as_str(),
                "--recursive",
                "--force",
                "--one-file-system",
                "--",
                &folder,
            ]);
            run(&self.tools.systemd_run, &args, QUICK).await?;
        }
        Ok(Response::Done)
    }
}

/// `systemd-run` for a base's build: this binary as `build-sandbox-base`,
/// in a sandbox like the agent's, but with the network (Debian's mirrors),
/// the storage's folder `writable` its only writable place, the devices
/// a chroot needs and the base's zvol `device` alone of the disks.
pub(crate) fn build_unit_args(writable: &str, device: &Path, agent: &Path, hex: &str) -> Vec<String> {
    let mut args: Vec<String> = vec![
        format!("--unit={BUILD_UNIT}"),
        "--wait".into(),
        "--pipe".into(),
        "--collect".into(),
        "--quiet".into(),
        "--description=zendiloOS: build a base image of sandboxes".into(),
    ];
    let properties = [
        "NoNewPrivileges=yes".to_owned(),
        "ProtectSystem=strict".to_owned(),
        format!("ReadWritePaths={writable}"),
        "ProtectHome=yes".to_owned(),
        "PrivateTmp=yes".to_owned(),
        // The devices a chroot's maintainer scripts use, bound into the
        // tree by mmdebstrap; ZFS for the tree's dataset; the base's zvol.
        "DevicePolicy=closed".to_owned(),
        "DeviceAllow=/dev/null rw".to_owned(),
        "DeviceAllow=/dev/zero rw".to_owned(),
        "DeviceAllow=/dev/full rw".to_owned(),
        "DeviceAllow=/dev/random rw".to_owned(),
        "DeviceAllow=/dev/urandom rw".to_owned(),
        "DeviceAllow=/dev/tty rw".to_owned(),
        "DeviceAllow=/dev/ptmx rw".to_owned(),
        "DeviceAllow=char-pts rw".to_owned(),
        "DeviceAllow=/dev/zfs rw".to_owned(),
        format!("DeviceAllow={} rw", device.display()),
        "ProtectKernelModules=yes".to_owned(),
        "ProtectKernelLogs=yes".to_owned(),
        "ProtectControlGroups=yes".to_owned(),
        "ProtectClock=yes".to_owned(),
        "ProtectHostname=yes".to_owned(),
        "RestrictRealtime=yes".to_owned(),
        "LockPersonality=yes".to_owned(),
        "SystemCallArchitectures=native".to_owned(),
        // Debian's mirrors over IPv4 or IPv6; names resolved as the NAS
        // resolves them.
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK".to_owned(),
        format!("CapabilityBoundingSet={BUILD_CAPABILITIES}"),
        "InaccessiblePaths=-/etc/zendiloos -/etc/shadow -/etc/gshadow -/etc/ssh -/var/lib/zendiloos"
            .to_owned(),
        "BindReadOnlyPaths=-/run/zendiloos-removable".to_owned(),
        format!("RuntimeMaxSec={}", BUILD_FOR.as_secs()),
        "TimeoutStopSec=60".to_owned(),
        "MemoryMax=2G".to_owned(),
        "LimitNOFILE=65536".to_owned(),
    ];
    args.extend(properties.iter().map(|property| format!("--property={property}")));
    args.extend([agent.to_string_lossy().into_owned(), "build-sandbox-base".into(), hex.into()]);
    args
}

async fn run(program: &Program, args: &[&str], limits: Limits) -> Result<(), OperationError> {
    let output = zendiloos_exec::run(program, args, limits).await?;
    if output.status.success() {
        return Ok(());
    }
    let name = program
        .path()
        .file_name()
        .map_or_else(|| program.path().display().to_string(), |n| n.to_string_lossy().into_owned());
    let complaint = output.stderr.trim().replace('\n', " ");
    Err(OperationError::Failed(format!("{name} failed: {complaint}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bases_are_their_zvols_with_ready_and_clones() {
        let text = "tank/zendiloos.sandboxes/base-1\t800000000\t-\n\
                    tank/zendiloos.sandboxes/base-1@ready\t800000000\ttank/zendiloos.sandboxes/0a1b2c3d4e5f-system,tank/zendiloos.sandboxes/0a1b2c3d4e6f-system\n\
                    tank/zendiloos.sandboxes/base-2\t4096\t-\n\
                    tank/zendiloos.sandboxes/base-3\t810000000\t-\n\
                    tank/zendiloos.sandboxes/base-3@ready\t810000000\t\n\
                    tank/zendiloos.sandboxes/0a1b2c3d4e5f-system\t123\t-\n\
                    tank/zendiloos.sandboxes/base-07\t1\t-\n\
                    tank/zendiloos.sandboxes/base-3@other\t1\t-\n\
                    cold/zendiloos.sandboxes/base-9\t1\t-\n\
                    tank/zendiloos.sandboxes/build\t1\t-\n";
        let bases = bases_listed(text, "tank/zendiloos.sandboxes");
        let summary: Vec<(u32, bool, u64, u32)> = bases
            .iter()
            .map(|facts| (facts.base.get(), facts.ready, facts.referenced_bytes, facts.clones))
            .collect();
        assert_eq!(summary, [(1, true, 800_000_000, 2), (2, false, 4096, 0), (3, true, 810_000_000, 0)]);
    }

    #[test]
    fn the_suite_is_the_nas_own() {
        assert_eq!(
            suite_of("PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nVERSION_CODENAME=trixie\n"),
            "trixie"
        );
        assert_eq!(suite_of("VERSION_CODENAME=\"forky\"\n"), "forky");
        assert_eq!(suite_of(""), "trixie");
        assert_eq!(suite_of("VERSION_CODENAME=trixie main\n"), "trixie", "nothing but a name");
        assert_eq!(suite_of("VERSION_CODENAME=../x\n"), "trixie");
    }

    #[test]
    fn a_base_comes_from_the_mirrors_the_nas_uses_for_debian() {
        let deb822 = "Types: deb deb-src\nURIs: http://ftp.de.debian.org/debian/\nSuites: trixie trixie-updates\n\
                      Components: main non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n\
                      Types: deb\nURIs: http://security.debian.org/debian-security\nSuites: trixie-security\n\
                      Components: main\n";
        // A third party's naming the suite, even with `main`, is never
        // taken for Debian's.
        let third = "deb [signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian trixie stable\n\
                     deb http://apt.example.com/repo trixie main\n";
        let sources = vec![
            ("apt-example.list".to_owned(), third.to_owned()),
            ("debian.sources".to_owned(), deb822.to_owned()),
        ];
        let lines = debian_sources(&sources, "trixie");
        assert_eq!(
            lines,
            [
                "deb http://ftp.de.debian.org/debian trixie main",
                "deb http://ftp.de.debian.org/debian trixie-updates main",
                "deb http://security.debian.org/debian-security trixie-security main",
            ]
        );
        // The one-line format, options and comments read past.
        let list = "# deb cdrom:[Debian 13]/ trixie main\n\
                    deb [arch=amd64] http://apt-cache.lan:3142/mirror.example.org/debian/ trixie main contrib # here\n\
                    deb-src http://mirror.example.org/debian trixie main\n";
        let lines = debian_sources(&[("sources.list".to_owned(), list.to_owned())], "trixie");
        assert_eq!(lines[0], "deb http://apt-cache.lan:3142/mirror.example.org/debian trixie main");
        assert_eq!(lines[2], "deb http://security.debian.org/debian-security trixie-security main");
        // Nothing usable: Debian's own; never a file or CD-ROM, nor a
        // disabled stanza.
        let odd = "Types: deb\nURIs: file:/srv/mirror\nSuites: trixie\n\n\
                   Enabled: no\nTypes: deb\nURIs: http://disabled.example.org/debian\nSuites: trixie\n";
        let lines = debian_sources(&[("local.sources".to_owned(), odd.to_owned())], "trixie");
        assert_eq!(lines[0], "deb http://deb.debian.org/debian trixie main");
        assert!(debian_sources(&[], "trixie").iter().all(|line| !line.contains('\n')));
    }

    #[test]
    fn a_build_may_write_the_storage_and_its_zvol_alone_and_reach_the_network() {
        let args = build_unit_args(
            "/volume1/@sandboxes",
            Path::new("/dev/zd16"),
            Path::new("/usr/libexec/zendiloos/zendiloos-agent"),
            "7b7d",
        );
        let has = |wanted: &str| args.iter().any(|arg| arg == wanted);
        assert!(has("--property=ReadWritePaths=/volume1/@sandboxes"));
        assert!(has("--property=DeviceAllow=/dev/zd16 rw"));
        assert!(has("--property=DevicePolicy=closed"));
        assert!(has("--property=ProtectSystem=strict"));
        assert!(!args.iter().any(|arg| arg.contains("PrivateNetwork")), "the mirrors are reached");
        // dpkg gives sudo its set-user-ID bit: never RestrictSUIDSGID.
        assert!(!args.iter().any(|arg| arg.contains("RestrictSUIDSGID")));
        assert_eq!(args[args.len() - 2..], ["build-sandbox-base", "7b7d"]);
        assert_eq!(args[0], "--unit=zendiloos-sandbox-base.service");
    }
}
