//! A base image of sandboxes built (docs/architecture.md, 4.17): the work
//! of `build-sandbox-base`, which the system agent starts in a transient
//! unit that may reach Debian's mirrors, write only the sandboxes' folder
//! and open only the base's zvol of the disks.
//!
//! The unit mounts the build's dataset (the one of the sandboxes' that
//! programs may run from) in its own mount namespace, writes the files the
//! guest needs beside the tree, and runs `mmdebstrap --variant=apt` with
//! Debian's signed archives and the NAS's keyring. Its customize hooks make
//! the account `agent` (UID 1000, sudo without a password, docker), the
//! guest's umask 0007, Docker started on demand only, the guest tools'
//! unit, and a small initramfs (`MODULES=list`). The kernel and initramfs
//! are copied out beside the zvol, and the tree is written onto it as ext4
//! (`mkfs.ext4 -d`). What mmdebstrap writes goes to the agent line by line,
//! and on to the job's log.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use zendiloos_agent_proto::{
    SANDBOX_ACCOUNT, SANDBOX_ACCOUNT_ID, SANDBOX_FOLDER_TAG, SANDBOX_GUEST_PROGRAM, SANDBOX_GUEST_TOOLS,
    SANDBOX_HOME_LABEL, SANDBOX_ROOT_LABEL, SANDBOX_TOOLS_LABEL,
};

use crate::volume_archive::{UnitLine, decode};

/// What a sandbox's system needs: the concept's list (docs/architecture.md,
/// 4.17) and what a booting VM needs that mmdebstrap's `apt` variant leaves
/// out, as it installs no recommended packages: `docker-cli` (Debian 13's
/// `docker.io` has only the daemon), `dbus` (or the guest ignores an ACPI
/// shutdown), and `nftables` and `iproute2` for the guest tools. The kernel
/// is the machine's architecture's cloud kernel, added apart.
pub(crate) const PACKAGES: [&str; 26] = [
    "systemd-sysv",
    "udev",
    "kmod",
    "initramfs-tools",
    "zstd",
    "e2fsprogs",
    "netbase",
    "procps",
    "dbus",
    "docker.io",
    "docker-cli",
    "git",
    "tmux",
    "curl",
    "ca-certificates",
    "openssh-client",
    "nodejs",
    "npm",
    "python3",
    "build-essential",
    "sudo",
    "less",
    "nano",
    "vim-tiny",
    "nftables",
    "iproute2",
];

/// Marks the files zendiloOS writes into the guest.
const WRITTEN: &str = "# Written by zendiloOS (docs/architecture.md, 4.17).";

/// What the system agent asks of the unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BaseJob {
    /// The build's dataset: `<pool>/zendiloos.sandboxes/build`.
    pub dataset: String,
    /// Where it is mounted in the unit: `/volume<N>/@sandboxes/build`.
    pub tree: PathBuf,
    /// Where the kernel and initramfs go: `/volume<N>/@sandboxes/base-<n>`.
    pub out: PathBuf,
    /// The base's zvol, by its node: `/dev/zdN`.
    pub device: PathBuf,
    /// Debian's name of the architecture: `amd64` or `arm64`.
    pub architecture: String,
    /// The release: `trixie`.
    pub suite: String,
    /// apt's lines for Debian's archives.
    pub sources: Vec<String>,
    pub mmdebstrap: PathBuf,
    pub mkfs_ext4: PathBuf,
}

#[derive(Debug)]
enum BuildError {
    Refused(String),
    Failed(String),
}

fn failed(what: impl std::fmt::Display, error: impl std::fmt::Display) -> BuildError {
    BuildError::Failed(format!("{what}: {error}"))
}

/// Runs the job, printing [`UnitLine`]s to `out` and letting the programs
/// it runs write there too; whether the base was built.
pub fn run_base_job(hex: &str, out: &mut dyn Write) -> bool {
    let say = |out: &mut dyn Write, line: &UnitLine| {
        let _ = writeln!(out, "{}", serde_json::to_string(line).unwrap_or_default());
        let _ = out.flush();
    };
    let outcome = decode::<BaseJob>(hex).map_err(BuildError::Refused).and_then(|job| {
        check(&job)?;
        build(&job, &mut |step| say(out, &UnitLine::Progress { step: step.to_owned(), percent: 0 }))
    });
    match outcome {
        Ok(built) => {
            say(out, &UnitLine::Done(serde_json::to_value(built).unwrap_or_default()));
            true
        }
        Err(BuildError::Refused(message)) => {
            say(out, &UnitLine::Failed { message, refused: true });
            false
        }
        Err(BuildError::Failed(message)) => {
            say(out, &UnitLine::Failed { message, refused: false });
            false
        }
    }
}

/// The job as the agent makes it: absolute places, the build's dataset
/// below the sandboxes', a node of a zvol, a known architecture, a suite's
/// name and plain lines of apt's.
fn check(job: &BaseJob) -> Result<(), BuildError> {
    let refuse = |what: &str| Err(BuildError::Refused(format!("not a base image's build: {what}")));
    let plain = |path: &Path| {
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, std::path::Component::RootDir | std::path::Component::Normal(_)))
    };
    if !job.dataset.ends_with("/zendiloos.sandboxes/build") || job.dataset.contains(char::is_whitespace) {
        return refuse("the dataset");
    }
    if ![&job.tree, &job.out, &job.device, &job.mmdebstrap, &job.mkfs_ext4].iter().all(|path| plain(path)) {
        return refuse("a place");
    }
    if !job.device.to_string_lossy().starts_with("/dev/zd") {
        return refuse("the zvol");
    }
    if !["amd64", "arm64"].contains(&job.architecture.as_str()) {
        return refuse("the architecture");
    }
    if job.suite.is_empty() || !job.suite.bytes().all(|b| b.is_ascii_lowercase()) {
        return refuse("the suite");
    }
    if job.sources.is_empty()
        || !job
            .sources
            .iter()
            .all(|line| line.starts_with("deb ") && line.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    {
        return refuse("the sources");
    }
    Ok(())
}

/// What the build found, for the answer.
#[derive(Debug, Serialize)]
struct Built {
    debian: String,
    kernel: String,
    referenced_bytes: u64,
}

fn build(job: &BaseJob, step: &mut dyn FnMut(&str)) -> Result<Built, BuildError> {
    // What an earlier build of this number left goes first.
    if fs::symlink_metadata(&job.out).is_ok() {
        fs::remove_dir_all(&job.out).map_err(|e| failed(job.out.display(), e))?;
    }
    fs::create_dir_all(&job.tree).map_err(|e| failed(job.tree.display(), e))?;
    step("mount");
    program("/usr/bin/mount", &["-t", "zfs", "-o", "exec,nosuid,nodev", &job.dataset, &path(&job.tree)])?;
    let built = in_tree(job, step);
    let unmounted = program("/usr/bin/umount", &[&path(&job.tree)]);
    let _ = fs::remove_dir(&job.tree);
    if built.is_err() {
        let _ = fs::remove_dir_all(&job.out);
    }
    let built = built?;
    unmounted?;
    Ok(built)
}

fn in_tree(job: &BaseJob, step: &mut dyn FnMut(&str)) -> Result<Built, BuildError> {
    let files = job.tree.join("files");
    let root = job.tree.join("rootfs");
    write_guest_files(&files)?;
    step("mmdebstrap");
    let args = mmdebstrap_args(job, &files, &root);
    let status = Command::new(&job.mmdebstrap)
        .args(&args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8")
        .env("TMPDIR", "/tmp")
        .stdin(Stdio::null())
        .status()
        .map_err(|e| failed(job.mmdebstrap.display(), e))?;
    if !status.success() {
        return Err(BuildError::Failed(format!("mmdebstrap failed ({status}): its lines above say why")));
    }

    step("kernel");
    let (kernel, vmlinuz, initrd) = kernel_in(&root.join("boot"))?;
    fs::create_dir_all(&job.out).map_err(|e| failed(job.out.display(), e))?;
    copy_out(&vmlinuz, &job.out.join("vmlinuz"))?;
    copy_out(&initrd, &job.out.join("initrd.img"))?;
    let debian = fs::read_to_string(root.join("etc/debian_version"))
        .map(|text| text.trim().chars().take(32).collect())
        .unwrap_or_default();

    step("ext4");
    let mkfs = [
        "-F",
        "-q",
        "-t",
        "ext4",
        "-L",
        SANDBOX_ROOT_LABEL,
        "-E",
        "lazy_itable_init=0,lazy_journal_init=0",
        "-d",
        &path(&root),
        &path(&job.device),
    ];
    program(&path(&job.mkfs_ext4), &mkfs)?;
    Ok(Built { debian, kernel, referenced_bytes: 0 })
}

fn path(place: &Path) -> String {
    place.to_string_lossy().into_owned()
}

/// Runs `name`, its lines going where the unit's go.
fn program(name: &str, args: &[&str]) -> Result<(), BuildError> {
    let status = Command::new(name)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .status()
        .map_err(|e| failed(name, e))?;
    if status.success() {
        Ok(())
    } else {
        Err(BuildError::Failed(format!("{name} {} failed ({status})", args.join(" "))))
    }
}

/// mmdebstrap's arguments: Debian's `apt` variant with the packages, the
/// guest's files copied in and its customize hooks, into `root`.
pub(crate) fn mmdebstrap_args(job: &BaseJob, files: &Path, root: &Path) -> Vec<String> {
    let mut packages: Vec<String> = PACKAGES.iter().map(|package| (*package).to_owned()).collect();
    packages.push(format!("linux-image-cloud-{}", job.architecture));
    let files = path(files);
    let hooks = [
        // The guest's files: fstab, the units, sudo, the umask, the
        // initramfs's modules; and the places its disks are mounted at.
        format!("copy-in {files}/etc {files}/opt {files}/workspace /"),
        format!(
            "chroot \"$1\" useradd --create-home --uid {SANDBOX_ACCOUNT_ID} --user-group --shell /bin/bash \
             --groups sudo,docker {SANDBOX_ACCOUNT}"
        ),
        "chmod 0440 \"$1/etc/sudoers.d/zendiloos\"".to_owned(),
        // What the agent writes in the folder keeps the share's 0660/2770.
        // Debian 13's login.defs names no UMASK (pam_umask's default is
        // 022): the line is added where it is not there.
        "if grep -q '^UMASK' \"$1/etc/login.defs\"; then sed -i 's/^UMASK.*/UMASK\\t\\t007/' \"$1/etc/login.defs\"; \
         else printf 'UMASK\\t\\t007\\n' >> \"$1/etc/login.defs\"; fi"
            .to_owned(),
        // Docker starts when something asks for it, not at every boot.
        "chroot \"$1\" systemctl enable docker.socket zendiloos-guest.service".to_owned(),
        "chroot \"$1\" systemctl disable docker.service".to_owned(),
        // containerd's unit comes with Docker's package in Debian 13; one
        // without it has nothing to start.
        "if [ -e \"$1/usr/lib/systemd/system/containerd.service\" ]; then \
         chroot \"$1\" systemctl disable containerd.service; fi"
            .to_owned(),
        "chroot \"$1\" passwd --lock root".to_owned(),
        // A small initramfs: the cloud kernel has virtio's PCI and ext4
        // built in; only the disk's driver is a module.
        "sed -i 's/^MODULES=.*/MODULES=list/' \"$1/etc/initramfs-tools/initramfs.conf\"".to_owned(),
        "chroot \"$1\" update-initramfs -u -k all".to_owned(),
        // Each sandbox makes its own at its first boot.
        "rm -f \"$1/etc/machine-id\" \"$1/var/lib/dbus/machine-id\"; : > \"$1/etc/machine-id\"".to_owned(),
    ];
    let mut args = vec![
        "--variant=apt".to_owned(),
        "--mode=root".to_owned(),
        "--format=directory".to_owned(),
        format!("--architectures={}", job.architecture),
        format!("--include={}", packages.join(",")),
        "--aptopt=Acquire::Retries \"5\"".to_owned(),
    ];
    args.extend(hooks.into_iter().map(|hook| format!("--customize-hook={hook}")));
    args.push(job.suite.clone());
    args.push(path(root));
    args.extend(job.sources.iter().cloned());
    args
}

/// The files the guest needs, below `files` as they go below its `/`.
pub(crate) fn guest_files() -> Vec<(&'static str, String, u32)> {
    let tools = SANDBOX_GUEST_TOOLS;
    vec![
        (
            "etc/fstab",
            format!(
                "{WRITTEN}\n\
                 # The system disk (a clone of the base, grown at boot to the sandbox's size), the home\n\
                 # disk, the guest tools' disk and the folder of a share.\n\
                 LABEL={SANDBOX_ROOT_LABEL}  /  ext4  rw,errors=remount-ro,x-systemd.growfs  0 1\n\
                 LABEL={SANDBOX_HOME_LABEL}  /home/{SANDBOX_ACCOUNT}  ext4  rw,nofail,x-systemd.growfs,x-systemd.device-timeout=10s  0 2\n\
                 LABEL={SANDBOX_TOOLS_LABEL}  {tools}  ext4  ro,nofail,x-systemd.device-timeout=10s  0 0\n\
                 {SANDBOX_FOLDER_TAG}  /{SANDBOX_FOLDER_TAG}  virtiofs  rw,nofail  0 0\n"
            ),
            0o644,
        ),
        ("etc/hostname", "sandbox\n".to_owned(), 0o644),
        // mmdebstrap copies the NAS's own in; the guest asks the guest
        // tools, which write it again at every start.
        (
            "etc/resolv.conf",
            format!(
                "{WRITTEN}\n# The guest tools answer names (docs/architecture.md, 4.18).\nnameserver 127.0.0.1\n"
            ),
            0o644,
        ),
        (
            "etc/hosts",
            "127.0.0.1\tlocalhost\n127.0.1.1\tsandbox\n::1\tlocalhost ip6-localhost ip6-loopback\n"
                .to_owned(),
            0o644,
        ),
        (
            "etc/sudoers.d/zendiloos",
            format!(
                "{WRITTEN}\n# The guest's root is the agent's: nothing inside a sandbox is a boundary.\n\
                 {SANDBOX_ACCOUNT} ALL=(ALL) NOPASSWD:ALL\nDefaults umask=0007\n"
            ),
            0o440,
        ),
        (
            "etc/profile.d/zendiloos-umask.sh",
            format!(
                "{WRITTEN}\n# Files in the shared folder keep the share's 0660/2770 only with this umask:\n\
                 # virtiofsd creates them with the mode the guest asks for.\numask 0007\n"
            ),
            0o644,
        ),
        (
            "etc/initramfs-tools/modules",
            format!(
                "{WRITTEN}\n# MODULES=list: the system disk's driver; the rest is built into the kernel.\nvirtio_blk\n"
            ),
            0o644,
        ),
        (
            "etc/systemd/system/zendiloos-guest.service",
            format!(
                "{WRITTEN}\n\
                 # The guest tools (docs/architecture.md, 4.18) come on a read-only disk of their\n\
                 # own, so an update of zendiloOS never needs a new base image.\n\
                 [Unit]\n\
                 Description=zendiloOS guest tools: the network over vsock, the terminal, readiness\n\
                 RequiresMountsFor={tools}\n\
                 ConditionPathExists={tools}/{SANDBOX_GUEST_PROGRAM}\n\
                 Before=docker.service docker.socket network-online.target\n\
                 Wants=network-online.target\n\
                 \n\
                 [Service]\n\
                 ExecStart={tools}/{SANDBOX_GUEST_PROGRAM}\n\
                 Restart=always\n\
                 RestartSec=1\n\
                 \n\
                 [Install]\n\
                 WantedBy=multi-user.target\n"
            ),
            0o644,
        ),
        (
            "etc/systemd/system/docker.service.d/zendiloos.conf",
            format!(
                "{WRITTEN}\n# Containers reach the network through the guest tools.\n[Unit]\nAfter=zendiloos-guest.service\n"
            ),
            0o644,
        ),
    ]
}

fn write_guest_files(files: &Path) -> Result<(), BuildError> {
    if fs::symlink_metadata(files).is_ok() {
        fs::remove_dir_all(files).map_err(|e| failed(files.display(), e))?;
    }
    for folder in [
        files.join("etc"),
        files.join(SANDBOX_GUEST_TOOLS.trim_start_matches('/')),
        files.join(SANDBOX_FOLDER_TAG),
    ] {
        fs::create_dir_all(&folder).map_err(|e| failed(folder.display(), e))?;
    }
    // As Debian's sudo keeps it: copied in, the folder's mode goes along.
    let sudoers = files.join("etc/sudoers.d");
    fs::create_dir_all(&sudoers).map_err(|e| failed(sudoers.display(), e))?;
    fs::set_permissions(&sudoers, fs::Permissions::from_mode(0o750))
        .map_err(|e| failed(sudoers.display(), e))?;
    for (place, text, mode) in guest_files() {
        let file = files.join(place);
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder).map_err(|e| failed(folder.display(), e))?;
        }
        let mut written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&file)
            .map_err(|e| failed(file.display(), e))?;
        written.write_all(text.as_bytes()).map_err(|e| failed(file.display(), e))?;
        // Whatever the umask took.
        fs::set_permissions(&file, fs::Permissions::from_mode(mode))
            .map_err(|e| failed(file.display(), e))?;
    }
    Ok(())
}

/// The kernel in the tree's `/boot`: its version, and its file and its
/// initramfs's. Looked for by name, never through the links in `/` (one
/// that is absolute would lead out of the tree); the newest if several.
fn kernel_in(boot: &Path) -> Result<(String, PathBuf, PathBuf), BuildError> {
    let entries = fs::read_dir(boot).map_err(|e| failed(boot.display(), e))?;
    let mut versions: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            entry.file_name().to_str().and_then(|name| name.strip_prefix("vmlinuz-")).map(str::to_owned)
        })
        .filter(|version| boot.join(format!("initrd.img-{version}")).is_file())
        .collect();
    versions.sort_by(|a, b| compare_versions(a, b));
    let version = versions
        .pop()
        .ok_or_else(|| BuildError::Failed("the tree has no kernel with an initramfs".into()))?;
    let kernel = boot.join(format!("vmlinuz-{version}"));
    let initrd = boot.join(format!("initrd.img-{version}"));
    Ok((version, kernel, initrd))
}

/// Versions compared by their numbers where both have numbers.
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |text: &str| -> Vec<u64> {
        text.split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect()
    };
    parts(a).cmp(&parts(b)).then_with(|| a.cmp(b))
}

/// Copies a regular file of the tree, never through a link.
fn copy_out(from: &Path, to: &Path) -> Result<(), BuildError> {
    let source = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(from)
        .map_err(|e| failed(from.display(), e))?;
    if !source.metadata().map_err(|e| failed(from.display(), e))?.is_file() {
        return Err(BuildError::Failed(format!("{} is no file", from.display())));
    }
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(to)
        .map_err(|e| failed(to.display(), e))?;
    std::io::copy(&mut &source, &mut target).map_err(|e| failed(to.display(), e))?;
    target.sync_all().map_err(|e| failed(to.display(), e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn job() -> BaseJob {
        BaseJob {
            dataset: "tank/zendiloos.sandboxes/build".into(),
            tree: "/volume1/@sandboxes/build".into(),
            out: "/volume1/@sandboxes/base-1".into(),
            device: "/dev/zd16".into(),
            architecture: "amd64".into(),
            suite: "trixie".into(),
            sources: vec!["deb http://deb.debian.org/debian trixie main".into()],
            mmdebstrap: "/usr/bin/mmdebstrap".into(),
            mkfs_ext4: "/usr/sbin/mkfs.ext4".into(),
        }
    }

    #[test]
    fn only_a_job_the_agent_makes_runs() {
        assert!(check(&job()).is_ok());
        let odd: [fn(&mut BaseJob); 8] = [
            |job| job.dataset = "tank/data".into(),
            |job| job.tree = "/volume1/@sandboxes/../etc".into(),
            |job| job.out = "relative".into(),
            |job| job.device = "/dev/sda".into(),
            |job| job.architecture = "riscv64".into(),
            |job| job.suite = "trixie; rm".into(),
            |job| job.sources = vec!["deb http://x trixie main\ndeb http://y".into()],
            |job| job.sources = Vec::new(),
        ];
        for change in odd {
            let mut job = job();
            change(&mut job);
            assert!(matches!(check(&job), Err(BuildError::Refused(_))), "{job:?}");
        }
        let mut out = Vec::new();
        assert!(!run_base_job("zz", &mut out));
        assert!(String::from_utf8(out).unwrap().contains("\"refused\":true"));
    }

    #[test]
    fn mmdebstrap_builds_debian_with_the_guests_files() {
        let args = mmdebstrap_args(
            &job(),
            Path::new("/volume1/@sandboxes/build/files"),
            Path::new("/volume1/@sandboxes/build/rootfs"),
        );
        assert_eq!(args[..3], ["--variant=apt", "--mode=root", "--format=directory"]);
        let include = args.iter().find(|arg| arg.starts_with("--include=")).unwrap();
        for package in
            ["docker-cli", "dbus", "linux-image-cloud-amd64", "build-essential", "nftables", "sudo"]
        {
            assert!(include.split([',', '=']).any(|word| word == package), "{package}: {include}");
        }
        let hooks: Vec<&String> = args.iter().filter(|arg| arg.starts_with("--customize-hook=")).collect();
        assert!(hooks[0].ends_with("copy-in /volume1/@sandboxes/build/files/etc /volume1/@sandboxes/build/files/opt /volume1/@sandboxes/build/files/workspace /"));
        assert!(hooks.iter().any(|hook| hook.contains("useradd --create-home --uid 1000")
            && hook.ends_with("--groups sudo,docker agent")));
        assert!(hooks.iter().any(|hook| hook.contains("enable docker.socket zendiloos-guest.service")));
        assert!(hooks.iter().any(|hook| hook.ends_with("systemctl disable docker.service")));
        let umask = hooks.iter().find(|hook| hook.contains("login.defs")).unwrap();
        assert!(
            umask.contains("else printf 'UMASK\\t\\t007\\n' >>"),
            "added where Debian names none: {umask}"
        );
        assert!(
            hooks
                .iter()
                .any(|hook| hook.contains("then chroot \"$1\" systemctl disable containerd.service; fi"))
        );
        let minimal = hooks.iter().position(|hook| hook.contains("MODULES=list")).unwrap();
        let rebuilt = hooks.iter().position(|hook| hook.contains("update-initramfs")).unwrap();
        assert!(minimal < rebuilt);
        // The suite, the tree, then the sources, last.
        assert_eq!(
            args[args.len() - 3..],
            ["trixie", "/volume1/@sandboxes/build/rootfs", "deb http://deb.debian.org/debian trixie main"]
        );
        let mut arm = job();
        arm.architecture = "arm64".into();
        let args = mmdebstrap_args(&arm, Path::new("/f"), Path::new("/r"));
        assert!(args.iter().any(|arg| arg == "--architectures=arm64"));
        assert!(args.iter().any(|arg| arg.contains("linux-image-cloud-arm64")));
    }

    #[test]
    fn the_guest_mounts_its_disks_by_label_and_starts_the_tools_from_theirs() {
        let files = guest_files();
        let file = |name: &str| files.iter().find(|(place, ..)| *place == name).unwrap().clone();
        let (_, fstab, _) = file("etc/fstab");
        assert!(
            fstab.contains("LABEL=zendiloos-root  /  ext4  rw,errors=remount-ro,x-systemd.growfs  0 1"),
            "{fstab}"
        );
        assert!(fstab.contains("LABEL=zendiloos-tools  /opt/zendiloos-guest  ext4  ro,nofail"), "{fstab}");
        assert!(fstab.contains("workspace  /workspace  virtiofs"), "{fstab}");
        let (_, unit, _) = file("etc/systemd/system/zendiloos-guest.service");
        assert!(unit.contains("ExecStart=/opt/zendiloos-guest/zendiloos-sandbox-guest\n"), "{unit}");
        assert!(unit.contains("RequiresMountsFor=/opt/zendiloos-guest\n"), "{unit}");
        let (_, sudo, mode) = file("etc/sudoers.d/zendiloos");
        assert_eq!(mode, 0o440);
        assert!(sudo.contains("agent ALL=(ALL) NOPASSWD:ALL\n") && sudo.contains("Defaults umask=0007\n"));
        assert!(file("etc/profile.d/zendiloos-umask.sh").1.contains("umask 0007\n"));
        assert!(file("etc/initramfs-tools/modules").1.ends_with("virtio_blk\n"));
        assert!(file("etc/resolv.conf").1.ends_with("nameserver 127.0.0.1\n"), "never the NAS's resolver");
        assert!(
            file("etc/systemd/system/docker.service.d/zendiloos.conf")
                .1
                .contains("After=zendiloos-guest.service")
        );

        let folder = tempfile::tempdir().unwrap();
        write_guest_files(folder.path()).unwrap();
        let sudoers = fs::metadata(folder.path().join("etc/sudoers.d/zendiloos")).unwrap();
        assert_eq!(sudoers.permissions().mode() & 0o7777, 0o440);
        assert!(
            folder.path().join("opt/zendiloos-guest").is_dir() && folder.path().join("workspace").is_dir()
        );
        // Again: what was there is written anew.
        write_guest_files(folder.path()).unwrap();
    }

    #[test]
    fn the_kernel_is_found_by_name_in_the_trees_boot() {
        let boot = tempfile::tempdir().unwrap();
        let b = boot.path();
        for name in [
            "vmlinuz-6.12.9+deb13-cloud-amd64",
            "initrd.img-6.12.9+deb13-cloud-amd64",
            "vmlinuz-6.12.57+deb13-cloud-amd64",
            "initrd.img-6.12.57+deb13-cloud-amd64",
            "vmlinuz-6.13.1-cloud-amd64",
            "config-6.12.57+deb13-cloud-amd64",
        ] {
            fs::write(b.join(name), name).unwrap();
        }
        let (version, kernel, initrd) = kernel_in(b).unwrap();
        assert_eq!(version, "6.12.57+deb13-cloud-amd64", "the newest with an initramfs");
        assert_eq!(
            (kernel.file_name().unwrap(), initrd.file_name().unwrap()),
            (
                OsStr::new("vmlinuz-6.12.57+deb13-cloud-amd64"),
                OsStr::new("initrd.img-6.12.57+deb13-cloud-amd64")
            )
        );

        let out = tempfile::tempdir().unwrap();
        copy_out(&kernel, &out.path().join("vmlinuz")).unwrap();
        assert_eq!(
            fs::read_to_string(out.path().join("vmlinuz")).unwrap(),
            "vmlinuz-6.12.57+deb13-cloud-amd64"
        );
        // Never through a link: one could lead out of the tree.
        std::os::unix::fs::symlink("/etc/hostname", b.join("link")).unwrap();
        assert!(copy_out(&b.join("link"), &out.path().join("initrd.img")).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(kernel_in(empty.path()).is_err());
    }
}
