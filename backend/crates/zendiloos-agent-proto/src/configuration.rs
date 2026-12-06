//! The configuration backup's share of the host: the files zendiloOS wrote
//! that its database does not say again (the web interface's certificates,
//! Samba's passwords, ZFS's host id, the IDs handed out, the Backup
//! plugin's SSH key, acme.sh's accounts and certificates, the projects'
//! files as they were deployed) and the accounts' Linux users and groups
//! with their IDs. Read whole into a backup, and
//! written back from one on another installation. Only these places, each
//! named by what it is, never by a path zendiloosd sends; settings the
//! agent writes from typed values (SSH, the clock, TLS, the host name) are
//! read here for zendiloosd to understand and go back through their own
//! requests, and the network's files are read only.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::{AcmeCa, AcmeDomain, BACKUP_KEY, BACKUP_STATE, GroupName, ProjectName, UserName, VmId};

/// What acme.sh keeps, its account's (`zendiloos-acme`).
pub const ACME_STATE: &str = "/var/lib/zendiloos-acme";
/// Where the agent keeps what an administrator's project was last deployed
/// from, `<project>.json`.
pub const PROJECT_FILES: &str = "/etc/zendiloos/projects";
/// Where the agent keeps the VMs' domains as it defined them, and what the
/// host's devices each VM is given are (`zendiloos-<id>.devices`).
pub const VM_DOMAINS: &str = "/etc/zendiloos/vms";
/// The most a project's file may hold in a backup: what a restore's
/// request carries at once (a request has 2 MiB, base64 takes a third
/// more). What Compose made of a project is at most 1 MiB itself.
pub const PROJECT_FILE_MAX: usize = 1024 * 1024;

/// What acme.sh keeps of an account, below `accounts/<n>/` of
/// [`ACME_STATE`] (acme.sh's `--config-home`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AcmeAccountFile {
    /// `account.conf`: acme.sh's settings of the account (its address,
    /// what a DNS provider's script saved).
    Settings,
    /// `ca/<server>/directory/account.key`: the account's key at a CA.
    Key(AcmeCa),
    /// `ca/<server>/directory/account.json`: what the CA answered when the
    /// account was registered.
    Registration(AcmeCa),
    /// `ca/<server>/directory/ca.conf`: the account's URL at the CA.
    CaSettings(AcmeCa),
}

impl AcmeAccountFile {
    /// Every file of an account, in the order a backup reads them.
    pub fn all() -> Vec<Self> {
        let mut all = vec![Self::Settings];
        for ca in AcmeCa::ALL {
            all.extend([Self::Key(ca), Self::Registration(ca), Self::CaSettings(ca)]);
        }
        all
    }

    /// Its path below the account's folder.
    fn components(self) -> Vec<&'static str> {
        let (ca, file) = match self {
            Self::Settings => return vec!["account.conf"],
            Self::Key(ca) => (ca, "account.key"),
            Self::Registration(ca) => (ca, "account.json"),
            Self::CaSettings(ca) => (ca, "ca.conf"),
        };
        let [host, path] = ca.folder();
        vec!["ca", host, path, file]
    }

    fn parse(components: &[&str]) -> Option<Self> {
        Self::all().into_iter().find(|file| file.components() == components)
    }
}

/// What acme.sh keeps of a certificate, below
/// `certificates/<n>/<main name>[_ecc]/` (its `--cert-home`), that a renewal
/// reads again: the rest it makes anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AcmeCertificateFile {
    /// `<name>.conf`: its names, key length and CA as acme.sh noted them.
    Settings,
    /// `<name>.key`: its key, which a renewal keeps.
    Key,
}

impl AcmeCertificateFile {
    pub const ALL: [Self; 2] = [Self::Settings, Self::Key];

    fn extension(self) -> &'static str {
        match self {
            Self::Settings => "conf",
            Self::Key => "key",
        }
    }
}

/// Where a file of the configuration lives. On the wire its absolute path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ConfigurationPath {
    /// `/etc/zendiloos/tls/zendiloos.crt`: the machine's own certificate.
    OwnCertificate,
    /// `/etc/zendiloos/tls/zendiloos.key`.
    OwnKey,
    /// `/etc/zendiloos/web/certificates/<n>/fullchain.pem`: an issued one.
    IssuedCertificate(u32),
    /// `/etc/zendiloos/web/certificates/<n>/key.pem`.
    IssuedKey(u32),
    /// `/etc/zendiloos/nginx/tls.conf`: the oldest TLS version; read only.
    TlsSettings,
    /// `/etc/ssh/sshd_config.d/00-zendiloos.conf`; read only.
    SshSettings,
    /// `/etc/systemd/timesyncd.conf.d/zendiloos.conf`; read only.
    TimeServers,
    /// `/var/lib/samba/private/passdb.tdb`: the accounts' SMB passwords.
    SambaPasswords,
    /// `/etc/hostid`: ZFS's host id, by which a pool knows its machine.
    HostId,
    /// `/etc/zendiloos/id-high-water`: the highest UID and GID handed out.
    IdHighWater,
    /// `/etc/zendiloos/volume-backup-keys`: the keys the system agent signs
    /// volume backups' manifests with, one per line, the signing one first;
    /// restored, merged with those there.
    VolumeBackupKeys,
    /// `/etc/systemd/network/05-zendiloos-<name>.network` or `.netdev`;
    /// read only: a network from elsewhere is applied with confirmation.
    Network(String),
    /// `/var/lib/zendiloos-backup/id_ed25519`: the Backup plugin's key for
    /// SSH servers, which know its public half.
    BackupKey,
    /// `/var/lib/zendiloos-backup/id_ed25519.pub`.
    BackupPublicKey,
    /// `/var/lib/zendiloos-acme/accounts/<n>/…`: an account of acme.sh's.
    AcmeAccount(u32, AcmeAccountFile),
    /// `/var/lib/zendiloos-acme/certificates/<n>/<name>[_ecc]/<name>.conf`
    /// or `.key`: what acme.sh keeps of an issued certificate, by its
    /// first name and whether its key is ECDSA.
    AcmeCertificate { certificate: u32, name: AcmeDomain, ecc: bool, file: AcmeCertificateFile },
    /// `/etc/zendiloos/projects/<project>.json`: an administrator's
    /// project as it was last deployed, its binds pinned.
    Project(ProjectName),
    /// `/etc/zendiloos/vms/zendiloos-<id>.devices`: what the host's USB and
    /// PCI devices a VM is given are, recorded when it was given them and
    /// checked before each start.
    VmDevices(VmId),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a file of zendiloOS's configuration")]
pub struct InvalidConfigurationPath;

const CERTIFICATES: &str = "/etc/zendiloos/web/certificates/";
const NETWORK: &str = "/etc/systemd/network/";

/// A folder's number as the agent names them: digits, no leading zero.
fn folder_number(text: &str) -> Option<u32> {
    let valid = !text.is_empty()
        && text.len() <= 9
        && text.bytes().all(|b| b.is_ascii_digit())
        && !text.starts_with('0');
    if valid { text.parse().ok() } else { None }
}

impl ConfigurationPath {
    /// Whether a restore writes it back as the backup has it.
    pub fn restorable(&self) -> bool {
        !matches!(self, Self::TlsSettings | Self::SshSettings | Self::TimeServers | Self::Network(_))
    }

    /// The most a file of it may hold.
    pub fn max_bytes(&self) -> usize {
        match self {
            Self::SambaPasswords => 8 * 1024 * 1024,
            Self::HostId => 4,
            Self::OwnCertificate | Self::IssuedCertificate(_) => 64 * 1024,
            Self::Project(_) => PROJECT_FILE_MAX,
            _ => 16 * 1024,
        }
    }

    /// Its path below [`ACME_STATE`], for acme.sh's files.
    pub fn acme_components(&self) -> Option<Vec<String>> {
        match self {
            Self::AcmeAccount(account, file) => Some(
                ["accounts".to_owned(), account.to_string()]
                    .into_iter()
                    .chain(file.components().into_iter().map(str::to_owned))
                    .collect(),
            ),
            Self::AcmeCertificate { certificate, name, ecc, file } => {
                let folder = if *ecc { format!("{}_ecc", name.as_str()) } else { name.as_str().to_owned() };
                Some(vec![
                    "certificates".to_owned(),
                    certificate.to_string(),
                    folder,
                    format!("{}.{}", name.as_str(), file.extension()),
                ])
            }
            _ => None,
        }
    }

    fn parse_acme(rest: &str) -> Option<Self> {
        let components: Vec<&str> = rest.split('/').collect();
        match components.as_slice() {
            ["accounts", number, file @ ..] => {
                Some(Self::AcmeAccount(folder_number(number)?, AcmeAccountFile::parse(file)?))
            }
            ["certificates", number, folder, file] => {
                let certificate = folder_number(number)?;
                let (name, ecc) = match folder.strip_suffix("_ecc") {
                    Some(name) => (name, true),
                    None => (*folder, false),
                };
                let name = AcmeDomain::parse(name).ok()?;
                let file = AcmeCertificateFile::ALL
                    .into_iter()
                    .find(|kind| *file == format!("{}.{}", name.as_str(), kind.extension()))?;
                Some(Self::AcmeCertificate { certificate, name, ecc, file })
            }
            _ => None,
        }
    }

    pub fn parse(path: &str) -> Result<Self, InvalidConfigurationPath> {
        Ok(match path {
            "/etc/zendiloos/tls/zendiloos.crt" => Self::OwnCertificate,
            "/etc/zendiloos/tls/zendiloos.key" => Self::OwnKey,
            "/etc/zendiloos/nginx/tls.conf" => Self::TlsSettings,
            "/etc/ssh/sshd_config.d/00-zendiloos.conf" => Self::SshSettings,
            "/etc/systemd/timesyncd.conf.d/zendiloos.conf" => Self::TimeServers,
            "/var/lib/samba/private/passdb.tdb" => Self::SambaPasswords,
            "/etc/hostid" => Self::HostId,
            "/etc/zendiloos/id-high-water" => Self::IdHighWater,
            "/etc/zendiloos/volume-backup-keys" => Self::VolumeBackupKeys,
            _ => {
                let backup = path.strip_prefix(BACKUP_STATE).and_then(|rest| rest.strip_prefix('/'));
                let acme = path.strip_prefix(ACME_STATE).and_then(|rest| rest.strip_prefix('/'));
                let project = path
                    .strip_prefix(PROJECT_FILES)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .and_then(|rest| rest.strip_suffix(".json"));
                let vm = path
                    .strip_prefix(VM_DOMAINS)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .and_then(|rest| rest.strip_suffix(".devices"));
                if let Some(file) = backup {
                    match file.strip_prefix(BACKUP_KEY) {
                        Some("") => Self::BackupKey,
                        Some(".pub") => Self::BackupPublicKey,
                        _ => return Err(InvalidConfigurationPath),
                    }
                } else if let Some(rest) = acme {
                    Self::parse_acme(rest).ok_or(InvalidConfigurationPath)?
                } else if let Some(name) = project {
                    Self::Project(ProjectName::parse(name).map_err(|_| InvalidConfigurationPath)?)
                } else if let Some(domain) = vm {
                    Self::VmDevices(VmId::of_domain(domain).ok_or(InvalidConfigurationPath)?)
                } else if let Some(rest) = path.strip_prefix(CERTIFICATES) {
                    let (number, file) = rest.split_once('/').ok_or(InvalidConfigurationPath)?;
                    let number = folder_number(number).ok_or(InvalidConfigurationPath)?;
                    match file {
                        "fullchain.pem" => Self::IssuedCertificate(number),
                        "key.pem" => Self::IssuedKey(number),
                        _ => return Err(InvalidConfigurationPath),
                    }
                } else if let Some(name) = path.strip_prefix(NETWORK) {
                    if network_file_name(name) {
                        Self::Network(name.to_owned())
                    } else {
                        return Err(InvalidConfigurationPath);
                    }
                } else {
                    return Err(InvalidConfigurationPath);
                }
            }
        })
    }

    pub fn as_path(&self) -> String {
        match self {
            Self::OwnCertificate => "/etc/zendiloos/tls/zendiloos.crt".into(),
            Self::OwnKey => "/etc/zendiloos/tls/zendiloos.key".into(),
            Self::IssuedCertificate(n) => format!("{CERTIFICATES}{n}/fullchain.pem"),
            Self::IssuedKey(n) => format!("{CERTIFICATES}{n}/key.pem"),
            Self::TlsSettings => "/etc/zendiloos/nginx/tls.conf".into(),
            Self::SshSettings => "/etc/ssh/sshd_config.d/00-zendiloos.conf".into(),
            Self::TimeServers => "/etc/systemd/timesyncd.conf.d/zendiloos.conf".into(),
            Self::SambaPasswords => "/var/lib/samba/private/passdb.tdb".into(),
            Self::HostId => "/etc/hostid".into(),
            Self::IdHighWater => "/etc/zendiloos/id-high-water".into(),
            Self::VolumeBackupKeys => "/etc/zendiloos/volume-backup-keys".into(),
            Self::Network(name) => format!("{NETWORK}{name}"),
            Self::BackupKey => format!("{BACKUP_STATE}/{BACKUP_KEY}"),
            Self::BackupPublicKey => format!("{BACKUP_STATE}/{BACKUP_KEY}.pub"),
            Self::AcmeAccount(..) | Self::AcmeCertificate { .. } => {
                format!("{ACME_STATE}/{}", self.acme_components().unwrap_or_default().join("/"))
            }
            Self::Project(name) => format!("{PROJECT_FILES}/{}.json", name.as_str()),
            Self::VmDevices(id) => format!("{VM_DOMAINS}/{}.devices", id.domain()),
        }
    }
}

/// `05-zendiloos-<interface>.network` or `.netdev`, as the agent names its
/// systemd-networkd files.
pub fn network_file_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("05-zendiloos-") else { return false };
    let Some(interface) = rest.strip_suffix(".network").or_else(|| rest.strip_suffix(".netdev")) else {
        return false;
    };
    (1..=15).contains(&interface.len())
        && interface.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !interface.starts_with(['.', '-'])
}

impl TryFrom<String> for ConfigurationPath {
    type Error = InvalidConfigurationPath;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ConfigurationPath> for String {
    fn from(path: ConfigurationPath) -> Self {
        path.as_path()
    }
}

/// A file's content, on the wire in base64.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FileContent(Vec<u8>);

impl FileContent {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// Keys and passwords go by: never in a log.
impl std::fmt::Debug for FileContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FileContent({} bytes)", self.0.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not base64")]
pub struct InvalidFileContent;

impl TryFrom<String> for FileContent {
    type Error = InvalidFileContent;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        base64::engine::general_purpose::STANDARD.decode(value).map(Self).map_err(|_| InvalidFileContent)
    }
}

impl From<FileContent> for String {
    fn from(content: FileContent) -> Self {
        base64::engine::general_purpose::STANDARD.encode(content.0)
    }
}

/// One file of the configuration, no larger than its place allows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ConfigurationFileFields", into = "ConfigurationFileFields")]
pub struct ConfigurationFile {
    pub path: ConfigurationPath,
    pub content: FileContent,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigurationFileFields {
    path: ConfigurationPath,
    content: FileContent,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the file is larger than its place allows")]
pub struct InvalidConfigurationFile;

impl ConfigurationFile {
    pub fn new(path: ConfigurationPath, content: Vec<u8>) -> Result<Self, InvalidConfigurationFile> {
        Self::try_from(ConfigurationFileFields { path, content: FileContent(content) })
    }
}

impl TryFrom<ConfigurationFileFields> for ConfigurationFile {
    type Error = InvalidConfigurationFile;

    fn try_from(fields: ConfigurationFileFields) -> Result<Self, Self::Error> {
        if fields.content.0.len() > fields.path.max_bytes() {
            return Err(InvalidConfigurationFile);
        }
        Ok(Self { path: fields.path, content: fields.content })
    }
}

impl From<ConfigurationFile> for ConfigurationFileFields {
    fn from(file: ConfigurationFile) -> Self {
        Self { path: file.path, content: file.content }
    }
}

/// The IDs the agent hands out to people's users and groups.
pub const MANAGED_IDS: std::ops::RangeInclusive<u32> = 2000..=59999;

/// An account's Linux user, with the UID its files have on the volumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoredUser {
    pub name: UserName,
    #[serde(deserialize_with = "managed_id")]
    pub uid: u32,
}

/// A group, with its GID and members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoredGroup {
    pub name: GroupName,
    #[serde(deserialize_with = "managed_id")]
    pub gid: u32,
    pub members: Vec<UserName>,
}

fn managed_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let id = u32::deserialize(deserializer)?;
    if MANAGED_IDS.contains(&id) {
        Ok(id)
    } else {
        Err(serde::de::Error::custom("an ID zendiloOS hands out is from 2000 to 59999"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_files_are_named_by_what_they_are() {
        for path in [
            "/etc/zendiloos/tls/zendiloos.crt",
            "/etc/zendiloos/tls/zendiloos.key",
            "/etc/zendiloos/web/certificates/3/fullchain.pem",
            "/etc/zendiloos/web/certificates/12/key.pem",
            "/etc/zendiloos/nginx/tls.conf",
            "/etc/ssh/sshd_config.d/00-zendiloos.conf",
            "/etc/systemd/timesyncd.conf.d/zendiloos.conf",
            "/var/lib/samba/private/passdb.tdb",
            "/etc/hostid",
            "/etc/zendiloos/id-high-water",
            "/etc/systemd/network/05-zendiloos-enp1s0.network",
            "/etc/systemd/network/05-zendiloos-br0.netdev",
            "/var/lib/zendiloos-backup/id_ed25519",
            "/var/lib/zendiloos-backup/id_ed25519.pub",
            "/var/lib/zendiloos-acme/accounts/1/account.conf",
            "/var/lib/zendiloos-acme/accounts/1/ca/acme-v02.api.letsencrypt.org/directory/account.key",
            "/var/lib/zendiloos-acme/accounts/2/ca/acme-staging-v02.api.letsencrypt.org/directory/account.json",
            "/var/lib/zendiloos-acme/accounts/2/ca/acme-staging-v02.api.letsencrypt.org/directory/ca.conf",
            "/var/lib/zendiloos-acme/certificates/3/nas.example.org/nas.example.org.conf",
            "/var/lib/zendiloos-acme/certificates/3/nas.example.org_ecc/nas.example.org.key",
            "/var/lib/zendiloos-acme/certificates/4/*.example.org/*.example.org.key",
            "/etc/zendiloos/projects/teslamate.json",
            "/etc/zendiloos/vms/zendiloos-0a1b2c3d4e5f.devices",
        ] {
            let parsed = ConfigurationPath::parse(path).unwrap_or_else(|_| panic!("{path}"));
            assert_eq!(parsed.as_path(), path);
        }
        assert_eq!(
            ConfigurationPath::parse(
                "/var/lib/zendiloos-acme/certificates/3/nas.example.org_ecc/nas.example.org.key"
            ),
            Ok(ConfigurationPath::AcmeCertificate {
                certificate: 3,
                name: AcmeDomain::parse("nas.example.org").unwrap(),
                ecc: true,
                file: AcmeCertificateFile::Key,
            })
        );
        for path in [
            "/etc/shadow",
            "/etc/zendiloos/web/certificates/../../../shadow/key.pem",
            "/etc/zendiloos/web/certificates/03/key.pem",
            "/etc/zendiloos/web/certificates/3/other.pem",
            "/etc/zendiloos/web/certificates/3",
            "/etc/systemd/network/10-other.network",
            "/etc/systemd/network/05-zendiloos-../x.network",
            "/etc/systemd/network/05-zendiloos-enp1s0.link",
            "/etc/hostid/",
            "/var/lib/zendiloos-backup/id_rsa",
            "/var/lib/zendiloos-backup/id_ed25519/",
            "/var/lib/zendiloos-backup",
            "/var/lib/zendiloos-acme/accounts/1/http.header",
            "/var/lib/zendiloos-acme/accounts/01/account.conf",
            "/var/lib/zendiloos-acme/accounts/1/ca/evil.example.org/directory/account.key",
            "/var/lib/zendiloos-acme/accounts/1/ca/../../account.conf",
            "/var/lib/zendiloos-acme/certificates/3/nas.example.org/other.example.org.key",
            "/var/lib/zendiloos-acme/certificates/3/nas.example.org/nas.example.org.cer",
            "/var/lib/zendiloos-acme/certificates/3/../nas.example.org.key",
            "/var/lib/zendiloos-acme/certificates/3/nas.example.org/sub/nas.example.org.key",
            "/var/lib/zendiloos-acme/webroot/x",
            "/etc/zendiloos/projects/Tesla.json",
            "/etc/zendiloos/projects/../shadow.json",
            "/etc/zendiloos/projects/teslamate.json.pull",
            "/etc/zendiloos/apps/kuma.json",
            "/etc/zendiloos/vms/zendiloos-0a1b2c3d4e5f.xml",
            "/etc/zendiloos/vms/zendiloos-0A1B2C3D4E5F.devices",
            "/etc/zendiloos/vms/other-0a1b2c3d4e5f.devices",
            "/etc/zendiloos/vms/zendiloos-../x.devices",
        ] {
            assert!(ConfigurationPath::parse(path).is_err(), "{path}");
        }
        let devices = ConfigurationPath::VmDevices(VmId::parse("0a1b2c3d4e5f").unwrap());
        assert!(devices.restorable() && devices.max_bytes() == 16 * 1024);
        assert!(
            ConfigurationPath::SambaPasswords.restorable() && ConfigurationPath::IssuedKey(1).restorable()
        );
        assert!(!ConfigurationPath::SshSettings.restorable());
        assert!(!ConfigurationPath::Network("05-zendiloos-eth0.network".into()).restorable());
        assert!(
            ConfigurationPath::BackupKey.restorable()
                && ConfigurationPath::AcmeAccount(1, AcmeAccountFile::Settings).restorable()
        );
        let project = ConfigurationPath::Project(ProjectName::parse("immich").unwrap());
        assert!(project.restorable() && project.max_bytes() == PROJECT_FILE_MAX);
        assert_eq!(AcmeAccountFile::all().len(), 7, "the settings and three files per CA");
    }

    #[test]
    fn contents_travel_as_base64_within_their_limit() {
        let file = ConfigurationFile::new(ConfigurationPath::HostId, vec![1, 2, 3, 4]).unwrap();
        let json = serde_json::to_string(&file).unwrap();
        assert_eq!(json, r#"{"path":"/etc/hostid","content":"AQIDBA=="}"#);
        assert_eq!(serde_json::from_str::<ConfigurationFile>(&json).unwrap(), file);
        assert!(ConfigurationFile::new(ConfigurationPath::HostId, vec![0; 5]).is_err());
        assert!(
            serde_json::from_str::<ConfigurationFile>(r#"{"path":"/etc/hostid","content":"AQIDBAU="}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<ConfigurationFile>(r#"{"path":"/etc/hostid","content":"*"}"#).is_err()
        );
        assert_eq!(format!("{:?}", file.content), "FileContent(4 bytes)");
    }

    #[test]
    fn restored_ids_are_the_managed_ones() {
        assert!(serde_json::from_str::<RestoredUser>(r#"{"name":"anna","uid":2001}"#).is_ok());
        assert!(serde_json::from_str::<RestoredUser>(r#"{"name":"anna","uid":0}"#).is_err());
        assert!(serde_json::from_str::<RestoredUser>(r#"{"name":"anna","uid":1000}"#).is_err());
        assert!(
            serde_json::from_str::<RestoredGroup>(r#"{"name":"family","gid":60000,"members":[]}"#).is_err()
        );
    }
}
