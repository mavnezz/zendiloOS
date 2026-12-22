//! A sandbox's life on the host (docs/architecture.md, 4.17): made with its
//! QEMU's account, disks, kernel and domain; started with its run
//! directory, pin, virtiofsd and the tools disk of this release; stopped,
//! reset and removed; started with the machine once a boot; its use, its
//! terminal's channel and its serial log for zendiloosd.
//!
//! Every domain is named `zendiloos-sandbox-<id>`, its XML built here from
//! the checked [`SandboxSpec`] and kept with the spec in
//! `/etc/zendiloos/sandboxes`, so the agent can start it again by itself.

use std::os::fd::OwnedFd;

use zendiloos_agent_proto::{
    ARCHITECTURE, CheckpointWhy, SANDBOX_NAS_RESERVE, SandboxGuestConfig, SandboxId, SandboxKept,
    SandboxShare, SandboxSpec, SandboxStorage,
};

use super::domain_xml::{Places, domain_xml, tools_in};
use super::run::{FilesJob, PinJob, UpJob, run_directory};
use super::units::{
    FolderUnit, down_unit_args, folder_unit, folder_unit_args, home_mkfs_args, run_unit, run_unit_args,
};
use super::*;
use crate::accounts::FILES_GROUP;
use crate::passwd;

/// libvirt's client with its fixed connection.
const CONNECT: [&str; 2] = ["--connect", "qemu:///system"];
/// What a guest is given to shut down before its domain is destroyed.
const STOP_WAIT: Duration = Duration::from_secs(60);
/// What libvirt calls a domain that runs in some way.
const ON: [&str; 6] = ["running", "idle", "blocked", "paused", "in shutdown", "pmsuspended"];
/// The most of a serial log handed on: its end.
const MAX_LOG: u64 = 64 * 1024;
/// Most of `/proc/spl/kstat/zfs/arcstats` read.
const MAX_ARCSTATS: u64 = 64 * 1024;
/// How long a sandbox's zvol's device is waited for, at most: a clone's
/// came more than a minute late on the nested CI machine.
const DEVICE_WAIT: Duration = Duration::from_secs(180);

fn virsh<'a>(args: &[&'a str]) -> Vec<&'a str> {
    CONNECT.iter().copied().chain(args.iter().copied()).collect()
}

/// The QEMU account's numbers: its UID and its own group, the domain's DAC
/// label.
#[derive(Debug, Clone, Copy)]
pub(super) struct QemuIds {
    uid: u32,
    group: u32,
}

/// The boot the sandboxes started with the machine in, and those still to
/// start.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    boot: String,
    pending: Vec<SandboxId>,
}

/// Whether a sandbox of `wanted` bytes may start: what the running domains
/// were given (`given`), it, and the NAS's reserve (2 GiB and ZFS's least
/// cache, `arc_min`) within the machine's memory (`total`).
pub(crate) fn memory_fits(total: u64, arc_min: u64, given: u64, wanted: u64) -> bool {
    given.saturating_add(wanted).saturating_add(SANDBOX_NAS_RESERVE).saturating_add(arc_min) <= total
}

/// ZFS's least cache, `c_min` of its statistics, in bytes.
pub(crate) fn arc_min(arcstats: &str) -> u64 {
    arcstats
        .lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("c_min")).then(|| words.nth(1)?.parse().ok()).flatten()
        })
        .unwrap_or(0)
}

/// What every domain `virsh domstats --balloon` lists was given, in bytes.
pub(crate) fn given_bytes(domstats: &str) -> u64 {
    domstats
        .lines()
        .filter_map(|line| line.trim().strip_prefix("balloon.maximum="))
        .filter_map(|kib| kib.trim().parse::<u64>().ok())
        .map(|kib| kib.saturating_mul(1024))
        .sum()
}

/// The lines of `virsh list --all` of sandboxes' domains alone.
pub(crate) fn sandbox_lines(list: &str) -> String {
    list.lines()
        .filter(|line| line.split_whitespace().nth(1).and_then(SandboxId::of_domain).is_some())
        .map(|line| format!("{line}\n"))
        .collect()
}

/// `domstats`' blocks of sandboxes' domains alone.
pub(crate) fn sandbox_blocks(text: &str) -> String {
    let mut kept = String::new();
    let mut keep = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Domain: '") {
            keep = rest.strip_suffix('\'').and_then(SandboxId::of_domain).is_some();
        }
        if keep {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// A serial log as the page shows it: printable, the terminal's escapes
/// left out, `\r` dropped.
pub(crate) fn printable_log(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                // CSI: ESC [ … a letter; others: ESC and one more.
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if next.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The tools disk of this release: `tools-<version>.img`, the version's
/// characters other than letters, digits, `.`, `+`, `~` and `-` as `_`.
pub(crate) fn tools_name(version: &str) -> String {
    let version: String = version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '~' | '-') { c } else { '_' })
        .collect();
    format!("tools-{version}.img")
}

impl Sandboxes {
    /// `/etc/zendiloos/sandboxes/zendiloos-sandbox-<id>.<extension>`.
    fn kept(&self, id: &SandboxId, extension: &str) -> PathBuf {
        self.paths.domains.join(format!("{}.{extension}", id.domain()))
    }

    /// The sandbox's own folder on the storage, with its kernel.
    fn own_folder(&self, storage: &SandboxStorage, id: &SandboxId) -> PathBuf {
        sandboxes_root(&self.host, storage.volume).join(id.as_str())
    }

    fn tools_image(&self, storage: &SandboxStorage) -> PathBuf {
        sandboxes_root(&self.host, storage.volume).join(tools_name(crate::VERSION))
    }

    fn dataset(storage: &SandboxStorage) -> String {
        format!("{}/{SANDBOXES_DATASET}", storage.pool.as_str())
    }

    /// The spec kept as the sandbox was defined last.
    fn kept_spec(&self, id: &SandboxId) -> Option<SandboxSpec> {
        let text = fs::read(self.kept(id, "json")).ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// What libvirt says the domain does; none if it is not defined.
    pub(super) async fn domain_state(&self, id: &SandboxId) -> Result<Option<String>, OperationError> {
        if !self.tools.virsh.exists() {
            return Ok(None);
        }
        let domain = id.domain();
        let output = zendiloos_exec::run(&self.tools.run_virsh, virsh(&["domstate", &domain]), QUICK).await?;
        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()));
        }
        let listed =
            zendiloos_exec::run(&self.tools.run_virsh, virsh(&["list", "--all", "--name"]), QUICK).await?;
        if !listed.status.success() {
            return Err(OperationError::Failed(format!(
                "libvirt does not say what {domain} does: {}",
                listed.stderr.trim()
            )));
        }
        if String::from_utf8_lossy(&listed.stdout).lines().any(|name| name.trim() == domain) {
            return Err(OperationError::Failed(format!(
                "libvirt does not say what {domain} does: {}",
                output.stderr.trim()
            )));
        }
        Ok(None)
    }

    pub(super) async fn is_on(&self, id: &SandboxId) -> Result<bool, OperationError> {
        Ok(self.domain_state(id).await?.is_some_and(|state| ON.contains(&state.as_str())))
    }

    /// The storage of `storage`, mounted: a sandbox's disks and kernel are
    /// there, and libvirt is not bound to it.
    pub(super) fn mounted_storage(&self, storage: &SandboxStorage) -> Result<PathBuf, OperationError> {
        self.storage_is(&storage.pool, storage.volume)?;
        let root = sandboxes_root(&self.host, storage.volume);
        if self.host.share_mounts && crate::app_shares::open_mounted(&root).is_err() {
            return Err(refused(format!(
                "the sandboxes' storage is not mounted at {}: is its pool {} imported?",
                root.display(),
                storage.pool.as_str()
            )));
        }
        Ok(root)
    }

    async fn read_accounts(&self) -> Result<(String, String), OperationError> {
        let read =
            |path: &Path| fs::read_to_string(path).map_err(|e| OperationError::Read(path.to_owned(), e));
        Ok((read(&self.accounts.passwd)?, read(&self.accounts.group)?))
    }

    /// The sandbox's QEMU account `zdl-sbx-<id>`, made where it is missing:
    /// a system account in `kvm` (`/dev/kvm`), with a group of its own it is
    /// a member of, which its domain's label names: what libvirt makes or
    /// gives the domain is that group's, never `kvm`'s, which every QEMU is
    /// in.
    pub(super) async fn qemu_account(&self, id: &SandboxId) -> Result<QemuIds, OperationError> {
        let name = id.account();
        let (passwd_text, group_text) = self.read_accounts().await?;
        if passwd::group_id(&group_text, &name).is_none() {
            self.tools.etc.shadow_tool(&self.tools.groupadd, &["--system", "--", &name]).await?;
        }
        if passwd::lookup(&passwd_text, &name).is_none() {
            let args = [
                "--system",
                "--no-log-init",
                "--no-create-home",
                "--home-dir",
                "/nonexistent",
                "--shell",
                "/usr/sbin/nologin",
                "--comment",
                "zendiloOS sandbox",
                "--gid",
                "kvm",
                "--groups",
                &name,
                "--",
                &name,
            ];
            self.tools.etc.shadow_tool(&self.tools.useradd, &args).await?;
        }
        let (passwd_text, group_text) = self.read_accounts().await?;
        let missing = |what: &str| OperationError::Failed(format!("{what} is missing after it was made"));
        let (uid, _) = passwd::lookup(&passwd_text, &name).ok_or_else(|| missing(&name))?;
        let group = passwd::group_id(&group_text, &name).ok_or_else(|| missing(&name))?;
        if !passwd::members(&group_text, &name).contains(&name.as_str()) {
            return Err(OperationError::Failed(format!("{name} is not in its own group")));
        }
        Ok(QemuIds { uid, group })
    }

    /// The sandbox's QEMU account and its group go; gone already is no
    /// failure.
    async fn remove_qemu_account(&self, id: &SandboxId) -> Result<(), OperationError> {
        let name = id.account();
        let (passwd_text, _) = self.read_accounts().await?;
        if passwd::lookup(&passwd_text, &name).is_some() {
            self.tools.etc.shadow_tool(&self.tools.userdel, &["--", &name]).await?;
        }
        // userdel may have taken the group of the account's name along.
        let (_, group_text) = self.read_accounts().await?;
        if passwd::group_id(&group_text, &name).is_some() {
            self.tools.etc.shadow_tool(&self.tools.groupdel, &["--", &name]).await?;
        }
        Ok(())
    }

    /// Runs this binary as `sandbox-files` in a unit that may write the
    /// storage's folder alone.
    async fn files_unit(&self, root: &Path, job: &FilesJob, what: &str) -> Result<(), OperationError> {
        let agent = self.host.agent.to_string_lossy().into_owned();
        let writable = format!("--property=ReadWritePaths={}", root.display());
        let description = format!("--description=zendiloOS: {what}");
        let hex = encode(job);
        let mut args = vec!["--wait", "--pipe", "--collect", "--quiet", description.as_str()];
        args.extend(crate::volumes::SANDBOX);
        args.extend([
            writable.as_str(),
            "--property=CapabilityBoundingSet=",
            agent.as_str(),
            "sandbox-files",
            &hex,
        ]);
        run(&self.tools.systemd_run, &args, SLOW).await
    }

    /// The sandbox's own kernel and initramfs, copied from its base.
    pub(super) async fn copy_kernel(&self, spec: &SandboxSpec, root: &Path) -> Result<(), OperationError> {
        let job = FilesJob::Kernel {
            from: root.join(spec.base.name()),
            to: self.own_folder(&spec.storage, &spec.id),
        };
        self.files_unit(root, &job, "the kernel of a sandbox").await
    }

    /// The tools disk of this release, made where it is missing.
    pub(super) async fn tools_disk(
        &self,
        storage: &SandboxStorage,
        root: &Path,
    ) -> Result<PathBuf, OperationError> {
        let image = self.tools_image(storage);
        if image.is_file() {
            return Ok(image);
        }
        if !self.paths.guest_files.join(zendiloos_agent_proto::SANDBOX_GUEST_PROGRAM).is_file() {
            return Err(refused(format!(
                "the guest tools are missing in {}: this build of zendiloOS brings none",
                self.paths.guest_files.display()
            )));
        }
        let job = FilesJob::Tools {
            source: self.paths.guest_files.clone(),
            image: image.clone(),
            mkfs: self.tools.mkfs_ext4.clone(),
        };
        self.files_unit(root, &job, "the guest tools' disk of sandboxes").await?;
        Ok(image)
    }

    /// The XML of a domain as it runs, not as it was defined last: what it
    /// started with. None where libvirt does not say.
    async fn running_xml(&self, id: &SandboxId) -> Option<String> {
        let domain = id.domain();
        let output =
            zendiloos_exec::run(&self.tools.run_virsh, virsh(&["dumpxml", &domain]), QUICK).await.ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Tools disks of earlier releases no running sandbox uses any more go:
    /// neither as it runs (an edit after an update points its kept XML at
    /// this release's already) nor as it was defined last. Where libvirt
    /// does not say what one runs with, all stay.
    async fn forget_old_tools(&self, storage: &SandboxStorage) {
        let root = sandboxes_root(&self.host, storage.volume);
        let current = tools_name(crate::VERSION);
        let Ok(entries) = fs::read_dir(&root) else { return };
        let old: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                    name.starts_with("tools-") && name.ends_with(".img") && name != current
                })
            })
            .collect();
        if old.is_empty() {
            return;
        }
        let mut used = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.paths.domains) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(id) = name.strip_suffix(".xml").and_then(SandboxId::of_domain) else { continue };
                if !self.is_on(&id).await.unwrap_or(true) {
                    continue;
                }
                if let Ok(xml) = fs::read_to_string(entry.path()) {
                    used.extend(tools_in(&xml).map(PathBuf::from));
                }
                match self.running_xml(&id).await {
                    Some(xml) => used.extend(tools_in(&xml).map(PathBuf::from)),
                    None => return,
                }
            }
        }
        let unused: Vec<PathBuf> = old.into_iter().filter(|path| !used.contains(path)).collect();
        if let Err(error) = self.remove_paths(&root, &unused, "old guest tools of sandboxes").await {
            tracing::warn!(%error, "sandboxes: older tools disks stay until the next start or stop");
        }
    }

    /// Removes `paths` below `root` with `rm` in a unit that may write only
    /// that folder.
    async fn remove_paths(&self, root: &Path, paths: &[PathBuf], what: &str) -> Result<(), OperationError> {
        let paths: Vec<PathBuf> =
            paths.iter().filter(|path| fs::symlink_metadata(path).is_ok()).cloned().collect();
        if paths.is_empty() {
            return Ok(());
        }
        let rm = self.tools.rm.to_string_lossy().into_owned();
        let writable = format!("--property=ReadWritePaths={}", root.display());
        let description = format!("--description=zendiloOS: remove {what}");
        let listed: Vec<String> = paths.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        let mut args = vec!["--wait", "--pipe", "--collect", "--quiet", description.as_str()];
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
        args.extend(listed.iter().map(String::as_str));
        run(&self.tools.systemd_run, &args, QUICK).await
    }

    /// Defines the domain from `spec` and keeps it with the spec and its
    /// autostart mark.
    pub(super) async fn define_domain(&self, spec: &SandboxSpec, ids: QemuIds) -> Result<(), OperationError> {
        let root = sandboxes_root(&self.host, spec.storage.volume);
        let own = self.own_folder(&spec.storage, &spec.id);
        let places = Places {
            zvols: self.paths.zvols.clone(),
            kernel: own.join("vmlinuz"),
            initrd: own.join("initrd.img"),
            tools: root.join(tools_name(crate::VERSION)),
            run: run_directory(&self.paths.run, &spec.id),
            emulator: self.tools.qemu.clone(),
            qboot: self.paths.qboot.clone(),
            uid: ids.uid,
            gid: ids.group,
            architecture: ARCHITECTURE,
            virtualization: self.cpu_facts().1,
        };
        let xml = domain_xml(spec, &places);
        fs::create_dir_all(&self.paths.domains)
            .map_err(|e| OperationError::Write(self.paths.domains.clone(), e))?;
        let file = self.kept(&spec.id, "xml");
        let new = self.kept(&spec.id, "xml.new");
        crate::durable::replace(&new, xml.as_bytes())?;
        let path = new.to_string_lossy().into_owned();
        // Not `--validate`: libvirt's schema still holds cgroup v1's range of
        // 100 to 1000 for `<blkiotune><weight>`, while it writes the weight
        // as cgroup v2's `io.weight` (1 to 10 000, 100 by default), where a
        // sandbox's 50 belongs. libvirt reads the XML strictly all the same.
        if let Err(error) = run(&self.tools.run_virsh, &virsh(&["define", &path]), QUICK).await {
            let _ = fs::remove_file(&new);
            return Err(error);
        }
        fs::rename(&new, &file).map_err(|e| OperationError::Write(file.clone(), e))?;
        let json = serde_json::to_vec(spec).map_err(|e| OperationError::Failed(e.to_string()))?;
        crate::durable::replace(&self.kept(&spec.id, "json"), &json)?;
        let marker = self.kept(&spec.id, "autostart");
        if spec.autostart {
            crate::durable::replace(&marker, b"")?;
        } else {
            remove_if_there(&marker)?;
        }
        Ok(())
    }

    /// The sandbox's system disk: a clone of its base's `@ready` (devices
    /// only, no partitions on the host), grown to its size, in one `zfs
    /// clone`. Not grown by a `zfs set volsize` after it: a `volmode` given
    /// with a clone has ZFS make its device again in the background, and a
    /// `zfs set volsize` while it does holds the zvol, so that ZFS fails to
    /// make the device and never tries again (seen on the nested CI machine).
    async fn clone_system(&self, spec: &SandboxSpec) -> Result<(), OperationError> {
        let dataset = Self::dataset(&spec.storage);
        let origin = format!("{dataset}/{}@ready", spec.base.name());
        let system = format!("{dataset}/{}", spec.id.system_disk());
        let size = format!("volsize={}G", spec.system_gib);
        let args = [
            "clone",
            "-o",
            &size,
            "-o",
            "volmode=dev",
            "-o",
            "compression=lz4",
            origin.as_str(),
            system.as_str(),
        ];
        run(&self.tools.zfs, &args, QUICK).await?;
        // libvirt wants its device there.
        self.zvol_device_within(&system, DEVICE_WAIT).await.map(drop)
    }

    /// The base is there to clone: its `@ready` and its kernel.
    pub(super) async fn require_base(&self, spec: &SandboxSpec, root: &Path) -> Result<(), OperationError> {
        let ready = self
            .bases(&spec.storage)
            .await?
            .unwrap_or_default()
            .into_iter()
            .any(|facts| facts.base == spec.base && facts.ready);
        if !ready || !root.join(spec.base.name()).join("vmlinuz").is_file() {
            return Err(refused(format!("the base image {} is not ready", spec.base.name())));
        }
        Ok(())
    }

    /// Makes a sandbox ([`Request::CreateSandbox`]); what it made goes again
    /// when a step fails.
    ///
    /// [`Request::CreateSandbox`]: zendiloos_agent_proto::Request::CreateSandbox
    pub(crate) async fn create_sandbox(&self, spec: &SandboxSpec) -> Result<Response, OperationError> {
        let lock = self.changes_of(spec.id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        let root = self.mounted_storage(&spec.storage)?;
        self.require_base(spec, &root).await?;
        let dataset = Self::dataset(&spec.storage);
        let system = format!("{dataset}/{}", spec.id.system_disk());
        let home = format!("{dataset}/{}", spec.id.home_disk());
        if self.domain_state(&spec.id).await?.is_some()
            || self.exists(&system).await?
            || self.exists(&home).await?
        {
            return Err(refused(format!("the sandbox {} is there already", spec.id.as_str())));
        }
        let made = async {
            let ids = self.qemu_account(&spec.id).await?;
            self.clone_system(spec).await?;
            let size = format!("{}G", spec.home_gib);
            let args = [
                "create",
                "-s",
                "-V",
                &size,
                "-o",
                "volblocksize=16k",
                "-o",
                "compression=lz4",
                "-o",
                "volmode=dev",
                &home,
            ];
            run(&self.tools.zfs, &args, QUICK).await?;
            let device = self.zvol_device_within(&home, DEVICE_WAIT).await?;
            let mkfs = home_mkfs_args(&self.tools.mkfs_ext4, &device);
            let mkfs: Vec<&str> = mkfs.iter().map(String::as_str).collect();
            run(&self.tools.systemd_run, &mkfs, SLOW).await?;
            self.copy_kernel(spec, &root).await?;
            self.define_domain(spec, ids).await
        }
        .await;
        if let Err(error) = made {
            tracing::warn!(%error, sandbox = spec.id.as_str(), "sandboxes: a sandbox could not be made; what it got goes");
            if let Err(again) = self.remove_inner(&spec.id, &spec.storage, false).await {
                tracing::warn!(%again, sandbox = spec.id.as_str(), "sandboxes: what a failed making left stays");
            }
            return Err(error);
        }
        Ok(Response::Done)
    }

    /// Defines a sandbox anew ([`Request::DefineSandbox`]): its settings for
    /// its next start; its disks grow while it is stopped.
    ///
    /// [`Request::DefineSandbox`]: zendiloos_agent_proto::Request::DefineSandbox
    pub(crate) async fn define_sandbox(&self, spec: &SandboxSpec) -> Result<Response, OperationError> {
        let lock = self.changes_of(spec.id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        if self.domain_state(&spec.id).await?.is_none() && self.kept_spec(&spec.id).is_none() {
            return Err(refused(format!("there is no sandbox {}", spec.id.as_str())));
        }
        let running = self.is_on(&spec.id).await?;
        let before = self.kept_spec(&spec.id);
        let resized = before.as_ref().is_some_and(|before| {
            before.system_gib != spec.system_gib
                || before.home_gib != spec.home_gib
                || before.vcpus != spec.vcpus
                || before.memory_mib != spec.memory_mib
                || before.folder != spec.folder
        });
        if running && resized {
            return Err(refused("its resources and folder change only while it is stopped"));
        }
        if !running {
            self.mounted_storage(&spec.storage)?;
            let dataset = Self::dataset(&spec.storage);
            for (zvol, gib) in
                [(spec.id.system_disk(), spec.system_gib), (spec.id.home_disk(), spec.home_gib)]
            {
                let zvol = format!("{dataset}/{zvol}");
                let wanted = u64::from(gib) << 30;
                match self.volsize(&zvol).await? {
                    Some(size) if size > wanted => {
                        return Err(refused(format!("{zvol} has {size} bytes: a disk never shrinks")));
                    }
                    Some(size) if size < wanted => {
                        run(&self.tools.zfs, &["set", &format!("volsize={gib}G"), &zvol], QUICK).await?;
                    }
                    Some(_) => {}
                    None => return Err(refused(format!("{zvol} is missing"))),
                }
            }
        }
        let ids = self.qemu_account(&spec.id).await?;
        self.define_domain(spec, ids).await?;
        Ok(Response::Done)
    }

    async fn volsize(&self, zvol: &str) -> Result<Option<u64>, OperationError> {
        let output =
            zendiloos_exec::run(&self.tools.zfs, ["get", "-H", "-p", "-o", "value", "volsize", zvol], QUICK)
                .await?;
        if !output.status.success() {
            return if self.exists(zvol).await? {
                Err(OperationError::Failed(format!("zfs failed: {}", output.stderr.trim())))
            } else {
                Ok(None)
            };
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().parse().ok())
    }

    /// What every running domain was given, the machine's memory and ZFS's
    /// least cache.
    async fn memory(&self) -> Result<(String, u64, u64, u64), OperationError> {
        let args = ["domstats", "--list-active", "--nowait", "--cpu-total", "--balloon"];
        let output = zendiloos_exec::run(&self.tools.run_virsh, virsh(&args), QUICK)
            .await?
            .success(&self.tools.run_virsh)?;
        let domstats = String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)?;
        let meminfo = fs::read_to_string(&self.paths.meminfo).unwrap_or_default();
        let mut arcstats = String::new();
        if let Ok(file) = fs::File::open(&self.paths.arcstats) {
            let _ = file.take(MAX_ARCSTATS).read_to_string(&mut arcstats);
        }
        let given = given_bytes(&domstats);
        Ok((domstats, given, crate::vms::memory_bytes(&meminfo), arc_min(&arcstats)))
    }

    /// Starts a sandbox ([`Request::StartSandbox`]).
    ///
    /// [`Request::StartSandbox`]: zendiloos_agent_proto::Request::StartSandbox
    pub(crate) async fn start_sandbox(&self, spec: &SandboxSpec) -> Result<Response, OperationError> {
        let lock = self.changes_of(spec.id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        let root = self.mounted_storage(&spec.storage)?;
        if self.is_on(&spec.id).await? {
            return Err(refused("the sandbox runs already"));
        }
        // A copy back the agent no longer waits for (it restarted while one
        // ran) would go on rewriting the folder virtiofsd serves.
        if self.undo_runs(&spec.id).await? {
            return Err(OperationError::Busy("its folder is being copied back from a checkpoint".into()));
        }
        let dataset = Self::dataset(&spec.storage);
        for zvol in [spec.id.system_disk(), spec.id.home_disk()] {
            let zvol = format!("{dataset}/{zvol}");
            if !self.exists(&zvol).await? {
                return Err(refused(format!("its disk {zvol} is missing")));
            }
            // Its device, which ZFS makes in the background after a clone,
            // a change of size or the pool's import.
            self.zvol_device_within(&zvol, DEVICE_WAIT).await?;
        }
        let own = self.own_folder(&spec.storage, &spec.id);
        if !own.join("vmlinuz").is_file() || !own.join("initrd.img").is_file() {
            self.require_base(spec, &root).await?;
            self.copy_kernel(spec, &root).await?;
        }
        let ids = self.qemu_account(&spec.id).await?;
        let (passwd_text, group_text) = self.read_accounts().await?;
        crate::accounts::require_managed(&passwd_text, &group_text, &spec.account)?;
        let (uid, _) = passwd::lookup(&passwd_text, spec.account.as_str())
            .ok_or_else(|| refused(format!("the account {} is gone", spec.account.as_str())))?;
        let files = passwd::group_id(&group_text, FILES_GROUP)
            .ok_or_else(|| OperationError::Setup(format!("group {FILES_GROUP} is missing")))?;
        let pin = spec.folder.as_ref().map(|folder| PinJob {
            share: self
                .host
                .volumes
                .join(format!("volume{}", folder.volume.get()))
                .join(folder.share.as_str()),
            path: folder.path.clone(),
        });
        if let Some(pin) = &pin
            && self.host.share_mounts
            && crate::app_shares::find(&pin.share, &pin.path)? != crate::app_shares::Found::Folder
        {
            return Err(refused(format!(
                "the folder {} of {} is missing or no folder",
                pin.path.as_str(),
                pin.share.display()
            )));
        }
        self.tools_disk(&spec.storage, &root).await?;
        let starting = crate::waiting::lock(&self.starting).await?;
        let (_, given, total, arc) = self.memory().await?;
        let wanted = u64::from(spec.memory_mib) << 20;
        if !memory_fits(total, arc, given, wanted) {
            return Err(refused(format!(
                "not enough memory: the running sandboxes and VMs were given {} MiB of {} MiB, and the NAS keeps {} MiB",
                given >> 20,
                total >> 20,
                (SANDBOX_NAS_RESERVE + arc) >> 20
            )));
        }
        // Its folder's checkpoint, before anything of the sandbox's touches
        // it: a start with the machine takes one too.
        let checkpoint = match (&spec.checkpoint, &spec.folder) {
            (Some(at), Some(folder)) if !folder.read_only => {
                let share = SandboxShare {
                    pool: at.pool.clone(),
                    volume: folder.volume,
                    share: folder.share.clone(),
                };
                Some(self.pools.checkpoint(&spec.id, &share, CheckpointWhy::Start, &at.note).await?)
            }
            _ => None,
        };
        self.stop_units(&spec.id).await;
        let started = async {
            let job = UpJob {
                id: spec.id.clone(),
                run: self.paths.run.clone(),
                group: ids.group,
                files_group: files,
                folder: pin.clone(),
                config: spec.guest.as_str().to_owned(),
            };
            let mount = spec
                .folder
                .as_ref()
                .map(|folder| crate::pools::share_unit_name(folder.volume, &folder.share));
            let args = run_unit_args(spec.id.as_str(), &self.host.agent, &encode(&job), mount.as_deref());
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            run(&self.tools.systemd_run, &args, QUICK).await?;
            if let Some(folder) = &spec.folder {
                let directory = run_directory(&self.paths.run, &spec.id);
                let qemu = spec.id.account();
                let hidden = self.pools_folders();
                let unit = FolderUnit {
                    id: spec.id.as_str(),
                    qemu_account: &qemu,
                    account: spec.account.as_str(),
                    uid,
                    files_gid: files,
                    socket: &directory.join("folder.sock"),
                    pin: &directory.join("folder"),
                    read_only: folder.read_only,
                    virtiofsd: &self.tools.virtiofsd,
                    hidden: &hidden,
                };
                let args = folder_unit_args(&unit);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                run(&self.tools.systemd_run, &args, QUICK).await?;
            }
            self.define_domain(spec, ids).await?;
            let domain = spec.id.domain();
            run(&self.tools.run_virsh, &virsh(&["start", &domain]), SLOW).await
        }
        .await;
        if let Err(error) = started {
            self.stop_units(&spec.id).await;
            return Err(error);
        }
        drop(starting);
        self.forget_old_tools(&spec.storage).await;
        Ok(Response::SandboxStarted { checkpoint })
    }

    /// The pools' folders `/volume<N>` there are now: what virtiofsd never
    /// sees.
    fn pools_folders(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(&self.host.volumes)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry.file_name().to_str().and_then(|name| name.strip_prefix("volume")).is_some_and(
                            |number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()),
                        ) && entry.file_type().is_ok_and(|kind| kind.is_dir())
                    })
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        found
    }

    /// Stops the sandbox's virtiofsd and run unit, the pin and the run
    /// directory with them, and a copy back of its folder still running;
    /// what is not there is passed by. A run directory left without its
    /// unit is cleared by `sandbox-down` in a unit with the run unit's
    /// capabilities.
    pub(super) async fn stop_units(&self, id: &SandboxId) {
        let folder = folder_unit(id.as_str());
        let units = [
            format!("{folder}.socket"),
            format!("{folder}.service"),
            run_unit(id.as_str()),
            super::undo::undo_unit(id.as_str()),
        ];
        for unit in &units {
            let _ = zendiloos_exec::run(&self.tools.systemctl, ["stop", unit.as_str()], SLOW).await;
            let _ = zendiloos_exec::run(&self.tools.systemctl, ["reset-failed", unit.as_str()], QUICK).await;
        }
        let directory = run_directory(&self.paths.run, id);
        if fs::symlink_metadata(&directory).is_ok() {
            let args = down_unit_args(id.as_str(), &self.host.agent);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(error) = run(&self.tools.systemd_run, &args, QUICK).await {
                tracing::warn!(%error, sandbox = id.as_str(), "sandboxes: what a run left stays");
            }
        }
    }

    /// Stops a sandbox ([`Request::StopSandbox`]): an ACPI shutdown, the
    /// domain destroyed a minute later (at once with `force`), then its
    /// units. With `unmark` it no longer starts with the machine.
    ///
    /// [`Request::StopSandbox`]: zendiloos_agent_proto::Request::StopSandbox
    pub(crate) async fn stop_sandbox(
        &self,
        id: &SandboxId,
        force: bool,
        unmark: bool,
    ) -> Result<Response, OperationError> {
        let lock = self.changes_of(id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        if unmark {
            remove_if_there(&self.kept(id, "autostart"))?;
        }
        self.power_off(id, force).await?;
        self.stop_units(id).await;
        if let Some(spec) = self.kept_spec(id) {
            self.forget_old_tools(&spec.storage).await;
        }
        Ok(Response::Done)
    }

    /// Lets a paused sandbox go on ([`Request::ResumeSandbox`]). One whose
    /// storage is still full is paused again at its next write.
    ///
    /// [`Request::ResumeSandbox`]: zendiloos_agent_proto::Request::ResumeSandbox
    pub(crate) async fn resume_sandbox(&self, id: &SandboxId) -> Result<Response, OperationError> {
        let lock = self.changes_of(id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        if self.domain_state(id).await?.as_deref() != Some("paused") {
            return Err(refused("the sandbox is not paused"));
        }
        run(&self.tools.run_virsh, &virsh(&["resume", &id.domain()]), QUICK).await?;
        Ok(Response::Done)
    }

    /// The domain shut down, or destroyed after [`STOP_WAIT`] (at once with
    /// `force`).
    async fn power_off(&self, id: &SandboxId, force: bool) -> Result<(), OperationError> {
        if !self.is_on(id).await? {
            return Ok(());
        }
        let domain = id.domain();
        if !force {
            let output = zendiloos_exec::run(
                &self.tools.run_virsh,
                virsh(&["shutdown", "--mode", "acpi", &domain]),
                QUICK,
            )
            .await?;
            if output.status.success() {
                let until = Instant::now() + STOP_WAIT;
                while Instant::now() < until {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if !self.is_on(id).await? {
                        return Ok(());
                    }
                }
                tracing::info!(
                    sandbox = id.as_str(),
                    "sandboxes: the guest did not shut down within a minute"
                );
            }
        }
        let output = zendiloos_exec::run(&self.tools.run_virsh, virsh(&["destroy", &domain]), SLOW).await?;
        if !output.status.success() && self.is_on(id).await? {
            return Err(OperationError::Failed(format!("virsh failed: {}", output.stderr.trim())));
        }
        Ok(())
    }

    /// Gives a stopped sandbox a new system disk ([`Request::ResetSandboxSystem`]).
    ///
    /// [`Request::ResetSandboxSystem`]: zendiloos_agent_proto::Request::ResetSandboxSystem
    pub(crate) async fn reset_sandbox(&self, spec: &SandboxSpec) -> Result<Response, OperationError> {
        let lock = self.changes_of(spec.id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        let root = self.mounted_storage(&spec.storage)?;
        if self.is_on(&spec.id).await? {
            return Err(refused("the sandbox runs: stop it first"));
        }
        self.require_base(spec, &root).await?;
        let system = format!("{}/{}", Self::dataset(&spec.storage), spec.id.system_disk());
        self.destroy(&system).await?;
        self.clone_system(spec).await?;
        self.copy_kernel(spec, &root).await?;
        let ids = self.qemu_account(&spec.id).await?;
        self.define_domain(spec, ids).await?;
        Ok(Response::Done)
    }

    /// Removes a sandbox ([`Request::RemoveSandbox`]).
    ///
    /// [`Request::RemoveSandbox`]: zendiloos_agent_proto::Request::RemoveSandbox
    pub(crate) async fn remove_sandbox(
        &self,
        id: &SandboxId,
        storage: &SandboxStorage,
        pool_gone: bool,
    ) -> Result<Response, OperationError> {
        let lock = self.changes_of(id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.remove_inner(id, storage, pool_gone).await?;
        Ok(Response::Done)
    }

    /// What [`Sandboxes::remove_sandbox`] does, with the sandbox's lock held.
    async fn remove_inner(
        &self,
        id: &SandboxId,
        storage: &SandboxStorage,
        pool_gone: bool,
    ) -> Result<(), OperationError> {
        let dataset = Self::dataset(storage);
        let disks = [id.system_disk(), id.home_disk()].map(|zvol| format!("{dataset}/{zvol}"));
        // Before anything goes: disks nobody can look at now would stay
        // with nothing left that names them.
        if pool_gone {
            self.require_gone(&storage.pool).await?;
        } else {
            for disk in &disks {
                self.exists(disk).await?;
            }
        }
        if self.tools.virsh.exists() && self.domain_state(id).await?.is_some() {
            self.power_off(id, true).await?;
            run(&self.tools.run_virsh, &virsh(&["undefine", &id.domain()]), QUICK).await?;
        }
        self.stop_units(id).await;
        if !pool_gone {
            for disk in &disks {
                self.destroy(disk).await?;
            }
            let root = sandboxes_root(&self.host, storage.volume);
            self.remove_paths(&root, &[self.own_folder(storage, id)], "a sandbox's kernel").await?;
        }
        self.remove_qemu_account(id).await?;
        for extension in ["xml.new", "autostart", "json", "xml"] {
            remove_if_there(&self.kept(id, extension))?;
        }
        Ok(())
    }

    /// What the sandboxes do and use ([`Request::SandboxStats`]).
    ///
    /// [`Request::SandboxStats`]: zendiloos_agent_proto::Request::SandboxStats
    pub(crate) async fn sandbox_stats(&self) -> Result<Response, OperationError> {
        let meminfo = fs::read_to_string(&self.paths.meminfo).unwrap_or_default();
        if !self.tools.virsh.exists() || !self.tools.libvirtd.exists() {
            return Ok(Response::SandboxStats {
                virsh_list: String::new(),
                domstats: String::new(),
                given_bytes: 0,
                memory_bytes: crate::vms::memory_bytes(&meminfo),
                arc_min_bytes: 0,
                kept: self.kept_facts(),
            });
        }
        let output = zendiloos_exec::run(&self.tools.run_virsh, virsh(&["list", "--all"]), QUICK)
            .await?
            .success(&self.tools.run_virsh)?;
        let list = String::from_utf8(output.stdout).map_err(|_| OperationError::NotUtf8)?;
        let (domstats, given, total, arc) = self.memory().await?;
        Ok(Response::SandboxStats {
            virsh_list: sandbox_lines(&list),
            domstats: sandbox_blocks(&domstats),
            given_bytes: given,
            memory_bytes: total,
            arc_min_bytes: arc,
            kept: self.kept_facts(),
        })
    }

    /// The sandboxes kept, by their specs.
    fn kept_facts(&self) -> Vec<SandboxKept> {
        let named = |spec: &SandboxSpec| {
            let guest: serde_json::Value = serde_json::from_str(spec.guest.as_str()).ok()?;
            guest.get("name")?.as_str().map(str::to_owned)
        };
        self.kept_sandboxes()
            .iter()
            .filter_map(|id| self.kept_spec(id))
            .map(|spec| SandboxKept { name: named(&spec), cid: spec.cid, id: spec.id })
            .collect()
    }

    /// Connects to a running sandbox's terminal channel. The socket is
    /// libvirt's, root's (never labelled for the sandbox's QEMU), in the
    /// run directory, which is root's too: no QEMU can put anything there.
    /// It is opened without following a link all the same, must be a
    /// socket, and is connected to as the very file looked at.
    pub(crate) async fn open_terminal(&self, id: &SandboxId) -> Result<(Response, OwnedFd), OperationError> {
        use rustix::fs::{FileType, Mode, OFlags};

        let path = run_directory(&self.paths.run, id).join("term.sock");
        let opened =
            rustix::fs::open(&path, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty());
        let handle = match opened {
            Ok(handle) => handle,
            Err(rustix::io::Errno::NOENT) => return Err(refused("the sandbox is not running")),
            Err(error) => return Err(OperationError::Read(path, error.into())),
        };
        let stat = rustix::fs::fstat(&handle).map_err(|e| OperationError::Read(path.clone(), e.into()))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Socket {
            return Err(refused(format!("{} is no socket", path.display())));
        }
        let through = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&handle));
        let stream = tokio::time::timeout(Duration::from_secs(10), tokio::net::UnixStream::connect(&through))
            .await
            .map_err(|_| OperationError::Failed("the terminal's channel did not answer".into()))?
            .map_err(|error| {
                OperationError::Failed(format!("cannot reach the terminal's channel: {error}"))
            })?;
        let stream = stream.into_std().map_err(|e| OperationError::Failed(format!("the terminal: {e}")))?;
        stream.set_nonblocking(false).map_err(|e| OperationError::Failed(format!("the terminal: {e}")))?;
        Ok((Response::SandboxTerminal {}, OwnedFd::from(stream)))
    }

    /// The end of the sandbox's serial log, printable.
    pub(crate) fn serial_log(&self, id: &SandboxId) -> Result<Response, OperationError> {
        use std::io::{Seek, SeekFrom};
        use std::os::unix::fs::OpenOptionsExt;

        let path = run_directory(&self.paths.run, id).join("serial.log");
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let mut file = match fs::OpenOptions::new().read(true).custom_flags(flags.bits() as i32).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Response::SandboxSerialLog { text: String::new() });
            }
            Err(error) => return Err(OperationError::Read(path, error)),
        };
        let metadata = file.metadata().map_err(|e| OperationError::Read(path.clone(), e))?;
        if !metadata.is_file() {
            return Err(refused(format!("{} is no file", path.display())));
        }
        let from = metadata.len().saturating_sub(MAX_LOG);
        file.seek(SeekFrom::Start(from)).map_err(|e| OperationError::Read(path.clone(), e))?;
        let mut bytes = Vec::new();
        file.take(MAX_LOG).read_to_end(&mut bytes).map_err(|e| OperationError::Read(path, e))?;
        Ok(Response::SandboxSerialLog { text: printable_log(&bytes) })
    }

    /// Once a boot, as the agent first starts in it: every sandbox marked to
    /// start with the machine is started as any start is (its memory
    /// reckoned, its folder pinned). The boot is recorded with those still
    /// to start, so a restart of the agent goes on with the rest and
    /// starts none twice. zendiloosd tells the relay as it sees them run.
    pub(crate) async fn start_with_machine(&self) {
        let Ok(boot) = fs::read_to_string(&self.paths.boot_id) else { return };
        let boot = boot.trim().to_owned();
        let last: Option<Started> =
            fs::read(&self.paths.started).ok().and_then(|text| serde_json::from_slice(&text).ok());
        let mut started = match last {
            Some(started) if started.boot == boot => started,
            _ => {
                let pending = if self.missing().is_empty() { self.marked_to_start() } else { Vec::new() };
                Started { boot, pending }
            }
        };
        if !self.record_started(&started) {
            return;
        }
        while let Some(id) = started.pending.first().cloned() {
            match self.kept_spec(&id) {
                Some(spec) => match self.start_sandbox(&self.in_time_zone(spec)).await {
                    Ok(_) => tracing::info!(
                        sandbox = id.as_str(),
                        "sandboxes: the sandbox started with the machine"
                    ),
                    Err(error) => tracing::error!(
                        %error,
                        sandbox = id.as_str(),
                        "sandboxes: a sandbox that starts with the machine did not start"
                    ),
                },
                None => tracing::error!(
                    sandbox = id.as_str(),
                    "sandboxes: its settings are not kept; it did not start"
                ),
            }
            started.pending.remove(0);
            if !self.record_started(&started) {
                return;
            }
        }
    }

    /// `spec` with the NAS's time zone as it is now in the guest's
    /// configuration: as kept, it has the one of the last start or change
    /// zendiloosd asked for. As it is where the zone cannot be said.
    fn in_time_zone(&self, spec: SandboxSpec) -> SandboxSpec {
        let guest = || {
            let target = fs::read_link(&self.paths.localtime).ok()?;
            let zone = target.to_str()?.split_once("zoneinfo/")?.1.to_owned();
            let part = |part: &str| {
                part.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
            };
            if zone.len() > 64 || !zone.split('/').all(part) {
                return None;
            }
            let mut guest: serde_json::Value = serde_json::from_str(spec.guest.as_str()).ok()?;
            *guest.get_mut("time_zone")? = zone.into();
            SandboxGuestConfig::parse(&guest.to_string()).ok()
        };
        match guest() {
            Some(guest) => SandboxSpec { guest, ..spec },
            None => spec,
        }
    }

    fn marked_to_start(&self) -> Vec<SandboxId> {
        self.kept_with("autostart")
    }

    /// The sandboxes whose settings are kept.
    pub(super) fn kept_sandboxes(&self) -> Vec<SandboxId> {
        self.kept_with("json")
    }

    /// The sandboxes with a kept file of this extension.
    fn kept_with(&self, extension: &str) -> Vec<SandboxId> {
        let mut ids: Vec<SandboxId> = fs::read_dir(&self.paths.domains)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        SandboxId::of_domain(name.strip_suffix(extension)?.strip_suffix('.')?)
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids
    }

    fn record_started(&self, started: &Started) -> bool {
        let written = serde_json::to_vec(started)
            .map_err(|e| OperationError::Failed(e.to_string()))
            .and_then(|json| crate::durable::replace(&self.paths.started, &json));
        if let Err(error) = written {
            tracing::error!(%error, "sandboxes: the boot is not recorded; no sandbox starts with the machine");
            return false;
        }
        true
    }
}

/// Removes `file`; one that is not there is no failure.
fn remove_if_there(file: &Path) -> Result<(), OperationError> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(OperationError::Write(file.to_owned(), error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_leaves_the_nas_two_gib_and_zfs_its_least_cache() {
        let gib = 1_u64 << 30;
        // 16 GiB, 1 GiB for ZFS, 2 for the NAS: 13 to give.
        assert!(memory_fits(16 * gib, gib, 9 * gib, 4 * gib));
        assert!(!memory_fits(16 * gib, gib, 9 * gib + 1, 4 * gib));
        assert!(!memory_fits(4 * gib, 0, 0, 4 * gib));
        assert!(!memory_fits(0, u64::MAX, u64::MAX, u64::MAX), "never overflows into a yes");
        assert_eq!(arc_min("name type data\nc 4 8000\nc_min 4 1048576000\nc_max 4 9\n"), 1_048_576_000);
        assert_eq!(arc_min(""), 0);
    }

    #[test]
    fn only_the_sandboxes_domains_leave_the_agent_but_every_domain_counts_for_memory() {
        let list = " Id   Name                           State\n\
                    ------------------------------------------------\n \
                    3    zendiloos-sandbox-0a1b2c3d4e5f running\n \
                    4    zendiloos-0a1b2c3d4e5f         running\n \
                    -    zendiloos-sandbox-0a1b2c3d4e6f shut off\n";
        assert_eq!(
            sandbox_lines(list),
            " 3    zendiloos-sandbox-0a1b2c3d4e5f running\n -    zendiloos-sandbox-0a1b2c3d4e6f shut off\n"
        );
        let stats = "Domain: 'zendiloos-sandbox-0a1b2c3d4e5f'\n  cpu.time=100\n  balloon.maximum=4194304\n\n\
                     Domain: 'zendiloos-0a1b2c3d4e5f'\n  balloon.maximum=2097152\n\n\
                     Domain: 'someone-elses'\n  balloon.maximum=1048576\n";
        assert_eq!(given_bytes(stats), 7 << 30);
        let blocks = sandbox_blocks(stats);
        assert!(
            blocks.contains("cpu.time=100") && !blocks.contains("2097152") && !blocks.contains("1048576")
        );
    }

    #[test]
    fn the_serial_log_is_printable() {
        assert_eq!(
            printable_log(b"[  \x1b[0;32mOK  \x1b[0m] Started\r\nlogin:\x07 \xff\x1bc\n"),
            "[  OK  ] Started\nlogin: \u{fffd}\n"
        );
        assert_eq!(tools_name("0.6.0"), "tools-0.6.0.img");
        assert_eq!(tools_name("0.6.0~rc1+git/x"), "tools-0.6.0~rc1+git_x.img");
    }
}
