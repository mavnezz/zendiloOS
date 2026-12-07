//! What runs as root in a sandbox's transient units, outside the agent's
//! own sandbox (docs/architecture.md, 4.17):
//!
//! - `sandbox-up <job>` (the run unit's start): the run directory
//!   `/run/zendiloos-sandboxes/<id>/`, root's and 0700, with an ACL that
//!   lets the QEMU account's own group and `zendiloos-files` pass through it
//!   (execute only), so that its QEMU and virtiofsd reach what they open
//!   there by name (QEMU its folder's socket and `config.json`, virtiofsd
//!   the pin) while no other account even passes through it to the pin,
//!   and nobody but root lists it or puts, renames or removes anything in
//!   it: virtlogd, as root, writes and rotates the serial log by its name
//!   there. In it the guest's
//!   configuration (`config.json`, root's with the QEMU account's own group,
//!   0440), the serial log (root's, 0600) and the folder pinned at
//!   `folder`, walked to from the share's root name by name without
//!   following a link or leaving the share's file system, then cloned as a
//!   mount (`open_tree` + `move_mount`), as projects' folders are (4.9).
//! - `sandbox-down <id>` (the run unit's stop, and the agent's unit for what
//!   a run left): the pin unmounted, then the directory's entries removed
//!   one by one, never recursively, so a pin that would not go never leads
//!   into the share.
//! - `sandbox-files <job>`: a sandbox's own copies of its base's kernel and
//!   initramfs, and the tools disk of this release, made from the package's
//!   folder of the guest tools with `mkfs.ext4 -d`.

use std::fs;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{FileType, Mode, OFlags, XattrFlags, fstat, lsetxattr, open};
use rustix::mount::{MoveMountFlags, OpenTreeFlags, UnmountFlags, move_mount, open_tree, unmount};
use serde::{Deserialize, Serialize};
use zendiloos_agent_proto::{AppFolder, SANDBOX_TOOLS_LABEL, SandboxId};

use crate::acl::{self, Acl, Who};
use crate::app_shares;
use crate::volume_archive::decode;

/// What `sandbox-up` makes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpJob {
    pub id: SandboxId,
    /// `/run/zendiloos-sandboxes`.
    pub run: PathBuf,
    /// The sandbox's QEMU account's own group, which alone may read
    /// `config.json`, and which may pass through the directory.
    pub group: u32,
    /// `zendiloos-files`, virtiofsd's group, which may pass through the
    /// directory to the pin.
    pub files_group: u32,
    pub folder: Option<PinJob>,
    /// The guest's configuration, which the domain hands the guest through
    /// fw_cfg from `config.json`.
    pub config: String,
}

/// The folder to pin: `path` in the share mounted at `share`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinJob {
    pub share: PathBuf,
    pub path: AppFolder,
}

/// What `sandbox-files` does.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FilesJob {
    /// Copies `vmlinuz` and `initrd.img` of the folder `from` into `to`.
    Kernel { from: PathBuf, to: PathBuf },
    /// Makes the tools disk `image` from the folder `source`.
    Tools { source: PathBuf, image: PathBuf, mkfs: PathBuf },
}

const PATH_FLAGS: OFlags =
    OFlags::PATH.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

fn failed(what: impl std::fmt::Display, error: impl std::fmt::Display) -> String {
    format!("{what}: {error}")
}

/// `/run/zendiloos-sandboxes/<id>`.
pub(crate) fn run_directory(run: &Path, id: &SandboxId) -> PathBuf {
    run.join(id.as_str())
}

/// `sandbox-up <job>`.
pub fn sandbox_up(hex: &str) -> Result<(), String> {
    let job: UpJob = decode(hex)?;
    up(&job, rustix::process::geteuid().is_root())
}

/// `sandbox-down <id>`.
pub fn sandbox_down(run: &Path, id: &str) -> Result<(), String> {
    let id = SandboxId::parse(id).map_err(|_| format!("{id:?} is no sandbox"))?;
    down(&run_directory(run, &id))
}

/// `sandbox-files <job>`.
pub fn sandbox_files(hex: &str) -> Result<(), String> {
    match decode::<FilesJob>(hex)? {
        FilesJob::Kernel { from, to } => copy_kernel(&from, &to),
        FilesJob::Tools { source, image, mkfs } => make_tools(&source, &image, &mkfs),
    }
}

/// The run directory, root's, with the guest's configuration, the serial
/// log and the pin, passed through by the QEMU account's group and
/// `zendiloos-files` alone. `as_root` gives the configuration the QEMU
/// account's group; tests, which are no root, leave it.
pub(crate) fn up(job: &UpJob, as_root: bool) -> Result<(), String> {
    own_folder(&job.run, 0o711)?;
    let directory = run_directory(&job.run, &job.id);
    // What a run cut off left: a pin and files of an earlier start.
    if fs::symlink_metadata(&directory).is_ok() {
        down(&directory)?;
    }
    fs::DirBuilder::new().mode(0o700).create(&directory).map_err(|e| failed(directory.display(), e))?;
    // QEMU reads it as the guest starts (libvirt gives it to the QEMU
    // account while the domain runs); nobody else needs it.
    let config = directory.join("config.json");
    let mut written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(&config)
        .map_err(|e| failed(config.display(), e))?;
    written.write_all(job.config.as_bytes()).map_err(|e| failed(config.display(), e))?;
    if as_root {
        std::os::unix::fs::fchown(&written, None, Some(job.group))
            .map_err(|e| failed(config.display(), e))?;
    }
    written.set_permissions(fs::Permissions::from_mode(0o440)).map_err(|e| failed(config.display(), e))?;
    // virtlogd opens it as root and QEMU writes into a pipe: it stays
    // root's, and only root may replace it, so its rotation never follows a
    // link put there.
    let log = directory.join("serial.log");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(&log)
        .map_err(|e| failed(log.display(), e))?;
    if let Some(pin) = &job.folder {
        let at = directory.join("folder");
        fs::DirBuilder::new().mode(0o700).create(&at).map_err(|e| failed(at.display(), e))?;
        let source = app_shares::walk(&pin.share, &pin.path).map_err(|e| e.to_string())?;
        let stat = fstat(&source).map_err(|e| failed(pin.share.display(), e))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Err(format!("the folder {} of {} is no folder", pin.path.as_str(), pin.share.display()));
        }
        let target = open(&at, PATH_FLAGS, Mode::empty()).map_err(|e| failed(at.display(), e))?;
        let tree = open_tree(
            &source,
            "",
            OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC | OpenTreeFlags::AT_EMPTY_PATH,
        )
        .map_err(|e| failed(at.display(), e))?;
        move_mount(
            tree.as_fd(),
            "",
            target.as_fd(),
            "",
            MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
        )
        .map_err(|e| failed(at.display(), e))?;
    }
    // Entered by name by its QEMU and virtiofsd alone, never listed nor
    // written by any but root: 0700 and, by ACL, execute for the QEMU
    // account's group and `zendiloos-files` (its mode reads 0710). Not
    // 0711: the pin's root has the folder's own mode, and the share's root
    // (2770), which keeps others out of the folder in its place, is not on
    // the way to the pin.
    let mut acl = Acl::from_mode(0o700);
    acl.set(Who::Group(job.group), 0o1);
    acl.set(Who::Group(job.files_group), 0o1);
    acl.fix_mask();
    lsetxattr(&directory, acl::ACCESS, &acl.to_bytes(), XattrFlags::empty())
        .map_err(|e| failed(directory.display(), e))
}

/// Unmounts the pin, then removes the directory's entries one by one and
/// the directory: a folder that is still a mount point (or holds anything)
/// is never removed, so nothing of the share goes. The directory is root's,
/// so this needs no more than to unmount (`CAP_SYS_ADMIN`) and to look into
/// the pin (`CAP_DAC_READ_SEARCH`).
pub(crate) fn down(directory: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(directory.display(), error)),
    };
    let pin = directory.join("folder");
    while is_mount_point(&pin) {
        unmount(&pin, UnmountFlags::DETACH | UnmountFlags::NOFOLLOW).map_err(|e| failed(pin.display(), e))?;
    }
    for entry in entries {
        let path = entry.map_err(|e| failed(directory.display(), e))?.path();
        let removed = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir(&path),
            Ok(_) => fs::remove_file(&path),
            Err(error) => Err(error),
        };
        match removed {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(path.display(), error)),
        }
    }
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed(directory.display(), error)),
    }
}

/// Whether something is mounted at `path`.
fn is_mount_point(path: &Path) -> bool {
    app_shares::open_mounted(path).is_ok()
}

/// A folder of root's that nobody else may change, made with `mode` if
/// missing; never through a link.
fn own_folder(path: &Path, mode: u32) -> Result<(), String> {
    match fs::DirBuilder::new().mode(mode).create(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| failed(path.display(), e))?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(failed(path.display(), error)),
    }
    let folder = open(path, PATH_FLAGS, Mode::empty()).map_err(|e| failed(path.display(), e))?;
    let stat = fstat(&folder).map_err(|e| failed(path.display(), e))?;
    if stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(format!("{} may be changed by others than root", path.display()));
    }
    Ok(())
}

/// Copies `name` of the folder `from` into `to`, never through a link: a
/// regular file read, written beside and renamed into place.
fn copy_file(from: &Path, to: &Path, name: &str) -> Result<(), String> {
    let source = from.join(name);
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&source)
        .map_err(|e| failed(source.display(), e))?;
    if !input.metadata().map_err(|e| failed(source.display(), e))?.is_file() {
        return Err(format!("{} is no file", source.display()));
    }
    let target = to.join(name);
    let new = to.join(format!(".{name}.new"));
    let _ = fs::remove_file(&new);
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(&new)
        .map_err(|e| failed(new.display(), e))?;
    std::io::copy(&mut input, &mut output).map_err(|e| failed(new.display(), e))?;
    output.sync_all().map_err(|e| failed(new.display(), e))?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o644)).map_err(|e| failed(new.display(), e))?;
    fs::rename(&new, &target).map_err(|e| failed(target.display(), e))
}

/// The sandbox's own kernel and initramfs: libvirt gives a domain's kernel
/// to its QEMU account while it runs, so a base's would go to one sandbox.
pub(crate) fn copy_kernel(from: &Path, to: &Path) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o755).create(to) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(failed(to.display(), error)),
    }
    if fs::symlink_metadata(to).map_err(|e| failed(to.display(), e))?.file_type().is_symlink() {
        return Err(format!("{} is a link", to.display()));
    }
    for name in ["vmlinuz", "initrd.img"] {
        copy_file(from, to, name)?;
    }
    Ok(())
}

/// What the folder's files hold, roughly; links and other files count
/// nothing.
fn bytes_below(folder: &Path) -> u64 {
    fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .map(|metadata| if metadata.is_dir() { 4096 } else { metadata.len() })
                .sum()
        })
        .unwrap_or(0)
}

/// The tools disk: an ext4 image labelled `zendiloos-tools` of the folder
/// `source`, made beside and renamed into place, so a sandbox never sees
/// half of one. One there already stays.
pub(crate) fn make_tools(source: &Path, image: &Path, mkfs: &Path) -> Result<(), String> {
    if image.is_file() {
        return Ok(());
    }
    if !source.is_dir() {
        return Err(format!("{} is missing: the package brings no guest tools", source.display()));
    }
    let new = image.with_extension("img.new");
    let _ = fs::remove_file(&new);
    // Twice what the files hold, and room for ext4's own.
    let size = (bytes_below(source) * 2 + (24 << 20)).div_ceil(1 << 20) << 20;
    {
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&new)
            .map_err(|e| failed(new.display(), e))?;
        file.set_len(size).map_err(|e| failed(new.display(), e))?;
    }
    let output = std::process::Command::new(mkfs)
        .args(["-q", "-F", "-t", "ext4", "-L", SANDBOX_TOOLS_LABEL, "-d"])
        .arg(source)
        .arg(&new)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| failed(mkfs.display(), e))?;
    if !output.status.success() {
        let _ = fs::remove_file(&new);
        return Err(format!("mkfs.ext4 failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    fs::set_permissions(&new, fs::Permissions::from_mode(0o644)).map_err(|e| failed(new.display(), e))?;
    fs::File::open(&new).and_then(|file| file.sync_all()).map_err(|e| failed(new.display(), e))?;
    fs::rename(&new, image).map_err(|e| failed(image.display(), e))
}

/// Says a unit's error on standard error, for its journal and the agent.
pub fn report(outcome: Result<(), String>) -> bool {
    match outcome {
        Ok(()) => true,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_directory_is_made_afresh_and_removed_entry_by_entry() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let id = SandboxId::parse("0a1b2c3d4e5f").unwrap();
        let config = "{\"version\":1,\"name\":\"a\"}".to_owned();
        let job =
            UpJob { id: id.clone(), run: run.clone(), group: 980, files_group: 995, folder: None, config };
        up(&job, false).unwrap();
        let directory = run_directory(&run, &id);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        // Passed through by the QEMU's group and zendiloos-files alone (the
        // ACL's mask is the group class); the log root's, the configuration
        // its group's to read.
        assert_eq!((mode(&run), mode(&directory)), (0o711, 0o710));
        let mut value = vec![0_u8; 256];
        let length = rustix::fs::getxattr(&directory, acl::ACCESS, &mut value).unwrap();
        let acl = Acl::parse(&value[..length]).unwrap();
        assert_eq!((acl.named(Who::Group(980)), acl.named(Who::Group(995))), (Some(0o1), Some(0o1)));
        assert_eq!(acl.mask(), Some(0o1));
        assert_eq!(mode(&directory.join("serial.log")), 0o600);
        assert_eq!(mode(&directory.join("config.json")), 0o440);
        assert_eq!(
            fs::read_to_string(directory.join("config.json")).unwrap(),
            "{\"version\":1,\"name\":\"a\"}"
        );
        // A start again clears what the last one left.
        fs::write(directory.join("term.sock"), "").unwrap();
        up(&job, false).unwrap();
        assert!(!directory.join("term.sock").exists());
        // A folder with something in it is never removed: down stops there.
        fs::create_dir(directory.join("folder")).unwrap();
        fs::write(directory.join("folder/precious"), "").unwrap();
        assert!(down(&directory).is_err());
        assert!(directory.join("folder/precious").exists());
        fs::remove_file(directory.join("folder/precious")).unwrap();
        // What virtlogd's rotation leaves goes too.
        fs::write(directory.join("serial.log.0"), "").unwrap();
        down(&directory).unwrap();
        assert!(!directory.exists());
        down(&directory).unwrap();
    }

    #[test]
    fn the_kernel_is_copied_but_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (base, own) = (dir.path().join("base-1"), dir.path().join("0a1b2c3d4e5f"));
        fs::create_dir(&base).unwrap();
        fs::write(base.join("vmlinuz"), "kernel").unwrap();
        fs::write(base.join("initrd.img"), "initramfs").unwrap();
        copy_kernel(&base, &own).unwrap();
        assert_eq!(fs::read_to_string(own.join("vmlinuz")).unwrap(), "kernel");
        assert_eq!(fs::metadata(own.join("initrd.img")).unwrap().permissions().mode() & 0o777, 0o644);
        fs::remove_file(base.join("initrd.img")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", base.join("initrd.img")).unwrap();
        assert!(copy_kernel(&base, &own).is_err());
    }

    #[test]
    fn the_tools_disk_is_made_once_and_never_half() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("guest");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("zendiloos-sandbox-guest"), vec![0u8; 4096]).unwrap();
        let mkfs = dir.path().join("mkfs.ext4");
        fs::write(&mkfs, "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/mkfs.args\"\n").unwrap();
        fs::set_permissions(&mkfs, fs::Permissions::from_mode(0o755)).unwrap();
        // A script just written can be held open for a moment by a process
        // another test forks meanwhile: exec then fails with ETXTBSY.
        let make = |image: &Path| loop {
            match make_tools(&source, image, &mkfs) {
                Err(error) if error.contains("Text file busy") => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                outcome => break outcome,
            }
        };
        let image = dir.path().join("tools-0.6.0.img");
        make(&image).unwrap();
        assert!(image.is_file() && !dir.path().join("tools-0.6.0.img.new").exists());
        let args = fs::read_to_string(dir.path().join("mkfs.args")).unwrap();
        assert!(args.starts_with("-q -F -t ext4 -L zendiloos-tools -d "), "{args}");
        assert_eq!(fs::metadata(&image).unwrap().len(), 25 << 20);
        fs::write(&mkfs, "#!/bin/sh\necho no space >&2\nexit 1\n").unwrap();
        make(&image).unwrap();
        let other = dir.path().join("tools-0.7.0.img");
        assert!(make(&other).unwrap_err().contains("no space"));
        assert!(!other.exists() && !dir.path().join("tools-0.7.0.img.new").exists());
        assert!(make_tools(&dir.path().join("none"), &other, &mkfs).is_err());
    }
}
