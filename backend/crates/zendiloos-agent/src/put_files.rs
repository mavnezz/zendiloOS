//! Files a restore puts back where the agent may not write itself (its
//! sandbox keeps `/var` read only): acme.sh's state, which its account
//! owns, and the Backup plugin's, root's alone. This binary as
//! `put-files <base>` in a transient unit, run as the folder's owner with
//! only that folder writable and no capability, reads the files from its
//! standard input and writes each below `base`: every folder on the way
//! opened without following a link (made, private, where missing), the file
//! written beside its place, on disk, then renamed into it.
//!
//! The unit has the sandbox of the units that write the files directly in
//! `/etc` ([`crate::etc_units`]): no devices, network or other processes,
//! an empty `/run`, less than a minute, `connect()` refused, and none of
//! the system's secrets in sight.
//!
//! The agent hands it only paths made of a [`ConfigurationPath`]'s fixed
//! parts; they are checked here once more.
//!
//! [`ConfigurationPath`]: zendiloos_agent_proto::ConfigurationPath

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags, fchmod, fsync, mkdirat, open, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use zendiloos_agent_proto::FileContent;
use zendiloos_exec::Program;

use crate::etc_units::{LIMITS as UNIT_LIMITS, SANDBOX as UNIT_SANDBOX};
use crate::operations::OperationError;

/// The most read from standard input: more than one restore's request.
const MAX_INPUT: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

/// The unit's properties besides [`UNIT_SANDBOX`] and its folder: no
/// capability, files made private, none of the system's secrets, and no
/// `connect()` (it talks over its pipes).
const PUT_FILES: [&str; 4] = [
    "--property=CapabilityBoundingSet=",
    "--property=UMask=0077",
    "--property=InaccessiblePaths=-/etc/zendiloos -/etc/shadow -/etc/gshadow -/etc/ssh -/var/lib/zendiloos",
    "--property=SystemCallFilter=~connect:EPERM",
];

/// One file to write, below the unit's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PutFile {
    /// Its folders and its name.
    pub path: Vec<String>,
    /// `0o600` or `0o644`.
    pub mode: u32,
    pub content: FileContent,
}

/// Who writes below which folder: the account the unit runs as, and how
/// systemd gives it the folder.
pub(crate) enum Writer<'a> {
    /// acme.sh's account, its state folder writable.
    Account { user: &'a str },
    /// root without capabilities, the folder systemd's state directory.
    StateDirectory { name: &'a str },
}

/// Starts the units that put files back.
#[derive(Debug, Clone)]
pub(crate) struct PutFiles {
    systemd_run: Program,
    /// This program, which a unit runs as `put-files`.
    agent: PathBuf,
}

impl PutFiles {
    pub(crate) fn new(systemd_run: Program, agent: PathBuf) -> Self {
        Self { systemd_run, agent }
    }

    /// Writes `files` below `base` in a unit of its own (`unit`, a name
    /// for the journal), as `writer`.
    pub(crate) async fn put(
        &self,
        base: &Path,
        unit: &str,
        writer: Writer<'_>,
        files: &[PutFile],
    ) -> Result<(), OperationError> {
        let input = serde_json::to_vec(files).map_err(|e| OperationError::Failed(e.to_string()))?;
        let base_text = base.display().to_string();
        let mut args: Vec<String> = UNIT_SANDBOX.iter().map(|property| (*property).to_owned()).collect();
        args.extend([
            format!("--unit={unit}"),
            "--description=zendiloOS: put back files of a configuration backup".into(),
        ]);
        args.extend(PUT_FILES.iter().map(|property| (*property).to_owned()));
        match writer {
            Writer::Account { user } => args.extend([
                format!("--uid={user}"),
                format!("--gid={user}"),
                format!("--property=ReadWritePaths={base_text}"),
            ]),
            Writer::StateDirectory { name } => args.extend([
                format!("--property=StateDirectory={name}"),
                "--property=StateDirectoryMode=0700".into(),
            ]),
        }
        args.extend([self.agent.display().to_string(), "put-files".into(), base_text]);
        let output = zendiloos_exec::run_with_input(&self.systemd_run, &args, &input, UNIT_LIMITS).await?;
        if output.status.success() {
            return Ok(());
        }
        let complaint =
            output.stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("it failed");
        Err(OperationError::Failed(format!("the files were not put back: {complaint}")))
    }
}

fn invalid(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, why.to_owned())
}

/// A name of a folder or file: no separator, not `.` or `..`.
fn plain(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// The folder `name` in `at`, made private if missing; never a link.
fn folder_in(at: &OwnedFd, name: &str) -> std::io::Result<OwnedFd> {
    match openat(at, name, FOLDER, Mode::empty()) {
        Ok(folder) => Ok(folder),
        Err(Errno::NOENT) => {
            match mkdirat(at, name, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            Ok(openat(at, name, FOLDER, Mode::empty())?)
        }
        Err(error) => Err(error.into()),
    }
}

/// Writes `file` below the folder `base`.
fn put_one(base: &OwnedFd, file: &PutFile) -> std::io::Result<()> {
    let Some((name, folders)) = file.path.split_last() else { return Err(invalid("no name")) };
    if file.path.len() > MAX_DEPTH || !file.path.iter().all(|part| plain(part)) {
        return Err(invalid("not a path below the folder"));
    }
    if file.mode != 0o600 && file.mode != 0o644 {
        return Err(invalid("not a mode a restore writes"));
    }
    let mut at = base.try_clone()?;
    for folder in folders {
        at = folder_in(&at, folder)?;
    }
    let temporary = format!("{name}.zendiloos-new");
    match unlinkat(&at, temporary.as_str(), AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let written = openat(&at, temporary.as_str(), flags, Mode::from_raw_mode(file.mode))?;
    fchmod(&written, Mode::from_raw_mode(file.mode))?;
    let mut writer = std::fs::File::from(written);
    writer.write_all(file.content.as_bytes())?;
    fsync(writer.as_fd())?;
    renameat(&at, temporary.as_str(), &at, name.as_str())?;
    fsync(&at)?;
    Ok(())
}

/// `put-files <base>`: the files on `input` written below `base`; how many.
pub fn run_put_files(base: &Path, input: &mut impl Read) -> Result<usize, String> {
    let mut text = Vec::new();
    input.take(MAX_INPUT + 1).read_to_end(&mut text).map_err(|e| format!("standard input: {e}"))?;
    if text.len() as u64 > MAX_INPUT {
        return Err("more than a restore puts back".into());
    }
    let files: Vec<PutFile> =
        serde_json::from_slice(&text).map_err(|e| format!("not a list of files: {e}"))?;
    let folder = open(base, FOLDER, Mode::empty()).map_err(|e| format!("{}: {e}", base.display()))?;
    for file in &files {
        put_one(&folder, file).map_err(|e| format!("{}: {e}", file.path.join("/")))?;
    }
    Ok(files.len())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn input(files: &[PutFile]) -> Vec<u8> {
        serde_json::to_vec(files).unwrap()
    }

    fn file(path: &[&str], mode: u32, content: &str) -> PutFile {
        PutFile {
            path: path.iter().map(|part| (*part).to_owned()).collect(),
            mode,
            content: FileContent::new(content.as_bytes().to_vec()),
        }
    }

    #[test]
    fn files_go_below_the_folder_their_folders_made_private() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("accounts")).unwrap();
        fs::write(dir.path().join("accounts/old"), "kept").unwrap();
        let files = [
            file(
                &["accounts", "1", "ca", "acme-v02.api.letsencrypt.org", "directory", "account.key"],
                0o600,
                "key",
            ),
            file(&["id_ed25519.pub"], 0o644, "ssh-ed25519 AAAA"),
        ];

        assert_eq!(run_put_files(dir.path(), &mut input(&files).as_slice()), Ok(2));

        let key = dir.path().join("accounts/1/ca/acme-v02.api.letsencrypt.org/directory/account.key");
        assert_eq!(fs::read_to_string(&key).unwrap(), "key");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&key), 0o600);
        assert_eq!(mode(&dir.path().join("accounts/1")), 0o700);
        assert_eq!(mode(&dir.path().join("id_ed25519.pub")), 0o644);
        assert_eq!(fs::read_to_string(dir.path().join("accounts/old")).unwrap(), "kept");
        // Again, over what is there.
        let again = [file(&["id_ed25519.pub"], 0o644, "ssh-ed25519 BBBB")];
        assert_eq!(run_put_files(dir.path(), &mut input(&again).as_slice()), Ok(1));
        assert_eq!(fs::read_to_string(dir.path().join("id_ed25519.pub")).unwrap(), "ssh-ed25519 BBBB");
    }

    #[test]
    fn nothing_goes_through_a_link_or_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (base, elsewhere) = (dir.path().join("base"), dir.path().join("elsewhere"));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join("accounts")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("target"), base.join("linked")).unwrap();
        for bad in [
            file(&["accounts", "1", "account.conf"], 0o600, "x"),
            file(&["..", "elsewhere", "x"], 0o600, "x"),
            file(&["a/b"], 0o600, "x"),
            file(&[], 0o600, "x"),
            file(&["x"], 0o4755, "x"),
            file(&["x"], 0o666, "x"),
        ] {
            assert!(
                run_put_files(&base, &mut input(std::slice::from_ref(&bad)).as_slice()).is_err(),
                "{bad:?}"
            );
        }
        // The link in a file's place is replaced, never followed.
        assert_eq!(run_put_files(&base, &mut input(&[file(&["linked"], 0o600, "own")]).as_slice()), Ok(1));
        assert!(fs::symlink_metadata(base.join("linked")).unwrap().is_file());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none(), "nothing written elsewhere");
        assert!(run_put_files(&base, &mut b"not json".as_slice()).is_err());
        assert!(run_put_files(&dir.path().join("missing"), &mut b"[]".as_slice()).is_err());
    }
}
