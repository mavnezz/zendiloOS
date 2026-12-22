//! Sandboxes, small virtual machines for coding agents
//! (docs/architecture.md, 4.17): the plugin's facts, its storage and the
//! base images every sandbox's system disk is cloned from.
//!
//! The storage is one dataset, `<pool>/zendiloos.sandboxes` (`setuid`,
//! `devices` and `exec` off), mounted by its own unit at
//! `/volume<N>/@sandboxes`. libvirt's daemon is not bound to it: without
//! the pool, libvirt and every VM still start, and a sandbox's start looks
//! at the mount itself. A base image is the sparse zvol `base-<n>` below it
//! with the snapshot `@ready`, and its kernel and initramfs in
//! `/volume<N>/@sandboxes/base-<n>/`.
//!
//! A base is built by `mmdebstrap` from Debian's signed archives in a unit
//! of its own (`build-sandbox-base`, see [`crate::sandbox_base`]): the
//! storage's folder its only writable place, the network allowed. Its tree
//! lies meanwhile on the dataset `<pool>/zendiloos.sandboxes/build`, the
//! only one of the sandboxes' that programs may run from, mounted only
//! inside that unit; it goes once the tree was written onto the zvol.
//!
//! A build cut off (the agent stopped, the machine lost power) leaves a zvol
//! without `@ready`, the tree's dataset and their folders: they go at the
//! agent's next start ([`Sandboxes::recover`]) and before the next build.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zendiloos_agent_proto::{
    PoolName, Response, SANDBOX_RELAY_UNIT, SANDBOXES_DATASET, SANDBOXES_DIRECTORY, SandboxBase,
    SandboxBaseBuilt, SandboxBaseFacts, SandboxStorage, VolumeNumber,
};
use zendiloos_exec::{ExecError, Limits, Program, Surroundings};

use crate::accounts::AccountFiles;
use crate::etc_units::EtcUnits;
use crate::operations::OperationError;
use crate::pools::{HostPaths, Pools};
use crate::sandbox_base::{BaseJob, DEBIAN_KEYRINGS};
use crate::volume_archive::{UnitLine, encode};

mod checkpoints;
mod domain_xml;
mod life;
pub(crate) mod run;
mod undo;
mod units;

pub(crate) use checkpoints::Changes;
pub use run::{report as report_sandbox_unit, sandbox_down, sandbox_files, sandbox_up};
pub use undo::{NotUndone, PreparedUndo, prepare_sandbox_undo, sandbox_undo};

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
/// Most of dpkg's statoverrides read.
const MAX_STATOVERRIDE: u64 = 1024 * 1024;
/// What a build's unit may do besides what any root process may: give files
/// their owners, modes and capabilities as dpkg does, run maintainer scripts
/// as other users (apt fetches as `_apt`), mount `/proc`, `/sys` and the
/// build's dataset, and `chroot`; `useradd` tells the audit log.
const BUILD_CAPABILITIES: &str = "CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID \
     CAP_SETUID CAP_SETGID CAP_SETFCAP CAP_MKNOD CAP_KILL CAP_SYS_ADMIN CAP_SYS_CHROOT CAP_AUDIT_WRITE";
/// What a build's unit may not see: the agent's other units' list
/// ([`crate::volumes::SANDBOX`]) and the other secrets on the system.
const BUILD_HIDDEN: [&str; 13] = [
    "-/etc/zendiloos",
    "-/etc/shadow",
    "-/etc/gshadow",
    "-/etc/ssh",
    "-/etc/ssl/private",
    "-/var/lib/zendiloos",
    "-/var/lib/zendiloos-agent",
    "-/var/lib/zendiloos-backup",
    "-/var/lib/zendiloos-acme",
    "-/var/lib/libvirt",
    "-/var/lib/swtpm-localca",
    "-/var/lib/samba",
    "-/etc/libvirt",
];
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
    /// dpkg's statoverrides, where the plugin's installation gives
    /// `libvirt_qemu` its mode.
    pub statoverride: PathBuf,
    /// QEMU's folder of libvirt's, as dpkg's statoverride names it.
    pub libvirt_qemu: PathBuf,
    /// systemd's SSH generator, which the installation masks.
    pub ssh_generator: PathBuf,
    /// Where Debian's archive keyring is looked for: the folder of
    /// [`DEBIAN_KEYRINGS`]; other than that only in tests.
    pub keyrings: PathBuf,
    /// Where running sandboxes' run directories are
    /// ([`zendiloos_agent_proto::SANDBOX_RUN`]).
    pub run: PathBuf,
    /// The guest tools the package ships, which the tools disk is made of
    /// ([`zendiloos_agent_proto::SANDBOX_GUEST_FILES`]).
    pub guest_files: PathBuf,
    /// Each sandbox's domain as defined last, its settings and whether it
    /// starts with the machine: `/etc/zendiloos/sandboxes`.
    pub domains: PathBuf,
    /// ZFS's cache's statistics, with the least it keeps (`c_min`).
    pub arcstats: PathBuf,
    /// This boot's id, and the boot the sandboxes last started with the
    /// machine in (in the agent's state directory).
    pub boot_id: PathBuf,
    pub started: PathBuf,
    /// The NAS's time zone, by where the link leads.
    pub localtime: PathBuf,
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
            statoverride: PathBuf::from("/var/lib/dpkg/statoverride"),
            libvirt_qemu: PathBuf::from("/var/lib/libvirt/qemu"),
            ssh_generator: PathBuf::from("/etc/systemd/system-generators/systemd-ssh-generator"),
            keyrings: PathBuf::from("/usr/share/keyrings"),
            run: PathBuf::from(zendiloos_agent_proto::SANDBOX_RUN),
            guest_files: PathBuf::from(zendiloos_agent_proto::SANDBOX_GUEST_FILES),
            domains: PathBuf::from("/etc/zendiloos/sandboxes"),
            arcstats: PathBuf::from("/proc/spl/kstat/zfs/arcstats"),
            boot_id: PathBuf::from("/proc/sys/kernel/random/boot_id"),
            started: PathBuf::from("/var/lib/zendiloos-agent/sandboxes-started-boot"),
            localtime: PathBuf::from("/etc/localtime"),
        }
    }
}

/// The programs sandboxes need, from the agent's tools.
#[derive(Debug, Clone)]
pub(crate) struct SandboxTools {
    pub zfs: Program,
    pub zpool: Program,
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
    /// libvirt's client, run with fixed arguments on the sandboxes'
    /// domains alone.
    pub run_virsh: Program,
    /// The shadow tools for each sandbox's QEMU account, in units of their
    /// own ([`EtcUnits`]).
    pub useradd: Program,
    pub userdel: Program,
    pub groupadd: Program,
    pub groupdel: Program,
    pub etc: EtcUnits,
}

#[derive(Debug)]
pub(crate) struct Sandboxes {
    tools: SandboxTools,
    paths: SandboxPaths,
    host: HostPaths,
    accounts: AccountFiles,
    /// One build at a time; a second is refused, never queued.
    building: tokio::sync::Mutex<()>,
    /// One change of the storage's datasets at a time: a base made,
    /// snapshotted or removed, what a build left cleared, the storage
    /// taken off its pool.
    serial: tokio::sync::Mutex<()>,
    /// One change of a sandbox at a time, each its own.
    changes: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One start at a time from the memory's reckoning to its domain
    /// running, so two starts never both take the last of it.
    starting: tokio::sync::Mutex<()>,
    /// The shares' snapshots: a sandbox's checkpoints.
    pools: Arc<Pools>,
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

/// The sandboxes' mount units there are, by volume, with the pool each
/// names (none where it names no `<pool>/zendiloos.sandboxes`).
fn sandboxes_units(host: &HostPaths) -> Vec<(VolumeNumber, Option<PoolName>)> {
    let Ok(entries) = fs::read_dir(&host.units) else { return Vec::new() };
    let mut found = Vec::new();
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
        let pool = fs::read_to_string(entry.path()).ok().and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("What="))
                .and_then(|what| what.strip_suffix(&format!("/{SANDBOXES_DATASET}")))
                .and_then(|pool| PoolName::parse(pool).ok())
        });
        found.push((volume, pool));
    }
    found.sort_by_key(|(volume, _)| volume.get());
    found
}

/// Where the sandboxes' storage is: the mount unit of a volume's
/// `@sandboxes` that names `<pool>/zendiloos.sandboxes`. Two such units (a
/// hand's work: zendiloOS writes one only where there is none, see
/// [`storage_elsewhere`]) count as none, so nothing goes to the wrong place.
pub(crate) fn sandboxes_storage(host: &HostPaths) -> Option<SandboxStorage> {
    match &sandboxes_units(host)[..] {
        [(volume, Some(pool))] => Some(SandboxStorage { pool: pool.clone(), volume: *volume }),
        _ => None,
    }
}

/// The sandboxes' storage on another volume than `volume`, by its unit:
/// that one is the storage zendiloOS set up, and a second pool that
/// carries the dataset (imported from another installation) is not
/// mounted as one. Said as the pool the unit names, or its volume.
pub(crate) fn storage_elsewhere(host: &HostPaths, volume: VolumeNumber) -> Option<String> {
    sandboxes_units(host).into_iter().find(|(other, _)| *other != volume).map(|(other, pool)| {
        pool.map_or_else(|| format!("volume {}", other.get()), |pool| pool.as_str().to_owned())
    })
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
    /// The keyring its signatures are checked with, where it names one.
    signed_by: Option<String>,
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
            let signed_by = field("Signed-By").filter(|keyring| !keyring.is_empty());
            for uri in words("URIs") {
                found.push(Source {
                    uri,
                    suites: suites.clone(),
                    components: components.clone(),
                    signed_by: signed_by.clone(),
                });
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
            let (options, rest) = match rest.strip_prefix('[') {
                Some(options) => options.split_once(']').unwrap_or(("", "")),
                None => ("", rest),
            };
            let signed_by = options.split_whitespace().find_map(|option| {
                let (key, value) = option.split_once('=')?;
                key.eq_ignore_ascii_case("signed-by").then(|| value.to_owned())
            });
            let mut words = rest.split_whitespace();
            if let (Some(uri), Some(suite)) = (words.next(), words.next()) {
                found.push(Source {
                    uri: uri.to_owned(),
                    suites: vec![suite.to_owned()],
                    components: words.map(str::to_owned).collect(),
                    signed_by,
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
/// own sources use for them, Debian's own where they name none. Only
/// Debian's: a source counts only where it is checked with Debian's archive
/// keyring (`Signed-By`, as Debian 13's `debian.sources` names it), names
/// `suite`'s suites alone and `main`; the first such names each mirror. A
/// third party's archive the NAS may have added, even one whose path ends
/// in `debian` and that names the suite with `main`, is never taken. `sources`
/// are each file's name and text.
pub(crate) fn debian_sources(sources: &[(String, String)], suite: &str) -> Vec<String> {
    let all: Vec<Source> =
        sources.iter().flat_map(|(name, text)| sources_in(text, name.ends_with(".sources"))).collect();
    let of_suite =
        |name: &str| name == suite || name.strip_prefix(suite).is_some_and(|rest| rest.starts_with('-'));
    let debians = |source: &&Source| {
        source.signed_by.as_deref().is_some_and(|keyring| DEBIAN_KEYRINGS.contains(&keyring))
            && source.suites.iter().all(|name| of_suite(name))
    };
    let uri_for = |wanted: &str, kind: &str| {
        all.iter()
            .filter(debians)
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
    pub(crate) fn new(
        tools: SandboxTools,
        paths: SandboxPaths,
        host: HostPaths,
        accounts: AccountFiles,
        pools: Arc<Pools>,
    ) -> Self {
        Self {
            tools,
            paths,
            host,
            accounts,
            building: tokio::sync::Mutex::new(()),
            serial: tokio::sync::Mutex::new(()),
            changes: Mutex::default(),
            starting: tokio::sync::Mutex::new(()),
            pools,
        }
    }

    /// The lock of `id`'s changes.
    fn changes_of(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(changes.entry(id.to_owned()).or_default())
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
        let (cores, cpu_virtualization) = self.cpu_facts();
        let meminfo = fs::read_to_string(&self.paths.meminfo).unwrap_or_default();
        let storage = sandboxes_storage(&self.host);
        let bases = match &storage {
            Some(storage) => self.bases(storage).await?,
            None => None,
        };
        let relay = self.paths.system_units.join(SANDBOX_RELAY_UNIT).exists();
        let relay_enabled = relay
            && zendiloos_exec::run(
                &self.tools.systemctl,
                ["is-enabled", "--quiet", SANDBOX_RELAY_UNIT],
                QUICK,
            )
            .await
            .is_ok_and(|output| output.status.success());
        let mut statoverride = String::new();
        if let Ok(file) = fs::File::open(&self.paths.statoverride) {
            let _ = file.take(MAX_STATOVERRIDE).read_to_string(&mut statoverride);
        }
        Ok(Response::SandboxHost {
            architecture: zendiloos_agent_proto::ARCHITECTURE.to_owned(),
            kvm: self.paths.kvm.exists(),
            cpu_virtualization,
            vsock: self.paths.vsock.exists(),
            cores,
            memory_bytes: crate::vms::memory_bytes(&meminfo),
            missing: self.missing(),
            relay,
            relay_enabled,
            qemu_folder_overridden: overridden(&statoverride, &self.paths.libvirt_qemu),
            // A link to /dev/null, or whatever an administrator put there.
            ssh_generator_masked: fs::symlink_metadata(&self.paths.ssh_generator).is_ok(),
            unused_storage: self.unused_storage(storage.as_ref()).await,
            storage,
            bases_known: bases.is_some(),
            bases: bases.unwrap_or_default(),
        })
    }

    /// The machine's threads, and its CPU's virtualisation on amd64.
    fn cpu_facts(&self) -> (u32, Option<String>) {
        let mut cpuinfo = String::new();
        if let Ok(file) = fs::File::open(&self.paths.cpuinfo) {
            let _ = file.take(MAX_CPUINFO).read_to_string(&mut cpuinfo);
        }
        crate::vms::cpu_facts(&cpuinfo)
    }

    /// The pools other than the storage's that carry a dataset
    /// `zendiloos.sandboxes`: imported from another installation, never
    /// mounted as the storage (see [`storage_elsewhere`]).
    async fn unused_storage(&self, storage: Option<&SandboxStorage>) -> Vec<PoolName> {
        let args = ["list", "-H", "-o", "name", "-t", "filesystem", "-d", "1"];
        let Ok(output) = zendiloos_exec::run(&self.tools.zfs, args, QUICK).await else { return Vec::new() };
        if !output.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_suffix(&format!("/{SANDBOXES_DATASET}")))
            .filter_map(|pool| PoolName::parse(pool).ok())
            .filter(|pool| storage.is_none_or(|storage| &storage.pool != pool))
            .collect()
    }

    /// The zvols `base-<n>` on the storage as ZFS lists them, `ready` for
    /// those with `@ready`; none where the dataset cannot be listed (its
    /// pool not imported).
    async fn listed(
        &self,
        storage: &SandboxStorage,
    ) -> Result<Option<Vec<SandboxBaseFacts>>, OperationError> {
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let args =
            ["list", "-H", "-p", "-r", "-t", "volume,snapshot", "-o", "name,referenced,clones", &dataset];
        let output = zendiloos_exec::run(&self.tools.zfs, args, QUICK).await?;
        if !output.status.success() {
            tracing::warn!(stderr = output.stderr.trim(), "sandboxes: the bases cannot be listed");
            return Ok(None);
        }
        Ok(Some(bases_listed(&String::from_utf8_lossy(&output.stdout), &dataset)))
    }

    /// The base images on the storage: their zvols, whether each is ready
    /// (`@ready`, and its kernel and initramfs beside) and its clones; none
    /// where they cannot be looked at (the pool not imported).
    async fn bases(&self, storage: &SandboxStorage) -> Result<Option<Vec<SandboxBaseFacts>>, OperationError> {
        let Some(mut bases) = self.listed(storage).await? else { return Ok(None) };
        let root = sandboxes_root(&self.host, storage.volume);
        for facts in &mut bases {
            let folder = root.join(facts.base.name());
            facts.ready &= folder.join("vmlinuz").is_file() && folder.join("initrd.img").is_file();
        }
        Ok(Some(bases))
    }

    /// What builds cut off left (the agent stopped, the machine lost power):
    /// every zvol `base-<n>` without `@ready` and the build's tree, then
    /// their folders (a kernel copied out, the tree's mount point) and the
    /// folder of a base whose zvol is gone. The caller holds `serial`, and
    /// no build runs.
    async fn clear_unfinished(&self, storage: &SandboxStorage) -> Result<(), OperationError> {
        let Some(listed) = self.listed(storage).await? else { return Ok(()) };
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let root = sandboxes_root(&self.host, storage.volume);
        let mut folders = Vec::new();
        for facts in listed.iter().filter(|facts| !facts.ready) {
            tracing::warn!(base = facts.base.get(), "sandboxes: a base image whose build was cut off goes");
            self.destroy(&format!("{dataset}/{}", facts.base.name())).await?;
            folders.push(root.join(facts.base.name()));
        }
        let build = format!("{dataset}/{BUILD_DATASET}");
        if self.exists(&build).await? {
            tracing::warn!("sandboxes: the tree of a build that was cut off goes");
            self.destroy(&build).await?;
        }
        folders.push(root.join(BUILD_DATASET));
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if SandboxBase::of_name(&name)
                    .is_some_and(|base| !listed.iter().any(|facts| facts.base == base))
                {
                    folders.push(entry.path());
                }
            }
        }
        folders.sort();
        folders.dedup();
        folders.retain(|folder| fs::symlink_metadata(folder).is_ok());
        self.remove_folders(&root, &folders).await
    }

    /// At the agent's start: a copy back of a folder no request waits for
    /// any more is stopped; a build's unit no request waits for any more
    /// (the agent ended without stopping it) is stopped, and what builds cut
    /// off left goes ([`Sandboxes::clear_unfinished`]). Waits for the
    /// storage's lock as any change does; a build that began meanwhile
    /// clears it itself.
    pub(crate) async fn recover(&self) {
        self.stop_leftover_undos().await;
        let _serial = self.serial.lock().await;
        if self.building.try_lock().is_err() {
            return;
        }
        let Some(storage) = sandboxes_storage(&self.host) else { return };
        let active = zendiloos_exec::run(&self.tools.systemctl, ["is-active", "--quiet", BUILD_UNIT], QUICK)
            .await
            .is_ok_and(|output| output.status.success());
        if active {
            tracing::warn!("sandboxes: a base image's build nobody waits for is stopped");
            if let Err(error) = run(&self.tools.systemctl, &["stop", BUILD_UNIT], SLOW).await {
                tracing::warn!(%error, "sandboxes: the build's unit was not stopped");
                return;
            }
        }
        if let Err(error) = self.clear_unfinished(&storage).await {
            tracing::warn!(%error, "sandboxes: what a cut-off build left stays until the next build");
        }
    }

    /// Takes the storage off its pool ([`Request::RemoveSandboxStorage`]):
    /// refused while a build runs or a zvol is below its dataset; what a
    /// build cut off left goes first. Of a pool that is gone for good only
    /// the mount unit is there to go.
    ///
    /// [`Request::RemoveSandboxStorage`]: zendiloos_agent_proto::Request::RemoveSandboxStorage
    pub(crate) async fn remove_storage(
        &self,
        pool: &PoolName,
        volume: VolumeNumber,
        pool_gone: bool,
        pools: &Pools,
    ) -> Result<Response, OperationError> {
        let Ok(_building) = self.building.try_lock() else {
            return Err(refused("a base image is being built"));
        };
        let _serial = crate::waiting::lock(&self.serial).await?;
        let storage = self.storage_is(pool, volume)?;
        if pool_gone {
            self.require_gone(pool).await?;
            if let Some(id) = self.kept_sandboxes().first() {
                return Err(refused(format!("the sandbox {} is kept there: remove it first", id.as_str())));
            }
            pools.forget_sandboxes(pool, volume).await?;
            return Ok(Response::Done);
        }
        self.clear_unfinished(&storage).await?;
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        if self.exists(&dataset).await? {
            let args = ["list", "-H", "-o", "name", "-t", "volume", "-r", dataset.as_str()];
            let output = zendiloos_exec::run(&self.tools.zfs, args, QUICK).await?;
            if !output.status.success() {
                return Err(OperationError::Failed(format!("zfs failed: {}", output.stderr.trim())));
            }
            let zvols = String::from_utf8_lossy(&output.stdout).into_owned();
            if let Some(zvol) = zvols.lines().map(str::trim).find(|line| !line.is_empty()) {
                return Err(refused(format!(
                    "{zvol} is on the sandboxes' storage: remove its base image or sandbox first"
                )));
            }
        }
        pools.disable_sandboxes(pool, volume).await?;
        Ok(Response::Done)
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

    /// Before the storage goes on `pool`: the plugin installed. That no
    /// other volume holds it is checked where its unit is written, under
    /// the pools' lock ([`Pools::enable_sandboxes`]).
    pub(crate) fn may_set_up(&self) -> Result<(), OperationError> {
        self.require_installed()
    }

    /// Refused where `pool` is imported: it is not gone.
    async fn require_gone(&self, pool: &PoolName) -> Result<(), OperationError> {
        let output = zendiloos_exec::run(&self.tools.zpool, ["list", "-H", "-o", "name"], QUICK)
            .await?
            .success(&self.tools.zpool)?;
        if String::from_utf8_lossy(&output.stdout).lines().any(|line| line.trim() == pool.as_str()) {
            return Err(refused(format!("{} is imported", pool.as_str())));
        }
        Ok(())
    }

    /// Whether the dataset or zvol is there. Only ZFS's "dataset does not
    /// exist", with the pool there, says it is not: ZFS says the same of
    /// every dataset of a pool that is not imported, and anything else is
    /// no answer. A disk taken for gone that is not would stay behind with
    /// nothing that names it.
    async fn exists(&self, name: &str) -> Result<bool, OperationError> {
        let output = zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", name], QUICK).await?;
        if output.status.success() {
            return Ok(true);
        }
        let complaint = output.stderr.trim().replace('\n', " ");
        let pool = name.split('/').next().unwrap_or(name);
        if complaint.contains("dataset does not exist") {
            let imported =
                zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", pool], QUICK).await?;
            if imported.status.success() {
                return Ok(false);
            }
            return Err(OperationError::Failed(format!(
                "the pool {pool} is not imported: whether {name} is on it cannot be said"
            )));
        }
        Err(OperationError::Failed(format!("ZFS does not say whether {name} is there: {complaint}")))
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
        let keyring = self.debian_keyring()?;
        let dataset = format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str());
        let zvol = format!("{dataset}/{}", base.name());
        let build = format!("{dataset}/{BUILD_DATASET}");
        let root = sandboxes_root(&self.host, storage.volume);
        {
            let _serial = crate::waiting::lock(&self.serial).await?;
            // What builds cut off left, this number's among it.
            self.clear_unfinished(&storage).await?;
            if self.exists(&zvol).await? {
                return Err(refused(format!("{} is there already", base.name())));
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
        let built = self.build_in_unit(&storage, base, &build, &zvol, &root, keyring).await;
        // Whatever ended the build, what it made is settled now: never left
        // because its client hung up or the agent stops, which a wait for
        // a turn would give up on.
        let _serial = self.serial.lock().await;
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
                // Its folders, which a unit stopped halfway leaves: the
                // tree's mount point, a kernel copied out.
                let folders: Vec<PathBuf> = [root.join(BUILD_DATASET), root.join(base.name())]
                    .into_iter()
                    .filter(|folder| fs::symlink_metadata(folder).is_ok())
                    .collect();
                if let Err(again) = self.remove_folders(&root, &folders).await {
                    tracing::warn!(%again, "sandboxes: the folders of a failed build were not removed");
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
        keyring: PathBuf,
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
            keyring,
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

    /// Debian's archive keyring, the `.pgp` Debian 13 names or the `.gpg`
    /// beside it: the only keys a base's packages are checked with.
    fn debian_keyring(&self) -> Result<PathBuf, OperationError> {
        DEBIAN_KEYRINGS
            .iter()
            .filter_map(|keyring| Path::new(keyring).file_name())
            .map(|name| self.paths.keyrings.join(name))
            .find(|keyring| keyring.is_file())
            .ok_or_else(|| refused("Debian's archive keyring is missing: install debian-archive-keyring"))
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
        self.zvol_device_within(zvol, Duration::from_secs(30)).await
    }

    /// [`Sandboxes::zvol_device`], waiting up to `within` in all: ZFS makes
    /// a clone's device in the background, which takes its time on a busy or
    /// nested machine, and udev its link after. udev is let settle for at
    /// most what is left of it, then the link looked for a tenth of a second
    /// at a time for up to five seconds, again and again. From ten seconds
    /// on, and every thirty after, udev is asked to go through the zvols'
    /// devices again (`change`), so an event that went missing does not
    /// leave a link missing for good; from twenty seconds on, and every
    /// minute after, ZFS is asked to make the zvol's device again
    /// (`volmode=none`, then `dev`), for a device ZFS failed to make: it
    /// never tries again by itself. Only for a zvol nobody uses: the
    /// callers' are new, or a stopped sandbox's.
    async fn zvol_device_within(&self, zvol: &str, within: Duration) -> Result<PathBuf, OperationError> {
        const NUDGE_FIRST: Duration = Duration::from_secs(10);
        const NUDGE_EVERY: Duration = Duration::from_secs(30);
        const REMAKE_FIRST: Duration = Duration::from_secs(20);
        const REMAKE_EVERY: Duration = Duration::from_secs(60);
        let link = self.paths.zvols.join(zvol);
        let started = Instant::now();
        let until = started + within;
        let (mut nudge, mut remake) = (started + NUDGE_FIRST, started + REMAKE_FIRST);
        let (mut nudged, mut remade) = (0_u32, 0_u32);
        loop {
            if Instant::now() >= remake {
                for mode in ["volmode=none", "volmode=dev"] {
                    let _ = zendiloos_exec::run(&self.tools.zfs, ["set", mode, zvol], QUICK).await;
                }
                remade += 1;
                remake = Instant::now() + REMAKE_EVERY;
            }
            if Instant::now() >= nudge {
                let args = ["trigger", "--action=change", "--subsystem-match=block", "--sysname-match=zd*"];
                let _ = zendiloos_exec::run(&self.tools.udevadm, args, QUICK).await;
                nudged += 1;
                nudge = Instant::now() + NUDGE_EVERY;
            }
            let left = until.saturating_duration_since(Instant::now()).as_secs().clamp(1, 30);
            let settle = format!("--timeout={left}");
            let _ = zendiloos_exec::run(&self.tools.udevadm, ["settle", settle.as_str()], QUICK).await;
            let round = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(node) = fs::canonicalize(&link) {
                    let waited = started.elapsed().as_secs();
                    if waited >= 2 {
                        tracing::warn!(
                            zvol,
                            seconds = waited,
                            nudged,
                            remade,
                            "sandboxes: a zvol's device came late"
                        );
                    }
                    return Ok(node);
                }
                if Instant::now() >= round.min(until) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if Instant::now() >= until {
                break;
            }
        }
        // What is there instead, for whoever looks into why.
        let mut there: Vec<String> = link
            .parent()
            .and_then(|folder| fs::read_dir(folder).ok())
            .map(|entries| {
                entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
            })
            .unwrap_or_default();
        there.sort();
        Err(OperationError::Failed(format!(
            "{} did not show up within {} s, udev asked again {nudged} times, ZFS {remade} times (there: {})",
            link.display(),
            within.as_secs(),
            there.join(", ")
        )))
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
        let bases = self.bases(&storage).await?.unwrap_or_default();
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
            self.remove_folders(&root, &[folder]).await?;
        }
        Ok(Response::Done)
    }

    /// Removes `folders` below the storage's folder `root` (a base's kernel
    /// and initramfs, a build's leftovers): `rm` in a unit that may write
    /// only that folder, as the agent itself may not.
    async fn remove_folders(&self, root: &Path, folders: &[PathBuf]) -> Result<(), OperationError> {
        if folders.is_empty() {
            return Ok(());
        }
        let rm = self.tools.rm.to_string_lossy().into_owned();
        let writable = format!("--property=ReadWritePaths={}", root.display());
        let folders: Vec<String> =
            folders.iter().map(|folder| folder.to_string_lossy().into_owned()).collect();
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
        ]);
        args.extend(folders.iter().map(String::as_str));
        run(&self.tools.systemd_run, &args, QUICK).await
    }
}

/// Whether dpkg's statoverrides (`owner group mode path` a line) name
/// `folder`.
fn overridden(statoverride: &str, folder: &Path) -> bool {
    let folder = folder.to_string_lossy();
    statoverride.lines().any(|line| line.splitn(4, ' ').nth(3).is_some_and(|path| path.trim_end() == folder))
}

/// `systemd-run` for a base's build: this binary as `build-sandbox-base`,
/// hardened as far as dpkg and a chroot allow, which is less than the
/// agent's other units ([`crate::volumes::SANDBOX`]): the network (Debian's
/// mirrors), the capabilities dpkg and a chroot need, the storage's folder
/// `writable` its only writable place, the devices a chroot needs and the
/// base's zvol `device` alone of the disks, the system's secrets hidden.
///
/// Not there, and why: `SystemCallFilter=~@mount`, as the unit mounts the
/// tree's dataset and mmdebstrap's root mode mounts `/proc`, `/sys` and
/// `/dev`'s nodes into the tree; `RestrictSUIDSGID`, as dpkg gives sudo its
/// set-user-ID bit; `PrivateNetwork` and `RestrictAddressFamilies=AF_UNIX`,
/// for the mirrors; `PrivateDevices`, for ZFS and the zvol.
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
        // Read-only /proc/sys and /sys in the unit's own view; the /proc
        // and /sys mmdebstrap mounts into the tree are its own mounts,
        // which this does not cover.
        "ProtectKernelTunables=yes".to_owned(),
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
        // The secrets the agent's other units hide, and the keys of the
        // plugins' and services' own: the Backup plugin's SSH key and
        // rclone's remotes, ACME's accounts and keys, the VMs' UEFI keys,
        // TPMs and their CA, Samba's password database, TLS keys.
        format!("InaccessiblePaths={}", BUILD_HIDDEN.join(" ")),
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
        // As Debian 13's installer writes it.
        let deb822 = "Types: deb deb-src\nURIs: http://ftp.de.debian.org/debian/\nSuites: trixie trixie-updates\n\
                      Components: main non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n\n\
                      Types: deb\nURIs: http://ftp.de.debian.org/debian-security/\nSuites: trixie-security\n\
                      Components: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n";
        // A third party's naming the suite, even with `main` and a path
        // that ends in `debian`, is never taken for Debian's: azlux's and
        // Jellyfin's archives, sorted before Debian's own.
        let third = "deb [signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian trixie stable\n\
                     deb http://apt.example.com/repo trixie main\n\
                     deb [signed-by=/usr/share/keyrings/azlux-archive-keyring.gpg] http://packages.azlux.fr/debian/ trixie main\n";
        let jellyfin = "Types: deb\nURIs: https://repo.jellyfin.org/debian\nSuites: trixie\nComponents: main\n\
                        Architectures: amd64\nSigned-By: /etc/apt/keyrings/jellyfin.gpg\n";
        let sources = vec![
            ("azlux.list".to_owned(), third.to_owned()),
            ("debian.sources".to_owned(), deb822.to_owned()),
            ("jellyfin.sources".to_owned(), jellyfin.to_owned()),
        ];
        let lines = debian_sources(&sources, "trixie");
        assert_eq!(
            lines,
            [
                "deb http://ftp.de.debian.org/debian trixie main",
                "deb http://ftp.de.debian.org/debian trixie-updates main",
                "deb http://ftp.de.debian.org/debian-security trixie-security main",
            ]
        );
        // Only third parties': Debian's own mirrors.
        let only_theirs = vec![
            ("azlux.list".to_owned(), third.to_owned()),
            ("jellyfin.sources".to_owned(), jellyfin.to_owned()),
        ];
        assert_eq!(
            debian_sources(&only_theirs, "trixie"),
            [
                "deb http://deb.debian.org/debian trixie main",
                "deb http://deb.debian.org/debian trixie-updates main",
                "deb http://security.debian.org/debian-security trixie-security main",
            ]
        );
        // Even one that names Debian's keyring is passed by where it names
        // another release's suites.
        let other = "Types: deb\nURIs: http://mirror.example.org/debian\nSuites: trixie bookworm\nComponents: main\n\
                     Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n";
        let lines = debian_sources(&[("other.sources".to_owned(), other.to_owned())], "trixie");
        assert_eq!(lines[0], "deb http://deb.debian.org/debian trixie main");
        // The one-line format, options and comments read past; a line
        // without Debian's keyring is not Debian's.
        let list = "# deb cdrom:[Debian 13]/ trixie main\n\
                    deb http://unsigned.example.org/debian trixie main\n\
                    deb [arch=amd64 signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] http://apt-cache.lan:3142/mirror.example.org/debian/ trixie main contrib # here\n\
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
        assert!(has("--property=ProtectKernelTunables=yes"));
        // The secrets the agent's other units hide, and the plugins' keys.
        let hidden = args.iter().find(|arg| arg.starts_with("--property=InaccessiblePaths=")).unwrap();
        for secret in crate::volumes::SANDBOX
            .iter()
            .filter_map(|property| property.strip_prefix("--property=InaccessiblePaths="))
            .flat_map(str::split_whitespace)
            .chain(["-/var/lib/zendiloos-backup", "-/var/lib/zendiloos-acme", "-/var/lib/swtpm-localca"])
        {
            assert!(hidden.split(['=', ' ']).any(|path| path == secret), "{secret}: {hidden}");
        }
        assert!(!args.iter().any(|arg| arg.contains("PrivateNetwork")), "the mirrors are reached");
        // dpkg gives sudo its set-user-ID bit: never RestrictSUIDSGID.
        assert!(!args.iter().any(|arg| arg.contains("RestrictSUIDSGID")));
        assert_eq!(args[args.len() - 2..], ["build-sandbox-base", "7b7d"]);
        assert_eq!(args[0], "--unit=zendiloos-sandbox-base.service");
    }

    #[test]
    fn a_statoverride_is_found_by_its_folder() {
        let folder = Path::new("/var/lib/libvirt/qemu");
        assert!(overridden(
            "root root 0755 /var/lib/sudo\nroot libvirt-qemu 0751 /var/lib/libvirt/qemu\n",
            folder
        ));
        assert!(!overridden("root root 0751 /var/lib/libvirt/qemu/nvram\n", folder));
        assert!(!overridden("", folder));
    }
}
