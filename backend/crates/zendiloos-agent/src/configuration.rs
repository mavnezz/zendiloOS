//! The configuration backup's files (see
//! [`zendiloos_agent_proto::ConfigurationPath`]): read whole into a backup,
//! and the restorable ones written back from one. Each is a place of the
//! agent's own; a file is read only if it is a plain file there, never
//! through a link, and no larger than its place allows. acme.sh's files,
//! which its account could swap for links, are reached folder by folder
//! without following one.
//!
//! Samba's password database is put in place with the people's accounts
//! zendiloOS made only: Samba authenticates whoever it names. A copy of it
//! is listed (`pdbedit -L`) beside the place first, and anybody else taken
//! out of the copy (`pdbedit -x`), each said.
//!
//! The host id is written back only while no pool is imported, or if it is
//! this machine's already: a pool imported carries this machine's host id
//! in its labels, and with another one ZFS's units would take it for
//! another machine's at the next boot and leave it out.
//!
//! What lies where the agent's sandbox may not write is put back by a unit
//! of its own ([`crate::put_files`]): acme.sh's files as its account, the
//! Backup plugin's key pair as root without capabilities. A project's file
//! goes back with the unit that pins its binds, enabled for the next start.

use std::fs;
use std::io::{self, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{Dir, Mode, OFlags, open, openat};
use rustix::io::Errno;
use zendiloos_agent_proto::{
    AcmeAccountFile, AcmeCertificateFile, AcmeDomain, BACKUP_KEY, ConfigurationFile, ConfigurationPath,
    FileContent, MAX_RESPONSE_BYTES, ProjectName, Response, network_file_name,
};
use zendiloos_exec::{Limits, Program};

use crate::accounts::{AccountFiles, USERS_GROUP};
use crate::etc_units::{EtcFile, EtcUnits};
use crate::operations::OperationError;
use crate::projects::Projects;
use crate::put_files::{PutFile, PutFiles, Writer};
use crate::volume_archive::ManifestKeys;
use crate::web_server::WebServer;

const LIMITS: Limits = Limits { timeout: Duration::from_secs(60), max_stdout: 64 * 1024 };
const SAMBA: &str = "smbd.service";
/// Samba asks the kernel for the network's interfaces as it reads its
/// configuration, and stops if it finds none and is told none: the agent
/// has no network and no netlink. `pdbedit` is told one.
const SAMBA_INTERFACES: &str = "--option=interfaces=127.0.0.1/8";
/// The most a backup's files take in the agent's answer, which may have
/// 16 MiB, base64 a third more: the projects' files are left out beyond it.
const FILES_BUDGET: usize = MAX_RESPONSE_BYTES / 4 * 3 - 512 * 1024;
const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

/// Where each file of the configuration is; other than the real places in
/// tests. Most are the places of the operations that write them.
#[derive(Debug, Clone)]
pub struct ConfigurationPaths {
    pub own_certificate: PathBuf,
    pub own_key: PathBuf,
    /// `/etc/zendiloos/web/certificates`: `<n>/fullchain.pem`, `<n>/key.pem`.
    pub certificates: PathBuf,
    pub tls_settings: PathBuf,
    pub ssh_settings: PathBuf,
    pub time_servers: PathBuf,
    /// `/var/lib/samba/private/passdb.tdb`.
    pub samba_passwords: PathBuf,
    /// `/etc/hostid`.
    pub host_id: PathBuf,
    pub id_high_water: PathBuf,
    pub volume_backup_keys: PathBuf,
    /// `/etc/systemd/network`.
    pub network: PathBuf,
    /// The Backup plugin's state, `/var/lib/zendiloos-backup`.
    pub backup: PathBuf,
    /// What acme.sh keeps, `/var/lib/zendiloos-acme`.
    pub acme: PathBuf,
    /// The projects' files, `/etc/zendiloos/projects`.
    pub projects: PathBuf,
}

/// The places of the configuration no operation of its own writes.
#[derive(Debug, Clone)]
pub struct ConfigurationPlaces {
    pub samba_passwords: PathBuf,
    pub host_id: PathBuf,
}

impl Default for ConfigurationPlaces {
    fn default() -> Self {
        Self {
            samba_passwords: PathBuf::from("/var/lib/samba/private/passdb.tdb"),
            host_id: PathBuf::from("/etc/hostid"),
        }
    }
}

impl ConfigurationPaths {
    fn place(&self, path: &ConfigurationPath) -> PathBuf {
        match path {
            ConfigurationPath::OwnCertificate => self.own_certificate.clone(),
            ConfigurationPath::OwnKey => self.own_key.clone(),
            ConfigurationPath::IssuedCertificate(n) => {
                self.certificates.join(n.to_string()).join("fullchain.pem")
            }
            ConfigurationPath::IssuedKey(n) => self.certificates.join(n.to_string()).join("key.pem"),
            ConfigurationPath::TlsSettings => self.tls_settings.clone(),
            ConfigurationPath::SshSettings => self.ssh_settings.clone(),
            ConfigurationPath::TimeServers => self.time_servers.clone(),
            ConfigurationPath::SambaPasswords => self.samba_passwords.clone(),
            ConfigurationPath::HostId => self.host_id.clone(),
            ConfigurationPath::IdHighWater => self.id_high_water.clone(),
            ConfigurationPath::VolumeBackupKeys => self.volume_backup_keys.clone(),
            ConfigurationPath::Network(name) => self.network.join(name),
            ConfigurationPath::BackupKey => self.backup.join(BACKUP_KEY),
            ConfigurationPath::BackupPublicKey => self.backup.join(format!("{BACKUP_KEY}.pub")),
            ConfigurationPath::AcmeAccount(..) | ConfigurationPath::AcmeCertificate { .. } => path
                .acme_components()
                .unwrap_or_default()
                .iter()
                .fold(self.acme.clone(), |place, part| place.join(part)),
            ConfigurationPath::Project(name) => self.projects.join(format!("{}.json", name.as_str())),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Configuration {
    systemctl: Program,
    zpool: Program,
    pdbedit: Program,
    paths: ConfigurationPaths,
    accounts: AccountFiles,
    /// Held from looking for pools imported until the host id is written:
    /// a pool imported meanwhile would carry this machine's.
    pool_changes: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// The unit the host id, directly in `/etc`, is written in.
    etc: EtcUnits,
    /// The units that put back what lies in `/var`.
    put_files: PutFiles,
}

impl Configuration {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        systemctl: Program,
        zpool: Program,
        pdbedit: Program,
        paths: ConfigurationPaths,
        accounts: AccountFiles,
        pool_changes: std::sync::Arc<tokio::sync::Mutex<()>>,
        etc: EtcUnits,
        put_files: PutFiles,
    ) -> Self {
        Self { systemctl, zpool, pdbedit, paths, accounts, pool_changes, etc, put_files }
    }

    /// Every file of the configuration that is there, and the accounts.
    pub(crate) async fn read(
        &self,
        accounts: &crate::accounts::Accounts,
    ) -> Result<Response, OperationError> {
        let (users, groups) = accounts.managed().await?;
        let mut paths = vec![
            ConfigurationPath::OwnCertificate,
            ConfigurationPath::OwnKey,
            ConfigurationPath::TlsSettings,
            ConfigurationPath::SshSettings,
            ConfigurationPath::TimeServers,
            ConfigurationPath::SambaPasswords,
            ConfigurationPath::HostId,
            ConfigurationPath::IdHighWater,
            ConfigurationPath::VolumeBackupKeys,
            ConfigurationPath::BackupKey,
            ConfigurationPath::BackupPublicKey,
        ];
        for number in numbered_folders(&self.paths.certificates)? {
            paths
                .extend([ConfigurationPath::IssuedCertificate(number), ConfigurationPath::IssuedKey(number)]);
        }
        for name in names(&self.paths.network)? {
            if network_file_name(&name) {
                paths.push(ConfigurationPath::Network(name));
            }
        }
        let mut files = Vec::new();
        for path in paths {
            let place = self.paths.place(&path);
            if let Some(content) = read_plain(&place, path.max_bytes())? {
                files.push(
                    ConfigurationFile::new(path, content)
                        .map_err(|_| OperationError::Refused(format!("{} is too large", place.display())))?,
                );
            }
        }
        files.extend(self.read_acme()?);
        let mut taken: usize = files.iter().map(|file| file.content.as_bytes().len()).sum();
        for name in names(&self.paths.projects)? {
            let Some(project) = name.strip_suffix(".json").and_then(|name| ProjectName::parse(name).ok())
            else {
                continue;
            };
            let path = ConfigurationPath::Project(project);
            let place = self.paths.place(&path);
            match read_limited(&place, path.max_bytes())? {
                Found::Missing => {}
                Found::TooLarge => {
                    tracing::warn!(file = %place.display(), "configuration backup: a project's file is too large to keep; its project is in the database")
                }
                Found::Read(content) if taken + content.len() > FILES_BUDGET => {
                    tracing::warn!(file = %place.display(), "configuration backup: no room for a project's file; its project is in the database")
                }
                Found::Read(content) => {
                    taken += content.len();
                    files.extend(ConfigurationFile::new(path, content).ok());
                }
            }
        }
        Ok(Response::Configuration { files, users, groups })
    }

    /// What acme.sh keeps of each account and certificate that is there,
    /// below its state; a file of it too large is left out, as acme.sh's
    /// account could make one so.
    fn read_acme(&self) -> Result<Vec<ConfigurationFile>, OperationError> {
        let base = &self.paths.acme;
        let mut paths = Vec::new();
        for account in numbered_below(base, &["accounts"])? {
            paths.extend(
                AcmeAccountFile::all().into_iter().map(|file| ConfigurationPath::AcmeAccount(account, file)),
            );
        }
        for certificate in numbered_below(base, &["certificates"])? {
            let number = certificate.to_string();
            for folder in names_below(base, &["certificates", &number])? {
                let (name, ecc) = match folder.strip_suffix("_ecc") {
                    Some(name) => (name, true),
                    None => (folder.as_str(), false),
                };
                let Ok(name) = AcmeDomain::parse(name) else { continue };
                paths.extend(AcmeCertificateFile::ALL.into_iter().map(|file| {
                    ConfigurationPath::AcmeCertificate { certificate, name: name.clone(), ecc, file }
                }));
            }
        }
        let mut files = Vec::new();
        for path in paths {
            let Some(parts) = path.acme_components() else { continue };
            let Some((name, folders)) = parts.split_last() else { continue };
            let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
            let Some(folder) = folder_below(base, &folders)? else { continue };
            match read_at(&folder, name, path.max_bytes(), &self.paths.place(&path))? {
                Found::Missing => {}
                Found::TooLarge => {
                    tracing::warn!(
                        file = path.as_path(),
                        "configuration backup: acme.sh's file is too large to keep"
                    )
                }
                Found::Read(content) => files.extend(ConfigurationFile::new(path, content).ok()),
            }
        }
        Ok(files)
    }

    /// See [`zendiloos_agent_proto::Request::RestoreConfiguration`]. All is
    /// checked before anything is written.
    pub(crate) async fn restore(
        &self,
        files: &[ConfigurationFile],
        web: &WebServer,
        projects: &Projects,
    ) -> Result<Response, OperationError> {
        for file in files {
            check(file)?;
        }
        let key = files.iter().find(|file| file.path == ConfigurationPath::BackupKey);
        let public = files.iter().find(|file| file.path == ConfigurationPath::BackupPublicKey);
        if key.is_some() != public.is_some() {
            return Err(OperationError::Refused(
                "the Backup plugin's key is put back with its public half".into(),
            ));
        }
        let mut pinned = Vec::new();
        for file in files {
            if let ConfigurationPath::Project(project) = &file.path {
                pinned.push((project, projects.checked_pins(project, file.content.as_bytes())?));
            }
        }
        let host_id = files.iter().find(|file| file.path == ConfigurationPath::HostId);
        // No pool is imported between the look and the write.
        let _pools = match host_id {
            Some(_) => Some(crate::waiting::lock(&self.pool_changes).await?),
            None => None,
        };
        if let Some(file) = host_id {
            self.check_host_id(file.content.as_bytes()).await?;
        }
        let mut left_out = Vec::new();
        let mut samba_passwords = None;
        if let Some(file) = files.iter().find(|file| file.path == ConfigurationPath::SambaPasswords) {
            let (kept, taken_out) = self.peoples_samba_passwords(file.content.as_bytes()).await?;
            samba_passwords = Some(kept);
            left_out.extend(taken_out);
        }
        let mut pairs = Vec::new();
        for file in files {
            let (place, bytes) = (self.paths.place(&file.path), file.content.as_bytes());
            match file.path {
                ConfigurationPath::OwnCertificate | ConfigurationPath::IssuedCertificate(_) => {
                    pairs.push((place, bytes.to_vec(), 0o644));
                }
                ConfigurationPath::OwnKey | ConfigurationPath::IssuedKey(_) => {
                    pairs.push((place, bytes.to_vec(), 0o600));
                }
                _ => {}
            }
        }
        if !pairs.is_empty() {
            web.put_restored(&pairs).await?;
        }
        for file in files {
            let (place, bytes) = (self.paths.place(&file.path), file.content.as_bytes());
            match file.path {
                ConfigurationPath::SambaPasswords => {
                    let bytes = samba_passwords.as_deref().unwrap_or(bytes);
                    self.put_samba_passwords(&place, bytes).await?;
                }
                ConfigurationPath::HostId => {
                    self.etc.put(&place, EtcFile::File { content: bytes, mode: 0o644 }).await?;
                }
                ConfigurationPath::IdHighWater => {
                    let now = read_plain(&place, file.path.max_bytes())?.unwrap_or_default();
                    let merged =
                        merge_high_water(&String::from_utf8_lossy(&now), &String::from_utf8_lossy(bytes));
                    crate::durable::replace_mode(&place, merged.as_bytes(), 0o644)?;
                }
                // The keys there sign on; the restored ones verify too, so
                // the old machine's backups count as this one's.
                ConfigurationPath::VolumeBackupKeys => {
                    // Checked above: they are keys.
                    let Some(restored) = ManifestKeys::parse(&String::from_utf8_lossy(bytes)) else {
                        continue;
                    };
                    let now = read_plain(&place, file.path.max_bytes())?
                        .and_then(|now| ManifestKeys::parse(&String::from_utf8_lossy(&now)));
                    let merged = match now {
                        Some(now) => now.merged(&restored),
                        None => restored,
                    };
                    crate::durable::replace_mode(&place, merged.text().as_bytes(), 0o600)?;
                }
                _ => {}
            }
        }
        if let (Some(key), Some(public)) = (key, public) {
            let files = [
                put(vec![BACKUP_KEY.to_owned()], 0o600, &key.content),
                put(vec![format!("{BACKUP_KEY}.pub")], 0o644, &public.content),
            ];
            let writer = Writer::StateDirectory { name: "zendiloos-backup" };
            self.put("zendiloos-restore-backup-key.service", &self.paths.backup, writer, &files).await?;
        }
        let acme: Vec<PutFile> = files
            .iter()
            .filter_map(|file| Some(put(file.path.acme_components()?, 0o600, &file.content)))
            .collect();
        if !acme.is_empty() {
            let writer = Writer::Account { user: crate::acme::ACME_USER };
            self.put("zendiloos-restore-acme.service", &self.paths.acme, writer, &acme).await?;
        }
        for (project, pins) in pinned {
            let Some(file) =
                files.iter().find(|file| file.path == ConfigurationPath::Project(project.clone()))
            else {
                continue;
            };
            projects.restore(project, file.content.as_bytes(), &pins).await?;
        }
        tracing::info!(
            files = files.len(),
            left_out = left_out.len(),
            "the configuration's files were restored"
        );
        Ok(if left_out.is_empty() { Response::Done } else { Response::RestoredWithout { left_out } })
    }

    /// Refuses a host id other than this machine's while pools are
    /// imported: they carry this one in their labels.
    async fn check_host_id(&self, restored: &[u8]) -> Result<(), OperationError> {
        let place = &self.paths.host_id;
        if read_plain(place, ConfigurationPath::HostId.max_bytes())?.as_deref() == Some(restored) {
            return Ok(());
        }
        let listed = zendiloos_exec::run(&self.zpool, ["list", "-H", "-o", "name"], LIMITS).await?;
        let listed = listed.success(&self.zpool)?;
        let pools: Vec<String> = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if pools.is_empty() {
            return Ok(());
        }
        Err(OperationError::Refused(format!(
            "{}: kept as it is, as pools are imported here ({}) whose labels carry this machine's: \
             with the backup's, ZFS would take them for another machine's at the next boot and not import \
             them; the backup's pools are imported by force instead",
            ConfigurationPath::HostId.as_path(),
            pools.join(", ")
        )))
    }

    /// Samba's password database as restored, with the people's accounts
    /// zendiloOS made only (a managed UID, primary group [`USERS_GROUP`]):
    /// anybody else (root, a system or package account, an app's, one with
    /// no account here) is taken out of a copy beside its place, which is
    /// then listed again; what is left, and a sentence for each taken out.
    /// The copy is removed whatever happens.
    async fn peoples_samba_passwords(
        &self,
        restored: &[u8],
    ) -> Result<(Vec<u8>, Vec<String>), OperationError> {
        let place = &self.paths.samba_passwords;
        let mut copy = place.as_os_str().to_owned();
        copy.push(".zendiloos-check");
        let copy = PathBuf::from(copy);
        if let Some(parent) = place.parent() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|e| OperationError::Write(parent.to_owned(), e))?;
        }
        crate::durable::replace_mode(&copy, restored, 0o600)?;
        let kept = self.take_out_others(&copy).await;
        let _ = fs::remove_file(&copy);
        kept
    }

    /// [`Configuration::peoples_samba_passwords`] on its copy.
    async fn take_out_others(&self, copy: &Path) -> Result<(Vec<u8>, Vec<String>), OperationError> {
        let place = &self.paths.samba_passwords;
        let refused = |why: String| OperationError::Refused(format!("{}: {why}", place.display()));
        let others = self.others_in(copy).await?;
        let mut taken_out = Vec::new();
        for name in &others {
            let backend = format!("tdbsam:{}", copy.display());
            let user = format!("--user={name}");
            let args = [SAMBA_INTERFACES, "-b", backend.as_str(), "-x", user.as_str()];
            let deleted = zendiloos_exec::run(&self.pdbedit, args, LIMITS).await?;
            if !deleted.status.success() {
                return Err(refused(format!(
                    "{name:?} cannot be taken out of it ({})",
                    deleted.stderr.trim()
                )));
            }
            taken_out.push(format!(
                "Samba's password of {name:?}, who is not one of the people's accounts here: taken out"
            ));
        }
        if !others.is_empty() && !self.others_in(copy).await?.is_empty() {
            return Err(refused("it still names others than the people's accounts".into()));
        }
        let kept = fs::read(copy).map_err(|e| OperationError::Read(copy.to_owned(), e))?;
        Ok((kept, taken_out))
    }

    /// The names a copy of Samba's password database holds that are not
    /// the people's accounts here.
    async fn others_in(&self, copy: &Path) -> Result<Vec<String>, OperationError> {
        let place = &self.paths.samba_passwords;
        let refused = |why: String| OperationError::Refused(format!("{}: {why}", place.display()));
        let backend = format!("tdbsam:{}", copy.display());
        let args = [SAMBA_INTERFACES, "-L", "-b", backend.as_str()];
        let listed = zendiloos_exec::run(&self.pdbedit, args, LIMITS).await?;
        if !listed.status.success() {
            return Err(refused(format!("not a password database Samba reads ({})", listed.stderr.trim())));
        }
        let passwd = fs::read_to_string(&self.accounts.passwd)
            .map_err(|e| OperationError::Read(self.accounts.passwd.clone(), e))?;
        let group = fs::read_to_string(&self.accounts.group)
            .map_err(|e| OperationError::Read(self.accounts.group.clone(), e))?;
        let users_gid = crate::passwd::group_id(&group, USERS_GROUP);
        let mut others = Vec::new();
        // An entry is `name:uid:full name`, the UID -1 for a name with no
        // account; anything else is Samba speaking (a deprecated option).
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            let mut fields = line.splitn(3, ':');
            let (Some(name), Some(uid)) = (fields.next(), fields.next()) else { continue };
            if uid.trim().parse::<i64>().is_err() || name.is_empty() {
                continue;
            }
            let person = crate::passwd::lookup(&passwd, name).is_some_and(|(uid, gid)| {
                zendiloos_agent_proto::MANAGED_IDS.contains(&uid) && Some(gid) == users_gid
            });
            if !person {
                others.push(name.to_owned());
            }
        }
        Ok(others)
    }

    async fn put(
        &self,
        unit: &str,
        base: &Path,
        writer: Writer<'_>,
        files: &[PutFile],
    ) -> Result<(), OperationError> {
        self.put_files.put(base, unit, writer, files).await
    }

    /// Samba's passwords, with Samba stopped meanwhile (it keeps the
    /// database open) and started again if it ran.
    async fn put_samba_passwords(&self, place: &Path, bytes: &[u8]) -> Result<(), OperationError> {
        let active = zendiloos_exec::run(&self.systemctl, ["is-active", "--quiet", SAMBA], LIMITS)
            .await?
            .status
            .success();
        if active {
            self.systemctl(&["stop", SAMBA]).await?;
        }
        let written = (|| {
            if let Some(parent) = place.parent() {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| OperationError::Write(parent.to_owned(), e))?;
            }
            crate::durable::replace_mode(place, bytes, 0o600)
        })();
        if active {
            self.systemctl(&["start", SAMBA]).await?;
        }
        written
    }

    async fn systemctl(&self, args: &[&str]) -> Result<(), OperationError> {
        zendiloos_exec::run(&self.systemctl, args, LIMITS).await?.success(&self.systemctl)?;
        Ok(())
    }
}

/// A file for [`crate::put_files`].
fn put(path: Vec<String>, mode: u32, content: &FileContent) -> PutFile {
    PutFile { path, mode, content: content.clone() }
}

fn is_pem(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| text.trim_start().starts_with("-----BEGIN "))
}

/// The Backup plugin's private key as `ssh-keygen` writes it.
fn is_openssh_key(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| {
        let text = text.trim();
        text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----")
            && text.ends_with("-----END OPENSSH PRIVATE KEY-----")
    })
}

/// Its public half, one line: `ssh-ed25519 <key> [comment]`.
fn is_ed25519_line(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let line = text.strip_suffix('\n').unwrap_or(text);
    let mut parts = line.splitn(3, ' ');
    parts.next() == Some("ssh-ed25519")
        && parts.next().is_some_and(|key| {
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        })
        && parts.next().is_none_or(|comment| comment.bytes().all(|b| (0x20..0x7f).contains(&b)))
}

/// acme.sh's settings, which it reads as shell (`. account.conf`, `eval` of
/// a line): only comments and `NAME='value'` lines as acme.sh writes them
/// (or a plain value of safe characters), so reading one sets variables and
/// does nothing else.
fn is_acme_settings(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    text.lines().all(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return true;
        }
        let Some((name, value)) = line.split_once('=') else { return false };
        let name = !name.is_empty()
            && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let value = match value.strip_prefix('\'').and_then(|value| value.strip_suffix('\'')) {
            Some(quoted) => !quoted.contains('\''),
            None => value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:/@,+=".contains(&b)),
        };
        name && value
    })
}

/// What a restorable file must look like: certificates and keys are PEM,
/// the host id four bytes, the high-water file `uid=`/`gid=` lines, the
/// Backup plugin's keys OpenSSH's, acme.sh's settings only variables, a
/// project's file what Compose made of one with pins in its own places.
fn check(file: &ConfigurationFile) -> Result<(), OperationError> {
    let bytes = file.content.as_bytes();
    let refused = |why: &str| Err(OperationError::Refused(format!("{}: {why}", file.path.as_path())));
    match &file.path {
        path if !path.restorable() => refused("not restored from a backup"),
        ConfigurationPath::OwnCertificate
        | ConfigurationPath::IssuedCertificate(_)
        | ConfigurationPath::OwnKey
        | ConfigurationPath::IssuedKey(_)
        | ConfigurationPath::AcmeAccount(_, AcmeAccountFile::Key(_))
        | ConfigurationPath::AcmeCertificate { file: AcmeCertificateFile::Key, .. } => {
            if is_pem(bytes) {
                Ok(())
            } else {
                refused("not PEM")
            }
        }
        ConfigurationPath::BackupKey if !is_openssh_key(bytes) => refused("not an OpenSSH key"),
        ConfigurationPath::BackupPublicKey if !is_ed25519_line(bytes) => refused("not an Ed25519 public key"),
        ConfigurationPath::AcmeAccount(_, AcmeAccountFile::Settings | AcmeAccountFile::CaSettings(_))
        | ConfigurationPath::AcmeCertificate { file: AcmeCertificateFile::Settings, .. }
            if !is_acme_settings(bytes) =>
        {
            refused("not acme.sh's settings")
        }
        ConfigurationPath::AcmeAccount(_, AcmeAccountFile::Registration(_))
            if serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(bytes).is_err() =>
        {
            refused("not what the CA answered")
        }
        ConfigurationPath::HostId if bytes.len() != 4 => refused("not four bytes"),
        ConfigurationPath::IdHighWater => {
            let lines = std::str::from_utf8(bytes).is_ok_and(|text| {
                text.lines().all(|line| {
                    line.starts_with('#')
                        || line.trim().is_empty()
                        || ["uid=", "gid="].iter().any(|key| {
                            line.strip_prefix(key).is_some_and(|id| id.trim().parse::<u32>().is_ok())
                        })
                })
            });
            if lines { Ok(()) } else { refused("not the IDs handed out") }
        }
        ConfigurationPath::VolumeBackupKeys => {
            let keys = std::str::from_utf8(bytes).ok().and_then(ManifestKeys::parse);
            if keys.is_some() { Ok(()) } else { refused("not keys") }
        }
        _ => Ok(()),
    }
}

/// The higher of each ID in `now` and `restored`.
fn merge_high_water(now: &str, restored: &str) -> String {
    let id = |text: &str, key: &str| {
        text.lines().find_map(|line| line.strip_prefix(key)?.trim().parse::<u32>().ok())
    };
    let mut text = String::from("# The highest IDs zendiloos handed out; they are never reused.\n");
    for key in ["gid=", "uid="] {
        if let Some(highest) = id(now, key).max(id(restored, key)) {
            text.push_str(&format!("{key}{highest}\n"));
        }
    }
    text
}

/// What was found at a file's place.
enum Found {
    /// Nothing, a link or no plain file.
    Missing,
    TooLarge,
    Read(Vec<u8>),
}

/// `path` if it is a plain file (not a link), at most `max` bytes.
fn read_plain(path: &Path, max: usize) -> Result<Option<Vec<u8>>, OperationError> {
    match read_limited(path, max)? {
        Found::Missing => Ok(None),
        Found::TooLarge => {
            Err(OperationError::Refused(format!("{} is larger than {max} bytes", path.display())))
        }
        Found::Read(bytes) => Ok(Some(bytes)),
    }
}

/// `path` if it is a plain file (not a link); too large if more than `max`.
fn read_limited(path: &Path, max: usize) -> Result<Found, OperationError> {
    let file = match fs::OpenOptions::new().read(true).custom_flags(libc_nofollow()).open(path) {
        Ok(file) => file,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(Found::Missing);
        }
        // A link in its place (ELOOP) is not ours to read.
        Err(error) if error.raw_os_error() == Some(Errno::LOOP.raw_os_error()) => {
            return Ok(Found::Missing);
        }
        Err(error) => return Err(OperationError::Read(path.to_owned(), error)),
    };
    read_open(file, max, path)
}

fn read_open(file: fs::File, max: usize, shown: &Path) -> Result<Found, OperationError> {
    let meta = file.metadata().map_err(|e| OperationError::Read(shown.to_owned(), e))?;
    if !meta.is_file() || meta.nlink() == 0 {
        return Ok(Found::Missing);
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| OperationError::Read(shown.to_owned(), e))?;
    Ok(if bytes.len() > max { Found::TooLarge } else { Found::Read(bytes) })
}

/// The folder `components` below `base`, each opened without following a
/// link; none if one is missing, a link or no folder.
fn folder_below(base: &Path, components: &[&str]) -> Result<Option<OwnedFd>, OperationError> {
    let absent = |error: Errno| matches!(error, Errno::NOENT | Errno::NOTDIR | Errno::LOOP);
    let mut at = match open(base, FOLDER, Mode::empty()) {
        Ok(folder) => folder,
        Err(error) if absent(error) => return Ok(None),
        Err(error) => return Err(OperationError::Read(base.to_owned(), error.into())),
    };
    for name in components {
        at = match openat(&at, *name, FOLDER, Mode::empty()) {
            Ok(folder) => folder,
            Err(error) if absent(error) => return Ok(None),
            Err(error) => return Err(OperationError::Read(base.join(name), error.into())),
        };
    }
    Ok(Some(at))
}

/// The names in the folder `components` below `base` ([`folder_below`]),
/// sorted; none if it is not there.
fn names_below(base: &Path, components: &[&str]) -> Result<Vec<String>, OperationError> {
    let Some(folder) = folder_below(base, components)? else { return Ok(Vec::new()) };
    let listed = Dir::read_from(&folder).map_err(|e| OperationError::Read(base.to_owned(), e.into()))?;
    let mut names: Vec<String> = listed
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().ok().map(str::to_owned))
        .filter(|name| name != "." && name != "..")
        .collect();
    names.sort();
    Ok(names)
}

/// The numbered folders below `base` (`accounts/<n>`), by number.
fn numbered_below(base: &Path, components: &[&str]) -> Result<Vec<u32>, OperationError> {
    let mut numbers: Vec<u32> = names_below(base, components)?
        .iter()
        .filter(|name| !name.starts_with('0') && name.len() <= 9)
        .filter_map(|name| name.parse::<u32>().ok())
        .collect();
    numbers.sort_unstable();
    Ok(numbers)
}

/// The plain file `name` in `folder`, not through a link and without
/// waiting for a writer (a pipe in its place).
fn read_at(folder: &OwnedFd, name: &str, max: usize, shown: &Path) -> Result<Found, OperationError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let file = match openat(folder, name, flags, Mode::empty()) {
        Ok(file) => fs::File::from(file),
        Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::NXIO) => return Ok(Found::Missing),
        Err(error) => return Err(OperationError::Read(shown.to_owned(), error.into())),
    };
    read_open(file, max, shown)
}

fn libc_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// The names in `folder`; none if it is missing.
fn names(folder: &Path) -> Result<Vec<String>, OperationError> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(OperationError::Read(folder.to_owned(), error)),
    };
    let mut names: Vec<String> =
        entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect();
    names.sort();
    Ok(names)
}

/// The folders of issued certificates: numbers.
fn numbered_folders(folder: &Path) -> Result<Vec<u32>, OperationError> {
    Ok(names(folder)?
        .iter()
        .filter(|name| !name.starts_with('0') && name.len() <= 9)
        .filter_map(|name| name.parse::<u32>().ok())
        .filter(|number| folder.join(number.to_string()).is_dir())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ids_handed_out_only_rise() {
        assert_eq!(
            merge_high_water("uid=2003\n", "# kept\nuid=2010\ngid=2001\n"),
            "# The highest IDs zendiloos handed out; they are never reused.\ngid=2001\nuid=2010\n"
        );
        assert!(merge_high_water("uid=2020\ngid=2030\n", "uid=2010\n").contains("uid=2020\n"));
    }

    #[test]
    fn restorable_files_look_as_they_should() {
        let file = |path, content: &[u8]| ConfigurationFile::new(path, content.to_vec()).unwrap();
        assert!(check(&file(ConfigurationPath::OwnKey, b"-----BEGIN PRIVATE KEY-----\n")).is_ok());
        assert!(check(&file(ConfigurationPath::OwnKey, b"#!/bin/sh\n")).is_err());
        assert!(check(&file(ConfigurationPath::HostId, b"abc")).is_err());
        assert!(check(&file(ConfigurationPath::IdHighWater, b"uid=2001\nrm -rf\n")).is_err());
        assert!(check(&file(ConfigurationPath::SshSettings, b"Port 22\n")).is_err(), "through SetSsh");
    }

    const OPENSSH: &[u8] =
        b"-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\n";

    #[test]
    fn the_backup_plugins_keys_are_openssh_ones() {
        let file = |path, content: &[u8]| ConfigurationFile::new(path, content.to_vec()).unwrap();
        assert!(check(&file(ConfigurationPath::BackupKey, OPENSSH)).is_ok());
        assert!(check(&file(ConfigurationPath::BackupKey, b"-----BEGIN PRIVATE KEY-----\nx\n")).is_err());
        let public = b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGv1zDdNJ6P8b8 zendiloos-backup\n";
        assert!(check(&file(ConfigurationPath::BackupPublicKey, public)).is_ok());
        for bad in [
            &b"ssh-rsa AAAAB3NzaC1yc2E\n"[..],
            b"ssh-ed25519 AAAA\nssh-ed25519 BBBB\n",
            b"ssh-ed25519 AAAA;rm\n",
            b"ssh-ed25519 \n",
            b"command=\"sh\" ssh-ed25519 AAAA\n",
        ] {
            assert!(check(&file(ConfigurationPath::BackupPublicKey, bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn acme_shs_settings_set_variables_only() {
        let account = |content: &[u8]| {
            ConfigurationFile::new(
                ConfigurationPath::AcmeAccount(1, AcmeAccountFile::Settings),
                content.to_vec(),
            )
            .unwrap()
        };
        let written = b"\n#LOG_FILE=\"/var/lib/zendiloos-acme/acme.sh.log\"\n#LOG_LEVEL=1\n\n    \nACCOUNT_EMAIL='admin@example.org'\nSAVED_IONOS_PREFIX='__ACME_BASE64__START_cHJlZml4__ACME_BASE64__END_'\nUPGRADE_HASH=4a5b6c\n";
        assert!(check(&account(written)).is_ok());
        for bad in [
            &b"ACCOUNT_EMAIL='a'; rm -rf / #'\n"[..],
            b"ACCOUNT_EMAIL=$(id)\n",
            b"ACCOUNT_EMAIL=`id`\n",
            b"export X='y'\n",
            b"rm -rf /\n",
            b"1X='y'\n",
            b"X=\"$HOME\"\n",
            b"\xff\n",
        ] {
            assert!(check(&account(bad)).is_err(), "{bad:?}");
        }
        let key = ConfigurationPath::AcmeAccount(
            1,
            AcmeAccountFile::Key(zendiloos_agent_proto::AcmeCa::LetsEncrypt),
        );
        assert!(
            check(
                &ConfigurationFile::new(key.clone(), b"-----BEGIN EC PRIVATE KEY-----\n".to_vec()).unwrap()
            )
            .is_ok()
        );
        assert!(check(&ConfigurationFile::new(key, b"#!/bin/sh\n".to_vec()).unwrap()).is_err());
        let json = ConfigurationPath::AcmeAccount(
            1,
            AcmeAccountFile::Registration(zendiloos_agent_proto::AcmeCa::LetsEncrypt),
        );
        assert!(
            check(&ConfigurationFile::new(json.clone(), br#"{"status":"valid"}"#.to_vec()).unwrap()).is_ok()
        );
        assert!(check(&ConfigurationFile::new(json, b"[1]".to_vec()).unwrap()).is_err());
        let certificate = ConfigurationPath::AcmeCertificate {
            certificate: 3,
            name: AcmeDomain::parse("nas.example.org").unwrap(),
            ecc: false,
            file: AcmeCertificateFile::Settings,
        };
        let conf = b"Le_Domain='nas.example.org'\nLe_Alt='no'\nLe_Keylength='2048'\nLe_API='https://acme-v02.api.letsencrypt.org/directory'\n";
        assert!(check(&ConfigurationFile::new(certificate.clone(), conf.to_vec()).unwrap()).is_ok());
        assert!(
            check(&ConfigurationFile::new(certificate, b"Le_Domain='a'\nreboot\n".to_vec()).unwrap())
                .is_err()
        );
    }
}
