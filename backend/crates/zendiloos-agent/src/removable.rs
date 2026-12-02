//! Removable drives: USB sticks and disks, memory cards, mounted for the
//! administrators and ejected again.
//!
//! The agent does not trust zendiloosd's view of the drives. Before it
//! mounts one, and before it powers a disk off, it checks from `lsblk`
//! (the kernel's devices, udev's signatures, the mounts it sees):
//!
//! - exactly one file system has the drive's UUID, and it is one the agent
//!   mounts (FAT, exFAT, NTFS, ext4), directly on the disk or on a
//!   partition, with nothing held on top of it;
//! - its disk is a USB or removable one;
//! - nothing on that disk is a ZFS, RAID, LVM, bcache or LUKS member, or a
//!   device such as an array or a mapping (the system may boot from USB);
//! - nothing on that disk is mounted, used as swap, or held, except the
//!   drive itself at its own place.
//!
//! Before it unmounts a drive, and again before it powers its disk off, it
//! looks through every process's mounts (`/proc/<pid>/mountinfo`) for the
//! drive's file system. The host's `umount` reaches only a copy of its
//! mount at the drive's place that follows it and has nothing mounted
//! below it; a unit with a mount namespace of its own (the backup plugin's
//! runs and restores, `MountFlags=private`), or with a folder of the drive
//! bound in (`BindPaths=`, `ReadWritePaths=` of a VM's backup), keeps the
//! drive mounted there although the host's `umount` succeeds, and the file
//! system alive: it is refused as busy until that unit ended, before
//! anything is unmounted. Should a mount come meanwhile, the drive is
//! mounted at its place again before the refusal, as it was.
//!
//! Mounting and unmounting happen in the host's mount namespace, outside
//! the agent's sandbox, which only sees the result: `systemd-mount` asks
//! systemd for a transient mount unit, which is gone at the next boot and
//! is bound to its device, so systemd unmounts it when the drive is pulled
//! out; `umount` and `rmdir` (a place is removed once nothing is mounted
//! at it) run in transient services (`systemd-run`), and so does powering
//! the disk off, which writes to sysfs (this binary as
//! `power-off-drive <disk>`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use zendiloos_agent_proto::{DiskName, MEMBER_SIGNATURES, RemovableFilesystem, RemovableId, Response};
use zendiloos_exec::{Limits, Program};

use crate::accounts::{AccountFiles, USERS_GROUP};
use crate::config::Tools;
use crate::operations::OperationError;
use crate::passwd;
use crate::pools::HostPaths;

/// The `lsblk` columns the checks read.
const COLUMNS: &str = "KNAME,TYPE,TRAN,RM,RO,FSTYPE,UUID,MOUNTPOINTS";
/// Mounting replays a journal, unmounting writes what is cached: a slow
/// stick takes minutes for either.
const SLOW: Limits = Limits { timeout: Duration::from_secs(10 * 60), max_stdout: 64 * 1024 };
const QUICK: Limits = Limits { timeout: Duration::from_secs(30), max_stdout: 4 * 1024 * 1024 };

#[derive(Debug)]
pub(crate) struct Removable {
    lsblk: Program,
    systemd_mount: Program,
    systemd_run: Program,
    umount: PathBuf,
    rmdir: PathBuf,
    paths: HostPaths,
    /// The VMs' devices: a drive on one a VM is given is never mounted.
    vms: crate::vms::VmPaths,
    group: PathBuf,
    /// One change of drives at a time.
    serial: tokio::sync::Mutex<()>,
}

/// `lsblk --json --tree`, as far as the checks need it.
#[derive(Debug, Deserialize)]
struct Listing {
    blockdevices: Vec<Node>,
}

#[derive(Debug, Clone, Deserialize)]
struct Node {
    kname: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    tran: Option<String>,
    #[serde(default, deserialize_with = "flag")]
    rm: bool,
    #[serde(default, deserialize_with = "flag")]
    ro: bool,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default)]
    uuid: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    children: Vec<Node>,
}

impl Node {
    fn descendants(&self) -> Vec<&Node> {
        let mut all = vec![self];
        for child in &self.children {
            all.extend(child.descendants());
        }
        all
    }

    fn mounts(&self) -> impl Iterator<Item = &str> {
        self.mountpoints.iter().flatten().map(String::as_str)
    }
}

/// `true`/`false`, or `1`/`0` as older versions of lsblk print flags.
fn flag<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Bool(bool),
        Number(u8),
        Text(String),
    }
    Ok(match Option::<Flag>::deserialize(deserializer)? {
        Some(Flag::Bool(set)) => set,
        Some(Flag::Number(number)) => number != 0,
        Some(Flag::Text(text)) => text == "1",
        None => false,
    })
}

/// A drive that passed the checks of the module documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Drive {
    /// The disk it is on: what is powered off.
    disk: DiskName,
    /// The device carrying the file system: the disk itself or a partition.
    device: String,
    filesystem: RemovableFilesystem,
    read_only: bool,
}

fn refused(reason: String) -> OperationError {
    OperationError::Refused(reason)
}

/// `sda`, `sda1`, `mmcblk0`, `mmcblk0p1`: what reaches `/dev` on a command
/// line.
fn is_device_name(name: &str) -> bool {
    let digits = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return match rest.split_once('p') {
            Some((disk, partition)) => digits(disk) && digits(partition),
            None => digits(rest),
        };
    }
    let Some(rest) = name.strip_prefix("sd") else { return false };
    let letters = rest.bytes().take_while(u8::is_ascii_lowercase).count();
    let (disk, partition) = rest.split_at(letters);
    (1..=4).contains(&disk.len()) && (partition.is_empty() || digits(partition))
}

/// The checks of the module documentation, against `devices` as lsblk
/// lists them; `place` is the drive's own, where it may be mounted.
fn find(devices: &[Node], id: &RemovableId, place: &str) -> Result<Drive, OperationError> {
    let carrying: Vec<(&Node, &Node)> = devices
        .iter()
        .flat_map(|disk| disk.descendants().into_iter().map(move |node| (disk, node)))
        .filter(|(_, node)| node.uuid.as_deref() == Some(id.as_str()))
        .collect();
    let (disk, device) = match carrying.as_slice() {
        [] => return Err(refused(format!("there is no drive {id}"))),
        [one] => *one,
        many => return Err(refused(format!("{} file systems have the id {id}", many.len()))),
    };
    if disk.kind != "disk" || !(disk.rm || disk.tran.as_deref() == Some("usb")) {
        return Err(refused(format!("{} is no USB or removable disk", disk.kname)));
    }
    let disk_name =
        DiskName::parse(&disk.kname).map_err(|_| refused(format!("{} is no disk name", disk.kname)))?;
    for node in disk.descendants() {
        if let Some(signature) = node.fstype.as_deref().filter(|s| MEMBER_SIGNATURES.contains(s)) {
            return Err(refused(format!("{} is a {signature}: part of a pool, array or volume", node.kname)));
        }
        if node.kind != "disk" && node.kind != "part" {
            return Err(refused(format!("{} holds {} ({})", disk.kname, node.kname, node.kind)));
        }
        let own = std::ptr::eq(node, device);
        if let Some(mount) = node.mounts().find(|&mount| !own || mount != place) {
            return Err(refused(format!("{} is in use at {mount}", node.kname)));
        }
    }
    if !device.children.is_empty() {
        return Err(refused(format!("{} holds other devices", device.kname)));
    }
    let signature = device.fstype.as_deref().unwrap_or("");
    let filesystem = RemovableFilesystem::from_signature(signature)
        .ok_or_else(|| refused(format!("{signature} is no file system for a removable drive")))?;
    if !is_device_name(&device.kname) {
        return Err(refused(format!("{} is no device name", device.kname)));
    }
    Ok(Drive { disk: disk_name, device: device.kname.clone(), filesystem, read_only: device.ro || disk.ro })
}

/// Mount options: no setuid programs, device files or programs from the
/// drive; FAT, exFAT and NTFS have no owners of their own, so everything on
/// them is root's and the group `zendiloos-users`' (`gid`), read and
/// written by them only, executable by nobody. ext4 keeps its owners.
fn options(filesystem: RemovableFilesystem, gid: u32, read_only: bool) -> String {
    let mut options =
        vec!["nosuid".to_owned(), "nodev".to_owned(), "noexec".to_owned(), "noatime".to_owned()];
    options.push(if read_only { "ro" } else { "rw" }.to_owned());
    let owners = [format!("uid=0,gid={gid},fmask=0117,dmask=0007")];
    match filesystem {
        // `flush`: written out early, for drives pulled without ejecting.
        RemovableFilesystem::Fat => {
            options.extend(owners);
            options.extend(["utf8".to_owned(), "shortname=mixed".to_owned(), "flush".to_owned()]);
        }
        RemovableFilesystem::Exfat => options.extend(owners),
        // No names Windows cannot open again.
        RemovableFilesystem::Ntfs => {
            options.extend(owners);
            options.push("windows_names".to_owned());
        }
        RemovableFilesystem::Ext4 => {}
    }
    options.join(",")
}

/// The options of the file system mounted at `place`, as
/// `/proc/self/mountinfo` has them (field 5 the mount point; after the `-`
/// its type, its source and the file system's options); none if nothing
/// is. The file system's options, not the mount's: those are the same in
/// every namespace, while the agent's own sandbox (`ProtectSystem=strict`)
/// shows a drive mounted before it started as a read-only copy.
fn mounted(mountinfo: &str, place: &str) -> Option<String> {
    mountinfo.lines().rev().find_map(|line| {
        let point = line.split_whitespace().nth(4)?;
        let options = line.split_once(" - ")?.1.split_whitespace().nth(2)?;
        (point == place).then(|| options.to_owned())
    })
}

/// Whether file system options (`ro,fmask=…`) say read-only.
fn read_only(options: &str) -> bool {
    options.split(',').any(|option| option == "ro")
}

/// A line of a mountinfo: the mount's id and its parent's (fields 1 and 2),
/// the device number of its file system (3, `major:minor`), the folder of
/// the file system it shows (4, `/` for all of it), its mount point (5),
/// and whether it shares or follows another's (`shared:` or `master:`
/// among the optional fields up to `-`).
struct MountLine<'a> {
    id: &'a str,
    parent: &'a str,
    device: &'a str,
    root: &'a str,
    point: &'a str,
    propagated: bool,
}

fn mount_line(line: &str) -> Option<MountLine<'_>> {
    let mut fields = line.split_whitespace();
    let (id, parent, device) = (fields.next()?, fields.next()?, fields.next()?);
    let (root, point) = (fields.next()?, fields.next()?);
    // Its options, then the optional fields up to `-`.
    let mut optional = fields.skip(1).take_while(|field| *field != "-");
    let propagated = optional.any(|field| field.starts_with("shared:") || field.starts_with("master:"));
    Some(MountLine { id, parent, device, root, point, propagated })
}

/// Where a mount of a drive's file system is looked for.
#[derive(Debug, Clone, Copy)]
enum Reach<'a> {
    /// Where the host's unmounting of the drive at this place does not
    /// reach.
    Beyond(&'a str),
    /// Anywhere.
    Anywhere,
}

/// Whether a namespace's mounts (its mountinfo) have the file system of
/// the device `number` mounted where `reach` says. The host's unmounting
/// reaches a copy of its mount, all of the drive, that shares or follows it
/// (`shared:`, `master:`) and has nothing mounted on or below it: at the
/// drive's own place (a sandboxed service's), or at that place below
/// another folder, in a copy of the host's folders that follows them too
/// (the host's root bound in with `rslave`, as monitoring containers have
/// it: `/host/root/run/zendiloos-removable/…`). It leaves alone a copy with
/// mounts below it (a folder of the drive bound in for a unit,
/// `BindPaths=`, `ReadWritePaths=`), and such a bind mount itself,
/// although both are marked as following the host's, a copy that follows
/// none (`MountFlags=private`), and one anywhere else.
fn holds_drive(mountinfo: &str, number: &str, reach: Reach<'_>) -> bool {
    let mounts: Vec<MountLine<'_>> = mountinfo.lines().filter_map(mount_line).collect();
    let follows = |id: &str| mounts.iter().any(|other| other.id == id && other.propagated);
    mounts.iter().filter(|mount| mount.device == number).any(|mount| match reach {
        Reach::Anywhere => true,
        Reach::Beyond(place) => {
            let at_place = mount.point == place || (mount.point.ends_with(place) && follows(mount.parent));
            let reached = at_place
                && mount.root == "/"
                && mount.propagated
                && !mounts.iter().any(|other| other.parent == mount.id && other.id != mount.id);
            !reached
        }
    })
}

/// The processes below `processes` (`/proc`) whose mount namespace has the
/// file system of the device `number` mounted where `reach` says, each
/// named by its unit (`zendiloos-backup-….service`) or else its command,
/// once. A process gone meanwhile, or one whose mounts cannot be read, is
/// passed over.
fn holders(processes: &Path, number: &str, reach: Reach<'_>) -> Vec<String> {
    let Ok(entries) = fs::read_dir(processes) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter(|entry| {
            fs::read_to_string(entry.path().join("mountinfo"))
                .is_ok_and(|mounts| holds_drive(&mounts, number, reach))
        })
        .map(|entry| process_name(&entry.path()))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Holders as a person reads them: the first few, and how many more.
fn named(holders: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = holders.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if holders.len() > SHOWN {
        text.push_str(&format!(" and {} more", holders.len() - SHOWN));
    }
    text
}

/// A process as a person finds it: its unit, from its cgroup
/// (`0::/system.slice/zendiloos-backup-7-run.service`), or its command.
fn process_name(process: &Path) -> String {
    let unit = fs::read_to_string(process.join("cgroup")).ok().and_then(|cgroup| {
        cgroup.lines().find_map(|line| {
            let path = line.splitn(3, ':').nth(2)?;
            path.rsplit('/')
                .find(|part| part.ends_with(".service") || part.ends_with(".scope"))
                .map(str::to_owned)
        })
    });
    unit.or_else(|| fs::read_to_string(process.join("comm")).ok().map(|comm| comm.trim().to_owned()))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let pid = process.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            format!("process {pid}")
        })
}

/// The places with something mounted at them, below `place`: mount point
/// and source device (after the `-` separator: type, source).
fn mounts_below(mountinfo: &str, place: &str) -> Vec<(String, String)> {
    let prefix = format!("{place}/");
    mountinfo
        .lines()
        .filter_map(|line| {
            let point = line.split_whitespace().nth(4)?;
            let rest = line.split_once(" - ")?.1;
            let source = rest.split_whitespace().nth(1)?;
            point.starts_with(&prefix).then(|| (point.to_owned(), source.to_owned()))
        })
        .collect()
}

impl Removable {
    pub(crate) fn new(
        tools: &Tools,
        paths: HostPaths,
        vms: crate::vms::VmPaths,
        accounts: &AccountFiles,
    ) -> Result<Self, zendiloos_exec::ExecError> {
        Ok(Self {
            lsblk: Program::new(&tools.lsblk)?,
            systemd_mount: Program::new(&tools.systemd_mount)?,
            systemd_run: Program::new(&tools.systemd_run)?,
            umount: tools.umount.clone(),
            rmdir: tools.rmdir.clone(),
            paths,
            vms,
            group: accounts.group.clone(),
            serial: tokio::sync::Mutex::new(()),
        })
    }

    fn place(&self, id: &RemovableId) -> PathBuf {
        self.paths.removable.join(id.as_str())
    }

    async fn devices(&self) -> Result<Vec<Node>, OperationError> {
        let output =
            zendiloos_exec::run(&self.lsblk, ["--json", "--bytes", "--tree", "--output", COLUMNS], QUICK)
                .await?
                .success(&self.lsblk)?;
        let listing: Listing = serde_json::from_slice(&output.stdout)
            .map_err(|e| OperationError::Failed(format!("lsblk printed what it should not: {e}")))?;
        Ok(listing.blockdevices)
    }

    fn mountinfo(&self) -> Result<String, OperationError> {
        let path = &self.paths.mountinfo;
        fs::read_to_string(path).map_err(|e| OperationError::Read(path.clone(), e))
    }

    /// The device number of the drive's file system, `major:minor`.
    fn device_number(&self, drive: &Drive) -> Result<String, OperationError> {
        let path = self.paths.sys_block.join(&drive.device).join("dev");
        let number = fs::read_to_string(&path).map_err(|e| OperationError::Read(path.clone(), e))?;
        Ok(number.trim().to_owned())
    }

    pub(crate) async fn mount(&self, id: &RemovableId) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        let place = self.place(id);
        let place_text = place.to_string_lossy().into_owned();
        let drive = find(&self.devices().await?, id, &place_text)?;
        if let Some(options) = mounted(&self.mountinfo()?, &place_text) {
            return Ok(Response::RemovableMounted { read_only: read_only(&options) });
        }
        // A drive on a USB device or controller a VM is given is the VM's:
        // mounted, it would keep the VM from starting with it.
        let place_in_sysfs = fs::canonicalize(self.paths.sys_block.join(&drive.device)).ok();
        if let Some(vm) = place_in_sysfs.as_deref().and_then(|real| crate::vms::vm_given(&self.vms, real)) {
            return Err(refused(format!(
                "the drive is on a device the virtual machine {} is given; it is not mounted",
                vm.as_str()
            )));
        }
        self.mount_drive(&drive, id, &place_text, drive.read_only).await
    }

    /// Mounts `drive` at `place`: writable unless `read_only` or it cannot
    /// be written, then read-only.
    async fn mount_drive(
        &self,
        drive: &Drive,
        id: &RemovableId,
        place: &str,
        read_only: bool,
    ) -> Result<Response, OperationError> {
        let group =
            fs::read_to_string(&self.group).map_err(|e| OperationError::Read(self.group.clone(), e))?;
        let gid = passwd::group_id(&group, USERS_GROUP)
            .ok_or_else(|| OperationError::Setup(format!("group {USERS_GROUP} is missing")))?;
        if read_only {
            self.systemd_mount(drive, id, place, gid, true).await?;
            return Ok(Response::RemovableMounted { read_only: true });
        }
        // Write-protected, or NTFS that Windows left hibernated: at least
        // it can be read.
        if let Err(error) = self.systemd_mount(drive, id, place, gid, false).await {
            tracing::info!(%error, %id, "the drive cannot be written; mounting it read-only");
            self.systemd_mount(drive, id, place, gid, true).await.map_err(|_| error)?;
            return Ok(Response::RemovableMounted { read_only: true });
        }
        Ok(Response::RemovableMounted { read_only: false })
    }

    async fn systemd_mount(
        &self,
        drive: &Drive,
        id: &RemovableId,
        place: &str,
        gid: u32,
        read_only: bool,
    ) -> Result<(), OperationError> {
        let kind = format!("--type={}", drive.filesystem.kernel_type());
        let options = format!("--options={}", options(drive.filesystem, gid, read_only));
        let description = format!("--description=zendiloOS: removable drive {id}");
        let device = format!("/dev/{}", drive.device);
        let args = [
            "--no-ask-password",
            "--collect",
            "--fsck=no",
            "--automount=no",
            &kind,
            &options,
            &description,
            "--",
            &device,
            place,
        ];
        zendiloos_exec::run(&self.systemd_mount, args, SLOW).await?.success(&self.systemd_mount)?;
        Ok(())
    }

    pub(crate) async fn eject(&self, id: &RemovableId, power_off: bool) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        let place = self.place(id);
        let place_text = place.to_string_lossy().into_owned();
        // Checked as for mounting: nothing else is ever powered off.
        let drive = find(&self.devices().await?, id, &place_text)?;
        // A unit with mounts of its own, or a folder of the drive bound in,
        // keeps the file system in use where the host's unmounting does not
        // reach: the drive stays as it is.
        let number = self.device_number(&drive)?;
        let held = holders(&self.paths.processes, &number, Reach::Beyond(&place_text));
        if !held.is_empty() {
            return Err(OperationError::Busy(format!("the drive is mounted for {}", named(&held))));
        }
        let before = mounted(&self.mountinfo()?, &place_text);
        if before.is_some() {
            self.unmount(&place_text, false).await?;
        }
        // Never a disk whose file system is still mounted, here or for any
        // process: one that came meanwhile keeps it in use.
        if mounted(&self.mountinfo()?, &place_text).is_some() {
            return Err(OperationError::Busy("the drive is still mounted".to_owned()));
        }
        let held = holders(&self.paths.processes, &number, Reach::Anywhere);
        if !held.is_empty() {
            // Mounted at its place again, as it was: the file system lives
            // on all the same, and the drive stays usable here.
            if let Some(options) = &before {
                let read_only = drive.read_only || read_only(options);
                if let Err(error) = self.mount_drive(&drive, id, &place_text, read_only).await {
                    tracing::warn!(%error, %id, "the drive held elsewhere is not mounted at its place again");
                }
            }
            return Err(OperationError::Busy(format!("the drive is still mounted for {}", named(&held))));
        }
        if place.exists() {
            self.remove_place(&place_text).await?;
        }
        if power_off {
            let agent = self.paths.agent.to_string_lossy().into_owned();
            let unit = format!("--description=zendiloOS: power off {}", drive.disk.as_str());
            let args = [
                "--wait",
                "--pipe",
                "--collect",
                "--quiet",
                &unit,
                &agent,
                "power-off-drive",
                drive.disk.as_str(),
            ];
            zendiloos_exec::run(&self.systemd_run, args, QUICK).await?.success(&self.systemd_run)?;
        }
        Ok(Response::Done)
    }

    /// Removes a place with nothing mounted at it: `rmdir`, so only an
    /// empty folder goes.
    async fn remove_place(&self, place: &str) -> Result<(), OperationError> {
        let rmdir = self.rmdir.to_string_lossy().into_owned();
        let args = ["--wait", "--pipe", "--collect", "--quiet", rmdir.as_str(), "--", place];
        zendiloos_exec::run(&self.systemd_run, args, QUICK).await?.success(&self.systemd_run)?;
        Ok(())
    }

    /// `umount` in the host's namespace; `lazy` detaches it at once and
    /// lets go of it once nothing uses it any more.
    async fn unmount(&self, place: &str, lazy: bool) -> Result<(), OperationError> {
        let umount = self.umount.to_string_lossy().into_owned();
        let mut args = vec!["--wait", "--pipe", "--collect", "--quiet", umount.as_str()];
        if lazy {
            args.push("--lazy");
        }
        args.extend(["--", place]);
        let output = zendiloos_exec::run(&self.systemd_run, &args, SLOW).await?;
        if !output.status.success() && output.stderr.contains("busy") {
            let said = output.stderr.trim().to_owned();
            return Err(OperationError::Busy(format!("files on the drive are still open: {said}")));
        }
        output.success(&self.systemd_run)?;
        Ok(())
    }

    /// Lazily unmounts drives whose device is gone and removes every place
    /// with nothing mounted at it; the ids of those let go of.
    pub(crate) async fn clean(&self) -> Result<Response, OperationError> {
        let _serial = crate::waiting::lock(&self.serial).await?;
        let place = self.paths.removable.to_string_lossy().into_owned();
        let mut ids = Vec::new();
        for (point, source) in mounts_below(&self.mountinfo()?, &place) {
            let gone =
                source.strip_prefix("/dev/").is_none_or(|name| !self.paths.sys_block.join(name).exists());
            if gone {
                self.unmount(&point, true).await?;
            }
        }
        let still = mounts_below(&self.mountinfo()?, &place);
        let entries = match fs::read_dir(&self.paths.removable) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Response::RemovableCleaned { ids });
            }
            Err(error) => return Err(OperationError::Read(self.paths.removable.clone(), error)),
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let text = path.to_string_lossy();
            if still.iter().any(|(point, _)| *point == text) {
                continue;
            }
            let Some(id) = entry.file_name().to_str().and_then(|name| RemovableId::parse(name).ok()) else {
                tracing::warn!(path = %path.display(), "not the place of a removable drive; left alone");
                continue;
            };
            match self.remove_place(&text).await {
                Ok(()) => ids.push(id),
                Err(error) => tracing::warn!(%error, %id, "cannot remove the drive's place"),
            }
        }
        ids.sort();
        Ok(Response::RemovableCleaned { ids })
    }
}

/// `power-off-drive <disk>`, in a transient unit outside the agent's
/// sandbox: the SCSI layer lets go of the disk (writing its cache out and
/// stopping it), then its USB device is removed from the bus, which powers
/// the port off where the hub can; the drive can be pulled out then. Only
/// for a disk on USB or a removable one.
pub fn power_off_drive(paths: &HostPaths, disk: &DiskName) -> Result<(), String> {
    let block = paths.sys_block.join(disk.as_str());
    let removable = fs::read_to_string(block.join("removable")).is_ok_and(|text| text.trim() == "1");
    let device = fs::canonicalize(block.join("device"))
        .map_err(|e| format!("{}: no device of the disk: {e}", disk.as_str()))?;
    let usb = device
        .ancestors()
        .find(|dir| dir.join("idVendor").exists() && dir.join("remove").exists())
        .map(Path::to_owned);
    if usb.is_none() && !removable {
        return Err(format!("{} is no USB or removable disk", disk.as_str()));
    }
    let delete = device.join("delete");
    if delete.exists() {
        fs::write(&delete, "1").map_err(|e| format!("{}: {e}", delete.display()))?;
    }
    if let Some(usb) = usb {
        let remove = usb.join("remove");
        fs::write(&remove, "1").map_err(|e| format!("{}: {e}", remove.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn listing(value: serde_json::Value) -> Vec<Node> {
        serde_json::from_value::<Listing>(json!({ "blockdevices": value })).unwrap().blockdevices
    }

    fn stick(partition: serde_json::Value) -> serde_json::Value {
        json!({ "kname": "sdf", "type": "disk", "tran": "usb", "rm": true, "ro": false,
                "fstype": null, "uuid": null, "mountpoints": [null], "children": [partition] })
    }

    fn fat(mount: Option<&str>) -> serde_json::Value {
        json!({ "kname": "sdf1", "type": "part", "tran": null, "rm": true, "ro": false,
                "fstype": "vfat", "uuid": "1A2B-3C4D", "mountpoints": [mount] })
    }

    const PLACE: &str = "/run/zendiloos-removable/1A2B-3C4D";

    fn id() -> RemovableId {
        RemovableId::parse("1A2B-3C4D").unwrap()
    }

    fn reason(result: Result<Drive, OperationError>) -> String {
        match result {
            Err(OperationError::Refused(reason)) => reason,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn a_stick_with_fat_is_found_unmounted_or_at_its_place() {
        for mount in [None, Some(PLACE)] {
            let drive = find(&listing(json!([stick(fat(mount))])), &id(), PLACE).unwrap();
            assert_eq!(drive.disk.as_str(), "sdf");
            assert_eq!(drive.device, "sdf1");
            assert_eq!(drive.filesystem, RemovableFilesystem::Fat);
            assert!(!drive.read_only);
        }
        // A whole disk with a file system and no partitions, flags as 0/1.
        let whole = json!({ "kname": "sdg", "type": "disk", "tran": "usb", "rm": "0", "ro": 1,
                            "fstype": "exfat", "uuid": "1A2B-3C4D", "mountpoints": [null] });
        let drive = find(&listing(json!([whole])), &id(), PLACE).unwrap();
        assert_eq!((drive.device.as_str(), drive.read_only), ("sdg", true));
    }

    #[test]
    fn what_is_not_a_plain_removable_drive_is_refused() {
        let at = |value| reason(find(&listing(value), &id(), PLACE));
        assert!(at(json!([])).contains("no drive"));
        // A SATA disk.
        let mut sata = stick(fat(None));
        sata["tran"] = json!("sata");
        sata["rm"] = json!(false);
        assert!(at(json!([sata])).contains("no USB or removable disk"));
        // Mounted somewhere else, the system on a USB disk.
        assert!(at(json!([stick(fat(Some("/media/stick")))])).contains("in use at /media/stick"));
        let mut system = stick(fat(None));
        system["children"].as_array_mut().unwrap().push(
            json!({ "kname": "sdf2", "type": "part", "fstype": "ext4", "uuid": "r", "mountpoints": ["/"] }),
        );
        assert!(at(json!([system])).contains("in use at /"));
        // Another part of the disk belongs to a pool, an array or a mapping.
        for (kind, fstype) in [("part", "zfs_member"), ("part", "linux_raid_member"), ("part", "crypto_LUKS")]
        {
            let mut member = stick(fat(None));
            member["children"].as_array_mut().unwrap().push(
                json!({ "kname": "sdf2", "type": kind, "fstype": fstype, "uuid": "x", "mountpoints": [null] }),
            );
            assert!(at(json!([member])).contains(fstype), "{fstype}");
        }
        let mut held = fat(None);
        held["children"] = json!([{ "kname": "dm-0", "type": "crypt", "mountpoints": [null] }]);
        assert!(at(json!([stick(held)])).contains("dm-0"));
        // A file system that is not for removable drives.
        let mut btrfs = fat(None);
        btrfs["fstype"] = json!("btrfs");
        assert!(at(json!([stick(btrfs)])).contains("btrfs is no file system"));
        // Two with the same UUID: a cloned stick.
        let mut clone = stick(fat(None));
        clone["kname"] = json!("sdg");
        clone["children"][0]["kname"] = json!("sdg1");
        assert!(at(json!([stick(fat(None)), clone])).contains("2 file systems"));
        // A name that would not stay a name on a command line.
        let mut odd = fat(None);
        odd["kname"] = json!("sdf1 -o");
        assert!(at(json!([stick(odd)])).contains("no device name"));
    }

    #[test]
    fn device_names_are_disks_and_partitions_only() {
        for name in ["sda", "sdab1", "sdf12", "mmcblk0", "mmcblk1p1"] {
            assert!(is_device_name(name), "{name}");
        }
        for name in ["", "sd", "sda1b", "nvme0n1", "mmcblk", "mmcblkp1", "../sda", "sda 1", "sdaaaaa"] {
            assert!(!is_device_name(name), "{name}");
        }
    }

    #[test]
    fn options_keep_programs_and_owners_off_the_drive() {
        let fat = options(RemovableFilesystem::Fat, 990, false);
        assert_eq!(
            fat,
            "nosuid,nodev,noexec,noatime,rw,uid=0,gid=990,fmask=0117,dmask=0007,utf8,shortname=mixed,flush"
        );
        assert!(options(RemovableFilesystem::Ntfs, 990, true).contains(",ro,uid=0,gid=990,"));
        assert!(options(RemovableFilesystem::Ntfs, 990, true).ends_with("windows_names"));
        assert_eq!(options(RemovableFilesystem::Ext4, 990, false), "nosuid,nodev,noexec,noatime,rw");
        assert!(options(RemovableFilesystem::Exfat, 7, false).ends_with("gid=7,fmask=0117,dmask=0007"));
    }

    /// What is mounted where, read-only or not as its file system is: the
    /// agent's sandbox shows a drive mounted before it started as a
    /// read-only copy, which says nothing about the drive.
    #[test]
    fn mountinfo_tells_what_is_mounted_where() {
        let mountinfo = "22 1 0:21 / / rw,relatime - ext4 /dev/vda2 rw\n\
             90 22 8:81 / /run/zendiloos-removable/1A2B-3C4D ro,nosuid,nodev,noexec master:61 - vfat /dev/sdf1 rw,fmask=0117\n\
             91 22 8:97 / /run/zendiloos-removable/9F ro,nosuid - ntfs3 /dev/sdg1 ro,windows_names\n";
        assert_eq!(mounted(mountinfo, PLACE).as_deref(), Some("rw,fmask=0117"));
        assert!(!read_only(&mounted(mountinfo, PLACE).unwrap()), "writable where it was mounted");
        assert_eq!(mounted(mountinfo, "/run/zendiloos-removable/9F").as_deref(), Some("ro,windows_names"));
        assert!(read_only(&mounted(mountinfo, "/run/zendiloos-removable/9F").unwrap()));
        assert_eq!(mounted(mountinfo, "/run/zendiloos-removable/1A2B"), None);
        assert_eq!(
            mounts_below(mountinfo, "/run/zendiloos-removable"),
            [
                (PLACE.to_owned(), "/dev/sdf1".to_owned()),
                ("/run/zendiloos-removable/9F".to_owned(), "/dev/sdg1".to_owned())
            ]
        );
    }

    /// The host's mount is shared, a sandboxed unit's follows it (both go
    /// with the host's `umount`, or make it fail as busy); a unit with
    /// mounts of its own keeps its own, and one with a folder of the drive
    /// bound in keeps that and the copy below it, although both follow the
    /// host's: the host's unmounting reaches neither.
    #[test]
    fn mounts_the_hosts_unmounting_does_not_reach_are_told_from_those_it_does() {
        let beyond = Reach::Beyond(PLACE);
        let root = "380 1 0:21 / / ro shared:70 master:1 - ext4 /dev/vda2 rw\n";
        let host =
            "90 22 8:81 / /run/zendiloos-removable/1A2B-3C4D rw,nosuid shared:61 - vfat /dev/sdf1 rw\n";
        let following =
            "411 380 8:81 / /run/zendiloos-removable/1A2B-3C4D rw,nosuid master:61 - vfat /dev/sdf1 rw\n";
        let both =
            "411 380 8:81 / /run/zendiloos-removable/1A2B-3C4D rw shared:70 master:61 - vfat /dev/sdf1 rw\n";
        for mounts in [host, following, both] {
            let mountinfo = format!("{root}{mounts}");
            assert!(holds_drive(&mountinfo, "8:81", Reach::Anywhere), "{mounts}");
            assert!(!holds_drive(&mountinfo, "8:81", beyond), "{mounts}");
        }
        // Private: `MountFlags=private`.
        let own = "520 500 8:81 /nas /run/zendiloos-removable/1A2B-3C4D/nas rw,nosuid - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(own, "8:81", beyond));
        assert!(!holds_drive(own, "8:97", Reach::Anywhere), "another device");
        assert!(!holds_drive("garbage", "8:81", Reach::Anywhere));
        // `ReadWritePaths=` on a folder of the drive: bound onto itself,
        // below a copy that follows the host's.
        let bound = "412 411 8:81 /nas /run/zendiloos-removable/1A2B-3C4D/nas rw shared:71 master:61 - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{following}{bound}"), "8:81", beyond));
        // A copy below which something else is mounted.
        let tmpfs = "413 411 0:99 / /run/zendiloos-removable/1A2B-3C4D/tmp rw - tmpfs tmpfs rw\n";
        assert!(holds_drive(&format!("{root}{following}{tmpfs}"), "8:81", beyond));
        // `BindPaths=` of a folder of the drive elsewhere.
        let elsewhere = "414 380 8:81 /nas /srv/nas rw shared:72 master:61 - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{following}{elsewhere}"), "8:81", beyond));
        // At another place, as in a namespace with a root of its own.
        let moved = "415 380 8:81 / /media/stick rw master:61 - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{moved}"), "8:81", beyond));
    }

    /// A container with the host's root bound in with `rslave` (netdata,
    /// node-exporter: `/:/host/root:ro,rslave`) sees the drive at its place
    /// below `/host/root`, its copy following the host's mount below a copy
    /// of `/run` that follows the host's too: the host's `umount` reaches
    /// it, and it holds nothing. A folder of the drive bound so, a copy
    /// with something mounted below it, or one whose folder above follows
    /// nothing, still holds the drive.
    #[test]
    fn the_hosts_root_bound_into_a_container_does_not_hold_a_drive() {
        let beyond = Reach::Beyond(PLACE);
        let root = "600 550 0:60 / / rw,relatime - overlay overlay rw\n";
        let host_root = "610 600 0:21 / /host/root ro,relatime master:1 - ext4 /dev/vda2 rw\n";
        let run = "611 610 0:25 / /host/root/run ro,nosuid master:5 - tmpfs tmpfs rw\n";
        let drive = "612 611 8:81 / /host/root/run/zendiloos-removable/1A2B-3C4D ro,nosuid master:61 - vfat /dev/sdf1 rw\n";
        let reached = format!("{root}{host_root}{run}{drive}");
        assert!(holds_drive(&reached, "8:81", Reach::Anywhere), "it is there until the host's umount");
        assert!(!holds_drive(&reached, "8:81", beyond), "the host's umount reaches it");

        let private_run = "611 610 0:25 / /host/root/run ro,nosuid - tmpfs tmpfs rw\n";
        assert!(holds_drive(&format!("{root}{host_root}{private_run}{drive}"), "8:81", beyond));
        let own =
            "612 611 8:81 / /host/root/run/zendiloos-removable/1A2B-3C4D ro,nosuid - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{host_root}{run}{own}"), "8:81", beyond));
        let below = "613 612 0:99 / /host/root/run/zendiloos-removable/1A2B-3C4D/tmp rw - tmpfs tmpfs rw\n";
        assert!(holds_drive(&format!("{reached}{below}"), "8:81", beyond));
        let folder =
            "614 611 8:81 /nas /data/run/zendiloos-removable/1A2B-3C4D ro master:61 - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{host_root}{run}{folder}"), "8:81", beyond));
        let other_place =
            "615 611 8:81 / /host/root/run/zendiloos-removable/9F ro master:61 - vfat /dev/sdf1 rw\n";
        assert!(holds_drive(&format!("{root}{host_root}{run}{other_place}"), "8:81", beyond));
    }

    #[test]
    fn holders_are_named_a_few_at_a_time() {
        let holders: Vec<String> = (1..=7).map(|n| format!("unit{n}.service")).collect();
        assert_eq!(named(&holders[..2]), "unit1.service, unit2.service");
        assert_eq!(
            named(&holders),
            "unit1.service, unit2.service, unit3.service, unit4.service, unit5.service and 2 more"
        );
    }

    #[test]
    fn processes_holding_a_drive_are_named_by_their_unit_or_command() {
        let dir = tempfile::tempdir().unwrap();
        let process = |pid: &str, mountinfo: &str, cgroup: Option<&str>, comm: &str| {
            let folder = dir.path().join(pid);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("mountinfo"), mountinfo).unwrap();
            if let Some(cgroup) = cgroup {
                fs::write(folder.join("cgroup"), cgroup).unwrap();
            }
            fs::write(folder.join("comm"), comm).unwrap();
        };
        let root = "22 1 0:21 / / rw,relatime shared:1 - ext4 /dev/vda2 rw\n";
        let shared = "90 22 8:81 / /run/zendiloos-removable/1A2B-3C4D rw shared:61 - vfat /dev/sdf1 rw\n";
        let own = "520 500 8:81 /nas /run/zendiloos-removable/1A2B-3C4D/nas rw - vfat /dev/sdf1 rw\n";
        process("1", &format!("{root}{shared}"), Some("0::/init.scope\n"), "systemd\n");
        let unit = "0::/system.slice/zendiloos-backup-7-run.service\n";
        process("4242", &format!("{root}{own}"), Some(unit), "rsync\n");
        process("4243", &format!("{root}{own}"), Some(unit), "zendiloos-agent\n");
        process("4300", &format!("{root}{own}"), None, "rclone\n");
        process("self", &format!("{root}{own}"), None, "not a process\n");
        fs::write(dir.path().join("swaps"), "").unwrap();

        let beyond = Reach::Beyond("/run/zendiloos-removable/1A2B-3C4D");
        assert_eq!(holders(dir.path(), "8:81", beyond), ["rclone", "zendiloos-backup-7-run.service"]);
        assert_eq!(
            holders(dir.path(), "8:81", Reach::Anywhere),
            ["init.scope", "rclone", "zendiloos-backup-7-run.service"]
        );
        assert!(holders(dir.path(), "8:97", Reach::Anywhere).is_empty());
        assert!(holders(&dir.path().join("missing"), "8:81", Reach::Anywhere).is_empty());
    }

    /// A sysfs tree: the disk's device below a USB device.
    fn sysfs(root: &Path, usb: bool, removable: bool) -> HostPaths {
        let devices = root.join("devices/usb2/2-1");
        let scsi = devices.join("2-1:1.0/host6/target6:0:0/6:0:0:0");
        fs::create_dir_all(&scsi).unwrap();
        fs::write(scsi.join("delete"), "").unwrap();
        if usb {
            fs::write(devices.join("idVendor"), "0781\n").unwrap();
            fs::write(devices.join("remove"), "").unwrap();
        }
        let block = root.join("class-block/sdf");
        fs::create_dir_all(&block).unwrap();
        fs::write(block.join("removable"), if removable { "1\n" } else { "0\n" }).unwrap();
        std::os::unix::fs::symlink(&scsi, block.join("device")).unwrap();
        HostPaths { sys_block: root.join("class-block"), ..HostPaths::default() }
    }

    #[test]
    fn powering_off_lets_go_of_the_disk_then_of_its_usb_device() {
        let root = tempfile::tempdir().unwrap();
        let paths = sysfs(root.path(), true, false);
        power_off_drive(&paths, &DiskName::parse("sdf").unwrap()).unwrap();
        let scsi = root.path().join("devices/usb2/2-1/2-1:1.0/host6/target6:0:0/6:0:0:0");
        assert_eq!(fs::read_to_string(scsi.join("delete")).unwrap(), "1");
        assert_eq!(fs::read_to_string(root.path().join("devices/usb2/2-1/remove")).unwrap(), "1");
    }

    #[test]
    fn only_usb_or_removable_disks_are_powered_off() {
        let root = tempfile::tempdir().unwrap();
        let paths = sysfs(root.path(), false, false);
        let error = power_off_drive(&paths, &DiskName::parse("sdf").unwrap()).unwrap_err();
        assert!(error.contains("no USB or removable disk"), "{error}");
        let scsi = root.path().join("devices/usb2/2-1/2-1:1.0/host6/target6:0:0/6:0:0:0");
        assert_eq!(fs::read_to_string(scsi.join("delete")).unwrap(), "", "untouched");
        // A card reader's disk: removable, no USB device above it.
        let reader = tempfile::tempdir().unwrap();
        let paths = sysfs(reader.path(), false, true);
        power_off_drive(&paths, &DiskName::parse("sdf").unwrap()).unwrap();
        let missing = power_off_drive(&paths, &DiskName::parse("sdz").unwrap()).unwrap_err();
        assert!(missing.contains("no device"), "{missing}");
    }
}
