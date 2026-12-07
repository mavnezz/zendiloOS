//! `sandbox-undo <job>`: a sandbox's folder copied back from one of its
//! checkpoints, in a unit of its own (docs/architecture.md, 4.17), as a
//! volume's restore is: the share its one writable place, the capabilities
//! to give each entry the owner, group, mode and times the checkpoint has
//! (`CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID`),
//! nothing else of the machine reachable. Never `zfs rollback`: the
//! share's other folders and its later snapshots stay as they are.
//!
//! The checkpoint is the share's snapshot, which the unit mounts read-only
//! in its own mount namespace (`CAP_SYS_ADMIN`, given up on the thread that
//! copies once it is mounted), not through `<share>/.zfs/snapshot`: ZFS
//! mounts a snapshot entered there in the host's namespace, which a unit's
//! namespace sees only where the share's mount propagates into it (not on a
//! NAS whose mounts are private, where the kernel tried 40 times and left
//! as many mounts behind). Nothing of the mount outlives the unit.
//! Both trees are walked name by name from directory descriptors, without
//! following a link and without leaving their file system. Per folder a
//! plan ([`plan`]) says what goes: what the checkpoint lacks is removed, an
//! entry that is still the very one of the checkpoint stays (the same inode
//! with the same change time and size, which no program can set back, so
//! an agent that wrote a file and put its times back is not believed), and
//! everything else is written anew beside and renamed into place. Folders
//! get their owner, mode and times back once filled.

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, Dir, FileType, Gid, Mode, OFlags, RenameFlags, Stat, Timespec, Timestamps, Uid, chownat, fchmod,
    fchown, fstat, futimens, mkdirat, openat, readlinkat, renameat_with, statat, symlinkat, unlinkat,
    utimensat,
};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use zendiloos_agent_proto::{AppFolder, SnapshotLabel};

use crate::volume_archive::decode;

/// Deepest nesting copied back or removed.
const MAX_DEPTH: u32 = 256;
/// What a copy back writes beside before renaming into place.
const TEMPORARY: &str = ".zendiloos-undo-";
/// What the unit may do besides what any root process may on its own
/// files: mount the checkpoint in its own namespace (given up once it is),
/// read every entry of the checkpoint and the folder, write them, and give
/// them back their owners, groups, modes (with a folder's set-group-ID bit)
/// and times.
pub(crate) const UNDO_CAPABILITIES: &str =
    "CAP_SYS_ADMIN CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID";
/// Where the unit mounts the checkpoint: in its private `/tmp`.
const CHECKPOINT_MOUNT: &str = "/tmp/zendiloos-checkpoint";

/// What `sandbox-undo` copies back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoJob {
    /// Where the share is mounted: `/volume<N>/<share>`.
    pub share: PathBuf,
    pub label: SnapshotLabel,
    pub folder: AppFolder,
    /// The share and its snapshot are file systems of their own (only
    /// tests, whose shares are plain folders and read the snapshot at
    /// `.zfs/snapshot/<label>`, say otherwise).
    pub mounted: bool,
    /// The snapshot the unit mounts: `<pool>/<share>@<label>`, which the
    /// agent found there.
    pub snapshot: String,
}

/// What a copy back did: entries written anew (files, links and folders
/// made), removed (what the checkpoint lacks, each with all inside it) and
/// left as they were.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Undone {
    pub written: u64,
    pub removed: u64,
    pub kept: u64,
}

/// `systemd-run` for `sandbox-undo` of sandbox `id`: waited for, in the
/// sandbox every unit of the agent's has, the share at `share` its one
/// writable place, with [`UNDO_CAPABILITIES`].
pub(crate) fn undo_unit_args(id: &str, agent: &Path, share: &Path, hex: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--wait".to_owned(),
        "--pipe".to_owned(),
        "--collect".to_owned(),
        "--quiet".to_owned(),
        format!("--unit=zendiloos-sandbox-{id}-undo"),
        format!("--description=zendiloOS: the folder of sandbox {id} copied back from a checkpoint"),
    ]
    .to_vec();
    args.extend(crate::volumes::SANDBOX.iter().map(|property| (*property).to_owned()));
    args.extend([
        format!("--property=ReadWritePaths={}", share.display()),
        format!("--property=CapabilityBoundingSet={UNDO_CAPABILITIES}"),
        // The checkpoint's mount, in the unit's own namespace.
        "--property=SystemCallFilter=@mount".to_owned(),
        agent.display().to_string(),
        "sandbox-undo".to_owned(),
        hex.to_owned(),
    ]);
    args
}

/// `sandbox-undo <job>`: what it did goes to standard output as one line
/// of JSON.
pub fn sandbox_undo(hex: &str) -> Result<(), String> {
    let job: UndoJob = decode(hex)?;
    let undone = undo(&job, rustix::process::geteuid().is_root())?;
    let line = serde_json::to_string(&undone).map_err(|e| e.to_string())?;
    println!("{line}");
    Ok(())
}

/// The kind of an entry, as a copy back treats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Folder,
    File,
    Link,
    /// A pipe, socket or device: never made.
    Other,
}

/// What a plan looks at of an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Facts {
    pub name: Vec<u8>,
    pub kind: Kind,
    pub inode: u64,
    pub size: u64,
    /// When its inode last changed, in nanoseconds: set by the kernel at
    /// every change of its data or attributes, by no program.
    pub changed: i128,
}

/// What a copy back does with one name of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// In the folder alone, or of another kind than the checkpoint's
    /// entry: removed (with all inside it), before anything is written.
    Remove(Vec<u8>),
    /// Still the very entry of the checkpoint: left as it is.
    Keep(Vec<u8>),
    /// A file or link written anew from the checkpoint.
    Write(Vec<u8>),
    /// A folder gone into, made first where `make`.
    Enter { name: Vec<u8>, make: bool },
}

/// What happens to each name of a folder, given its entries in the
/// checkpoint and now: removals first, then the rest by name. Pipes,
/// sockets and devices are not made; one now that the checkpoint has too
/// stays.
pub(crate) fn plan(checkpoint: &[Facts], now: &[Facts]) -> Vec<Step> {
    let find = |name: &[u8]| checkpoint.iter().find(|facts| facts.name == name);
    let mut steps: Vec<Step> = Vec::new();
    for entry in now {
        match find(&entry.name) {
            Some(then) if then.kind == entry.kind => {}
            _ => steps.push(Step::Remove(entry.name.clone())),
        }
    }
    let mut wanted: Vec<&Facts> = checkpoint.iter().collect();
    wanted.sort_by(|a, b| a.name.cmp(&b.name));
    for then in wanted {
        let current =
            now.iter().find(|facts| facts.name == then.name).filter(|facts| facts.kind == then.kind);
        let name = then.name.clone();
        let step = match (then.kind, current) {
            (Kind::Folder, Some(_)) => Step::Enter { name, make: false },
            (Kind::Folder, None) => Step::Enter { name, make: true },
            (Kind::Other, Some(_)) => Step::Keep(name),
            (Kind::Other, None) => continue,
            (_, Some(current))
                if current.inode == then.inode
                    && current.changed == then.changed
                    && current.size == then.size =>
            {
                Step::Keep(name)
            }
            _ => Step::Write(name),
        };
        steps.push(step);
    }
    steps
}

fn kind_of(stat: &Stat) -> Kind {
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => Kind::Folder,
        FileType::RegularFile => Kind::File,
        FileType::Symlink => Kind::Link,
        _ => Kind::Other,
    }
}

fn facts_of(name: &CStr, stat: &Stat) -> Facts {
    Facts {
        name: name.to_bytes().to_vec(),
        kind: kind_of(stat),
        inode: stat.st_ino,
        size: u64::try_from(stat.st_size).unwrap_or(0),
        changed: i128::from(stat.st_ctime) * 1_000_000_000 + i128::from(stat.st_ctime_nsec),
    }
}

fn timestamps(stat: &Stat) -> Timestamps {
    Timestamps {
        last_access: Timespec { tv_sec: stat.st_atime, tv_nsec: stat.st_atime_nsec as _ },
        last_modification: Timespec { tv_sec: stat.st_mtime, tv_nsec: stat.st_mtime_nsec as _ },
    }
}

/// Where in the folder: for error messages.
fn shown(path: &[u8]) -> String {
    if path.is_empty() { ".".to_owned() } else { String::from_utf8_lossy(path).into_owned() }
}

fn joined(path: &[u8], name: &[u8]) -> Vec<u8> {
    if path.is_empty() { name.to_vec() } else { [path, b"/", name].concat() }
}

const FOLDER_FLAGS: OFlags =
    OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

/// Opens folder `name` of `directory` without following a link.
fn open_folder(directory: BorrowedFd<'_>, name: &CStr) -> Result<OwnedFd, Errno> {
    openat(directory, name, FOLDER_FLAGS, Mode::empty())
}

/// A copy back under way.
struct Copy {
    /// The file systems of the checkpoint and of the folder: nothing on
    /// another is entered.
    then_device: u64,
    now_device: u64,
    /// Owners are given back (as root); tests, which are no root, leave
    /// them.
    as_root: bool,
    undone: Undone,
    /// Names of what is written beside, counted up.
    written_beside: u64,
}

impl Copy {
    /// Every entry of `directory` with what [`lstat`] says, on the file
    /// system `device`; those on another are left out.
    fn entries(directory: &OwnedFd) -> Result<Vec<(CString, Stat)>, Errno> {
        let mut found = Vec::new();
        for entry in Dir::read_from(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let stat = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
            found.push((name.to_owned(), stat));
        }
        Ok(found)
    }

    /// A free name to write beside.
    fn beside(&mut self) -> CString {
        self.written_beside += 1;
        CString::new(format!("{TEMPORARY}{}-{}", std::process::id(), self.written_beside))
            .unwrap_or_else(|_| c".zendiloos-undo".to_owned())
    }

    /// Gives `made` the owner, group, mode and times `then` has.
    fn settle(&self, made: BorrowedFd<'_>, then: &Stat, file: bool) -> Result<(), Errno> {
        if self.as_root {
            fchown(made, Some(Uid::from_raw(then.st_uid)), Some(Gid::from_raw(then.st_gid)))?;
        }
        // A file's set-ID bits are not given back: shares are mounted
        // nosuid anyway, and a copy is no place to make such a file.
        let mode = if file { then.st_mode & 0o1777 } else { then.st_mode & 0o7777 };
        fchmod(made, Mode::from_raw_mode(mode))?;
        futimens(made, &timestamps(then))
    }

    /// Copies the folder `then` into the folder `now`, `path` deep in the
    /// sandbox's folder.
    fn folder(&mut self, then: &OwnedFd, now: &OwnedFd, path: &[u8], depth: u32) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(format!("{}: folders are nested too deeply", shown(path)));
        }
        let failed = |name: &[u8], error: Errno| format!("{}: {error}", shown(&joined(path, name)));
        let in_checkpoint: Vec<(CString, Stat)> = Self::entries(then)
            .map_err(|e| failed(b"", e))?
            .into_iter()
            .filter(|(_, stat)| stat.st_dev == self.then_device)
            .collect();
        let in_folder = Self::entries(now).map_err(|e| failed(b"", e))?;
        if let Some((name, _)) = in_folder.iter().find(|(_, stat)| stat.st_dev != self.now_device) {
            return Err(format!(
                "{}: another file system is mounted there",
                shown(&joined(path, name.to_bytes()))
            ));
        }
        let then_facts: Vec<Facts> = in_checkpoint.iter().map(|(name, stat)| facts_of(name, stat)).collect();
        let now_facts: Vec<Facts> = in_folder.iter().map(|(name, stat)| facts_of(name, stat)).collect();
        let stat_of = |name: &[u8]| {
            in_checkpoint
                .iter()
                .find(|(entry, _)| entry.to_bytes() == name)
                .map(|(entry, stat)| (entry, stat))
        };
        for step in plan(&then_facts, &now_facts) {
            match step {
                Step::Remove(name) => {
                    let c = CString::new(name.clone()).map_err(|_| shown(&name))?;
                    remove_tree(now.as_fd(), &c, self.now_device, depth).map_err(|e| failed(&name, e))?;
                    self.undone.removed += 1;
                }
                Step::Keep(_) => self.undone.kept += 1,
                Step::Write(name) => {
                    let Some((entry, stat)) = stat_of(&name) else { continue };
                    self.write(then, now, entry, stat).map_err(|e| failed(&name, e))?;
                    self.undone.written += 1;
                }
                Step::Enter { name, make } => {
                    let Some((entry, stat)) = stat_of(&name) else { continue };
                    if make {
                        mkdirat(now, entry.as_c_str(), Mode::from_raw_mode(0o700))
                            .map_err(|e| failed(&name, e))?;
                        self.undone.written += 1;
                    }
                    let inner_then = open_folder(then.as_fd(), entry).map_err(|e| failed(&name, e))?;
                    let inner_now = open_folder(now.as_fd(), entry).map_err(|e| failed(&name, e))?;
                    if fstat(&inner_now).map_err(|e| failed(&name, e))?.st_dev != self.now_device {
                        return Err(format!(
                            "{}: another file system is mounted there",
                            shown(&joined(path, &name))
                        ));
                    }
                    self.folder(&inner_then, &inner_now, &joined(path, &name), depth + 1)?;
                    self.settle(inner_now.as_fd(), stat, false).map_err(|e| failed(&name, e))?;
                }
            }
        }
        Ok(())
    }

    /// Writes the file or link `name` of the checkpoint's folder `then`
    /// beside in `now`, with its owner, group, mode and times, and renames
    /// it into place.
    fn write(&mut self, then: &OwnedFd, now: &OwnedFd, name: &CStr, stat: &Stat) -> Result<(), Errno> {
        let beside = self.beside();
        match kind_of(stat) {
            Kind::File => {
                let source = File::from(openat(
                    then,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )?);
                if kind_of(&fstat(&source)?) != Kind::File {
                    return Err(Errno::INVAL);
                }
                let target = File::from(openat(
                    now,
                    beside.as_c_str(),
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                )?);
                let written = (|| {
                    let (mut reading, mut writing) = (&source, &target);
                    // copy_file_range: on ZFS, blocks are cloned where it can.
                    std::io::copy(&mut reading, &mut writing).map_err(|e| {
                        Errno::from_raw_os_error(e.raw_os_error().unwrap_or(Errno::IO.raw_os_error()))
                    })?;
                    self.settle(target.as_fd(), stat, true)
                })();
                if let Err(error) = written {
                    let _ = unlinkat(now, beside.as_c_str(), AtFlags::empty());
                    return Err(error);
                }
            }
            Kind::Link => {
                let link = readlinkat(then, name, Vec::new())?;
                symlinkat(link.as_c_str(), now, beside.as_c_str())?;
                let settled = (|| {
                    if self.as_root {
                        chownat(
                            now,
                            beside.as_c_str(),
                            Some(Uid::from_raw(stat.st_uid)),
                            Some(Gid::from_raw(stat.st_gid)),
                            AtFlags::SYMLINK_NOFOLLOW,
                        )?;
                    }
                    utimensat(now, beside.as_c_str(), &timestamps(stat), AtFlags::SYMLINK_NOFOLLOW)
                })();
                if let Err(error) = settled {
                    let _ = unlinkat(now, beside.as_c_str(), AtFlags::empty());
                    return Err(error);
                }
            }
            Kind::Folder | Kind::Other => return Err(Errno::INVAL),
        }
        // Over what has the name now (a file or link: a folder there was
        // removed first).
        renameat_with(now, beside.as_c_str(), now, name, RenameFlags::empty()).inspect_err(|_| {
            let _ = unlinkat(now, beside.as_c_str(), AtFlags::empty());
        })
    }
}

/// Removes `name` from `directory` with everything in it, name by name
/// from descriptors, never following a link nor leaving the file system
/// `device`.
fn remove_tree(directory: BorrowedFd<'_>, name: &CStr, device: u64, depth: u32) -> Result<(), Errno> {
    let stat = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(()),
        other => other?,
    };
    if kind_of(&stat) != Kind::Folder {
        return unlinkat(directory, name, AtFlags::empty());
    }
    if stat.st_dev != device {
        return Err(Errno::XDEV);
    }
    if depth >= MAX_DEPTH {
        return Err(Errno::LOOP);
    }
    let inner = open_folder(directory, name)?;
    if fstat(&inner)?.st_dev != device {
        return Err(Errno::XDEV);
    }
    // In batches, from the start each time: removing while reading can skip
    // entries.
    loop {
        let mut batch = Vec::new();
        for entry in Dir::read_from(&inner)? {
            let entry = entry?;
            if entry.file_name() != c"." && entry.file_name() != c".." {
                batch.push(entry.file_name().to_owned());
            }
            if batch.len() >= 256 {
                break;
            }
        }
        if batch.is_empty() {
            break;
        }
        for child in batch {
            remove_tree(inner.as_fd(), &child, device, depth + 1)?;
        }
    }
    unlinkat(directory, name, AtFlags::REMOVEDIR)
}

/// Opens the folder `folder` below `root` name by name, without following
/// a link or leaving `root`'s file system; with `make`, the last name is
/// made where it is missing (the folders on the way must be there).
fn walk(root: &OwnedFd, folder: &AppFolder, make: bool) -> Result<OwnedFd, String> {
    let device = fstat(root).map_err(|e| e.to_string())?.st_dev;
    let names: Vec<&str> = folder.names().collect();
    let mut current = open_folder(root.as_fd(), c".").map_err(|e| e.to_string())?;
    for (index, name) in names.iter().enumerate() {
        let c = CString::new(*name).map_err(|_| format!("{name:?} is no name"))?;
        let next = match open_folder(current.as_fd(), &c) {
            Err(Errno::NOENT) if make && index + 1 == names.len() => {
                mkdirat(&current, c.as_c_str(), Mode::from_raw_mode(0o700))
                    .map_err(|e| format!("{}: {e}", folder.as_str()))?;
                open_folder(current.as_fd(), &c)
            }
            other => other,
        }
        .map_err(|e| format!("{}: {name} is missing, a link or no folder ({e})", folder.as_str()))?;
        if fstat(&next).map_err(|e| e.to_string())?.st_dev != device {
            return Err(format!("{}: another file system is mounted on the way", folder.as_str()));
        }
        current = next;
    }
    Ok(current)
}

/// The checkpoint mounted read-only (and without set-ID programs, devices
/// or programs to run) in the unit's own namespace, opened; then this
/// thread, which copies, gives up mounting.
fn mount_checkpoint(job: &UndoJob) -> Result<OwnedFd, String> {
    let share = job.share.file_name().map(OsStr::as_bytes).map(String::from_utf8_lossy).unwrap_or_default();
    let wanted = format!("/{share}@{}", job.label.as_str());
    if !job.snapshot.ends_with(&wanted) || job.snapshot.contains(['\n', ',', ' ']) {
        return Err(format!("{} is not the share's snapshot {wanted}", job.snapshot));
    }
    match std::fs::create_dir(CHECKPOINT_MOUNT) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{CHECKPOINT_MOUNT}: {error}")),
    }
    use rustix::mount::{MountFlags, mount};
    let flags = MountFlags::RDONLY | MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC;
    mount(job.snapshot.as_str(), CHECKPOINT_MOUNT, "zfs", flags, None)
        .map_err(|e| format!("the checkpoint {} could not be mounted: {e}", job.snapshot))?;
    let checkpoint = rustix::fs::open(CHECKPOINT_MOUNT, FOLDER_FLAGS, Mode::empty())
        .map_err(|e| format!("the checkpoint {}: {e}", job.snapshot))?;
    let mut sets = rustix::thread::capabilities(None).map_err(|e| e.to_string())?;
    for set in [&mut sets.effective, &mut sets.permitted, &mut sets.inheritable] {
        set.remove(rustix::thread::CapabilitySet::SYS_ADMIN);
    }
    rustix::thread::set_capabilities(None, sets).map_err(|e| e.to_string())?;
    Ok(checkpoint)
}

/// The checkpoint as a folder `.zfs/snapshot/<label>` of the share: in
/// tests, whose shares are plain folders.
fn plain_checkpoint(job: &UndoJob, share: &OwnedFd) -> Result<OwnedFd, String> {
    let zfs = openat(share, ".zfs", OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW, Mode::empty())
        .map_err(|e| format!("{}/.zfs: {e}", job.share.display()))?;
    let snapshots =
        openat(&zfs, "snapshot", OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW, Mode::empty())
            .map_err(|e| format!("{}/.zfs/snapshot: {e}", job.share.display()))?;
    let label = CString::new(job.label.as_str()).map_err(|e| e.to_string())?;
    open_folder(snapshots.as_fd(), &label).map_err(|e| format!("the checkpoint {}: {e}", job.label.as_str()))
}

/// Copies the job's folder back from its checkpoint; `as_root` gives
/// entries their owners back.
pub(crate) fn undo(job: &UndoJob, as_root: bool) -> Result<Undone, String> {
    if job.folder.is_whole() {
        return Err("a sandbox's folder is never a share's root".into());
    }
    let share = if job.mounted {
        crate::app_shares::open_mounted(&job.share).map_err(|e| e.to_string())?
    } else {
        rustix::fs::open(&job.share, OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW, Mode::empty())
            .map_err(|e| format!("{}: {e}", job.share.display()))?
    };
    let share = open_folder(share.as_fd(), c".").map_err(|e| format!("{}: {e}", job.share.display()))?;
    let checkpoint = if job.mounted { mount_checkpoint(job)? } else { plain_checkpoint(job, &share)? };
    let share_device = fstat(&share).map_err(|e| e.to_string())?.st_dev;
    if job.mounted && fstat(&checkpoint).map_err(|e| e.to_string())?.st_dev == share_device {
        return Err(format!("the checkpoint {} is not mounted", job.label.as_str()));
    }
    let then = walk(&checkpoint, &job.folder, false)
        .map_err(|e| format!("the checkpoint has no such folder: {e}"))?;
    let now = walk(&share, &job.folder, true)?;
    let then_stat = fstat(&then).map_err(|e| e.to_string())?;
    let mut copy = Copy {
        then_device: then_stat.st_dev,
        now_device: share_device,
        as_root,
        undone: Undone::default(),
        written_beside: 0,
    };
    copy.folder(&then, &now, b"", 0)?;
    copy.settle(now.as_fd(), &then_stat, false).map_err(|e| format!(".: {e}"))?;
    Ok(copy.undone)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;

    fn facts(name: &str, kind: Kind, inode: u64, changed: i128) -> Facts {
        Facts { name: name.as_bytes().to_vec(), kind, inode, size: 10, changed }
    }

    #[test]
    fn the_plan_removes_first_and_believes_only_an_unchanged_inode() {
        let then = [
            facts("same", Kind::File, 1, 100),
            facts("touched", Kind::File, 2, 100),
            facts("gone", Kind::File, 3, 100),
            facts("dir", Kind::Folder, 4, 100),
            facts("was-file", Kind::File, 5, 100),
            facts("link", Kind::Link, 6, 100),
            facts("fifo", Kind::Other, 7, 100),
            facts("lost-fifo", Kind::Other, 8, 100),
            facts("lost-dir", Kind::Folder, 9, 100),
        ];
        let now = [
            facts("same", Kind::File, 1, 100),
            // Its data changed and its times set back: its change time says so.
            facts("touched", Kind::File, 2, 200),
            facts("was-file", Kind::Folder, 10, 100),
            facts("dir", Kind::Folder, 4, 300),
            facts("new", Kind::File, 11, 100),
            facts("link", Kind::Link, 6, 100),
            facts("fifo", Kind::Other, 7, 900),
        ];
        let name = |text: &str| text.as_bytes().to_vec();
        assert_eq!(
            plan(&then, &now),
            [
                Step::Remove(name("was-file")),
                Step::Remove(name("new")),
                Step::Enter { name: name("dir"), make: false },
                Step::Keep(name("fifo")),
                Step::Write(name("gone")),
                Step::Keep(name("link")),
                Step::Enter { name: name("lost-dir"), make: true },
                Step::Keep(name("same")),
                Step::Write(name("touched")),
                Step::Write(name("was-file")),
            ]
        );
        // A file of the same inode and change time but another size (a
        // second file system's numbers by chance) is written anew too.
        let mut sized = facts("same", Kind::File, 1, 100);
        sized.size = 11;
        assert_eq!(plan(&then[..1], &[sized]), [Step::Write(name("same"))]);
    }

    /// A share with `.zfs/snapshot/<label>` as a plain folder, as the job
    /// sees it in tests.
    fn share() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("projects");
        let checkpoint = share.join(".zfs/snapshot/zdl-2026-12-07_10.00.00");
        fs::create_dir_all(&checkpoint).unwrap();
        (dir, share, checkpoint)
    }

    fn job(share: &Path, folder: &str) -> UndoJob {
        UndoJob {
            share: share.to_owned(),
            label: SnapshotLabel::parse("zdl-2026-12-07_10.00.00").unwrap(),
            folder: AppFolder::parse(folder).unwrap(),
            mounted: false,
            snapshot: "tank/projects@zdl-2026-12-07_10.00.00".into(),
        }
    }

    #[test]
    fn the_folder_comes_back_as_the_checkpoint_has_it_and_the_rest_of_the_share_stays() {
        let (dir, share, checkpoint) = share();
        // The checkpoint: web/site with a file, a folder with a file, a link.
        let then = checkpoint.join("web/site");
        fs::create_dir_all(then.join("src")).unwrap();
        fs::write(then.join("index.html"), "<h1>then</h1>").unwrap();
        fs::write(then.join("src/app.js"), "then()").unwrap();
        fs::set_permissions(then.join("src/app.js"), fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("index.html", then.join("start")).unwrap();
        // Now: the file changed, the folder gone, a new file, a link that
        // leads out of the share, and another folder of the share.
        let now = share.join("web/site");
        fs::create_dir_all(&now).unwrap();
        fs::write(now.join("index.html"), "<h1>broken</h1>").unwrap();
        fs::write(now.join("new.txt"), "new").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), "keep").unwrap();
        std::os::unix::fs::symlink(&outside, now.join("start")).unwrap();
        std::os::unix::fs::symlink(&outside, now.join("escape")).unwrap();
        fs::create_dir_all(share.join("other")).unwrap();
        fs::write(share.join("other/notes"), "mine").unwrap();

        let undone = undo(&job(&share, "web/site"), false).unwrap();

        assert_eq!(fs::read_to_string(now.join("index.html")).unwrap(), "<h1>then</h1>");
        assert_eq!(fs::read_to_string(now.join("src/app.js")).unwrap(), "then()");
        assert_eq!(fs::metadata(now.join("src/app.js")).unwrap().permissions().mode() & 0o7777, 0o640);
        assert_eq!(
            fs::metadata(now.join("src/app.js")).unwrap().mtime(),
            fs::metadata(then.join("src/app.js")).unwrap().mtime()
        );
        assert!(!now.join("new.txt").exists());
        assert_eq!(fs::read_link(now.join("start")).unwrap(), Path::new("index.html"));
        assert!(fs::symlink_metadata(now.join("escape")).is_err());
        // Nothing through the links, nothing beside the folder.
        assert_eq!(fs::read_to_string(outside.join("precious")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(share.join("other/notes")).unwrap(), "mine");
        assert_eq!(undone, Undone { written: 4, removed: 2, kept: 0 });
        // Nothing left beside.
        let names: Vec<String> = fs::read_dir(&now)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|name| name.starts_with(TEMPORARY)), "{names:?}");

        // Again: everything is the checkpoint's now, but written anew is
        // what is not the very same inode; a second run keeps the folder.
        let again = undo(&job(&share, "web/site"), false).unwrap();
        assert_eq!(fs::read_to_string(now.join("index.html")).unwrap(), "<h1>then</h1>");
        assert_eq!(again.removed, 0);
    }

    #[test]
    fn a_folder_replaced_by_a_link_is_never_followed() {
        let (dir, share, checkpoint) = share();
        fs::create_dir_all(checkpoint.join("work/sub")).unwrap();
        fs::write(checkpoint.join("work/sub/file"), "then").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), "keep").unwrap();
        fs::create_dir_all(share.join("work")).unwrap();
        std::os::unix::fs::symlink(&outside, share.join("work/sub")).unwrap();

        undo(&job(&share, "work"), false).unwrap();

        assert!(fs::symlink_metadata(share.join("work/sub")).unwrap().is_dir());
        assert_eq!(fs::read_to_string(share.join("work/sub/file")).unwrap(), "then");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(outside.join("precious")).unwrap(), "keep");
    }

    #[test]
    fn the_folder_itself_must_be_reached_without_a_link() {
        let (dir, share, checkpoint) = share();
        fs::create_dir_all(checkpoint.join("work")).unwrap();
        fs::write(checkpoint.join("work/file"), "then").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        // The folder is a link now: refused, the link's target untouched.
        std::os::unix::fs::symlink(&outside, share.join("work")).unwrap();
        assert!(undo(&job(&share, "work"), false).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        // Gone: made again.
        fs::remove_file(share.join("work")).unwrap();
        undo(&job(&share, "work"), false).unwrap();
        assert_eq!(fs::read_to_string(share.join("work/file")).unwrap(), "then");
        // A checkpoint without the folder: refused, nothing changed.
        fs::create_dir_all(share.join("later")).unwrap();
        fs::write(share.join("later/kept"), "now").unwrap();
        let error = undo(&job(&share, "later"), false).unwrap_err();
        assert!(error.contains("no such folder"), "{error}");
        assert!(share.join("later/kept").exists());
        // Never the share's root.
        let mut whole = job(&share, "later");
        whole.folder = AppFolder::whole();
        assert!(undo(&whole, false).is_err());
    }

    #[test]
    fn only_the_shares_own_snapshot_is_mounted() {
        let (_dir, share, _) = share();
        for snapshot in [
            "tank/other@zdl-2026-12-07_10.00.00",
            "tank/projects@zdl-2026-12-07_10.00.01",
            "tank/projects@zdl-2026-12-07_10.00.00,x",
            "tank/projects",
            "tank/xprojects@zdl-2026-12-07_10.00.00",
        ] {
            let mut wrong = job(&share, "web");
            wrong.snapshot = snapshot.into();
            let error = mount_checkpoint(&wrong).unwrap_err();
            assert!(error.contains("is not the share's snapshot"), "{snapshot}: {error}");
        }
    }

    #[test]
    fn the_unit_may_write_the_share_alone() {
        let args = undo_unit_args(
            "0a1b2c3d4e5f",
            Path::new("/usr/libexec/zendiloos/zendiloos-agent"),
            Path::new("/volume1/projects"),
            "7b7d",
        );
        let has = |wanted: &str| args.iter().any(|arg| arg == wanted);
        for wanted in [
            "--wait",
            "--unit=zendiloos-sandbox-0a1b2c3d4e5f-undo",
            "--property=ProtectSystem=strict",
            "--property=PrivateNetwork=yes",
            "--property=ReadWritePaths=/volume1/projects",
            "--property=CapabilityBoundingSet=CAP_SYS_ADMIN CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID",
            "--property=SystemCallFilter=@mount",
            "--property=SystemCallFilter=~connect:EPERM",
        ] {
            assert!(has(wanted), "{wanted}: {args:?}");
        }
        assert_eq!(
            args[args.len() - 3..],
            ["/usr/libexec/zendiloos/zendiloos-agent", "sandbox-undo", "7b7d"]
        );
        assert_eq!(args.iter().filter(|arg| arg.starts_with("--property=ReadWritePaths=")).count(), 1);
    }
}
