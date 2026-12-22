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

use super::undo::{UNDO_UNTOUCHED, UndoJob, Undone, undo_unit, undo_unit_args};
use super::*;

/// How long zendiloosd waits for a long request, a folder's copy back
/// among them.
const UNDO_FOR: Duration = Duration::from_secs(2 * 60 * 60);
/// What the copy back's unit leaves of that: systemd stops it once it ran
/// [`UNDO_FOR`] less this, and the agent answers before zendiloosd gives up.
const UNDO_MARGIN: Duration = Duration::from_secs(10 * 60);
/// `systemctl stop`, which waits for the unit to end (it is killed a
/// minute after it was asked to stop).
const STOPPING: Limits = Limits { timeout: Duration::from_secs(3 * 60), max_stdout: 64 * 1024 };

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

/// `(+N)` or `(-N)`: how `zfs diff` says an entry's count of links changed.
fn link_delta(field: &str) -> bool {
    field
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|delta| delta.strip_prefix(['+', '-']))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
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

    /// One line of `zfs diff -H -F`: `<change>\t<type>\t<path>`, for a
    /// rename `R\t<type>\t<from>\t<to>`, and for an entry whose count of
    /// links changed `M\t<type>\t<path>\t(<+N or -N>)`. A folder whose
    /// entries changed (`M` of a `/`) says nothing its entries do not, and
    /// is passed by; so is any other line.
    pub(crate) fn line(&mut self, line: &str) {
        let fields: Vec<&str> = line.split('\t').collect();
        let (change, kind, from, to) = match fields[..] {
            [change, kind, path] => (change, kind, path, None),
            ["R", kind, from, to] => ("R", kind, from, Some(to)),
            ["M", kind, path, links] if link_delta(links) => ("M", kind, path, None),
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
    /// (no pin, no virtiofsd: what a start or stop that was cut off left
    /// goes first), in a unit that may write the share alone and works name
    /// by name from descriptors, never through a link. Refused, not failed,
    /// where the unit changed nothing.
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
        if self.undo_runs(id).await? {
            return Err(OperationError::Busy("its folder is being copied back from a checkpoint".into()));
        }
        // The domain is off: only what a start or stop that was cut off
        // left, which nothing else would clear.
        let left = super::run::run_directory(&self.paths.run, id);
        if fs::symlink_metadata(&left).is_ok() {
            self.stop_units(id).await;
            if fs::symlink_metadata(&left).is_ok() {
                return Err(refused("what the sandbox's last run left cannot be cleared"));
            }
        }
        let snapshot = self.pools.share_snapshot(share, label).await?;
        if self.pools.checkpoint_of(&snapshot).await?.as_ref() != Some(id) {
            return Err(refused(format!("{snapshot} is no checkpoint of sandbox {}", id.as_str())));
        }
        let taken = self.pools.snapshot_created(&snapshot).await?;
        let mount =
            self.host.volumes.join(format!("volume{}", share.volume.get())).join(share.share.as_str());
        // The unit mounts the checkpoint in its own namespace: never opened
        // through `.zfs/snapshot` here, which would have ZFS mount it in the
        // host's namespace, unseen by the agent's and the unit's where the
        // share's mount is private.
        let job = UndoJob {
            share: mount.clone(),
            label: label.clone(),
            folder: folder.clone(),
            mounted: self.host.share_mounts,
            snapshot,
            taken,
        };
        let runs_for = UNDO_FOR.saturating_sub(UNDO_MARGIN);
        let args = undo_unit_args(id.as_str(), &self.host.agent, &mount, &encode(&job), runs_for);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        // Waited for a little longer than systemd lets it run; whatever
        // ends the wait otherwise (the time out, zendiloosd gone, the agent
        // asked to stop) stops the unit and waits until it is gone, so no
        // copy back ever goes on with the sandbox's lock let go.
        let limits = Limits { timeout: runs_for + UNDO_MARGIN / 2, max_stdout: 64 * 1024 };
        let ran = tokio::select! {
            ran = zendiloos_exec::run(&self.tools.systemd_run, &args, limits) => Some(ran),
            () = crate::waiting::given_up() => None,
        };
        let output = match ran {
            Some(Ok(output)) => output,
            Some(Err(error)) => {
                self.stop_undo(id).await?;
                return Err(error.into());
            }
            None => {
                self.stop_undo(id).await?;
                return Err(OperationError::Failed(
                    "the copy back was stopped: zendiloosd gave up waiting, or the agent stops".into(),
                ));
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let why = output.stderr.trim();
            let why = if why.is_empty() { stdout.trim() } else { why };
            let why = format!("the folder was not copied back: {why}");
            return Err(match output.status.code() {
                Some(UNDO_UNTOUCHED) => refused(why),
                _ => OperationError::Failed(why),
            });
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

    /// Whether the copy back of `id`'s folder runs (its unit is there and
    /// not ended).
    pub(super) async fn undo_runs(&self, id: &SandboxId) -> Result<bool, OperationError> {
        let unit = undo_unit(id.as_str());
        let args = ["show", "--property=ActiveState", "--value", unit.as_str()];
        let output = zendiloos_exec::run(&self.tools.systemctl, args, QUICK).await?;
        let state = String::from_utf8_lossy(&output.stdout);
        Ok(output.status.success() && !matches!(state.trim(), "inactive" | "failed" | ""))
    }

    /// Stops the copy back of `id`'s folder and waits until its unit is
    /// gone; a failure where it still runs.
    pub(super) async fn stop_undo(&self, id: &SandboxId) -> Result<(), OperationError> {
        let unit = undo_unit(id.as_str());
        if let Err(error) =
            zendiloos_exec::run(&self.tools.systemctl, ["stop", unit.as_str()], STOPPING).await
        {
            tracing::warn!(%error, unit, "sandboxes: the copy back's unit was not stopped");
        }
        if self.undo_runs(id).await? {
            return Err(OperationError::Failed(format!("{unit} still runs")));
        }
        Ok(())
    }

    /// At the agent's start: a copy back nobody waits for any more (the
    /// agent ended while it ran) is stopped, each under its sandbox's lock,
    /// so one a request started meanwhile is waited for instead. Only where
    /// the sandboxes' storage is set up: no sandbox, no copy back.
    pub(super) async fn stop_leftover_undos(&self) {
        if sandboxes_storage(&self.host).is_none() {
            return;
        }
        let args =
            ["list-units", "--all", "--plain", "--no-legend", "--full", "zendiloos-sandbox-*-undo.service"];
        let listed = match zendiloos_exec::run(&self.tools.systemctl, args, QUICK).await {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout).into_owned(),
            Ok(output) => {
                return tracing::warn!(
                    stderr = output.stderr.trim(),
                    "sandboxes: the copies back are not listed"
                );
            }
            Err(error) => return tracing::warn!(%error, "sandboxes: the copies back are not listed"),
        };
        for line in listed.lines() {
            let mut words = line.split_whitespace();
            let (Some(name), _, Some(active)) = (words.next(), words.next(), words.next()) else { continue };
            let Some(id) = name
                .strip_prefix("zendiloos-sandbox-")
                .and_then(|rest| rest.strip_suffix("-undo.service"))
                .and_then(|id| SandboxId::parse(id).ok())
            else {
                continue;
            };
            if matches!(active, "inactive" | "failed") {
                continue;
            }
            let lock = self.changes_of(id.as_str());
            let _change = lock.lock().await;
            match self.undo_runs(&id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(%error, sandbox = id.as_str(), "sandboxes: a copy back nobody waits for stays");
                    continue;
                }
            }
            tracing::warn!(
                sandbox = id.as_str(),
                "sandboxes: a copy back nobody waits for any more is stopped"
            );
            if let Err(error) = self.stop_undo(&id).await {
                tracing::warn!(%error, sandbox = id.as_str(), "sandboxes: a copy back nobody waits for stays");
            }
        }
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
                // Counts of links changed: the entry changed; a folder's
                // passed by as its other lines are, and a fourth field of
                // another shape is no such line.
                "M\tF\t/volume1/projects/web/site/hard.txt\t(+1)",
                "M\tF\t/volume1/projects/web/site/unlinked.txt\t(-2)",
                "M\t/\t/volume1/projects/web/site/src\t(+1)",
                "M\tF\t/volume1/projects/web/site/odd.txt\t+1",
                "M\tF\t/volume1/projects/web/site/odd.txt\t(+)",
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
                change(Changed, "hard.txt", None, false),
                change(Changed, "unlinked.txt", None, false),
            ]
        );
        assert_eq!((total, more), (11, false));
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
