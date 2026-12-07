//! A sandbox's checkpoints (docs/architecture.md, 4.17): what changed in its
//! folder since one (`zfs diff` of the share, the folder's lines kept), its
//! folder copied back from one while it is stopped (in a unit of its own,
//! [`super::undo`]), never `zfs rollback`, which would take every other
//! folder of the share back too and every later snapshot with it; and its
//! domain defined again after a configuration restored onto a NAS
//! installed afresh. The snapshots themselves are the shares'
//! ([`crate::pools::Pools::checkpoint`]).

use std::os::unix::ffi::OsStrExt;

use zendiloos_agent_proto::{
    AppFolder, SandboxChange, SandboxChangeKind, SandboxId, SandboxShare, SandboxSpec, SnapshotLabel,
};

use super::undo::{UndoJob, Undone, undo_unit_args};
use super::*;

/// How long a folder's copy back may take: zendiloosd waits two hours for
/// a long request.
const UNDO_FOR: Duration = Duration::from_secs(2 * 60 * 60);

/// The lines of `zfs diff -H -F` that concern one folder of a share, as
/// they come: the first `limit` kept, all counted.
pub(crate) struct Changes {
    /// `<mount>/<folder>`, as `zfs diff` writes paths (decoded).
    folder: Vec<u8>,
    limit: usize,
    kept: Vec<SandboxChange>,
    total: u64,
}

/// A path `zfs diff` wrote: bytes outside printable ASCII, spaces and `\`
/// come as `\` and four octal digits.
fn decode(path: &str) -> Vec<u8> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = bytes[index] == b'\\'
            && bytes
                .get(index + 1..index + 5)
                .is_some_and(|digits| digits.iter().all(|d| (b'0'..=b'7').contains(d)));
        if escaped {
            let digits = std::str::from_utf8(&bytes[index + 1..index + 5]).unwrap_or("0");
            decoded.push(u8::try_from(u32::from_str_radix(digits, 8).unwrap_or(0) & 0xff).unwrap_or(0));
            index += 5;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    decoded
}

impl Changes {
    pub(crate) fn new(mount: &Path, folder: &AppFolder, limit: u32) -> Self {
        let mut path = mount.as_os_str().as_bytes().to_vec();
        for name in folder.names() {
            path.push(b'/');
            path.extend_from_slice(name.as_bytes());
        }
        Self { folder: path, limit: usize::try_from(limit).unwrap_or(usize::MAX), kept: Vec::new(), total: 0 }
    }

    /// The path in the folder of `path` (empty for the folder itself);
    /// none for one outside it.
    fn inside(&self, path: &[u8]) -> Option<String> {
        let rest = path.strip_prefix(self.folder.as_slice())?;
        match rest {
            [] => Some(String::new()),
            [b'/', inner @ ..] => Some(String::from_utf8_lossy(inner).into_owned()),
            _ => None,
        }
    }

    /// One line of `zfs diff -H -F`: `<change>\t<type>\t<path>`, or for a
    /// rename `R\t<type>\t<from>\t<to>`. A folder whose entries changed
    /// (`M` of a `/`) says nothing its entries do not, and is passed by;
    /// so is any other line (a warning of `zfs diff`'s).
    pub(crate) fn line(&mut self, line: &str) {
        let fields: Vec<&str> = line.split('\t').collect();
        let (change, kind, from, to) = match fields[..] {
            [change, kind, path] => (change, kind, path, None),
            ["R", kind, from, to] => ("R", kind, from, Some(to)),
            _ => return,
        };
        let folder = kind == "/";
        let from = self.inside(&decode(from));
        let to = to.and_then(|to| self.inside(&decode(to)));
        let entry = match (change, from, to) {
            ("+", Some(path), _) => SandboxChange { kind: SandboxChangeKind::Added, path, to: None, folder },
            ("-", Some(path), _) => {
                SandboxChange { kind: SandboxChangeKind::Removed, path, to: None, folder }
            }
            ("M", Some(path), _) if !folder => {
                SandboxChange { kind: SandboxChangeKind::Changed, path, to: None, folder }
            }
            // Renamed within the folder; out of it it is gone from the
            // folder, into it it is new there.
            ("R", Some(path), Some(to)) => {
                SandboxChange { kind: SandboxChangeKind::Renamed, path, to: Some(to), folder }
            }
            ("R", Some(path), None) => {
                SandboxChange { kind: SandboxChangeKind::Removed, path, to: None, folder }
            }
            ("R", None, Some(path)) => {
                SandboxChange { kind: SandboxChangeKind::Added, path, to: None, folder }
            }
            _ => return,
        };
        self.total += 1;
        if self.kept.len() < self.limit {
            self.kept.push(entry);
        }
    }

    /// What was kept, all that were counted, and whether more were counted
    /// than kept.
    pub(crate) fn done(self) -> (Vec<SandboxChange>, u64, bool) {
        let more = self.total > self.kept.len() as u64;
        (self.kept, self.total, more)
    }
}

impl Sandboxes {
    /// Copies a stopped sandbox's folder back from its checkpoint `label`
    /// ([`Request::UndoSandboxFolder`]): only a snapshot that names the
    /// sandbox, only while its domain is off and nothing of a run is left
    /// (no pin, no virtiofsd), in a unit that may write the share alone
    /// and works name by name from descriptors, never through a link.
    ///
    /// [`Request::UndoSandboxFolder`]: zendiloos_agent_proto::Request::UndoSandboxFolder
    pub(crate) async fn undo_folder(
        &self,
        id: &SandboxId,
        share: &SandboxShare,
        label: &SnapshotLabel,
        folder: &AppFolder,
    ) -> Result<Response, OperationError> {
        let lock = self.changes_of(id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        if folder.is_whole() {
            return Err(refused("a sandbox's folder is never a share's root"));
        }
        if self.tools.virsh.exists() && self.is_on(id).await? {
            return Err(refused("the sandbox runs: stop it first"));
        }
        if fs::symlink_metadata(super::run::run_directory(&self.paths.run, id)).is_ok() {
            return Err(refused("what the sandbox's last run left is still there: stop it first"));
        }
        let snapshot = self.pools.share_snapshot(share, label).await?;
        if self.pools.checkpoint_of(&snapshot).await?.as_ref() != Some(id) {
            return Err(refused(format!("{snapshot} is no checkpoint of sandbox {}", id.as_str())));
        }
        let mount =
            self.host.volumes.join(format!("volume{}", share.volume.get())).join(share.share.as_str());
        if self.host.share_mounts {
            // Opened here first, which has ZFS mount the snapshot: the unit
            // then finds it mounted (and mounts it again where it expired).
            let path = mount.join(".zfs").join("snapshot").join(label.as_str());
            if let Err(error) = fs::read_dir(&path) {
                tracing::debug!(%error, snapshot, "sandboxes: the checkpoint is mounted by the unit");
            }
        }
        let job = UndoJob {
            share: mount.clone(),
            label: label.clone(),
            folder: folder.clone(),
            mounted: self.host.share_mounts,
        };
        let args = undo_unit_args(id.as_str(), &self.host.agent, &mount, &encode(&job));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let limits = Limits { timeout: UNDO_FOR, max_stdout: 64 * 1024 };
        let output = zendiloos_exec::run(&self.tools.systemd_run, &args, limits).await?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let why = output.stderr.trim();
            let why = if why.is_empty() { stdout.trim() } else { why };
            return Err(OperationError::Failed(format!("the folder was not copied back: {why}")));
        }
        let undone: Undone = stdout
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str(line).ok())
            .ok_or_else(|| OperationError::Failed("the copy back said nothing of what it did".into()))?;
        Ok(Response::SandboxFolderUndone {
            written: undone.written,
            removed: undone.removed,
            kept: undone.kept,
        })
    }

    /// Defines a sandbox's domain again where libvirt does not know it
    /// ([`Request::DefineSandboxAgain`]): only while both its disks are
    /// there, its QEMU account made again, its own kernel copied from its
    /// base where it is missing, the tools disk of this release made, and
    /// its domain defined from the spec and kept, as at a start. One libvirt
    /// knows is left as it is.
    ///
    /// [`Request::DefineSandboxAgain`]: zendiloos_agent_proto::Request::DefineSandboxAgain
    pub(crate) async fn define_again(&self, spec: &SandboxSpec) -> Result<Response, OperationError> {
        let lock = self.changes_of(spec.id.as_str());
        let _change = crate::waiting::lock(&lock).await?;
        self.require_installed()?;
        if self.domain_state(&spec.id).await?.is_some() {
            return Ok(Response::SandboxDomainAgain { defined: false, missing: Vec::new() });
        }
        let root = self.mounted_storage(&spec.storage)?;
        let dataset = format!("{}/{SANDBOXES_DATASET}", spec.storage.pool.as_str());
        let mut missing = Vec::new();
        for zvol in [spec.id.system_disk(), spec.id.home_disk()] {
            if !self.exists(&format!("{dataset}/{zvol}")).await? {
                missing.push(zvol);
            }
        }
        if !missing.is_empty() {
            return Ok(Response::SandboxDomainAgain { defined: false, missing });
        }
        let own = root.join(spec.id.as_str());
        if !own.join("vmlinuz").is_file() || !own.join("initrd.img").is_file() {
            self.require_base(spec, &root).await?;
            self.copy_kernel(spec, &root).await?;
        }
        self.tools_disk(&spec.storage, &root).await?;
        let ids = self.qemu_account(&spec.id).await?;
        self.define_domain(spec, ids).await?;
        tracing::info!(sandbox = spec.id.as_str(), "sandboxes: its domain was defined again");
        Ok(Response::SandboxDomainAgain { defined: true, missing: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(lines: &[&str], limit: u32) -> (Vec<SandboxChange>, u64, bool) {
        let folder = AppFolder::parse("web/site").unwrap();
        let mut changes = Changes::new(Path::new("/volume1/projects"), &folder, limit);
        for line in lines {
            changes.line(line);
        }
        changes.done()
    }

    fn change(kind: SandboxChangeKind, path: &str, to: Option<&str>, folder: bool) -> SandboxChange {
        SandboxChange { kind, path: path.into(), to: to.map(str::to_owned), folder }
    }

    #[test]
    fn the_folders_lines_of_zfs_diff_are_read_and_the_rest_passed_by() {
        use SandboxChangeKind::{Added, Changed, Removed, Renamed};
        let (kept, total, more) = changes(
            &[
                "M\t/\t/volume1/projects/web/site",
                "+\tF\t/volume1/projects/web/site/index.html",
                "M\tF\t/volume1/projects/web/site/app.js",
                "-\t/\t/volume1/projects/web/site/old",
                "M\t/\t/volume1/projects/web/site/src",
                "R\tF\t/volume1/projects/web/site/a.txt\t/volume1/projects/web/site/src/a.txt",
                // Out of the folder and into it.
                "R\tF\t/volume1/projects/web/site/gone.txt\t/volume1/projects/elsewhere.txt",
                "R\tF\t/volume1/projects/notes.txt\t/volume1/projects/web/site/notes.txt",
                // Beside the folder, and a folder whose name only begins so.
                "+\tF\t/volume1/projects/web/other.txt",
                "+\tF\t/volume1/projects/web/site2/x",
                // Escaped: a space and a byte that is no UTF-8.
                "+\tF\t/volume1/projects/web/site/my\\0040file\\0303\\0274.txt",
                "+\tF\t/volume1/projects/web/site/back\\0134slash",
                "+\t@\t/volume1/projects/web/site/link",
                "Unable to determine path or stats for object 99 in tank/projects@zdl-x: No such file",
                "",
            ],
            100,
        );
        assert_eq!(
            kept,
            [
                change(Added, "index.html", None, false),
                change(Changed, "app.js", None, false),
                change(Removed, "old", None, true),
                change(Renamed, "a.txt", Some("src/a.txt"), false),
                change(Removed, "gone.txt", None, false),
                change(Added, "notes.txt", None, false),
                change(Added, "my fileü.txt", None, false),
                change(Added, "back\\slash", None, false),
                change(Added, "link", None, false),
            ]
        );
        assert_eq!((total, more), (9, false));
        // The folder itself removed or renamed away: said with an empty path.
        let (kept, _, _) = changes(&["-\t/\t/volume1/projects/web/site"], 10);
        assert_eq!(kept, [change(Removed, "", None, true)]);
    }

    #[test]
    fn what_is_kept_is_capped_but_all_is_counted() {
        let lines: Vec<String> = (0..25).map(|n| format!("+\tF\t/volume1/projects/web/site/f{n}")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let (kept, total, more) = changes(&lines, 10);
        assert_eq!((kept.len(), total, more), (10, 25, true));
        assert_eq!(kept[9].path, "f9");
        let (kept, total, more) = changes(&lines, 0);
        assert_eq!((kept.len(), total, more), (0, 25, true));
    }

    #[test]
    fn escapes_are_four_octal_digits() {
        assert_eq!(decode("a\\0040b"), b"a b");
        assert_eq!(decode("\\0377"), [0xff]);
        // Not an escape: kept as it is.
        assert_eq!(decode("a\\09b"), b"a\\09b");
        assert_eq!(decode("end\\"), b"end\\");
    }
}
