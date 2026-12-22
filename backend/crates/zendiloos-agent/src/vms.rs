//! Virtual machines through libvirt (docs/architecture.md, 4.13).
//!
//! libvirt's daemon runs outside this sandbox and does the work: it starts
//! QEMU as `libvirt-qemu`, confined by AppArmor, and passt for user-mode
//! networking. The agent talks to it with `virsh` over its Unix socket and
//! only ever names domains `zendiloos-<id>`; it never lists, changes or
//! removes another. Each domain's XML is built here from the checked
//! [`VmSpec`], never from text a client sent, and kept as
//! `/etc/zendiloos/vms/zendiloos-<id>.xml`; a change defines it anew from
//! the whole spec, so nothing is ever edited in place.
//!
//! The VMs' storage is in one or more locations, each the dataset
//! `<pool>/zendiloos.vms` of a pool zendiloOS made, mounted by its own unit
//! at `/volume<N>/@vms`. A VM's disks are sparse zvols
//! `<pool>/zendiloos.vms/<id>-disk<N>` (`volmode=dev`: no partitions of them
//! show up on the host), each on the location it was made on; they grow
//! and are added or removed only while it is shut off. Its CD drives hold
//! images of the library, `/volume<N>/@vms/isos/<image>.iso` on the first
//! location (zendiloosd says which volume that is), copied there
//! from a share by a unit of its own (`copy-vm-iso`, see [`crate::vm_iso`])
//! or uploaded through a pipe into one (`receive-vm-image`, see
//! [`crate::vm_upload`]): QEMU never sees a share, and libvirt, which hands
//! the files it attaches to QEMU's account, never changes a file in one. A
//! drive's medium changes while the VM runs too.
//!
//! The console is QEMU's VNC server on a Unix socket in
//! `/run/zendiloos-vms` (`libvirt-qemu`'s, made by systemd-tmpfiles). The
//! agent opens it without following a link, connects, and hands the socket
//! to zendiloosd, as it hands a terminal's master.
//!
//! A VM may have a TPM 2.0 (swtpm, whose state libvirt keeps in
//! `/var/lib/libvirt/swtpm/<uuid>`, which a redefinition keeps as it keeps
//! the UUID) and UEFI with Secure Boot and Microsoft's keys enrolled
//! (Debian's `OVMF_CODE_4M.ms.fd` and `OVMF_VARS_4M.ms.fd`, which libvirt
//! picks from the firmware QEMU describes), and be given USB and PCI
//! devices of the host's ([`devices`]). Its disks are snapshotted together
//! ([`snapshots`]) and backed up into a share or onto a removable drive, and
//! restored, by units of their own ([`backups`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zendiloos_agent_proto::{
    InterfaceName, PciAddress, PoolName, Response, VM_CONSOLES, VM_IMAGE_UPLOAD_MAX, VM_IMAGES_DIRECTORY,
    VMS_DATASET, VMS_DIRECTORY, VmAction, VmBoot, VmDisk, VmDiskBus, VmDiskSlot, VmDriveSlot, VmFirmware,
    VmId, VmImageFile, VmImageId, VmIsoSource, VmNetwork, VmNicModel, VmOs, VmSpec, VmStorage, VmUsbDevice,
    VmUuid, VolumeNumber,
};
use zendiloos_exec::{ExecError, Limits, Program, Surroundings};

use crate::operations::OperationError;
use crate::pools::{HostPaths, link_units};
use crate::vm_iso::IsoJob;
use crate::vm_upload::UploadJob;
use crate::volume_archive::{UnitLine, encode};
pub use devices::DevicePaths;

/// libvirt's system instance; `virsh` is always told so, whatever its
/// environment would say.
const CONNECT: [&str; 2] = ["--connect", "qemu:///system"];
/// Room for the list of all snapshots too, some 100 bytes each.
const QUICK: Limits =
    Limits { timeout: Duration::from_secs(60), max_stdout: crate::pools::SNAPSHOTS_LIMITS.max_stdout };
/// Starting a VM waits for QEMU; destroying a large zvol takes a while.
const SLOW: Limits = Limits { timeout: Duration::from_secs(5 * 60), max_stdout: 1024 * 1024 };
/// What an ISO's copy may take; zendiloosd waits two hours for a long request.
const COPY_FOR: Duration = Duration::from_secs(100 * 60);
/// What an upload may take, from the browser's first byte to its last: a
/// large image over a slow line.
const UPLOAD_FOR: Duration = Duration::from_secs(12 * 3600);
/// How long the end of an upload is waited for once its pipe is closed:
/// the image written out and named. Within a quick request's time.
const FINISH_WITHIN: Duration = Duration::from_secs(90);
/// Uploads under way at once.
const UPLOADS_AT_ONCE: usize = 4;
/// An upload's end nobody asked for is forgotten after this.
const UPLOAD_KEPT: Duration = Duration::from_secs(15 * 60);
/// Most of `/proc/cpuinfo` read: a line of flags per thread.
const MAX_CPUINFO: u64 = 8 * 1024 * 1024;
/// The unit an ISO is copied in reads the share, whoever owns the file.
const COPY_CAPABILITIES: &str = "CAP_DAC_READ_SEARCH";
/// Marks the files zendiloOS writes for libvirt, so that one an
/// administrator wrote is never replaced.
const MARKER: &str = "# Written by zendiloOS";
/// What libvirt calls the states in which QEMU runs.
const ON: [&str; 6] = ["running", "idle", "blocked", "paused", "in shutdown", "pmsuspended"];
/// What a firmware's description says of OVMF with Microsoft's keys
/// enrolled, which Secure Boot needs.
const ENROLLED: [&str; 2] = ["\"enrolled-keys\"", "\"secure-boot\""];
/// A firmware's description read at most.
const MAX_DESCRIPTOR: u64 = 64 * 1024;

pub(crate) mod backups;
pub(crate) mod devices;
mod firmware;
mod snapshots;

/// Where the agent looks at the machine and keeps the domains' XML; other
/// than the real places only in tests.
#[derive(Debug, Clone)]
pub struct VmPaths {
    pub kvm: PathBuf,
    pub cpuinfo: PathBuf,
    pub meminfo: PathBuf,
    /// The host's devices a VM can be given, the IOMMU's groups among them.
    pub devices: DevicePaths,
    /// The firmware QEMU describes, `/usr/share/qemu/firmware`: OVMF with
    /// Microsoft's keys enrolled is there for Secure Boot.
    pub firmware: PathBuf,
    /// The host's own descriptions of firmware, `/etc/qemu/firmware`, which
    /// come before Debian's: zendiloOS's OVMF with Microsoft's certificates
    /// of 2023 too is described there ([`firmware`]).
    pub own_firmware: PathBuf,
    /// Where zendiloOS keeps the UEFI variables that description starts a
    /// VM from: the agent's state directory.
    pub variables: PathBuf,
    /// virt-firmware's copies of the certificates it enrols.
    pub certificates: PathBuf,
    /// libvirt's copies of the VMs' UEFI variables, `<domain>_VARS.fd`.
    pub nvram: PathBuf,
    /// The TPMs' states, `<uuid>/tpm2/` each, as swtpm keeps them.
    pub swtpm: PathBuf,
    /// Where systemd keeps transient units' files: those of backups and
    /// restores left running when the agent starts are there.
    pub transient: PathBuf,
    /// The accounts: swtpm's, whose a TPM's restored state becomes.
    pub passwd: PathBuf,
    /// The XML of each domain defined: `zendiloos-<id>.xml`.
    pub domains: PathBuf,
    /// Where the consoles' sockets are ([`VM_CONSOLES`]).
    pub consoles: PathBuf,
    /// Makes [`VmPaths::consoles`] at every boot, `libvirt-qemu`'s.
    pub tmpfiles: PathBuf,
    /// Lets the AppArmor profile libvirt makes for each VM use its console
    /// socket there: a file of zendiloOS's in the abstraction's own folder
    /// (Debian's QEMU driver clears `local/abstractions/libvirt-qemu` as
    /// obsolete).
    pub apparmor: PathBuf,
    /// Where the zvols' devices are: `/dev/zvol`.
    pub zvols: PathBuf,
    /// systemd-networkd's folder with zendiloOS's files, which say which
    /// bridges are internal networks.
    pub network: PathBuf,
    /// The rules that keep the NAS off them, as the network's changes
    /// write them ([`crate::internal_networks`]).
    pub internal: PathBuf,
    /// What VMs reach through passt ([`crate::vm_user_network`]).
    pub user_network: PathBuf,
    /// The host's routes, `/proc/1/net/route` and `/proc/1/net/ipv6_route`
    /// (the agent's own network is another): the cards of its default
    /// routes are where passt's connections may leave.
    pub routes: PathBuf,
    pub routes6: PathBuf,
    /// libvirt's own autostart, a link per domain: never on for
    /// zendiloOS's, which start with the machine through the agent.
    pub libvirt_autostart: PathBuf,
    /// This boot's id, `/proc/sys/kernel/random/boot_id`.
    pub boot_id: PathBuf,
    /// The boot the VMs last started with the machine in, in the agent's
    /// state directory.
    pub started: PathBuf,
}

impl Default for VmPaths {
    fn default() -> Self {
        Self {
            kvm: PathBuf::from("/dev/kvm"),
            cpuinfo: PathBuf::from("/proc/cpuinfo"),
            meminfo: PathBuf::from("/proc/meminfo"),
            devices: DevicePaths::default(),
            firmware: PathBuf::from("/usr/share/qemu/firmware"),
            own_firmware: PathBuf::from("/etc/qemu/firmware"),
            variables: PathBuf::from("/var/lib/zendiloos-agent/firmware"),
            certificates: PathBuf::from("/usr/lib/python3/dist-packages/virt/firmware/certs"),
            nvram: PathBuf::from("/var/lib/libvirt/qemu/nvram"),
            swtpm: PathBuf::from("/var/lib/libvirt/swtpm"),
            transient: PathBuf::from("/run/systemd/transient"),
            passwd: PathBuf::from("/etc/passwd"),
            domains: PathBuf::from("/etc/zendiloos/vms"),
            consoles: PathBuf::from(VM_CONSOLES),
            tmpfiles: PathBuf::from("/etc/tmpfiles.d/zendiloos-vms.conf"),
            apparmor: PathBuf::from("/etc/apparmor.d/abstractions/libvirt-qemu.d/zendiloos-consoles"),
            zvols: PathBuf::from("/dev/zvol"),
            network: PathBuf::from("/etc/systemd/network"),
            internal: PathBuf::from(crate::network::INTERNAL_NETWORKS),
            user_network: PathBuf::from(crate::vm_user_network::FILE),
            routes: PathBuf::from("/proc/1/net/route"),
            routes6: PathBuf::from("/proc/1/net/ipv6_route"),
            libvirt_autostart: PathBuf::from("/etc/libvirt/qemu/autostart"),
            boot_id: PathBuf::from("/proc/sys/kernel/random/boot_id"),
            started: PathBuf::from("/var/lib/zendiloos-agent/vms-started-boot"),
        }
    }
}

/// The programs the VMs need, from the agent's tools.
#[derive(Debug, Clone)]
pub(crate) struct VmTools {
    pub virsh: Program,
    pub zfs: Program,
    pub systemctl: Program,
    pub systemd_run: Program,
    /// Asks systemd-networkd whether a VM's bridge is one of the host's.
    pub busctl: Program,
    /// Waits for a snapshot's device to show, for a backup.
    pub udevadm: Program,
    /// Adds Microsoft's certificates of 2023 to the UEFI variables
    /// (python3-virt-firmware); may be missing.
    pub virt_fw_vars: Program,
    /// Only looked for: libvirt's daemon and QEMU, which libvirt runs, and
    /// swtpm, which it starts for a TPM.
    pub libvirtd: PathBuf,
    pub qemu: PathBuf,
    pub swtpm: PathBuf,
    /// Run in transient units.
    pub tmpfiles: PathBuf,
    pub rm: PathBuf,
}

/// The boot the VMs started with the machine in, and those of them still to
/// start: `vms-started-boot` in the agent's state directory.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    boot: String,
    pending: Vec<VmId>,
    /// Those that did not start, until zendiloosd took them to tell of
    /// ([`Vms::take_start_failures`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failed: Vec<VmId>,
}

/// How long a VM that did not start with the machine is tried again: a
/// pool imported late, a USB device or a bridge not there yet, libvirt
/// still starting.
const START_AGAIN_FOR: Duration = Duration::from_secs(10 * 60);
/// The pause before the first other try; each next one is twice as long,
/// up to a minute.
const START_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// How an upload's unit ended.
#[derive(Debug, Clone)]
enum Received {
    Stored(u64),
    Refused(String),
    Failed(String),
}

/// An upload under way: its end, once the unit ended.
#[derive(Debug)]
struct Upload {
    ended: tokio::sync::watch::Receiver<Option<(Instant, Received)>>,
}

#[derive(Debug)]
pub(crate) struct Vms {
    tools: VmTools,
    paths: VmPaths,
    host: HostPaths,
    /// One change of a VM at a time: two deletes of one VM, or a define
    /// beside its delete, must not interleave; a start comes between none.
    serial: tokio::sync::Mutex<()>,
    /// The VMs a restore is under way for. A restore does not hold
    /// [`Vms::serial`] while its unit writes, so other VMs may be changed
    /// meanwhile; these are neither started, changed nor deleted.
    restoring: Mutex<BTreeSet<VmId>>,
    /// Backups and restores ended (canceled): those asked for before, still
    /// waiting for their turn, do not start.
    ends: crate::waiting::Ends<VmId>,
    uploads: Mutex<BTreeMap<VmImageId, Upload>>,
    /// One change at a time of what is left to start with the machine
    /// ([`Started`]).
    starting: std::sync::Mutex<()>,
    /// libvirt's own autostart of a VM was taken over as the agent started:
    /// libvirt started them in this boot already.
    took_over: std::sync::atomic::AtomicBool,
}

fn refused(reason: impl Into<String>) -> OperationError {
    OperationError::Refused(reason.into())
}

/// The VMs' mount unit on a volume: `volume<N>-\x40vms.mount`.
pub(crate) fn vms_unit_name(volume: VolumeNumber) -> String {
    format!("volume{}-\\x40vms.mount", volume.get())
}

/// `/volume<N>/@vms`.
pub(crate) fn vms_root(host: &HostPaths, volume: VolumeNumber) -> PathBuf {
    host.volumes.join(format!("volume{}", volume.get())).join(VMS_DIRECTORY)
}

/// The locations of the VMs' storage: each mount unit of a volume's
/// `@vms` that names `<pool>/zendiloos.vms`, by volume. Two that name one
/// pool (a hand's work) count as none of that pool, so nothing goes to the
/// wrong place.
pub(crate) fn vms_locations(host: &HostPaths) -> Vec<VmStorage> {
    let Ok(entries) = fs::read_dir(&host.units) else { return Vec::new() };
    let mut found: Vec<VmStorage> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) = name.strip_prefix("volume").and_then(|rest| rest.strip_suffix("-\\x40vms.mount"))
        else {
            continue;
        };
        let Ok(volume) =
            number.parse::<u16>().map_err(|_| ()).and_then(|n| VolumeNumber::new(n).map_err(|_| ()))
        else {
            continue;
        };
        let Ok(text) = fs::read_to_string(entry.path()) else { continue };
        let pool = text
            .lines()
            .find_map(|line| line.strip_prefix("What="))
            .and_then(|what| what.strip_suffix(&format!("/{VMS_DATASET}")))
            .and_then(|pool| PoolName::parse(pool).ok());
        if let Some(pool) = pool {
            found.push(VmStorage { pool, volume });
        }
    }
    let twice: Vec<PoolName> = found
        .iter()
        .filter(|location| found.iter().filter(|other| other.pool == location.pool).count() > 1)
        .map(|location| location.pool.clone())
        .collect();
    found.retain(|location| !twice.contains(&location.pool));
    found.sort_by_key(|location| location.volume.get());
    found
}

/// What a disk of a VM becomes on an update.
enum DiskPlan {
    Keep,
    Make,
    Grow,
}

/// What a definition does with the record of what the host's devices the
/// VM is given are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Record {
    /// They are given now: those new to the VM are recorded as they are.
    Given,
    /// Defined again from the records: nothing is recorded, as whatever sits
    /// at a device's place now may not be what the VM was given. Also a
    /// restore over the VM until it holds: should it be undone, the domain
    /// from before comes back with its records as they were.
    Kept,
}

/// What the host's devices a VM is given are not known to be
/// (`zendiloos-<id>.unknown-devices`): those its domain was defined again
/// with that no record says, by USB vendor and product and PCI address. A
/// start is refused while it is given one, until it is given it again.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UnknownDevices {
    #[serde(default)]
    usb: Vec<String>,
    #[serde(default)]
    pci: Vec<String>,
}

impl UnknownDevices {
    fn is_empty(&self) -> bool {
        self.usb.is_empty() && self.pci.is_empty()
    }

    fn holds_usb(&self, device: VmUsbDevice) -> bool {
        self.usb.contains(&device.id())
    }

    fn holds_pci(&self, address: &PciAddress) -> bool {
        self.pci.iter().any(|unknown| unknown == address.as_str())
    }
}

/// What a definition does with the domain's autostart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Autostart {
    /// As its spec says.
    Spec,
    /// As it is: a restore turns it off before it writes and back on once
    /// it is done.
    Leave,
}

impl Vms {
    pub(crate) fn new(tools: VmTools, paths: VmPaths, host: HostPaths) -> Self {
        Self {
            tools,
            paths,
            host,
            serial: tokio::sync::Mutex::new(()),
            restoring: Mutex::default(),
            ends: crate::waiting::Ends::default(),
            uploads: Mutex::default(),
            starting: std::sync::Mutex::new(()),
            took_over: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn installed(&self) -> bool {
        self.tools.virsh.path().exists() && self.tools.libvirtd.exists() && self.tools.qemu.exists()
    }

    pub(crate) fn require_installed(&self) -> Result<(), OperationError> {
        if self.installed() {
            Ok(())
        } else {
            Err(refused("libvirt and QEMU are not installed: install the plugin first"))
        }
    }

    /// The bridge a VM goes on is a link of the host's and a bridge. This
    /// sandbox has a network of its own: its sysfs and netlink show only
    /// its loopback, so the host's links are asked of systemd-networkd over
    /// D-Bus, which knows every link of the host's, also those it does not
    /// manage (`GetLinkByName`), and describes each (`DescribeLink`: its
    /// kind and type). A link it does not know, or describes as anything
    /// but a bridge, is refused; so is every bridge where systemd-networkd
    /// does not run, as on a host with ifupdown or NetworkManager. Should
    /// it know the link but not describe it, the link is taken as it is:
    /// libvirt refuses to start a VM on anything but a bridge.
    async fn check_bridge(&self, bridge: &InterfaceName) -> Result<(), OperationError> {
        let no_bridge = || refused(format!("{} is no bridge of this machine", bridge.as_str()));
        let Some((index, _)) = crate::network::networkd_link(&self.tools.busctl, bridge).await else {
            return Err(no_bridge());
        };
        match crate::network::networkd_kind(&self.tools.busctl, index).await {
            Some((kind, kind_of_type)) => {
                let is_bridge =
                    kind.as_deref() == Some("bridge") || kind_of_type.as_deref() == Some("bridge");
                if is_bridge { Ok(()) } else { Err(no_bridge()) }
            }
            None => {
                tracing::warn!(bridge = bridge.as_str(), "vms: systemd-networkd did not describe the bridge");
                Ok(())
            }
        }
    }

    /// A card a VM goes on directly (macvtap) is a wired card or a bond of
    /// the host's, as systemd-networkd describes the link: of the type
    /// `ether` with no kind (a card; a `veth` or a VLAN has one), or of the
    /// kind `bond`. Anything else, or a link it does not know, is refused;
    /// one it knows but does not describe is taken as it is, as libvirt
    /// refuses to put macvtap on what cannot carry it.
    async fn check_card(&self, card: &InterfaceName) -> Result<(), OperationError> {
        let no_card = || refused(format!("{} is no wired card or bond of this machine", card.as_str()));
        let Some((index, _)) = crate::network::networkd_link(&self.tools.busctl, card).await else {
            return Err(no_card());
        };
        match crate::network::networkd_kind(&self.tools.busctl, index).await {
            Some((kind, kind_of_type)) => {
                let wired = kind.is_none() && kind_of_type.as_deref() == Some("ether");
                if wired || kind.as_deref() == Some("bond") { Ok(()) } else { Err(no_card()) }
            }
            None => {
                tracing::warn!(card = card.as_str(), "vms: systemd-networkd did not describe the card");
                Ok(())
            }
        }
    }

    /// An internal network is a bridge of the host's, one zendiloOS made
    /// without members or an address, and the NAS keeps itself off it now
    /// ([`crate::internal_networks`]): otherwise a VM on it could reach
    /// the NAS.
    async fn check_internal(&self, bridge: &InterfaceName) -> Result<(), OperationError> {
        self.check_bridge(bridge).await?;
        let kept_off = crate::internal_networks::keeps_off(
            &self.tools.systemctl,
            &self.paths.network,
            &self.paths.internal,
            bridge,
        )
        .await;
        if kept_off {
            Ok(())
        } else {
            Err(refused(format!(
                "{} is no internal network the NAS keeps itself off: a bridge zendiloOS made without members \
                 or an address",
                bridge.as_str()
            )))
        }
    }

    /// What the machine offers VMs.
    pub(crate) fn host_facts(&self) -> Result<Response, OperationError> {
        let mut cpuinfo = String::new();
        if let Ok(file) = fs::File::open(&self.paths.cpuinfo) {
            let _ = file.take(MAX_CPUINFO).read_to_string(&mut cpuinfo);
        }
        let (cores, cpu_virtualization) = cpu_facts(&cpuinfo);
        let meminfo = fs::read_to_string(&self.paths.meminfo).unwrap_or_default();
        let iommu = devices::iommu(&self.paths.devices, &cpuinfo).on;
        Ok(Response::VmHost {
            architecture: zendiloos_agent_proto::ARCHITECTURE.to_owned(),
            kvm: self.paths.kvm.exists(),
            cpu_virtualization,
            iommu,
            installed: self.installed(),
            swtpm: self.tools.swtpm.exists(),
            secure_boot: self.secure_boot_firmware(),
            secure_boot_2023: self.secure_boot_firmware()
                && firmware::can_enrol(&self.firmware_places(), &self.tools.virt_fw_vars),
            cores,
            memory_bytes: memory_bytes(&meminfo),
            locations: vms_locations(&self.host),
        })
    }

    /// Whether QEMU describes an OVMF with Microsoft's keys enrolled and
    /// Secure Boot (Debian's `40-edk2-x86_64-secure-enrolled.json`), which
    /// libvirt picks for a VM with Secure Boot.
    fn secure_boot_firmware(&self) -> bool {
        let Ok(entries) = fs::read_dir(&self.paths.firmware) else { return false };
        entries.flatten().filter(|entry| entry.file_name().to_string_lossy().ends_with(".json")).any(
            |entry| {
                let mut text = String::new();
                fs::File::open(entry.path())
                    .and_then(|file| file.take(MAX_DESCRIPTOR).read_to_string(&mut text))
                    .is_ok()
                    && ENROLLED.iter().all(|feature| text.contains(feature))
            },
        )
    }

    fn firmware_places(&self) -> firmware::FirmwarePlaces<'_> {
        firmware::FirmwarePlaces {
            debian: &self.paths.firmware,
            own: &self.paths.own_firmware,
            variables: &self.paths.variables,
            certificates: &self.paths.certificates,
        }
    }

    /// The host's USB and PCI devices, and the IOMMU.
    pub(crate) async fn host_devices(&self) -> Result<Response, OperationError> {
        let mut cpuinfo = String::new();
        if let Ok(file) = fs::File::open(&self.paths.cpuinfo) {
            let _ = file.take(MAX_CPUINFO).read_to_string(&mut cpuinfo);
        }
        Ok(Response::VmHostDevices {
            iommu: devices::iommu(&self.paths.devices, &cpuinfo),
            usb: devices::usb_devices(&self.paths.devices, &self.host, &self.tools.busctl).await,
            pci: devices::pci_devices(&self.paths.devices, &self.host, &self.tools.busctl).await,
        })
    }

    /// After the VMs' dataset is mounted: the consoles' folder at every
    /// boot and now, AppArmor's leave to use it, and libvirt's daemon
    /// enabled and running.
    pub(crate) async fn prepare_libvirt(&self) -> Result<Response, OperationError> {
        self.require_installed()?;
        self.write_local_files()?;
        self.make_consoles().await?;
        // Before any VM runs: what a card through passt reaches.
        crate::vm_user_network::sync(&self.tools.systemctl, &self.passt_places()).await?;
        enable_libvirt(&self.tools.systemctl).await?;
        Ok(Response::Done)
    }

    /// Where the rules of what passt reaches come from and go.
    pub(super) fn passt_places(&self) -> crate::vm_user_network::Places<'_> {
        crate::vm_user_network::Places {
            file: &self.paths.user_network,
            passwd: &self.paths.passwd,
            routes: &self.paths.routes,
            routes6: &self.paths.routes6,
        }
    }

    /// zendiloOS's files for libvirt in `/etc`: the consoles' folder made at
    /// every boot, and AppArmor's leave for QEMU to look into it. Written
    /// as the VMs are set up and as the agent starts, so an update brings
    /// them as this version has them.
    pub(super) fn write_local_files(&self) -> Result<(), OperationError> {
        let consoles = self.paths.consoles.display();
        // `libvirt-qemu`'s, so QEMU makes its sockets there; the group root
        // and the set-group-ID bit give them root's group, so the agent
        // (root without CAP_DAC_OVERRIDE) may connect.
        let tmpfiles = format!(
            "{MARKER}: the consoles of virtual machines, QEMU's VNC sockets.\n\
             d {consoles} 2770 libvirt-qemu root -\n"
        );
        write_own(&self.paths.tmpfiles, &tmpfiles)?;
        // The folder alone: each VM's profile names its own socket
        // (virt-aa-helper), so no QEMU uses another VM's console.
        let apparmor = format!(
            "{MARKER}: QEMU may look into its consoles' folder (docs/architecture.md, 4.13).\n\
             {consoles}/ r,\n"
        );
        if let Err(error) = write_own(&self.paths.apparmor, &apparmor) {
            tracing::warn!(%error, "vms: cannot write AppArmor's local rules for the consoles");
        }
        Ok(())
    }

    /// The consoles' folder, made by systemd-tmpfiles outside this sandbox
    /// (`/run` is read-only here).
    async fn make_consoles(&self) -> Result<(), OperationError> {
        if self.paths.consoles.is_dir() {
            return Ok(());
        }
        let tmpfiles = self.tools.tmpfiles.to_string_lossy().into_owned();
        let conf = self.paths.tmpfiles.to_string_lossy().into_owned();
        let args = [
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "--description=zendiloOS: the consoles' folder of virtual machines",
            tmpfiles.as_str(),
            "--create",
            conf.as_str(),
        ];
        run(&self.tools.systemd_run, &args, QUICK).await
    }

    // The image library.

    /// `/volume<N>/@vms/isos`.
    fn images_folder(&self, volume: VolumeNumber) -> PathBuf {
        vms_root(&self.host, volume).join(VM_IMAGES_DIRECTORY)
    }

    fn image_file(&self, volume: VolumeNumber, image: &VmImageId) -> PathBuf {
        self.images_folder(volume).join(image.file_name())
    }

    /// Copies the ISO from the share into the library as `image`, in a
    /// unit of its own that may write only the VMs' folder, reporting how
    /// far it is.
    pub(crate) async fn copy_image(
        &self,
        image: &VmImageId,
        volume: VolumeNumber,
        source: &VmIsoSource,
    ) -> Result<Response, OperationError> {
        let storage = self.storage_on(volume)?;
        let share = self
            .host
            .volumes
            .join(format!("volume{}", source.share.volume.get()))
            .join(source.share.share.as_str());
        if self.host.share_mounts {
            zendiloos_fileops::ShareRoot::open(
                &self.host.volumes,
                source.share.volume,
                &source.share.share,
                true,
            )
            .map_err(|e| refused(format!("the share {} cannot be used: {e}", source.share.share.as_str())))?;
        }
        let root = vms_root(&self.host, storage.volume);
        let job = IsoJob {
            share,
            path: source.path.clone(),
            folder: self.images_folder(storage.volume),
            name: image.file_name(),
        };
        let unit = format!("zendiloos-vm-iso-{}.service", image.as_str());
        let description =
            format!("zendiloOS: copy an ISO into the library of virtual machines ({})", image.as_str());
        let args = unit_args(
            &unit,
            &description,
            &root,
            COPY_CAPABILITIES,
            COPY_FOR,
            &self.host.agent,
            "copy-vm-iso",
            &encode(&job),
        );
        let bytes = self.copy_unit(&unit, &args).await?;
        Ok(Response::VmImageStored { bytes })
    }

    /// Runs the copy's unit; its progress becomes the request's, its
    /// answer the bytes copied.
    async fn copy_unit(&self, unit: &str, args: &[String]) -> Result<u64, OperationError> {
        let until = Instant::now() + COPY_FOR;
        let mut said: Option<UnitLine> = None;
        let ran = {
            let mut heard = |line: &str| match serde_json::from_str::<UnitLine>(line) {
                Ok(UnitLine::Progress { percent, .. }) => crate::progress::step("copying_iso", Some(percent)),
                Ok(other) => said = Some(other),
                Err(_) => tracing::debug!(line, "an ISO's unit wrote"),
            };
            let limits =
                Limits { timeout: until.saturating_duration_since(Instant::now()), max_stdout: 1024 * 1024 };
            let surroundings = Surroundings::default();
            let running =
                zendiloos_exec::run_lines(&self.tools.systemd_run, args, &surroundings, limits, &mut heard);
            tokio::select! {
                ran = running => Some(ran),
                () = crate::waiting::given_up() => None,
            }
        };
        let output = match ran {
            Some(Ok(output)) => output,
            Some(Err(ExecError::Timeout { .. })) | None => {
                let _ = run(&self.tools.systemctl, &["stop", unit], SLOW).await;
                return Err(OperationError::Failed(format!("{unit} was stopped before the ISO was copied")));
            }
            Some(Err(error)) => return Err(error.into()),
        };
        unit_end(said, output.status.success(), &output.stderr)
    }

    /// The library's images: regular files named `<image>.iso`.
    pub(crate) fn images(&self, volume: VolumeNumber) -> Result<Response, OperationError> {
        let storage = self.storage_on(volume)?;
        let folder = self.images_folder(storage.volume);
        let mut files = Vec::new();
        match fs::read_dir(&folder) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let Some(image) = VmImageId::of_file_name(&entry.file_name().to_string_lossy()) else {
                        continue;
                    };
                    // Not followed: a link is no image.
                    if let Ok(meta) = fs::symlink_metadata(entry.path())
                        && meta.is_file()
                    {
                        files.push(VmImageFile { image, bytes: meta.len() });
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(OperationError::Read(folder, error)),
        }
        files.sort_by(|a, b| a.image.cmp(&b.image));
        Ok(Response::VmImages { files })
    }

    /// Removes an image's file; zendiloosd checked no VM has it.
    pub(crate) async fn delete_image(
        &self,
        image: &VmImageId,
        volume: VolumeNumber,
    ) -> Result<Response, OperationError> {
        let storage = self.storage_on(volume)?;
        let file = self.image_file(storage.volume, image);
        if fs::symlink_metadata(&file).is_ok() {
            self.remove_file(&file, &vms_root(&self.host, storage.volume)).await?;
        }
        Ok(Response::Done)
    }

    /// `rm` in a transient unit that may write only the VMs' folder; the
    /// path is made of checked parts.
    async fn remove_file(&self, file: &Path, writable: &Path) -> Result<(), OperationError> {
        let rm = self.tools.rm.to_string_lossy().into_owned();
        let file = file.to_string_lossy().into_owned();
        let writable = format!("--property=ReadWritePaths={}", writable.display());
        let mut args = vec![
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "--description=zendiloOS: remove an image of virtual machines",
        ];
        args.extend(crate::volumes::SANDBOX);
        args.extend([
            writable.as_str(),
            "--property=CapabilityBoundingSet=",
            rm.as_str(),
            "--force",
            "--",
            &file,
        ]);
        run(&self.tools.systemd_run, &args, QUICK).await
    }

    /// Starts an upload's unit, which reads the pipe whose writing end is
    /// handed over. It may write only the VMs' folder and has no capability.
    pub(crate) async fn open_upload(
        &self,
        image: &VmImageId,
        volume: VolumeNumber,
        bytes: u64,
    ) -> Result<(Response, OwnedFd), OperationError> {
        let storage = self.storage_on(volume)?;
        if bytes == 0 || bytes > VM_IMAGE_UPLOAD_MAX {
            return Err(refused(format!(
                "an uploaded image has 1 byte to {} GiB",
                VM_IMAGE_UPLOAD_MAX >> 30
            )));
        }
        let root = vms_root(&self.host, storage.volume);
        let free = rustix::fs::statvfs(&root).map_err(|e| OperationError::Read(root.clone(), e.into()))?;
        let available = free.f_bavail.saturating_mul(free.f_frsize);
        if bytes > available {
            return Err(refused(format!(
                "the image needs {} MiB, and the pool has {} MiB free",
                bytes.div_ceil(1 << 20),
                available >> 20
            )));
        }
        if self.image_file(storage.volume, image).exists() {
            return Err(OperationError::Conflict);
        }
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
            .map_err(|e| OperationError::Failed(format!("no pipe for the upload: {e}")))?;
        let (told, ended) = tokio::sync::watch::channel(None);
        {
            let mut uploads = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
            uploads.retain(|_, upload| match &*upload.ended.borrow() {
                Some((at, _)) => at.elapsed() < UPLOAD_KEPT,
                None => true,
            });
            if uploads.contains_key(image) {
                return Err(OperationError::Conflict);
            }
            if uploads.len() >= UPLOADS_AT_ONCE {
                return Err(refused(format!("{UPLOADS_AT_ONCE} uploads of images are under way already")));
            }
            uploads.insert(image.clone(), Upload { ended });
        }
        let job = UploadJob { folder: self.images_folder(storage.volume), name: image.file_name(), bytes };
        let unit = upload_unit(image);
        let description = format!("zendiloOS: receive an image of virtual machines ({})", image.as_str());
        let args = unit_args(
            &unit,
            &description,
            &root,
            "",
            UPLOAD_FOR,
            &self.host.agent,
            "receive-vm-image",
            &encode(&job),
        );
        let (systemd_run, systemctl) = (self.tools.systemd_run.clone(), self.tools.systemctl.clone());
        tokio::spawn(async move {
            let limits = Limits { timeout: UPLOAD_FOR, max_stdout: 64 * 1024 };
            let ran = zendiloos_exec::run_on(&systemd_run, &args, fs::File::from(reader), limits).await;
            let received = match ran {
                Ok(output) => {
                    let said = String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .filter_map(|line| serde_json::from_str::<UnitLine>(line).ok())
                        .next_back();
                    match unit_end(said, output.status.success(), &output.stderr) {
                        Ok(bytes) => Received::Stored(bytes),
                        Err(OperationError::Refused(reason)) => Received::Refused(reason),
                        Err(error) => Received::Failed(error.to_string()),
                    }
                }
                Err(error) => {
                    if matches!(error, ExecError::Timeout { .. }) {
                        let _ = run(&systemctl, &["stop", unit.as_str()], SLOW).await;
                    }
                    Received::Failed(format!("the upload's unit: {error}"))
                }
            };
            told.send_replace(Some((Instant::now(), received)));
        });
        Ok((Response::VmImageUpload {}, writer))
    }

    /// Waits for the end of an upload whose pipe is closed.
    pub(crate) async fn finish_upload(&self, image: &VmImageId) -> Result<Response, OperationError> {
        let upload = self.uploads.lock().unwrap_or_else(PoisonError::into_inner).remove(image);
        let Some(mut upload) = upload else {
            return Err(refused(format!("no upload of image {} is under way", image.as_str())));
        };
        let ended = tokio::time::timeout(FINISH_WITHIN, async {
            let ended = upload.ended.wait_for(Option::is_some).await;
            ended.ok().and_then(|ended| (*ended).as_ref().map(|(_, received)| received.clone()))
        })
        .await;
        let received = match ended {
            Ok(received) => received,
            Err(_) => {
                let _ = run(&self.tools.systemctl, &["stop", upload_unit(image).as_str()], SLOW).await;
                return Err(OperationError::Failed(
                    "the upload's unit did not finish; it was stopped".into(),
                ));
            }
        };
        match received {
            Some(Received::Stored(bytes)) => Ok(Response::VmImageStored { bytes }),
            Some(Received::Refused(reason)) => Err(OperationError::Refused(reason)),
            Some(Received::Failed(reason)) => Err(OperationError::Failed(reason)),
            None => Err(OperationError::Failed("the upload's unit ended without a word".into())),
        }
    }

    // The VMs.

    /// The location of the VMs' storage on `volume`.
    fn storage_on(&self, volume: VolumeNumber) -> Result<VmStorage, OperationError> {
        let locations = vms_locations(&self.host);
        if locations.is_empty() {
            return Err(refused("the virtual machines' storage is not set up"));
        }
        locations.into_iter().find(|location| location.volume == volume).ok_or_else(|| {
            refused(format!("no location of the virtual machines' storage is on volume {}", volume.get()))
        })
    }

    /// `location` is one of the VMs' storage, its pool on its volume.
    fn location(&self, location: &VmStorage) -> Result<(), OperationError> {
        let found = self.storage_on(location.volume)?;
        if found.pool != location.pool {
            return Err(refused(format!(
                "the virtual machines' storage on volume {} is not on pool {}",
                location.volume.get(),
                location.pool.as_str()
            )));
        }
        Ok(())
    }

    /// Every location a VM's disks are on is one of the storage's, with its
    /// dataset there.
    async fn locations_of(&self, spec: &VmSpec) -> Result<(), OperationError> {
        for location in spec.locations() {
            self.location(location)?;
            let dataset = Self::dataset(&location.pool);
            if !self.exists(&dataset).await? {
                return Err(refused(format!("there is no dataset {dataset}")));
            }
        }
        Ok(())
    }

    fn dataset(pool: &PoolName) -> String {
        format!("{}/{VMS_DATASET}", pool.as_str())
    }

    fn zvol(pool: &PoolName, id: &VmId, slot: VmDiskSlot) -> String {
        format!("{}/{}", Self::dataset(pool), id.disk(slot))
    }

    /// A disk's zvol, on its location.
    fn disk_zvol(spec: &VmSpec, disk: &VmDisk) -> String {
        Self::zvol(&disk.location.pool, &spec.id, disk.slot)
    }

    /// The zvols of the VM's disk in `slot` on every location there is,
    /// those that are there. A location whose pool is not imported is
    /// passed over if the VM has no disk of that slot there, by its
    /// definition; if it has, or none is kept, ZFS not knowing the pool is
    /// no answer. A zvol left there from a disk removed before is not seen
    /// then, and is while a later change or the VM's deletion looks again.
    async fn zvols_in(&self, id: &VmId, slot: VmDiskSlot) -> Result<Vec<String>, OperationError> {
        self.zvols_but(id, slot, &[]).await
    }

    /// [`Vms::zvols_in`], leaving out the locations on the pools `gone`.
    async fn zvols_but(
        &self,
        id: &VmId,
        slot: VmDiskSlot,
        gone: &[PoolName],
    ) -> Result<Vec<String>, OperationError> {
        let mut found = Vec::new();
        for location in vms_locations(&self.host) {
            if gone.contains(&location.pool) {
                continue;
            }
            let zvol = Self::zvol(&location.pool, id, slot);
            match self.exists(&zvol).await {
                Ok(true) => found.push(zvol),
                Ok(false) => {}
                Err(error) => {
                    if self.imported(&location.pool).await? || self.names(id, &zvol) != Some(false) {
                        return Err(error);
                    }
                }
            }
        }
        Ok(found)
    }

    /// Whether the VM's definition, as the agent keeps it, has the disk
    /// `zvol`, or any below the dataset `zvol`; none without a definition.
    fn names(&self, id: &VmId, zvol: &str) -> Option<bool> {
        let xml = fs::read_to_string(self.domain_file(id)).ok()?;
        let device = self.paths.zvols.join(zvol);
        let device = device.display();
        Some(xml.contains(&format!("dev='{device}'")) || xml.contains(&format!("dev='{device}/")))
    }

    /// Whether ZFS has the pool imported; anything but that it is there or
    /// is not is no answer.
    async fn imported(&self, pool: &PoolName) -> Result<bool, OperationError> {
        self.there_to_define(pool.as_str()).await
    }

    /// The locations whose pool is not imported.
    pub(crate) async fn absent_locations(&self) -> Result<Vec<VmStorage>, OperationError> {
        let mut absent = Vec::new();
        for location in vms_locations(&self.host) {
            if !self.imported(&location.pool).await? {
                absent.push(location);
            }
        }
        Ok(absent)
    }

    /// `zfs list` with `args` of every location's dataset; where one's pool
    /// is not imported, which fails the whole of it, of the others'.
    async fn list_locations(&self, args: &[&str]) -> Result<String, OperationError> {
        let list = async |locations: Vec<VmStorage>| {
            if locations.is_empty() {
                return Ok(String::new());
            }
            let datasets: Vec<String> =
                locations.iter().map(|location| Self::dataset(&location.pool)).collect();
            let args = args.iter().copied().chain(datasets.iter().map(String::as_str));
            let output = zendiloos_exec::run(&self.tools.zfs, args, QUICK).await?.success(&self.tools.zfs)?;
            String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)
        };
        let mut locations = vms_locations(&self.host);
        match list(locations.clone()).await {
            Ok(listed) => Ok(listed),
            Err(error) => {
                let absent = self.absent_locations().await?;
                if absent.is_empty() {
                    return Err(error);
                }
                locations.retain(|location| !absent.contains(location));
                list(locations).await
            }
        }
    }

    /// A VM starts only with the pools of its disks imported and the images
    /// in its drives there: libvirt itself waits for no pool, so that one
    /// missing keeps only the VMs on it off.
    async fn storage_there(&self, id: &VmId) -> Result<(), OperationError> {
        let Ok(xml) = fs::read_to_string(self.domain_file(id)) else { return Ok(()) };
        for location in vms_locations(&self.host) {
            if self.names(id, &Self::dataset(&location.pool)) == Some(true)
                && !self.imported(&location.pool).await?
            {
                return Err(refused(format!(
                    "the pool {}, which its disks are on, is not imported",
                    location.pool.as_str()
                )));
            }
        }
        for file in xml.split("<source file='").skip(1).filter_map(|rest| rest.split('\'').next()) {
            if !Path::new(file).exists() {
                return Err(refused(format!(
                    "the image {file} in one of its drives is not there: import the pool it is on, or eject it"
                )));
            }
        }
        Ok(())
    }

    fn domain_file(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.xml", id.domain()))
    }

    /// Marks a domain whose UEFI variables start afresh at its next start
    /// (`virsh start --reset-nvram`).
    fn reset_marker(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.reset-nvram", id.domain()))
    }

    /// What libvirt says the domain does (`running`, `shut off`, …); none
    /// if it is not defined. Any other failure of libvirt's (its daemon
    /// restarting, its socket hanging) is one: a domain libvirt cannot be
    /// asked about is never taken for one that is not there. virsh says
    /// "failed to get domain" of both, so the list of all domains tells.
    async fn domain_state(&self, id: &VmId) -> Result<Option<String>, OperationError> {
        let domain = id.domain();
        let output = zendiloos_exec::run(&self.tools.virsh, virsh(&["domstate", &domain]), QUICK).await?;
        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()));
        }
        let complaint = output.stderr.trim().trim_start_matches("error: ").replace('\n', " ");
        let cannot =
            |why: &str| OperationError::Failed(format!("libvirt does not say what {domain} does: {why}"));
        let listed =
            zendiloos_exec::run(&self.tools.virsh, virsh(&["list", "--all", "--name"]), QUICK).await?;
        if !listed.status.success() {
            return Err(cannot(&listed.stderr.trim().trim_start_matches("error: ").replace('\n', " ")));
        }
        if String::from_utf8_lossy(&listed.stdout).lines().any(|name| name.trim() == domain) {
            return Err(cannot(&complaint));
        }
        Ok(None)
    }

    async fn defined(&self, id: &VmId) -> Result<bool, OperationError> {
        Ok(self.domain_state(id).await?.is_some())
    }

    /// The UUID libvirt gave a defined domain. Defining it again must name
    /// it: XML without one is a new domain to libvirt, refused as long as
    /// one of the same name is there.
    async fn domain_uuid(&self, id: &VmId) -> Result<String, OperationError> {
        let domain = id.domain();
        let output = zendiloos_exec::run(&self.tools.virsh, virsh(&["domuuid", &domain]), QUICK).await?;
        let uuid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() || !is_uuid(&uuid) {
            return Err(OperationError::Failed(format!("libvirt gave no UUID for {domain}: {uuid}")));
        }
        Ok(uuid)
    }

    /// The zvol's size in bytes; none if there is no such zvol. That ZFS
    /// could not be asked is no such answer (see [`Vms::exists`]).
    async fn volsize(&self, dataset: &str) -> Result<Option<u64>, OperationError> {
        let output = zendiloos_exec::run(
            &self.tools.zfs,
            ["get", "-H", "-p", "-o", "value", "volsize", dataset],
            QUICK,
        )
        .await?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).trim().parse().ok());
        }
        self.missing(dataset, &output.stderr).await.map(|()| None)
    }

    /// Whether the dataset is there. Only ZFS's "dataset does not exist",
    /// with the dataset's pool there, says it is not: a pool that is not
    /// imported says the same of every dataset of it, and anything else is
    /// no answer. A disk taken for gone that is not would be left out of an
    /// undo, or made anew over itself.
    async fn exists(&self, dataset: &str) -> Result<bool, OperationError> {
        let output =
            zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", dataset], QUICK).await?;
        if output.status.success() {
            return Ok(true);
        }
        self.missing(dataset, &output.stderr).await.map(|()| false)
    }

    /// Whether a disk's zvol is there to define its VM again with. Unlike
    /// [`Vms::exists`], one on a pool that is not imported is not, as ZFS
    /// says of every dataset of it: nothing is made or destroyed on the
    /// answer, the VM waits for its pool. Anything else ZFS says is no
    /// answer.
    async fn there_to_define(&self, dataset: &str) -> Result<bool, OperationError> {
        let output =
            zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", dataset], QUICK).await?;
        if output.status.success() {
            return Ok(true);
        }
        if output.stderr.contains("dataset does not exist") {
            return Ok(false);
        }
        let complaint = output.stderr.trim().replace('\n', " ");
        Err(OperationError::Failed(format!("ZFS does not say whether {dataset} is there: {complaint}")))
    }

    /// Fine if ZFS's `complaint` about `dataset` is that it does not exist
    /// and its pool is imported; else what ZFS said.
    async fn missing(&self, dataset: &str, complaint: &str) -> Result<(), OperationError> {
        let said = || {
            let complaint = complaint.trim().replace('\n', " ");
            OperationError::Failed(format!("ZFS does not say whether {dataset} is there: {complaint}"))
        };
        let pool = dataset.split('/').next().unwrap_or(dataset);
        if !complaint.contains("dataset does not exist") || pool == dataset {
            return Err(said());
        }
        let imported =
            zendiloos_exec::run(&self.tools.zfs, ["list", "-H", "-o", "name", pool], QUICK).await?;
        if imported.status.success() { Ok(()) } else { Err(said()) }
    }

    /// The zvols of the VM's disks in `spec` that its domain, as libvirt
    /// has it, does not use: left from a disk removed before whose zvol
    /// did not go, or on another location than the disk now. A disk of
    /// `spec` in such a slot is a new one, so they go first; one that does
    /// not refuses the change, and a new disk is never an old one with its
    /// data.
    async fn clear_leftovers(&self, spec: &VmSpec) -> Result<(), OperationError> {
        let domain = spec.id.domain();
        let defined =
            zendiloos_exec::run(&self.tools.virsh, virsh(&["dumpxml", "--inactive", &domain]), QUICK)
                .await?
                .success(&self.tools.virsh)?;
        let defined = String::from_utf8_lossy(&defined.stdout).into_owned();
        for disk in spec.disks() {
            for zvol in self.zvols_in(&spec.id, disk.slot).await? {
                let device = self.paths.zvols.join(&zvol);
                if defined.contains(&format!("dev='{}'", device.display())) {
                    continue;
                }
                tracing::warn!(
                    vm = spec.id.as_str(),
                    zvol,
                    "vms: a zvol left from a disk removed before goes"
                );
                run(&self.tools.zfs, &["destroy", "-r", &zvol], SLOW).await.map_err(|error| {
                    refused(format!(
                        "disk {} would be {zvol}, left from a disk removed before, which does not go: {error}",
                        disk.slot.get()
                    ))
                })?;
            }
        }
        Ok(())
    }

    /// The images the drives hold are in the library, the bridges the cards
    /// go on are the host's, the cards they go on directly are its wired
    /// cards or bonds, and the internal networks are kept off the NAS.
    async fn check_devices(&self, spec: &VmSpec) -> Result<(), OperationError> {
        if spec.images().next().is_some() {
            self.storage_on(spec.library)?;
        }
        for image in spec.images() {
            let file = self.image_file(spec.library, image);
            if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
                return Err(refused(format!("the image {} is not in the library", image.as_str())));
            }
        }
        let mut asked = BTreeSet::new();
        for nic in spec.nics() {
            match &nic.network {
                VmNetwork::User => {}
                VmNetwork::Bridge { bridge } if asked.insert(("bridge", bridge.as_str())) => {
                    self.check_bridge(bridge).await?;
                }
                VmNetwork::Direct { card } if asked.insert(("direct", card.as_str())) => {
                    self.check_card(card).await?;
                }
                VmNetwork::Internal { bridge } if asked.insert(("internal", bridge.as_str())) => {
                    self.check_internal(bridge).await?;
                }
                VmNetwork::Bridge { .. } | VmNetwork::Direct { .. } | VmNetwork::Internal { .. } => {}
            }
        }
        if spec.tpm() && !self.tools.swtpm.exists() {
            return Err(refused("swtpm is not installed: install the plugin's packages for a TPM first"));
        }
        if spec.secure_boot() && !self.secure_boot_firmware() {
            return Err(refused(
                "there is no OVMF with Microsoft's keys enrolled for Secure Boot: install Debian's ovmf",
            ));
        }
        // A USB device the VM has already is checked at its start, not at
        // every change: the NAS may use it while the VM is off.
        let had = fs::read_to_string(self.domain_file(&spec.id))
            .map(|xml| devices::handed_over(&xml).0)
            .unwrap_or_default();
        let new: Vec<VmUsbDevice> =
            spec.usb().iter().filter(|device| !had.contains(device)).copied().collect();
        self.check_host_devices(&new, spec.pci()).await
    }

    /// No USB device plugged in nor PCI device is one the host needs, and
    /// each PCI device goes with its whole IOMMU group.
    async fn check_host_devices(
        &self,
        usb: &[VmUsbDevice],
        pci: &[PciAddress],
    ) -> Result<(), OperationError> {
        if !usb.is_empty() {
            let found = devices::usb_devices(&self.paths.devices, &self.host, &self.tools.busctl).await;
            devices::check_usb(usb, &found)?;
        }
        if !pci.is_empty() {
            let iommu = devices::iommu(&self.paths.devices, "").on;
            let found = devices::pci_devices(&self.paths.devices, &self.host, &self.tools.busctl).await;
            devices::check_pci(pci, &found, iommu)?;
        }
        Ok(())
    }

    /// `zendiloos-<id>.devices`: what the host's devices the VM is given
    /// were when it was given them ([`devices::Identity`]).
    fn identity_file(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.devices", id.domain()))
    }

    fn recorded_identity(&self, id: &VmId) -> devices::Identity {
        recorded_identity(&self.paths.domains, id)
    }

    /// Records what the devices the VM is given are: those it had stay as
    /// they were recorded, those new to it are recorded as they are now.
    /// `before` is the domain as it was: a device not known since the
    /// domain was defined again stays so unless it is new to it (given
    /// again).
    fn record_identity(
        &self,
        id: &VmId,
        usb: &[VmUsbDevice],
        pci: &[PciAddress],
        before: Option<&str>,
    ) -> Result<(), OperationError> {
        let (had_usb, had_pci) = before.map(devices::handed_over).unwrap_or_default();
        let mut unknown = self.unknown_devices(id, &had_usb, &had_pci);
        unknown.usb.retain(|key| {
            usb.iter().any(|device| device.id() == *key) && had_usb.iter().any(|device| device.id() == *key)
        });
        unknown.pci.retain(|key| {
            pci.iter().any(|address| address.as_str() == key) && had_pci.iter().any(|a| a.as_str() == key)
        });
        self.note_unknown(id, &unknown)?;
        let file = self.identity_file(id);
        if usb.is_empty() && pci.is_empty() {
            return remove_if_there(&file);
        }
        let usb: Vec<VmUsbDevice> =
            usb.iter().copied().filter(|device| !unknown.holds_usb(*device)).collect();
        let pci: Vec<PciAddress> =
            pci.iter().filter(|address| !unknown.holds_pci(address)).cloned().collect();
        let identity = devices::identify(&self.paths.devices, &usb, &pci, &self.recorded_identity(id));
        let json = serde_json::to_vec_pretty(&identity)
            .map_err(|e| OperationError::Failed(format!("the devices' record: {e}")))?;
        crate::durable::replace(&file, &json)
    }

    /// Puts back the record of what the host's devices a VM is given are
    /// from a configuration backup (checked: [`is_identity_record`]) where
    /// none is kept: a VM given its devices here has its own. Where one is,
    /// only the devices noted as not known take the backup's record (a
    /// change that kept them wrote a record without them). The devices it
    /// records are known from then on.
    pub(crate) async fn restore_identity(&self, id: &VmId, bytes: &[u8]) -> Result<(), OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        let file = self.identity_file(id);
        // A note that cannot be read stays: its devices stay unknown.
        let noted = fs::read(self.unknown_file(id))
            .ok()
            .and_then(|json| serde_json::from_slice::<UnknownDevices>(&json).ok());
        if fs::symlink_metadata(&file).is_ok() {
            let Some(unknown) = &noted else { return Ok(()) };
            // One that cannot be read stays as it is.
            let own =
                fs::read(&file).ok().and_then(|json| serde_json::from_slice::<devices::Identity>(&json).ok());
            let backup = serde_json::from_slice::<devices::Identity>(bytes).ok();
            let (Some(mut own), Some(backup)) = (own, backup) else { return Ok(()) };
            let before = own.clone();
            for key in &unknown.usb {
                if let Some(record) = backup.usb.get(key) {
                    own.usb.entry(key.clone()).or_insert_with(|| record.clone());
                }
            }
            for key in &unknown.pci {
                if let Some(record) = backup.pci.get(key) {
                    own.pci.entry(key.clone()).or_insert_with(|| record.clone());
                }
            }
            if own == before {
                return Ok(());
            }
            let json = serde_json::to_vec_pretty(&own)
                .map_err(|e| OperationError::Failed(format!("the devices' record: {e}")))?;
            crate::durable::replace(&file, &json)?;
        } else {
            fs::create_dir_all(&self.paths.domains)
                .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
            crate::durable::replace(&file, bytes)?;
        }
        let Some(mut unknown) = noted else { return Ok(()) };
        let recorded = self.recorded_identity(id);
        unknown.usb.retain(|key| !recorded.usb.contains_key(key));
        unknown.pci.retain(|key| !recorded.pci.contains_key(key));
        self.note_unknown(id, &unknown)
    }

    /// `zendiloos-<id>.unknown-devices` ([`UnknownDevices`]).
    fn unknown_file(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.unknown-devices", id.domain()))
    }

    /// The devices of `usb` and `pci` the VM is given that are not known:
    /// all of them if what says so cannot be read.
    fn unknown_devices(&self, id: &VmId, usb: &[VmUsbDevice], pci: &[PciAddress]) -> UnknownDevices {
        let all = || UnknownDevices {
            usb: usb.iter().map(|device| device.id()).collect(),
            pci: pci.iter().map(|address| address.as_str().to_owned()).collect(),
        };
        match fs::read(self.unknown_file(id)) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|_| all()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => UnknownDevices::default(),
            Err(_) => all(),
        }
    }

    /// Notes which devices of the VM are not known; none, nothing.
    fn note_unknown(&self, id: &VmId, unknown: &UnknownDevices) -> Result<(), OperationError> {
        let file = self.unknown_file(id);
        if unknown.is_empty() {
            return remove_if_there(&file);
        }
        fs::create_dir_all(&self.paths.domains)
            .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
        let json = serde_json::to_vec_pretty(unknown)
            .map_err(|e| OperationError::Failed(format!("the devices not known: {e}")))?;
        crate::durable::replace(&file, &json)
    }

    /// Before every start, also with the machine: the host's devices the
    /// domain is given are there, each USB device once (libvirt could not
    /// tell two apart), none the host needs, the PCI devices each with its
    /// whole group, and each the device the VM was given ([`devices::Identity`]).
    /// Devices of a VM given them before they were recorded are recorded
    /// now.
    async fn check_handed_over(&self, id: &VmId) -> Result<(), OperationError> {
        let Ok(xml) = fs::read_to_string(self.domain_file(id)) else { return Ok(()) };
        let (usb, pci) = devices::handed_over(&xml);
        // Defined again from the records, which do not say what they are:
        // whatever sits at their places now is not taken for them.
        let unknown = self.unknown_devices(id, &usb, &pci);
        let not_known = |what: String, kind: &str| {
            refused(format!(
                "the virtual machine was defined again without a record of which {what} it was given: give it \
                 its {kind} devices again (take the device away, save, and give it again) to have the one there \
                 now"
            ))
        };
        if let Some(device) = usb.iter().find(|device| unknown.holds_usb(**device)) {
            return Err(not_known(format!("USB device {}", device.id()), "USB"));
        }
        if let Some(address) = pci.iter().find(|address| unknown.holds_pci(address)) {
            return Err(not_known(format!("PCI device at {}", address.as_str()), "PCI"));
        }
        for device in usb.iter().copied() {
            match devices::usb_count(&self.paths.devices, device) {
                1 => {}
                0 => {
                    return Err(refused(format!(
                        "the USB device {} the virtual machine is given is not plugged in",
                        device.id()
                    )));
                }
                _ => {
                    return Err(refused(format!(
                        "more than one USB device {} is plugged in, and they cannot be told apart: unplug \
                         all but one",
                        device.id()
                    )));
                }
            }
        }
        self.check_host_devices(&usb, &pci).await?;
        let recorded = self.recorded_identity(id);
        devices::check_identity(&self.paths.devices, &usb, &pci, &recorded)?;
        let unrecorded = pci.iter().any(|address| !recorded.pci.contains_key(address.as_str()))
            || usb.iter().any(|device| !recorded.usb.contains_key(&device.id()));
        if unrecorded && let Err(error) = self.record_identity(id, &usb, &pci, Some(&xml)) {
            tracing::warn!(%error, vm = id.as_str(), "vms: what the VM's devices are is not recorded");
        }
        Ok(())
    }

    async fn make_disk(&self, spec: &VmSpec, disk: &VmDisk) -> Result<(), OperationError> {
        let zvol = Self::disk_zvol(spec, disk);
        let size = format!("{}G", disk.size.gib());
        run(&self.tools.zfs, &["create", "-s", "-V", &size, "-o", "volmode=dev", &zvol], SLOW).await
    }

    async fn destroy_disks(&self, zvols: &[String]) {
        for zvol in zvols {
            let _ = run(&self.tools.zfs, &["destroy", zvol], SLOW).await;
        }
    }

    /// Makes a new VM's disks, each on its location, and defines its domain.
    pub(crate) async fn define(&self, spec: &VmSpec) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_installed()?;
        self.locations_of(spec).await?;
        if self.defined(&spec.id).await? {
            return Err(OperationError::Conflict);
        }
        self.check_devices(spec).await?;
        let mut made = Vec::new();
        for disk in spec.disks() {
            let zvol = Self::disk_zvol(spec, disk);
            if self.exists(&zvol).await? {
                continue;
            }
            if let Err(error) = self.make_disk(spec, disk).await {
                self.destroy_disks(&made).await;
                return Err(error);
            }
            made.push(zvol);
        }
        if let Err(error) = self.define_domain(spec, false, Autostart::Spec, Record::Given).await {
            self.destroy_disks(&made).await;
            return Err(error);
        }
        Ok(Response::Done)
    }

    /// Defines a VM's domain again where libvirt does not know it, only if
    /// every disk's zvol is there (none is made), with the UUID the spec
    /// carries: see [`zendiloos_agent_proto::Request::DefineVmAgain`].
    pub(crate) async fn define_again(&self, spec: &VmSpec) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_installed()?;
        // Not while a backup or restore of it runs; one cut off is undone
        // first, which defines the domain it had before again.
        self.settled(&spec.id).await?;
        if self.defined(&spec.id).await? {
            let uuid = VmUuid::parse(&self.domain_uuid(&spec.id).await?).ok();
            return Ok(Response::VmDomainAgain { uuid, defined: false, missing: Vec::new() });
        }
        // Its deletion was cut off once its domain was gone: it is not to
        // come back, nor to start with the machine.
        if self.deleting_marker(&spec.id).exists() {
            return Err(refused(
                "the virtual machine was being deleted when that was cut off: delete it again",
            ));
        }
        let mut missing = Vec::new();
        for disk in spec.disks() {
            if !self.there_to_define(&Self::disk_zvol(spec, disk)).await? {
                missing.push(disk.slot);
            }
        }
        if !missing.is_empty() {
            return Ok(Response::VmDomainAgain { uuid: None, defined: false, missing });
        }
        self.locations_of(spec).await?;
        // What only a start needs is left to the start; the NAS must still be
        // kept off an internal network that is there.
        let mut asked = BTreeSet::new();
        for nic in spec.nics() {
            if let VmNetwork::Internal { bridge } = &nic.network
                && asked.insert(bridge.as_str())
                && crate::network::networkd_link(&self.tools.busctl, bridge).await.is_some()
            {
                self.check_internal(bridge).await?;
            }
        }
        // What its devices are is known only from a record: one there is
        // none of is not taken to be what now sits at its place, which a
        // start would then pass. Noted first, so a definition cut off after
        // libvirt took it leaves no device of it taken for known.
        let recorded = self.recorded_identity(&spec.id);
        let unknown = UnknownDevices {
            usb: spec.usb().iter().map(|d| d.id()).filter(|id| !recorded.usb.contains_key(id)).collect(),
            pci: spec
                .pci()
                .iter()
                .map(|a| a.as_str().to_owned())
                .filter(|address| !recorded.pci.contains_key(address))
                .collect(),
        };
        self.note_unknown(&spec.id, &unknown)?;
        self.define_domain(spec, false, Autostart::Spec, Record::Kept).await?;
        let uuid = VmUuid::parse(&self.domain_uuid(&spec.id).await?).ok();
        tracing::info!(vm = spec.id.as_str(), "vms: the domain was defined again");
        Ok(Response::VmDomainAgain { uuid, defined: true, missing: Vec::new() })
    }

    /// Changes a VM that is shut off: its disks made, grown or destroyed as
    /// `spec` and `remove` say, its domain defined anew. Nothing is changed
    /// if a disk would shrink.
    pub(crate) async fn update(
        &self,
        spec: &VmSpec,
        remove: &[VmDiskSlot],
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_installed()?;
        self.locations_of(spec).await?;
        self.settled(&spec.id).await?;
        match self.domain_state(&spec.id).await? {
            None => return Err(refused(format!("there is no virtual machine {}", spec.id.as_str()))),
            Some(state) if state != "shut off" => {
                return Err(refused(
                    "the virtual machine is not shut off: its hardware changes only while it is off",
                ));
            }
            Some(_) => {}
        }
        if let Some(slot) = remove.iter().find(|slot| spec.disks().iter().any(|disk| disk.slot == **slot)) {
            return Err(refused(format!("disk {} is both kept and removed", slot.get())));
        }
        self.check_devices(spec).await?;
        self.clear_leftovers(spec).await?;
        let mut plan = Vec::new();
        for disk in spec.disks() {
            let zvol = Self::disk_zvol(spec, disk);
            let size = self.volsize(&zvol).await?;
            // A disk stays on the location it was made on.
            if size.is_none()
                && let Some(elsewhere) = self.zvols_in(&spec.id, disk.slot).await?.first()
            {
                return Err(refused(format!(
                    "disk {} lies on {elsewhere}: a disk stays where it was made",
                    disk.slot.get()
                )));
            }
            let step = match size {
                None => DiskPlan::Make,
                Some(size) if size < disk.size.bytes() => DiskPlan::Grow,
                Some(size) if size > disk.size.bytes() => {
                    return Err(refused(format!(
                        "disk {} has {} GiB: a disk only grows",
                        disk.slot.get(),
                        size.div_ceil(1 << 30)
                    )));
                }
                Some(_) => DiskPlan::Keep,
            };
            plan.push((disk, step));
        }
        let mut made = Vec::new();
        for (disk, step) in plan {
            let zvol = Self::disk_zvol(spec, disk);
            let done = match step {
                DiskPlan::Keep => Ok(()),
                DiskPlan::Make => self.make_disk(spec, disk).await.map(|()| made.push(zvol.clone())),
                DiskPlan::Grow => {
                    let size = format!("volsize={}G", disk.size.gib());
                    run(&self.tools.zfs, &["set", &size, &zvol], SLOW).await
                }
            };
            if let Err(error) = done {
                self.destroy_disks(&made).await;
                return Err(error);
            }
        }
        if let Err(error) = self.define_domain(spec, true, Autostart::Spec, Record::Given).await {
            self.destroy_disks(&made).await;
            return Err(error);
        }
        // The VM is as `spec` says now, whatever comes of its old disks.
        self.destroy_removed(&spec.id, remove).await;
        Ok(Response::Done)
    }

    /// Destroys the disks in `remove` (with their snapshots) once the
    /// domain no longer names them. One that does not go stays where it is
    /// and is said: the change holds all the same, so zendiloosd records
    /// what the domain is now.
    async fn destroy_removed(&self, id: &VmId, remove: &[VmDiskSlot]) {
        for slot in remove {
            let zvols = match self.zvols_in(id, *slot).await {
                Ok(zvols) => zvols,
                Err(error) => {
                    tracing::warn!(%error, vm = id.as_str(), slot = slot.get(), "vms: a removed disk may stay");
                    continue;
                }
            };
            for zvol in zvols {
                if let Err(error) = run(&self.tools.zfs, &["destroy", "-r", &zvol], SLOW).await {
                    tracing::warn!(%error, vm = id.as_str(), zvol, "vms: a removed disk stays");
                }
            }
        }
        if !remove.is_empty() {
            for location in self.absent_locations().await.unwrap_or_default() {
                tracing::warn!(
                    vm = id.as_str(),
                    pool = location.pool.as_str(),
                    "vms: a removed disk may stay on a pool that is not imported"
                );
            }
        }
    }

    /// Puts the image `spec` has in drive `slot` into it, or ejects it: the
    /// domain defined anew, and the medium changed at once while it runs.
    pub(crate) async fn change_media(
        &self,
        spec: &VmSpec,
        slot: VmDriveSlot,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_installed()?;
        self.locations_of(spec).await?;
        self.not_restoring(&spec.id).await?;
        let Some(state) = self.domain_state(&spec.id).await? else {
            return Err(refused(format!("there is no virtual machine {}", spec.id.as_str())));
        };
        let drive = spec.drive(slot).ok_or_else(|| refused(format!("there is no drive {}", slot.get())))?;
        self.check_devices(spec).await?;
        self.define_domain(spec, true, Autostart::Spec, Record::Given).await?;
        if !ON.contains(&state.as_str()) {
            return Ok(Response::Done);
        }
        let domain = spec.id.domain();
        let target = drive_target(slot);
        let file = drive
            .image
            .as_ref()
            .map(|image| self.image_file(spec.library, image).to_string_lossy().into_owned());
        let mut args = vec!["change-media", domain.as_str(), target.as_str()];
        match &file {
            Some(file) => args.extend([file.as_str(), "--update"]),
            None => args.push("--eject"),
        }
        // A guest that locked its tray holds the medium otherwise.
        args.extend(["--live", "--force"]);
        let output = zendiloos_exec::run(&self.tools.virsh, virsh(&args), SLOW).await?;
        if output.status.success() {
            return Ok(Response::Done);
        }
        let complaint = output.stderr.trim().trim_start_matches("error: ").replace('\n', " ");
        Err(OperationError::Failed(format!("the medium did not change while the VM runs: {complaint}")))
    }

    /// Gives the VM the USB devices `spec` names: the domain defined anew
    /// and, while it runs, `detach` pulled out of it and `attach` plugged
    /// in at once, each present exactly once.
    pub(crate) async fn change_usb(
        &self,
        spec: &VmSpec,
        attach: &[VmUsbDevice],
        detach: &[VmUsbDevice],
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_installed()?;
        self.locations_of(spec).await?;
        self.not_restoring(&spec.id).await?;
        let Some(state) = self.domain_state(&spec.id).await? else {
            return Err(refused(format!("there is no virtual machine {}", spec.id.as_str())));
        };
        if attach.iter().any(|device| !spec.usb().contains(device))
            || detach.iter().any(|device| spec.usb().contains(device))
        {
            return Err(refused("the USB devices plugged in or out are not those the VM is given"));
        }
        let running = ON.contains(&state.as_str());
        if running {
            for device in attach {
                if devices::usb_count(&self.paths.devices, *device) != 1 {
                    return Err(refused(format!(
                        "the USB device {} is not plugged in exactly once",
                        device.id()
                    )));
                }
            }
        }
        self.check_devices(spec).await?;
        self.define_domain(spec, true, Autostart::Spec, Record::Given).await?;
        if !running {
            return Ok(Response::Done);
        }
        let domain = spec.id.domain();
        let file = self.paths.domains.join(format!("{domain}.usb.xml"));
        let path = file.to_string_lossy().into_owned();
        let plugged = async {
            for (device, command) in detach
                .iter()
                .map(|device| (device, "detach-device"))
                .chain(attach.iter().map(|device| (device, "attach-device")))
            {
                crate::durable::replace(&file, usb_hostdev(*device, "").as_bytes())?;
                let output =
                    zendiloos_exec::run(&self.tools.virsh, virsh(&[command, &domain, &path, "--live"]), SLOW)
                        .await?;
                if !output.status.success() {
                    let complaint = output.stderr.trim().trim_start_matches("error: ").replace('\n', " ");
                    return Err(OperationError::Failed(format!(
                        "the USB device {} was not plugged {} while the VM runs: {complaint}",
                        device.id(),
                        if command == "attach-device" { "in" } else { "out" }
                    )));
                }
            }
            Ok(())
        }
        .await;
        let _ = fs::remove_file(&file);
        plugged.map(|()| Response::Done)
    }

    /// Writes the domain's XML and defines it; the file kept is libvirt's
    /// definition, also when libvirt refuses the new one. `existing`: the
    /// domain is defined already. Fails only while libvirt has not taken
    /// the definition: once it has, the disks it names are the VM's, and
    /// what follows (the file kept, the UEFI variables' marker, autostart)
    /// only warns should it fail, so no caller undoes them under it.
    async fn define_domain(
        &self,
        spec: &VmSpec,
        existing: bool,
        autostart: Autostart,
        record: Record,
    ) -> Result<(), OperationError> {
        let console = self.paths.consoles.join(format!("{}.vnc", spec.id.as_str()));
        // A new domain takes the UUID zendiloosd keeps for the VM; one defined
        // already keeps libvirt's.
        let uuid = if existing {
            Some(self.domain_uuid(&spec.id).await?)
        } else {
            spec.uuid.as_ref().map(|uuid| uuid.as_str().to_owned())
        };
        let places = Places {
            zvols: self.paths.zvols.clone(),
            images: self.images_folder(spec.library),
            console,
            uuid,
        };
        let xml = domain_xml(spec, &places);
        if spec.firmware == VmFirmware::Uefi && spec.secure_boot() {
            // libvirt picks the firmware as it defines the domain, and
            // records the template its variables are made from then.
            match firmware::ensure(&self.firmware_places(), &self.tools.virt_fw_vars).await {
                Ok(true) => {}
                Ok(false) => tracing::info!(
                    vm = spec.id.as_str(),
                    "vms: without virt-firmware the VM's UEFI variables have Microsoft's certificates of 2011 only"
                ),
                Err(error) => tracing::warn!(
                    %error,
                    vm = spec.id.as_str(),
                    "vms: the UEFI variables with Microsoft's certificates of 2023 cannot be made; Debian's are taken"
                ),
            }
        }
        fs::create_dir_all(&self.paths.domains)
            .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
        let file = self.domain_file(&spec.id);
        // Another firmware, or Secure Boot switched: the UEFI variables
        // start afresh from the new firmware's template at the next start.
        let before = fs::read_to_string(&file).ok();
        let fresh_nvram =
            existing && before.as_deref().is_some_and(|before| os_section(before) != os_section(&xml));
        let new = file.with_extension("xml.new");
        crate::durable::replace(&new, xml.as_bytes())?;
        let path = new.to_string_lossy().into_owned();
        if let Err(error) = run(&self.tools.virsh, &virsh(&["define", "--validate", &path]), QUICK).await {
            let _ = fs::remove_file(&new);
            return Err(error);
        }
        let vm = spec.id.as_str();
        if existing && let Some(before) = &before {
            // Issue #71: where a card's address came from when it changes.
            for (slot, was, now) in changed_macs(before, &xml) {
                tracing::warn!(vm, slot, before = was, after = now, "vms: a card's MAC address changed");
            }
        }
        if let Err(error) = fs::rename(&new, &file) {
            tracing::error!(%error, vm, "vms: libvirt took the definition, but it is not kept");
        }
        if fresh_nvram && let Err(error) = crate::durable::replace(&self.reset_marker(&spec.id), b"") {
            tracing::error!(%error, vm, "vms: the UEFI variables will not start afresh at the next start");
        }
        if record == Record::Given
            && let Err(error) = self.record_identity(&spec.id, spec.usb(), spec.pci(), before.as_deref())
        {
            tracing::error!(%error, vm, "vms: what the VM's devices are is not recorded");
        }
        if autostart == Autostart::Spec
            && let Err(error) = self.mark_autostart(&spec.id, spec.autostart).await
        {
            tracing::warn!(%error, vm, autostart = spec.autostart, "vms: the VM's autostart did not change");
        }
        Ok(())
    }

    pub(crate) async fn set_autostart(&self, id: &VmId, autostart: bool) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.require_defined(id).await?;
        // A VM being restored starts with the machine only once it is.
        self.not_restoring(id).await?;
        self.mark_autostart(id, autostart).await?;
        Ok(Response::Done)
    }

    /// `zendiloos-<id>.autostart`: the VM starts with the machine, through
    /// the agent ([`Vms::start_with_machine`]).
    fn autostart_marker(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.autostart", id.domain()))
    }

    /// Whether the VM starts with the machine, by the agent's marker;
    /// libvirt's own autostart goes off, so nothing starts the VM past the
    /// checks of a start.
    pub(super) async fn mark_autostart(&self, id: &VmId, on: bool) -> Result<(), OperationError> {
        let marker = self.autostart_marker(id);
        if on {
            fs::create_dir_all(&self.paths.domains)
                .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
            crate::durable::replace(&marker, b"")?;
        } else {
            remove_if_there(&marker)?;
        }
        self.libvirt_autostart_off(id).await
    }

    /// libvirt's autostart of the domain off, if it is on.
    async fn libvirt_autostart_off(&self, id: &VmId) -> Result<(), OperationError> {
        let domain = id.domain();
        if fs::symlink_metadata(self.paths.libvirt_autostart.join(format!("{domain}.xml"))).is_ok() {
            run(&self.tools.virsh, &virsh(&["autostart", "--disable", &domain]), QUICK).await?;
        }
        Ok(())
    }

    /// As the agent starts: domains of zendiloOS's that libvirt starts with
    /// the machine itself (as before the agent did), which would skip the
    /// checks of a start, start through the agent instead.
    pub(super) async fn take_over_autostart(&self) {
        let Ok(entries) = fs::read_dir(&self.paths.libvirt_autostart) else { return };
        let ids: Vec<VmId> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                VmId::of_domain(name.strip_suffix(".xml")?)
            })
            .filter(|id| self.domain_file(id).exists())
            .collect();
        for id in ids {
            self.took_over.store(true, std::sync::atomic::Ordering::SeqCst);
            match self.mark_autostart(&id, true).await {
                Ok(()) => tracing::info!(
                    vm = id.as_str(),
                    "vms: the VM starts with the machine through the agent now"
                ),
                Err(error) => {
                    tracing::error!(%error, vm = id.as_str(), "vms: libvirt's autostart of the VM is not taken over")
                }
            }
        }
    }

    /// Once a boot, as the agent first starts in it: every VM marked to
    /// start with the machine then is started as any start is, so the
    /// host's devices it is given are checked first (and a restore cut off
    /// is undone). One that does not start is tried again for some minutes
    /// ([`START_AGAIN_FOR`]), unless it was started otherwise, deleted, or
    /// is not to start with the machine any more; one that stays off is said
    /// in the journal and kept for zendiloosd to tell of.
    ///
    /// The boot is recorded with the VMs still to start, each taken off
    /// once started or given up: a restart of the agent within the boot goes on with the
    /// rest and starts none twice, nor one marked only since. It is
    /// recorded also where the plugin is not installed, so VMs made later
    /// start from the next boot on. Only right after libvirt's own
    /// autostart was taken over (an update), which started them in this
    /// boot already, does none start.
    pub(crate) async fn start_with_machine(&self) {
        let Ok(boot) = fs::read_to_string(&self.paths.boot_id) else { return };
        let boot = boot.trim().to_owned();
        // The rest from before the agent was started anew: what became of
        // those VMs meanwhile is looked at first.
        let mut again = false;
        {
            let _one = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
            let mut started = self.read_started().filter(|started| started.boot == boot);
            again |= started.is_some();
            let started = started.get_or_insert_with(|| {
                let pending = if !self.installed() {
                    Vec::new()
                } else if self.took_over.load(std::sync::atomic::Ordering::SeqCst) {
                    tracing::info!(
                        "vms: libvirt started the VMs in this boot; from the next one on the agent does"
                    );
                    Vec::new()
                } else {
                    self.marked_to_start()
                };
                Started { boot, pending, failed: Vec::new() }
            });
            if !self.record_started(started) {
                return;
            }
        }
        let until = tokio::time::Instant::now() + START_AGAIN_FOR;
        let mut pause = START_AGAIN_AFTER;
        loop {
            let last = tokio::time::Instant::now() + pause > until;
            for id in self.still_pending() {
                // Started or stopped by someone while others were.
                if !self.still_pending().contains(&id) {
                    continue;
                }
                let mut failed = false;
                if !again || self.still_to_start(&id).await {
                    match self.control(&id, VmAction::Start).await {
                        Ok(_) => tracing::info!(vm = id.as_str(), "vms: the VM started with the machine"),
                        Err(error) if last => {
                            tracing::error!(
                                %error,
                                vm = id.as_str(),
                                "vms: a VM that starts with the machine did not start"
                            );
                            failed = true;
                        }
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                vm = id.as_str(),
                                "vms: a VM that starts with the machine did not start yet; tried again"
                            );
                            continue;
                        }
                    }
                }
                if !self.no_more_to_start(&id, failed) {
                    return;
                }
            }
            if self.still_pending().is_empty() {
                return;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(60));
            again = true;
        }
    }

    fn read_started(&self) -> Option<Started> {
        fs::read(&self.paths.started).ok().and_then(|text| serde_json::from_slice(&text).ok())
    }

    /// The VMs still to start with the machine in this boot.
    fn still_pending(&self) -> Vec<VmId> {
        self.read_started().map(|started| started.pending).unwrap_or_default()
    }

    /// The VM is not started with the machine any more in this boot: it was,
    /// someone decided otherwise, or (`failed`) it did not start. Whether
    /// that could be recorded.
    fn no_more_to_start(&self, id: &VmId, failed: bool) -> bool {
        let _one = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut started) = self.read_started() else { return true };
        if !started.pending.contains(id) {
            return true;
        }
        started.pending.retain(|pending| pending != id);
        if failed {
            started.failed.push(id.clone());
        }
        self.record_started(&started)
    }

    /// Whether a VM tried before is still to start with the machine: marked
    /// so, and off. libvirt not answering changes nothing.
    async fn still_to_start(&self, id: &VmId) -> bool {
        self.autostart_marker(id).exists()
            && match self.domain_state(id).await {
                Ok(state) => state.is_some_and(|state| state == "shut off"),
                Err(_) => true,
            }
    }

    /// The VMs that stayed off though they start with the machine, told
    /// once: zendiloosd notifies of them.
    pub(crate) fn take_start_failures(&self) -> Response {
        let _one = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut started) = self.read_started().filter(|started| !started.failed.is_empty()) else {
            return Response::VmStartFailures { vms: Vec::new() };
        };
        let vms = std::mem::take(&mut started.failed);
        if !self.record_started(&started) {
            return Response::VmStartFailures { vms: Vec::new() };
        }
        Response::VmStartFailures { vms }
    }

    /// While the agent runs, every half minute: the rules of what passt
    /// reaches are written anew when the cards of the host's default routes
    /// changed (a bridge made over the LAN's card, DHCP done after the
    /// boot), so a running VM's card leaves by the cards there are.
    pub(crate) async fn keep_passt_rules(&self) {
        let mut every = tokio::time::interval(Duration::from_secs(30));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if !self.installed() || crate::vm_user_network::written(&self.passt_places()) {
                continue;
            }
            match crate::vm_user_network::sync(&self.tools.systemctl, &self.passt_places()).await {
                Ok(()) => {
                    tracing::info!("vms: what cards through passt reach follows the default routes' cards")
                }
                Err(error) => {
                    tracing::warn!(%error, "vms: what cards through passt reach is not written anew")
                }
            }
        }
    }

    /// The VMs marked to start with the machine, by id.
    fn marked_to_start(&self) -> Vec<VmId> {
        let mut ids: Vec<VmId> = fs::read_dir(&self.paths.domains)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        VmId::of_domain(name.strip_suffix(".autostart")?)
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Writes what is left to start in this boot; whether it could.
    fn record_started(&self, started: &Started) -> bool {
        let written = serde_json::to_vec(started)
            .map_err(|e| OperationError::Failed(e.to_string()))
            .and_then(|json| crate::durable::replace(&self.paths.started, &json));
        if let Err(error) = written {
            tracing::error!(%error, "vms: the boot is not recorded; no VM starts with the machine");
            return false;
        }
        true
    }

    async fn require_defined(&self, id: &VmId) -> Result<(), OperationError> {
        self.require_installed()?;
        if self.defined(id).await? {
            Ok(())
        } else {
            Err(refused(format!("there is no virtual machine {}", id.as_str())))
        }
    }

    /// What someone asked for ([`Vms::control`]); from then on the VM is
    /// theirs, not started with the machine any more in this boot. One they
    /// could not start is tried on.
    pub(crate) async fn power(&self, id: &VmId, action: VmAction) -> Result<Response, OperationError> {
        if action != VmAction::Start {
            self.no_more_to_start(id, false);
        }
        let done = self.control(id, action).await?;
        self.no_more_to_start(id, false);
        Ok(done)
    }

    /// Starts, shuts down, restarts or powers off the VM. A start is one of
    /// the VM's changes: it waits for one under way (a rollback, a change
    /// of its hardware) and is refused while its disks are being restored
    /// or backed up, so QEMU never opens a disk something else writes.
    pub(crate) async fn control(&self, id: &VmId, action: VmAction) -> Result<Response, OperationError> {
        let _serial = match action {
            VmAction::Start => Some(crate::waiting::lock(&self.serial).await?),
            VmAction::Shutdown | VmAction::ForceOff | VmAction::Reboot => None,
        };
        self.require_defined(id).await?;
        let domain = id.domain();
        let reset = self.reset_marker(id);
        let args: Vec<&str> = match action {
            VmAction::Start => {
                self.settled(id).await?;
                self.storage_there(id).await?;
                self.check_handed_over(id).await?;
                self.user_network_in_force(id).await?;
                // Gone after a restart until systemd-tmpfiles made it again.
                self.make_consoles().await?;
                if reset.exists() { vec!["start", "--reset-nvram", &domain] } else { vec!["start", &domain] }
            }
            VmAction::Shutdown => vec!["shutdown", "--mode", "acpi", &domain],
            VmAction::ForceOff => vec!["destroy", &domain],
            VmAction::Reboot => vec!["reboot", "--mode", "acpi", &domain],
        };
        let output = zendiloos_exec::run(&self.tools.virsh, virsh(&args), SLOW).await?;
        if output.status.success() {
            if action == VmAction::Start {
                let _ = fs::remove_file(&reset);
            }
            return Ok(Response::Done);
        }
        // libvirt's own words: "domain is already active", "domain is not running".
        let complaint = output.stderr.trim().trim_start_matches("error: ").replace('\n', " ");
        Err(refused(complaint))
    }

    /// Powers the VM off, undefines it, destroys its disks on every location
    /// and removes its XML; the library's images stay. What is gone already
    /// is no failure, so a VM whose creation failed halfway goes too, and
    /// one whose restore was cut off. `on_no_disk` says which of the pools
    /// not imported are on no disk here either: what the VM had on those
    /// went with them. One that only needs importing refuses the deletion
    /// before anything goes, or its disks there would stay behind.
    pub(crate) async fn delete(
        &self,
        id: &VmId,
        on_no_disk: impl AsyncFnOnce(Vec<PoolName>) -> Result<Vec<PoolName>, OperationError>,
    ) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        self.not_busy(id).await?;
        if vms_locations(&self.host).is_empty() {
            return Err(refused("the virtual machines' storage is not set up"));
        }
        // Looked at with the lock held: a pool may have been imported while
        // the deletion waited for it.
        let absent = self.absent_locations().await?;
        let gone = on_no_disk(absent.iter().map(|location| location.pool.clone()).collect()).await?;
        for location in absent {
            if !gone.contains(&location.pool) && self.names(id, &Self::dataset(&location.pool)) != Some(false)
            {
                return Err(refused(format!(
                    "the pool {}, which its disks may be on, is not imported: import it first",
                    location.pool.as_str()
                )));
            }
        }
        self.remove_vm(id, &gone).await?;
        // A restore cut off is not undone any more: the VM is gone. Should
        // the removal fail, it still is, before the VM is next used.
        self.forget_restore(id)?;
        Ok(Response::Done)
    }

    /// What [`Vms::delete`] does, with the lock held. The VM is marked as
    /// being deleted before anything of it goes and until all of it went:
    /// should the deletion be cut off or fail with its disks still there,
    /// it is not defined again from the records (and so not started with
    /// the machine) until it is deleted again.
    pub(super) async fn remove_vm(&self, id: &VmId, gone: &[PoolName]) -> Result<(), OperationError> {
        let domain = id.domain();
        let deleting = self.deleting_marker(id);
        fs::create_dir_all(&self.paths.domains)
            .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
        crate::durable::replace(&deleting, b"")?;
        let undefined = async {
            if self.installed() && self.defined(id).await? {
                // Not running is fine; anything else shows in undefine.
                let _ = zendiloos_exec::run(&self.tools.virsh, virsh(&["destroy", &domain]), SLOW).await;
                let undefine = [
                    "undefine",
                    "--nvram",
                    "--tpm",
                    "--managed-save",
                    "--snapshots-metadata",
                    domain.as_str(),
                ];
                run(&self.tools.virsh, &virsh(&undefine), QUICK).await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = undefined {
            // The mark goes only once libvirt says the domain is still there,
            // the VM with it; while it is, the mark changes nothing. libvirt
            // may have undefined it all the same (virsh cut off by its time
            // limit as libvirtd went on), or may not say.
            if self.defined(id).await.unwrap_or(false) {
                let _ = remove_if_there(&deleting);
            }
            return Err(error);
        }
        for slot in (0..).map_while(|slot| VmDiskSlot::new(slot).ok()) {
            for zvol in self.zvols_but(id, slot, gone).await? {
                // Its snapshots with it.
                run(&self.tools.zfs, &["destroy", "-r", &zvol], SLOW).await?;
            }
        }
        let file = self.domain_file(id);
        for file in [
            file.with_extension("xml.new"),
            self.reset_marker(id),
            self.autostart_marker(id),
            self.identity_file(id),
            self.unknown_file(id),
            file,
            deleting,
        ] {
            remove_if_there(&file)?;
        }
        Ok(())
    }

    /// `zendiloos-<id>.deleting`: the VM's deletion began, its domain may
    /// be gone, its disks not yet ([`Vms::remove_vm`]).
    fn deleting_marker(&self, id: &VmId) -> PathBuf {
        self.paths.domains.join(format!("{}.deleting", id.domain()))
    }

    /// A VM with a card through passt starts only while the rules of what
    /// passt reaches are in force: put in force again should they not be
    /// (Debian's nftables.service flushed them, an older version wrote
    /// none).
    async fn user_network_in_force(&self, id: &VmId) -> Result<(), OperationError> {
        let Ok(xml) = fs::read_to_string(self.domain_file(id)) else { return Ok(()) };
        if !xml.contains("<interface type='user'>") {
            return Ok(());
        }
        let places = self.passt_places();
        if crate::vm_user_network::in_force(&self.tools.systemctl, &places).await {
            return Ok(());
        }
        crate::vm_user_network::sync(&self.tools.systemctl, &places).await.map_err(|error| {
            refused(format!(
                "the rules that hold what a card through passt reaches are not in force: {error}"
            ))
        })
    }

    /// `virsh list --all`, for zendiloosd to read.
    pub(crate) async fn states(&self) -> Result<Response, OperationError> {
        if !self.installed() {
            return Ok(Response::VmStates { virsh_list: String::new() });
        }
        let output = zendiloos_exec::run(&self.tools.virsh, virsh(&["list", "--all"]), QUICK)
            .await?
            .success(&self.tools.virsh)?;
        let virsh_list = String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)?;
        Ok(Response::VmStates { virsh_list })
    }

    /// `virsh domstats` once for every running domain, without waiting for
    /// a guest that does not answer; only zendiloOS's domains are passed
    /// on.
    pub(crate) async fn stats(&self) -> Result<Response, OperationError> {
        if !self.installed() {
            return Ok(Response::VmStats { domstats: String::new() });
        }
        let args = ["domstats", "--list-active", "--nowait", "--cpu-total", "--balloon", "--interface"];
        let output =
            zendiloos_exec::run(&self.tools.virsh, virsh(&args), QUICK).await?.success(&self.tools.virsh)?;
        let text = String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)?;
        Ok(Response::VmStats { domstats: own_domains(&text) })
    }

    /// What every location's dataset and the zvols on it hold, for
    /// zendiloosd to read: `zfs list` of the locations' datasets alone,
    /// those of pools imported.
    pub(crate) async fn storage_usage(&self) -> Result<Response, OperationError> {
        let columns = "name,type,used,usedbydataset,referenced,available,volsize";
        let args = ["list", "-H", "-p", "-r", "-t", "filesystem,volume", "-o", columns];
        let zfs_list = self.list_locations(&args).await?;
        Ok(Response::VmStorageUsage { zfs_list })
    }

    /// Connects to the VM's console. The socket is opened without following
    /// a link and must be one: QEMU's account owns the folder, and a link
    /// it put there must never lead the agent to another socket (Docker's)
    /// that zendiloosd would then hold.
    pub(crate) async fn open_console(&self, id: &VmId) -> Result<(Response, OwnedFd), OperationError> {
        use rustix::fs::{FileType, Mode, OFlags};

        let path = self.paths.consoles.join(format!("{}.vnc", id.as_str()));
        let opened =
            rustix::fs::open(&path, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty());
        let handle = match opened {
            Ok(handle) => handle,
            Err(rustix::io::Errno::NOENT) => {
                return Err(refused("the virtual machine is not running, or has no console"));
            }
            Err(error) => return Err(OperationError::Read(path, error.into())),
        };
        let stat = rustix::fs::fstat(&handle).map_err(|e| OperationError::Read(path.clone(), e.into()))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Socket {
            return Err(refused(format!("{} is no socket", path.display())));
        }
        // Through the descriptor: the very socket looked at, whatever the
        // name leads to by now.
        let through = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&handle));
        let stream = tokio::time::timeout(Duration::from_secs(10), tokio::net::UnixStream::connect(&through))
            .await
            .map_err(|_| OperationError::Failed("the console did not answer".into()))?
            .map_err(|error| OperationError::Failed(format!("cannot reach the console: {error}")))?;
        let stream = stream.into_std().map_err(|e| OperationError::Failed(format!("the console: {e}")))?;
        stream.set_nonblocking(false).map_err(|e| OperationError::Failed(format!("the console: {e}")))?;
        Ok((Response::VmConsole {}, OwnedFd::from(stream)))
    }
}

/// Whether `bytes` is a record of what the host's devices a VM is given
/// are, as the agent writes one: at most as many devices as a VM may be
/// given, PCI devices by their addresses, USB devices by vendor and product
/// (`046d:c31c`) with a port of digits, dots and dashes and a serial number
/// of printable characters.
pub(crate) fn is_identity_record(bytes: &[u8]) -> bool {
    use zendiloos_agent_proto::{VM_PCI_MAX, VM_USB_MAX};
    let Ok(identity) = serde_json::from_slice::<devices::Identity>(bytes) else { return false };
    let hex4 = |text: &str| {
        text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    identity.pci.len() <= VM_PCI_MAX
        && identity.usb.len() <= VM_USB_MAX
        && identity.pci.keys().all(|address| PciAddress::parse(address).is_ok())
        && identity.usb.iter().all(|(id, usb)| {
            id.split_once(':').is_some_and(|(vendor, product)| hex4(vendor) && hex4(product))
                && !usb.port.is_empty()
                && usb.port.len() <= 32
                && usb.port.bytes().all(|b| b.is_ascii_digit() || b"-.".contains(&b))
                && usb
                    .serial
                    .as_ref()
                    .is_none_or(|serial| serial.len() <= 255 && serial.chars().all(|c| !c.is_control()))
        })
}

/// What `domains` recorded of the host's devices the VM is given.
fn recorded_identity(domains: &Path, id: &VmId) -> devices::Identity {
    fs::read(domains.join(format!("{}.devices", id.domain())))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

/// The VM a block device (by its place in sysfs) is below a device of,
/// one of the host's that VM is given: a USB device by its vendor and
/// product and the serial number or port recorded, a PCI device by its
/// address. The NAS mounts no such drive of its own accord, so the VM
/// still starts with it.
pub(crate) fn vm_given(paths: &VmPaths, below: &Path) -> Option<VmId> {
    let entries = fs::read_dir(&paths.domains).ok()?;
    let mut ids: Vec<VmId> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            VmId::of_domain(name.strip_suffix(".xml")?)
        })
        .collect();
    ids.sort();
    ids.into_iter().find(|id| {
        let Ok(xml) = fs::read_to_string(paths.domains.join(format!("{}.xml", id.domain()))) else {
            return false;
        };
        let (usb, pci) = devices::handed_over(&xml);
        (!usb.is_empty() || !pci.is_empty())
            && devices::below_given(&paths.devices, &usb, &pci, &recorded_identity(&paths.domains, id), below)
    })
}

/// The unit an upload of `image` is received in.
fn upload_unit(image: &VmImageId) -> String {
    format!("zendiloos-vm-upload-{}.service", image.as_str())
}

/// `systemd-run` for one of this binary's jobs in a unit of its own: the
/// sandbox of [`crate::volumes::SANDBOX`], writable only `writable`, with
/// `capabilities` alone (none if empty), for `runtime` at most.
#[allow(clippy::too_many_arguments)]
fn unit_args(
    unit: &str,
    description: &str,
    writable: &Path,
    capabilities: &str,
    runtime: Duration,
    agent: &Path,
    command: &str,
    hex: &str,
) -> Vec<String> {
    let mut args: Vec<String> = [
        format!("--unit={unit}"),
        "--wait".into(),
        "--pipe".into(),
        "--collect".into(),
        "--quiet".into(),
        format!("--description={description}"),
    ]
    .into();
    args.extend(crate::volumes::SANDBOX.iter().map(|property| (*property).to_owned()));
    args.extend([
        format!("--property=ReadWritePaths={}", writable.display()),
        format!("--property=CapabilityBoundingSet={capabilities}"),
        format!("--property=RuntimeMaxSec={}", runtime.as_secs()),
        "--property=TimeoutStopSec=60".into(),
        agent.to_string_lossy().into_owned(),
        command.into(),
        hex.into(),
    ]);
    args
}

/// What a unit's last line and its end say: the bytes it stored, or why
/// not.
fn unit_end(said: Option<UnitLine>, success: bool, stderr: &str) -> Result<u64, OperationError> {
    match said {
        Some(UnitLine::Done(value)) if success => Ok(value["bytes"].as_u64().unwrap_or(0)),
        Some(UnitLine::Failed { message, refused: true }) => Err(OperationError::Refused(message)),
        Some(UnitLine::Failed { message, .. }) => Err(OperationError::Failed(message)),
        _ => {
            let tail = stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
            Err(OperationError::Failed(format!("the unit ended unexpectedly: {tail}")))
        }
    }
}

/// libvirt's daemon enabled and started, as `libvirt-daemon-system` would
/// do, which neither plugin installs; after its drop-ins changed, so the
/// VMs' and the sandboxes' set-ups, whichever comes first, leave it the
/// same.
pub(crate) async fn enable_libvirt(systemctl: &Program) -> Result<(), OperationError> {
    run(systemctl, &["daemon-reload"], QUICK).await?;
    // QEMU's output goes through virtlogd; without libvirt-daemon-system
    // nothing else enables its socket before the next boot. Without
    // Debian's SysV hooks: libvirtd has an init script, and update-rc.d
    // would write /etc/rc?.d, which this sandbox may not.
    link_units(systemctl, &["enable", "--now", "virtlogd.socket"]).await?;
    link_units(systemctl, &["enable", "--now", "libvirtd.socket"]).await?;
    link_units(systemctl, &["enable", "libvirtd.service"]).await?;
    run(systemctl, &["restart", "libvirtd.service"], SLOW).await
}

/// `domstats`' blocks of zendiloOS's domains only: `Domain: 'zendiloos-<id>'`
/// and the lines under it.
fn own_domains(text: &str) -> String {
    let mut kept = String::new();
    let mut keep = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Domain: '") {
            keep = rest.strip_suffix('\'').and_then(VmId::of_domain).is_some();
        }
        if keep {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// `virsh --connect qemu:///system <args>`.
fn virsh<'a>(args: &[&'a str]) -> Vec<&'a str> {
    CONNECT.iter().copied().chain(args.iter().copied()).collect()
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

/// Removes `file`; one that is not there is no failure.
fn remove_if_there(file: &Path) -> Result<(), OperationError> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(OperationError::Write(file.to_owned(), error)),
    }
}

/// Writes one of zendiloOS's files for libvirt, unless an administrator
/// wrote that file.
fn write_own(path: &Path, content: &str) -> Result<(), OperationError> {
    match fs::read_to_string(path) {
        Ok(existing) if !existing.starts_with(MARKER) => {
            return Err(refused(format!("{} was not written by zendiloOS; it stays", path.display())));
        }
        _ => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| OperationError::Write(parent.to_owned(), e))?;
    }
    crate::durable::replace(path, content.as_bytes())
}

/// The threads `/proc/cpuinfo` lists, and the CPU's virtualisation flag.
pub(crate) fn cpu_facts(cpuinfo: &str) -> (u32, Option<String>) {
    let mut cores = 0u32;
    let mut flag = None;
    for line in cpuinfo.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        match key.trim() {
            "processor" => cores += 1,
            "flags" if flag.is_none() => {
                let words: Vec<&str> = value.split_whitespace().collect();
                flag = ["vmx", "svm"].into_iter().find(|wanted| words.contains(wanted)).map(str::to_owned);
            }
            _ => {}
        }
    }
    (cores.max(1), flag)
}

/// `MemTotal` of `/proc/meminfo`, in bytes.
pub(crate) fn memory_bytes(meminfo: &str) -> u64 {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map_or(0, |kib| kib.saturating_mul(1024))
}

/// `&`, `<`, `>` and quotes as XML wants them. The values are checked
/// protocol types that hold none of these; escaped all the same.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

/// Where a domain's files are: the folder of the zvols' devices
/// (`/dev/zvol`, below which each disk is `<pool>/zendiloos.vms/<id>-disk<N>`
/// on its location), the library's folder, and its console's socket.
pub(crate) struct Places {
    pub zvols: PathBuf,
    pub images: PathBuf,
    pub console: PathBuf,
    /// The defined domain's UUID, when it is defined again; libvirt makes
    /// one up for a new domain.
    pub uuid: Option<String>,
}

/// `8b45cec4-586f-4885-973a-9e24c63b82fe`: what `virsh domuuid` answers.
fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, length)| group.len() == length && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `vda`, `vdb`, … or `sda`, `sdb`, … for the `index`th device of a bus.
fn target(prefix: &str, index: u8) -> String {
    format!("{prefix}{}", char::from(b'a' + index))
}

/// A disk's target: its slot on its bus, so a disk keeps its place
/// whatever else is added. SATA's `sda` to `sdh`.
fn disk_target(bus: VmDiskBus, slot: VmDiskSlot) -> String {
    match bus {
        VmDiskBus::Virtio => target("vd", slot.get()),
        VmDiskBus::Sata => target("sd", slot.get()),
    }
}

/// A drive's target: SATA after the disks' places, `sdi` to `sdk`.
fn drive_target(slot: VmDriveSlot) -> String {
    target("sd", 8 + slot.get())
}

/// A USB device of the host's as a domain is given it, indented by `indent`.
fn usb_hostdev(device: VmUsbDevice, indent: &str) -> String {
    format!(
        "{indent}<hostdev mode='subsystem' type='usb' managed='yes'>\n{indent}  <source>\n{indent}    \
         <vendor id='0x{:04x}'/>\n{indent}    <product id='0x{:04x}'/>\n{indent}  </source>\n{indent}</hostdev>\n",
        device.vendor, device.product
    )
}

/// The MAC address of each card of a domain's XML as zendiloOS writes it,
/// by the card's slot; cards of a file without slots (written before they
/// were noted) are left out.
fn card_macs(xml: &str) -> BTreeMap<u8, String> {
    let mut found = BTreeMap::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<interface ") {
        let card = &rest[start..];
        let end = card.find("</interface>").map_or(card.len(), |end| end + "</interface>".len());
        let (card, after) = card.split_at(end);
        let slot = card
            .split_once("<!-- card ")
            .and_then(|(_, rest)| rest.split_once(" -->"))
            .and_then(|(slot, _)| slot.parse().ok());
        let mac = card
            .split_once("<mac address='")
            .and_then(|(_, rest)| rest.split_once('\''))
            .map(|(mac, _)| mac.to_owned());
        if let (Some(slot), Some(mac)) = (slot, mac) {
            found.insert(slot, mac);
        }
        rest = after;
    }
    found
}

/// The cards whose slot has another MAC address in `after` than in
/// `before`: the slot, the address before, the address after.
fn changed_macs(before: &str, after: &str) -> Vec<(u8, String, String)> {
    let before = card_macs(before);
    card_macs(after)
        .into_iter()
        .filter_map(|(slot, now)| match before.get(&slot) {
            Some(was) if *was != now => Some((slot, was.clone(), now)),
            _ => None,
        })
        .collect()
}

/// The `<os>` element of a domain's XML: another one means another firmware.
fn os_section(xml: &str) -> &str {
    let start = xml.find("<os").unwrap_or(0);
    let end = xml.find("</os>").map_or(start, |end| end + 5);
    &xml[start..end.max(start)]
}

/// The domain's XML, from the checked spec alone.
pub(crate) fn domain_xml(spec: &VmSpec, places: &Places) -> String {
    let windows = spec.os == VmOs::Windows;
    let linux = spec.os == VmOs::Linux;
    let name = escape(&spec.id.domain());
    let uuid = places
        .uuid
        .as_deref()
        .filter(|uuid| is_uuid(uuid))
        .map(|uuid| format!("  <uuid>{}</uuid>\n", escape(uuid)))
        .unwrap_or_default();
    let memory = spec.memory.mib();
    let cpus = spec.cpus.get();
    let os = match (spec.firmware, spec.secure_boot()) {
        // OVMF with Microsoft's keys enrolled, as libvirt picks it from the
        // firmware QEMU describes (Debian's OVMF_CODE_4M.ms.fd and
        // OVMF_VARS_4M.ms.fd); Secure Boot needs SMM, below.
        (VmFirmware::Uefi, true) => "  <os firmware='efi'>\n    <type arch='x86_64' machine='q35'>hvm</type>\n    \
             <firmware>\n      <feature enabled='yes' name='enrolled-keys'/>\n      \
             <feature enabled='yes' name='secure-boot'/>\n    </firmware>\n    <loader secure='yes'/>\n  </os>\n"
            .to_owned(),
        (VmFirmware::Uefi, false) => "  <os firmware='efi'>\n    <type arch='x86_64' machine='q35'>hvm</type>\n    \
             <firmware>\n      <feature enabled='no' name='secure-boot'/>\n    </firmware>\n  </os>\n"
            .to_owned(),
        (VmFirmware::Bios, _) => "  <os>\n    <type arch='x86_64' machine='q35'>hvm</type>\n  </os>\n".to_owned(),
    };
    let smm =
        if spec.firmware == VmFirmware::Uefi && spec.secure_boot() { "    <smm state='on'/>\n" } else { "" };
    let hyperv = if windows {
        "    <hyperv mode='custom'>\n      <relaxed state='on'/>\n      <vapic state='on'/>\n      \
         <spinlocks state='on' retries='8191'/>\n    </hyperv>\n"
    } else {
        ""
    };
    let clock = if windows { "localtime" } else { "utc" };
    let boot = |device: VmBoot| {
        spec.boot()
            .iter()
            .position(|first| *first == device)
            .map(|index| format!("      <boot order='{}'/>\n", index + 1))
            .unwrap_or_default()
    };
    let mut devices = String::new();
    let mut disks = spec.disks().to_vec();
    disks.sort_by_key(|disk| disk.slot);
    for disk in disks {
        let source = places.zvols.join(Vms::disk_zvol(spec, &disk));
        let bus = match disk.bus {
            VmDiskBus::Virtio => "virtio",
            VmDiskBus::Sata => "sata",
        };
        devices.push_str(&format!(
            "    <disk type='block' device='disk'>\n      \
             <driver name='qemu' type='raw' cache='none' io='native' discard='unmap'/>\n      \
             <source dev='{source}'/>\n      <target dev='{target}' bus='{bus}'/>\n{boot}    </disk>\n",
            source = escape(&source.to_string_lossy()),
            target = disk_target(disk.bus, disk.slot),
            boot = boot(VmBoot::Disk(disk.slot)),
        ));
    }
    let mut drives = spec.drives().to_vec();
    drives.sort_by_key(|drive| drive.slot);
    for drive in drives {
        let source = drive
            .image
            .as_ref()
            .map(|image| {
                format!(
                    "      <source file='{}'/>\n",
                    escape(&places.images.join(image.file_name()).to_string_lossy())
                )
            })
            .unwrap_or_default();
        devices.push_str(&format!(
            "    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n{source}      \
             <target dev='{target}' bus='sata'/>\n      <readonly/>\n{boot}    </disk>\n",
            target = drive_target(drive.slot),
            boot = boot(VmBoot::Drive(drive.slot)),
        ));
    }
    devices.push_str("    <controller type='usb' model='qemu-xhci'/>\n");
    let mut nics = spec.nics().to_vec();
    nics.sort_by_key(|nic| nic.slot);
    for nic in nics {
        let model = match nic.model {
            VmNicModel::Virtio => "virtio",
            VmNicModel::E1000e => "e1000e",
        };
        // The card's slot, for the file kept alone (libvirt drops comments):
        // a change says when a slot's address changes (issue #71).
        let mac =
            format!("<!-- card {} -->\n      <mac address='{}'/>", nic.slot.get(), escape(nic.mac.as_str()));
        devices.push_str(&match &nic.network {
            // passt: the VM's traffic leaves from the NAS's own address; no
            // bridge, no NAT rules, nothing reaches the VM.
            VmNetwork::User => format!(
                "    <interface type='user'>\n      {mac}\n      <backend type='passt'/>\n      \
                 <model type='{model}'/>\n    </interface>\n"
            ),
            // A bridge of the host's, or an internal network: libvirt puts
            // the VM's tap on it.
            VmNetwork::Bridge { bridge } | VmNetwork::Internal { bridge } => format!(
                "    <interface type='bridge'>\n      {mac}\n      <source bridge='{}'/>\n      \
                 <model type='{model}'/>\n    </interface>\n",
                escape(bridge.as_str())
            ),
            // macvtap on the card, in bridge mode: on the card's LAN
            // without a bridge; the NAS and the VM do not reach each other.
            VmNetwork::Direct { card } => format!(
                "    <interface type='direct'>\n      {mac}\n      \
                 <source dev='{}' mode='bridge'/>\n      <model type='{model}'/>\n    </interface>\n",
                escape(card.as_str())
            ),
        });
    }
    // The host's USB devices by vendor and product, its PCI devices by
    // address: libvirt binds them to vfio-pci while the VM runs.
    for device in spec.usb() {
        devices.push_str(&usb_hostdev(*device, "    "));
    }
    for address in spec.pci() {
        let (domain, bus, slot, function) = address.parts();
        devices.push_str(&format!(
            "    <hostdev mode='subsystem' type='pci' managed='yes'>\n      <source>\n        \
             <address domain='0x{domain:04x}' bus='0x{bus:02x}' slot='0x{slot:02x}' function='0x{function:x}'/>\n      \
             </source>\n    </hostdev>\n"
        ));
    }
    if spec.tpm() {
        // swtpm, its state in /var/lib/libvirt/swtpm/<uuid>.
        devices.push_str(
            "    <tpm model='tpm-crb'>\n      <backend type='emulator' version='2.0'/>\n    </tpm>\n",
        );
    }
    // The QEMU guest agent's channel: a snapshot freezes the guest's file
    // systems through it, if the guest runs the agent.
    devices.push_str(
        "    <channel type='unix'>\n      <target type='virtio' name='org.qemu.guest_agent.0'/>\n    </channel>\n",
    );
    devices.push_str("    <input type='tablet' bus='usb'/>\n");
    devices.push_str(&format!(
        "    <graphics type='vnc'>\n      <listen type='socket' socket='{}'/>\n    </graphics>\n",
        escape(&places.console.to_string_lossy())
    ));
    devices.push_str(&format!(
        "    <video>\n      <model type='{}'/>\n    </video>\n",
        if linux { "virtio" } else { "vga" }
    ));
    if linux {
        // The guest tells what of its memory it uses, every few seconds.
        devices.push_str("    <memballoon model='virtio'>\n      <stats period='5'/>\n    </memballoon>\n");
        devices.push_str(
            "    <rng model='virtio'>\n      <backend model='random'>/dev/urandom</backend>\n    </rng>\n",
        );
    } else {
        devices.push_str("    <memballoon model='none'/>\n");
    }
    format!(
        "<!-- Written by zendiloOS from the VM's settings; changed only there. -->\n\
         <domain type='kvm'>\n  <name>{name}</name>\n{uuid}  \
         <memory unit='MiB'>{memory}</memory>\n  <currentMemory unit='MiB'>{memory}</currentMemory>\n  \
         <vcpu placement='static'>{cpus}</vcpu>\n{os}  <features>\n    <acpi/>\n    <apic/>\n{smm}{hyperv}  </features>\n  \
         <cpu mode='host-passthrough' check='none'/>\n  <clock offset='{clock}'/>\n  \
         <on_poweroff>destroy</on_poweroff>\n  <on_reboot>restart</on_reboot>\n  <on_crash>destroy</on_crash>\n  \
         <pm>\n    <suspend-to-mem enabled='no'/>\n    <suspend-to-disk enabled='no'/>\n  </pm>\n  \
         <devices>\n{devices}  </devices>\n</domain>\n"
    )
}

#[cfg(test)]
mod tests {
    use zendiloos_agent_proto::{
        MacAddress, VmCpus, VmDevices, VmDisk, VmDiskSize, VmDrive, VmMemory, VmNic, VmNicSlot, VmUsbDevice,
    };

    use super::*;

    fn tank() -> VmStorage {
        VmStorage { pool: PoolName::parse("tank").unwrap(), volume: VolumeNumber::new(1).unwrap() }
    }

    fn disk(slot: u8, gib: u32, bus: VmDiskBus) -> VmDisk {
        VmDisk {
            slot: VmDiskSlot::new(slot).unwrap(),
            size: VmDiskSize::new(gib).unwrap(),
            bus,
            location: tank(),
        }
    }

    fn nic(slot: u8, model: VmNicModel, network: VmNetwork) -> VmNic {
        VmNic {
            slot: VmNicSlot::new(slot).unwrap(),
            model,
            network,
            mac: MacAddress::parse(&format!("52:54:00:00:00:0{slot}")).unwrap(),
        }
    }

    fn drive(slot: u8, image: Option<&str>) -> VmDrive {
        VmDrive {
            slot: VmDriveSlot::new(slot).unwrap(),
            image: image.map(|id| VmImageId::parse(id).unwrap()),
        }
    }

    fn spec(os: VmOs, firmware: VmFirmware, devices: VmDevices) -> VmSpec {
        VmSpec::new(
            VmId::parse("0a1b2c3d4e5f").unwrap(),
            os,
            VmCpus::new(2).unwrap(),
            VmMemory::new(2048).unwrap(),
            firmware,
            devices,
            false,
            VolumeNumber::new(1).unwrap(),
        )
        .unwrap()
    }

    /// One virtio disk, a passt card, an ISO in the first drive, booted first.
    fn linux() -> VmDevices {
        VmDevices {
            disks: vec![disk(0, 20, VmDiskBus::Virtio)],
            nics: vec![nic(0, VmNicModel::Virtio, VmNetwork::User)],
            drives: vec![drive(0, Some("00000000000a"))],
            boot: vec![
                VmBoot::Drive(VmDriveSlot::new(0).unwrap()),
                VmBoot::Disk(VmDiskSlot::new(0).unwrap()),
            ],
            ..VmDevices::default()
        }
    }

    fn xml(spec: &VmSpec) -> String {
        let places = Places {
            zvols: PathBuf::from("/dev/zvol"),
            images: PathBuf::from("/volume1/@vms/isos"),
            console: PathBuf::from("/run/zendiloos-vms/0a1b2c3d4e5f.vnc"),
            uuid: None,
        };
        domain_xml(spec, &places)
    }

    #[test]
    fn a_card_whose_slot_gets_another_address_is_found() {
        let on = |slot: u8, mac: &str| VmNic {
            mac: MacAddress::parse(mac).unwrap(),
            ..nic(slot, VmNicModel::Virtio, VmNetwork::User)
        };
        let with =
            |nics: Vec<VmNic>| xml(&spec(VmOs::Linux, VmFirmware::Uefi, VmDevices { nics, ..linux() }));
        let before = with(vec![on(0, "52:54:00:00:00:0a"), on(2, "52:54:00:00:00:0c")]);
        assert_eq!(
            card_macs(&before).into_iter().collect::<Vec<_>>(),
            [(0, "52:54:00:00:00:0a".to_owned()), (2, "52:54:00:00:00:0c".to_owned())]
        );
        // Slot 2 gets another address, slot 1 is new, slot 0 stays.
        let after =
            with(vec![on(0, "52:54:00:00:00:0a"), on(1, "52:54:00:00:00:0b"), on(2, "52:54:00:00:00:0d")]);
        assert_eq!(
            changed_macs(&before, &after),
            [(2, "52:54:00:00:00:0c".to_owned(), "52:54:00:00:00:0d".to_owned())]
        );
        // A file written before the slots were noted says nothing.
        let old = before.replace("<!-- card 0 -->", "").replace("<!-- card 2 -->", "");
        assert!(changed_macs(&old, &after).is_empty());
    }

    #[test]
    fn a_domain_defined_again_keeps_its_uuid() {
        let spec = spec(VmOs::Linux, VmFirmware::Uefi, linux());
        let mut places = Places {
            zvols: PathBuf::from("/dev/zvol"),
            images: PathBuf::from("/volume1/@vms/isos"),
            console: PathBuf::from("/run/zendiloos-vms/0a1b2c3d4e5f.vnc"),
            uuid: Some("8b45cec4-586f-4885-973a-9e24c63b82fe".to_owned()),
        };
        let xml = domain_xml(&spec, &places);
        assert!(
            xml.contains(
                "<name>zendiloos-0a1b2c3d4e5f</name>\n  <uuid>8b45cec4-586f-4885-973a-9e24c63b82fe</uuid>\n"
            ),
            "{xml}"
        );
        // Anything else is left for libvirt to make up, never written.
        places.uuid = Some("8b45cec4-586f-4885-973a-9e24c63b82fe'/><x".to_owned());
        assert!(!domain_xml(&spec, &places).contains("<uuid>"));
        assert!(is_uuid("8b45cec4-586f-4885-973a-9e24c63b82fe"));
        assert!(!is_uuid("8b45cec4586f4885973a9e24c63b82fe") && !is_uuid(""));
    }

    #[test]
    fn a_linux_vm_gets_virtio_uefi_passt_and_its_iso_first() {
        let xml = xml(&spec(VmOs::Linux, VmFirmware::Uefi, linux()));
        for part in [
            "<domain type='kvm'>",
            "<name>zendiloos-0a1b2c3d4e5f</name>",
            "<memory unit='MiB'>2048</memory>",
            "<vcpu placement='static'>2</vcpu>",
            "<os firmware='efi'>",
            "<feature enabled='no' name='secure-boot'/>",
            "<source dev='/dev/zvol/tank/zendiloos.vms/0a1b2c3d4e5f-disk0'/>\n      <target dev='vda' bus='virtio'/>\n      <boot order='2'/>",
            "<source file='/volume1/@vms/isos/00000000000a.iso'/>\n      <target dev='sdi' bus='sata'/>\n      <readonly/>\n      <boot order='1'/>",
            "<interface type='user'>\n      <!-- card 0 -->\n      <mac address='52:54:00:00:00:00'/>\n      <backend type='passt'/>\n      <model type='virtio'/>",
            "<listen type='socket' socket='/run/zendiloos-vms/0a1b2c3d4e5f.vnc'/>",
            "<clock offset='utc'/>",
            "<stats period='5'/>",
            "<rng model='virtio'>",
        ] {
            assert!(xml.contains(part), "{part} missing in\n{xml}");
        }
        // No network of libvirt's, no filter, nothing listening on TCP.
        for absent in ["type='network'", "filterref", "port=", "listen type='address'", "hyperv"] {
            assert!(!xml.contains(absent), "{absent} in\n{xml}");
        }
        assert_eq!(xml.matches("<disk ").count(), 2);
    }

    /// A card on an internal network is on its bridge, as any other; one
    /// directly on a card is macvtap in bridge mode, without a bridge.
    #[test]
    fn internal_and_direct_cards() {
        let devices = VmDevices {
            nics: vec![
                nic(
                    0,
                    VmNicModel::Virtio,
                    VmNetwork::Internal { bridge: InterfaceName::parse("vmnet0").unwrap() },
                ),
                nic(
                    1,
                    VmNicModel::E1000e,
                    VmNetwork::Direct { card: InterfaceName::parse("enp2s0").unwrap() },
                ),
            ],
            ..linux()
        };
        let xml = xml(&spec(VmOs::Linux, VmFirmware::Uefi, devices));
        assert!(xml.contains(
            "<interface type='bridge'>\n      <!-- card 0 -->\n      <mac address='52:54:00:00:00:00'/>\n      <source bridge='vmnet0'/>\n      \
             <model type='virtio'/>\n    </interface>"
        ), "{xml}");
        assert!(
            xml.contains(
                "<interface type='direct'>\n      <!-- card 1 -->\n      <mac address='52:54:00:00:00:01'/>\n      \
             <source dev='enp2s0' mode='bridge'/>\n      <model type='e1000e'/>\n    </interface>"
            ),
            "{xml}"
        );
        for absent in
            ["type='network'", "filterref", "mode='vepa'", "mode='passthrough'", "<target dev='macvtap"]
        {
            assert!(!xml.contains(absent), "{absent} in\n{xml}");
        }
    }

    /// Each disk is on its location: its zvol below that pool's dataset.
    #[test]
    fn disks_on_two_locations() {
        let cold =
            VmStorage { pool: PoolName::parse("cold").unwrap(), volume: VolumeNumber::new(2).unwrap() };
        let devices = VmDevices {
            disks: vec![
                disk(0, 20, VmDiskBus::Virtio),
                VmDisk { location: cold, ..disk(1, 100, VmDiskBus::Sata) },
            ],
            ..linux()
        };
        let xml = xml(&spec(VmOs::Linux, VmFirmware::Uefi, devices));
        assert!(
            xml.contains(
                "<source dev='/dev/zvol/tank/zendiloos.vms/0a1b2c3d4e5f-disk0'/>\n      <target dev='vda'"
            ),
            "{xml}"
        );
        assert!(
            xml.contains(
                "<source dev='/dev/zvol/cold/zendiloos.vms/0a1b2c3d4e5f-disk1'/>\n      <target dev='sdb'"
            ),
            "{xml}"
        );
    }

    #[test]
    fn several_disks_cards_and_drives_keep_their_places_and_boot_in_order() {
        let bridge = VmNetwork::Bridge { bridge: InterfaceName::parse("br0").unwrap() };
        let devices = VmDevices {
            disks: vec![disk(2, 100, VmDiskBus::Sata), disk(0, 20, VmDiskBus::Virtio)],
            nics: vec![nic(1, VmNicModel::E1000e, bridge), nic(0, VmNicModel::Virtio, VmNetwork::User)],
            drives: vec![drive(2, None), drive(0, Some("00000000000a")), drive(1, Some("00000000000b"))],
            boot: vec![
                VmBoot::Disk(VmDiskSlot::new(2).unwrap()),
                VmBoot::Drive(VmDriveSlot::new(1).unwrap()),
            ],
            ..VmDevices::default()
        };
        let xml = xml(&spec(VmOs::Linux, VmFirmware::Uefi, devices));
        let at = |part: &str| xml.find(part).unwrap_or_else(|| panic!("{part} missing in\n{xml}"));
        // Disks by slot, then drives, each on its own target.
        assert!(
            at("0a1b2c3d4e5f-disk0'/>\n      <target dev='vda' bus='virtio'/>\n    </disk>")
                < at("-disk2'/>")
        );
        assert!(xml.contains(
            "0a1b2c3d4e5f-disk2'/>\n      <target dev='sdc' bus='sata'/>\n      <boot order='1'/>"
        ));
        assert!(xml.contains("00000000000b.iso'/>\n      <target dev='sdj' bus='sata'/>\n      <readonly/>\n      <boot order='2'/>"));
        assert!(xml.contains(
            "00000000000a.iso'/>\n      <target dev='sdi' bus='sata'/>\n      <readonly/>\n    </disk>"
        ));
        // An empty drive has no source: an image goes in while it runs.
        assert!(xml.contains("<driver name='qemu' type='raw'/>\n      <target dev='sdk' bus='sata'/>\n      <readonly/>\n    </disk>"), "{xml}");
        assert_eq!(xml.matches("<boot order=").count(), 2, "only what is in the boot order boots");
        assert!(at("52:54:00:00:00:00") < at("52:54:00:00:00:01"), "cards by slot");
        assert!(xml.contains(
            "<interface type='bridge'>\n      <!-- card 1 -->\n      <mac address='52:54:00:00:00:01'/>\n      <source bridge='br0'/>\n      <model type='e1000e'/>"
        ));
        assert_eq!(xml.matches("<interface ").count(), 2);
        assert_eq!(xml.matches("<disk ").count(), 5);
    }

    #[test]
    fn windows_gets_local_time_hyperv_and_vga() {
        let devices = VmDevices {
            disks: vec![disk(0, 64, VmDiskBus::Sata)],
            nics: vec![nic(0, VmNicModel::E1000e, VmNetwork::User)],
            drives: vec![],
            boot: vec![VmBoot::Disk(VmDiskSlot::new(0).unwrap())],
            ..VmDevices::default()
        };
        let xml = xml(&spec(VmOs::Windows, VmFirmware::Uefi, devices));
        assert!(xml.contains("<target dev='sda' bus='sata'/>\n      <boot order='1'/>"), "{xml}");
        assert!(xml.contains("<clock offset='localtime'/>") && xml.contains("<hyperv mode='custom'>"));
        assert!(xml.contains("<model type='vga'/>") && xml.contains("<memballoon model='none'/>"));
        assert!(!xml.contains("device='cdrom'"), "no drive, no drive");
    }

    /// Windows 11: a TPM 2.0 through swtpm, and Secure Boot with
    /// Microsoft's keys, which libvirt picks from the firmware QEMU
    /// describes, with SMM as it needs.
    #[test]
    fn a_tpm_and_secure_boot_with_microsofts_keys() {
        let devices = VmDevices { tpm: true, secure_boot: true, ..linux() };
        let xml = xml(&spec(VmOs::Windows, VmFirmware::Uefi, devices));
        for part in [
            "<os firmware='efi'>\n    <type arch='x86_64' machine='q35'>hvm</type>\n    <firmware>\n      \
             <feature enabled='yes' name='enrolled-keys'/>\n      <feature enabled='yes' name='secure-boot'/>\n    \
             </firmware>\n    <loader secure='yes'/>\n  </os>",
            "<features>\n    <acpi/>\n    <apic/>\n    <smm state='on'/>\n",
            "<tpm model='tpm-crb'>\n      <backend type='emulator' version='2.0'/>\n    </tpm>",
        ] {
            assert!(xml.contains(part), "{part} missing in\n{xml}");
        }
        // Without them: neither, and Secure Boot said to be off.
        let plain = self::xml(&spec(VmOs::Windows, VmFirmware::Uefi, linux()));
        assert!(plain.contains("<feature enabled='no' name='secure-boot'/>"), "{plain}");
        for absent in ["<tpm", "<smm", "enrolled-keys", "secure='yes'"] {
            assert!(!plain.contains(absent), "{absent} in\n{plain}");
        }
        // A TPM with BIOS is fine; Secure Boot is not.
        let bios = self::xml(&spec(VmOs::Other, VmFirmware::Bios, VmDevices { tpm: true, ..linux() }));
        assert!(bios.contains("<tpm model='tpm-crb'>") && !bios.contains("firmware="), "{bios}");
        let refused = VmSpec::new(
            VmId::parse("0a1b2c3d4e5f").unwrap(),
            VmOs::Other,
            VmCpus::new(1).unwrap(),
            VmMemory::new(512).unwrap(),
            VmFirmware::Bios,
            VmDevices { secure_boot: true, ..linux() },
            false,
            VolumeNumber::new(1).unwrap(),
        );
        assert!(refused.unwrap_err().to_string().contains("Secure Boot needs UEFI"));
    }

    /// The host's devices: USB by vendor and product, PCI by address and
    /// managed by libvirt (bound to vfio-pci only while the VM runs); every
    /// VM has the guest agent's channel.
    #[test]
    fn the_hosts_devices_and_the_guest_agents_channel() {
        let devices = VmDevices {
            usb: vec![VmUsbDevice { vendor: 0x046d, product: 0xc31c }],
            pci: vec![zendiloos_agent_proto::PciAddress::parse("0000:0a:1f.3").unwrap()],
            ..linux()
        };
        let xml = xml(&spec(VmOs::Linux, VmFirmware::Uefi, devices));
        for part in [
            "<hostdev mode='subsystem' type='usb' managed='yes'>\n      <source>\n        <vendor id='0x046d'/>\n        \
             <product id='0xc31c'/>\n      </source>\n    </hostdev>",
            "<hostdev mode='subsystem' type='pci' managed='yes'>\n      <source>\n        \
             <address domain='0x0000' bus='0x0a' slot='0x1f' function='0x3'/>\n      </source>\n    </hostdev>",
            "<channel type='unix'>\n      <target type='virtio' name='org.qemu.guest_agent.0'/>\n    </channel>",
        ] {
            assert!(xml.contains(part), "{part} missing in\n{xml}");
        }
        let (usb, pci) = devices::handed_over(&xml);
        assert_eq!(usb, [VmUsbDevice { vendor: 0x046d, product: 0xc31c }]);
        assert_eq!(pci[0].as_str(), "0000:0a:1f.3");
        assert!(!self::xml(&spec(VmOs::Linux, VmFirmware::Uefi, linux())).contains("<hostdev"));
    }

    #[test]
    fn another_firmware_is_another_os_section() {
        let uefi = xml(&spec(VmOs::Linux, VmFirmware::Uefi, linux()));
        let secure = xml(&spec(VmOs::Linux, VmFirmware::Uefi, VmDevices { secure_boot: true, ..linux() }));
        let more = xml(&spec(VmOs::Linux, VmFirmware::Uefi, VmDevices { tpm: true, ..linux() }));
        assert_ne!(os_section(&uefi), os_section(&secure));
        assert_eq!(os_section(&uefi), os_section(&more), "a TPM is no other firmware");
        assert!(os_section(&uefi).starts_with("<os firmware='efi'>") && os_section(&uefi).ends_with("</os>"));
    }

    #[test]
    fn bios_has_no_firmware_element() {
        let xml = xml(&spec(VmOs::Other, VmFirmware::Bios, linux()));
        assert!(xml.contains("<os>\n    <type arch='x86_64' machine='q35'>hvm</type>\n  </os>"), "{xml}");
        assert!(!xml.contains("firmware="));
    }

    #[test]
    fn values_are_escaped_should_one_ever_hold_markup() {
        assert_eq!(escape("a'<b>&\""), "a&apos;&lt;b&gt;&amp;&quot;");
    }

    #[test]
    fn only_zendiloos_domains_leave_the_agent() {
        let text = "Domain: 'win10'\n  cpu.time=1\n\nDomain: 'zendiloos-0a1b2c3d4e5f'\n  cpu.time=2\n  \
                    balloon.rss=3\n\nDomain: 'zendiloos-win10'\n  cpu.time=4\n";
        assert_eq!(own_domains(text), "Domain: 'zendiloos-0a1b2c3d4e5f'\n  cpu.time=2\n  balloon.rss=3\n\n");
        assert_eq!(own_domains(""), "");
    }

    #[test]
    fn a_units_end_says_what_it_stored() {
        let done = Some(UnitLine::Done(serde_json::json!({ "bytes": 7 })));
        assert_eq!(unit_end(done.clone(), true, "").unwrap(), 7);
        assert!(unit_end(done, false, "").is_err(), "a unit that failed stored nothing");
        let refused = Some(UnitLine::Failed { message: "short".into(), refused: true });
        assert!(matches!(unit_end(refused, false, ""), Err(OperationError::Refused(m)) if m == "short"));
        assert!(
            matches!(unit_end(None, false, "x\nKilled\n"), Err(OperationError::Failed(m)) if m.ends_with("Killed"))
        );
    }

    #[test]
    fn the_machine_is_read_from_proc_and_sys() {
        let cpuinfo =
            "processor\t: 0\nflags\t\t: fpu vme sse2 vmx ept\n\nprocessor\t: 1\nflags\t\t: fpu vmx\n";
        assert_eq!(cpu_facts(cpuinfo), (2, Some("vmx".into())));
        assert_eq!(cpu_facts("processor : 0\nflags : fpu svm\n").1.as_deref(), Some("svm"));
        assert_eq!(cpu_facts("processor : 0\nflags : fpu sse2\n").1, None);
        assert_eq!(memory_bytes("MemTotal:        2027168 kB\nMemFree: 1 kB\n"), 2_027_168 * 1024);
        assert_eq!(memory_bytes(""), 0);
    }

    #[test]
    fn the_locations_are_where_their_mount_units_say() {
        let units = tempfile::tempdir().unwrap();
        let host = HostPaths { units: units.path().to_owned(), ..HostPaths::default() };
        assert!(vms_locations(&host).is_empty());
        let cold =
            VmStorage { pool: PoolName::parse("cold").unwrap(), volume: VolumeNumber::new(2).unwrap() };
        fs::write(
            units.path().join("volume2-\\x40vms.mount"),
            "[Mount]\nWhat=cold/zendiloos.vms\nWhere=/volume2/@vms\n",
        )
        .unwrap();
        assert_eq!(vms_locations(&host), std::slice::from_ref(&cold));
        fs::write(units.path().join("volume1-\\x40vms.mount"), "[Mount]\nWhat=tank/zendiloos.vms\n").unwrap();
        assert_eq!(vms_locations(&host), [tank(), cold.clone()], "by volume");
        // A unit naming a pool another names already is a hand's work: neither counts.
        fs::write(units.path().join("volume3-\\x40vms.mount"), "[Mount]\nWhat=cold/zendiloos.vms\n").unwrap();
        // Nor does one naming anything else, or a volume out of bounds.
        fs::write(units.path().join("volume4-\\x40vms.mount"), "[Mount]\nWhat=tank/other\n").unwrap();
        fs::write(units.path().join("volume0-\\x40vms.mount"), "[Mount]\nWhat=zero/zendiloos.vms\n").unwrap();
        assert_eq!(vms_locations(&host), [tank()]);
    }

    #[test]
    fn files_an_administrator_wrote_stay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local/libvirt-qemu");
        write_own(&path, &format!("{MARKER}: one\n")).unwrap();
        write_own(&path, &format!("{MARKER}: two\n")).unwrap();
        assert!(fs::read_to_string(&path).unwrap().ends_with("two\n"));
        fs::write(&path, "/srv/isos/** r,\n").unwrap();
        assert!(write_own(&path, &format!("{MARKER}: three\n")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "/srv/isos/** r,\n");
    }
}
