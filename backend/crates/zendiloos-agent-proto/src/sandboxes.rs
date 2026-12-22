//! Sandboxes, small virtual machines for coding agents (docs/architecture.md,
//! 4.17): what zendiloosd may ask of the agent about the plugin, its storage
//! and the base images every sandbox's system disk is cloned from. Every
//! value is checked here, while the request is read.

use serde::{Deserialize, Serialize};

use crate::{AppFolder, PoolName, ShareName, SnapshotLabel, SnapshotNote, UserName, VmUuid, VolumeNumber};

/// Every sandbox's libvirt domain is named so: `zendiloos-sandbox-<id>`.
/// [`crate::VmId::of_domain`] wants twelve hexadecimal digits right after
/// `zendiloos-`, so the VMs' code never takes a sandbox for a VM.
pub const SANDBOX_DOMAIN_PREFIX: &str = "zendiloos-sandbox-";
/// The sandboxes' dataset below a pool: `<pool>/zendiloos.sandboxes`. The
/// dot keeps it from ever being a share, as for the VMs' and Docker's.
pub const SANDBOXES_DATASET: &str = "zendiloos.sandboxes";
/// Where it is mounted on the volume: `/volume<N>/@sandboxes`.
pub const SANDBOXES_DIRECTORY: &str = "@sandboxes";
/// The unit of the relay, which carries every sandbox's connections
/// (docs/architecture.md, 4.18). The plugin's installation enables it
/// where the package brought it.
pub const SANDBOX_RELAY_UNIT: &str = "zendiloos-sandbox-relay.service";
/// The label of a sandbox's system disk, a base image's ext4 file system.
pub const SANDBOX_ROOT_LABEL: &str = "zendiloos-root";
/// The label of the read-only disk with the guest tools, which every
/// sandbox is given; the base image mounts it at [`SANDBOX_GUEST_TOOLS`].
pub const SANDBOX_TOOLS_LABEL: &str = "zendiloos-tools";
/// Where the guest tools' disk is mounted in a sandbox.
pub const SANDBOX_GUEST_TOOLS: &str = "/opt/zendiloos-guest";
/// The guest tools' program on that disk, which the base image's units
/// (`zendiloos-sandbox-config`, `-network` and `-terminal.service`) start.
pub const SANDBOX_GUEST_PROGRAM: &str = "zendiloos-sandbox-guest";
/// The label of a sandbox's home disk, mounted at `/home/agent`.
pub const SANDBOX_HOME_LABEL: &str = "zendiloos-home";
/// The virtiofs tag of a sandbox's folder, mounted at `/workspace`.
pub const SANDBOX_FOLDER_TAG: &str = "workspace";
/// The account the agent works as in a sandbox, and its UID and GID.
pub const SANDBOX_ACCOUNT: &str = "agent";
pub const SANDBOX_ACCOUNT_ID: u32 = 1000;
/// Where a running sandbox's sockets, serial log and folder are:
/// `/run/zendiloos-sandboxes/<id>/`, which only its QEMU account and root
/// may enter.
pub const SANDBOX_RUN: &str = "/run/zendiloos-sandboxes";
/// The guest tools as the package ships them, the program and its units:
/// the agent makes the tools disk from this folder.
pub const SANDBOX_GUEST_FILES: &str = "/usr/lib/zendiloos/sandbox-guest";
/// The memory a start leaves the NAS besides ZFS's least cache: what the
/// sandboxes and VMs that run were given must leave this much.
pub const SANDBOX_NAS_RESERVE: u64 = 2 << 30;
/// A sandbox's QEMU runs as an account of its own, `zdl-sbx-<id>`.
pub const SANDBOX_ACCOUNT_PREFIX: &str = "zdl-sbx-";

/// Twelve lowercase hexadecimal digits, made by zendiloosd at random.
fn is_hex12(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A sandbox's id: twelve lowercase hexadecimal digits, made by zendiloosd.
/// It names the domain (`zendiloos-sandbox-<id>`) and the sandbox's zvols.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SandboxId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a sandbox id")]
pub struct InvalidSandboxId;

impl SandboxId {
    pub const LENGTH: usize = 12;

    pub fn parse(id: &str) -> Result<Self, InvalidSandboxId> {
        if is_hex12(id) { Ok(Self(id.to_owned())) } else { Err(InvalidSandboxId) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The libvirt domain: `zendiloos-sandbox-<id>`.
    pub fn domain(&self) -> String {
        format!("{SANDBOX_DOMAIN_PREFIX}{}", self.0)
    }

    /// The id of a sandbox's domain, from its name.
    pub fn of_domain(name: &str) -> Option<Self> {
        Self::parse(name.strip_prefix(SANDBOX_DOMAIN_PREFIX)?).ok()
    }

    /// The account its QEMU runs as, and that account's own group:
    /// `zdl-sbx-<id>`.
    pub fn account(&self) -> String {
        format!("{SANDBOX_ACCOUNT_PREFIX}{}", self.0)
    }

    /// Its zvols below the sandboxes' dataset: `<id>-system`, `<id>-home`.
    pub fn system_disk(&self) -> String {
        format!("{}-system", self.0)
    }

    pub fn home_disk(&self) -> String {
        format!("{}-home", self.0)
    }
}

impl TryFrom<String> for SandboxId {
    type Error = InvalidSandboxId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<SandboxId> for String {
    fn from(id: SandboxId) -> Self {
        id.0
    }
}

/// A base image by its number, counted up from 1 as images are built: its
/// zvol is `<pool>/zendiloos.sandboxes/base-<n>`, its kernel and initramfs
/// lie in `/volume<N>/@sandboxes/base-<n>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct SandboxBase(u32);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a base image's number (1 to {})", SandboxBase::MAX)]
pub struct InvalidSandboxBase;

impl SandboxBase {
    /// More than a NAS builds in its life, at one image a day.
    pub const MAX: u32 = 99_999;

    pub fn new(number: u32) -> Result<Self, InvalidSandboxBase> {
        if (1..=Self::MAX).contains(&number) { Ok(Self(number)) } else { Err(InvalidSandboxBase) }
    }

    pub fn get(self) -> u32 {
        self.0
    }

    /// Its zvol below the sandboxes' dataset, and its folder below their
    /// directory: `base-<n>`.
    pub fn name(self) -> String {
        format!("base-{}", self.0)
    }

    /// The base of a zvol's or folder's name: `base-<n>`, the number
    /// written as [`SandboxBase::name`] writes it (no leading zeros).
    pub fn of_name(name: &str) -> Option<Self> {
        let digits = name.strip_prefix("base-")?;
        if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Self::new(digits.parse().ok()?).ok()
    }
}

impl TryFrom<u32> for SandboxBase {
    type Error = InvalidSandboxBase;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<SandboxBase> for u32 {
    fn from(base: SandboxBase) -> Self {
        base.0
    }
}

/// The sandboxes' storage: the dataset `<pool>/zendiloos.sandboxes`
/// mounted at `/volume<N>/@sandboxes`, as the agent finds its mount unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxStorage {
    pub pool: PoolName,
    pub volume: VolumeNumber,
}

/// A base image as the agent finds it on the storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxBaseFacts {
    pub base: SandboxBase,
    /// Its zvol has the snapshot `@ready`, and its kernel and initramfs
    /// are beside: sandboxes can be made from it. One without is what a
    /// build left that did not finish.
    pub ready: bool,
    /// What its zvol holds, as ZFS counts it (`referenced`).
    pub referenced_bytes: u64,
    /// How many zvols are clones of its `@ready`: sandboxes' system disks.
    #[serde(default)]
    pub clones: u32,
}

/// A sandbox as the agent keeps it, in `/etc/zendiloos/sandboxes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxKept {
    pub id: SandboxId,
    pub cid: SandboxCid,
    /// As its guest's configuration names it.
    pub name: Option<String>,
}

/// What a base image's build found in the tree it made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxBaseBuilt {
    /// `/etc/debian_version` of the tree: `13.2`.
    pub debian: String,
    /// The kernel's version, as its file is named: `6.12.57+deb13-cloud-amd64`.
    pub kernel: String,
    /// What the zvol holds once written.
    pub referenced_bytes: u64,
}

/// A sandbox's vsock address, fixed in its domain: what the relay knows
/// it by. 0 to 2 are the hypervisor, the loopback and the host, and
/// `u32::MAX` means any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct SandboxCid(u32);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a sandbox's vsock address")]
pub struct InvalidSandboxCid;

impl SandboxCid {
    pub const FIRST: u32 = 3;

    pub fn new(cid: u32) -> Result<Self, InvalidSandboxCid> {
        if (Self::FIRST..u32::MAX).contains(&cid) { Ok(Self(cid)) } else { Err(InvalidSandboxCid) }
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for SandboxCid {
    type Error = InvalidSandboxCid;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<SandboxCid> for u32 {
    fn from(cid: SandboxCid) -> Self {
        cid.0
    }
}

/// The folder a sandbox works on: a folder of a share (never its root),
/// pinned at `/run/zendiloos-sandboxes/<id>/folder` while it runs and
/// served by virtiofsd as the sandbox's account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxFolder {
    pub volume: VolumeNumber,
    pub share: ShareName,
    /// In the share; never empty.
    pub path: AppFolder,
    pub read_only: bool,
}

/// The guest's configuration (the document of `zendiloos-sandbox-proto`'s
/// `config`), as zendiloosd made it: one JSON object of at most 64 KiB,
/// printable, which the domain hands the guest through fw_cfg. The agent
/// only checks that it is such an object; the guest reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SandboxGuestConfig(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a sandbox's configuration")]
pub struct InvalidSandboxGuestConfig;

impl SandboxGuestConfig {
    pub const MAX_BYTES: usize = 64 * 1024;

    pub fn parse(text: &str) -> Result<Self, InvalidSandboxGuestConfig> {
        let printable =
            text.bytes().all(|b| b == b'\n' || b == b'\t' || (b' '..=b'~').contains(&b) || b >= 0x80);
        let object = serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| value.is_object());
        if text.len() <= Self::MAX_BYTES && printable && object {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidSandboxGuestConfig)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SandboxGuestConfig {
    type Error = InvalidSandboxGuestConfig;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<SandboxGuestConfig> for String {
    fn from(config: SandboxGuestConfig) -> Self {
        config.0
    }
}

/// A sandbox as the agent makes, defines and starts it. Read only whole,
/// every value in its range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SpecFields", into = "SpecFields")]
pub struct SandboxSpec {
    pub id: SandboxId,
    /// Kept for good, so the domain defined anew stays the same machine.
    pub uuid: VmUuid,
    pub storage: SandboxStorage,
    /// The base its system disk is (or is to be) a clone of.
    pub base: SandboxBase,
    pub cid: SandboxCid,
    pub vcpus: u16,
    pub memory_mib: u32,
    /// The disks' sizes; they only grow.
    pub system_gib: u32,
    pub home_gib: u32,
    /// The account zendiloOS manages that virtiofsd works as in the folder:
    /// what the guest writes there belongs to it and `zendiloos-files`.
    pub account: UserName,
    pub folder: Option<SandboxFolder>,
    /// The agent starts it as the machine starts, once a boot.
    pub autostart: bool,
    pub guest: SandboxGuestConfig,
    /// A checkpoint of its folder is taken before each start (a
    /// read-write folder's): the pool of its share and the snapshot's note.
    pub checkpoint: Option<SandboxCheckpointAt>,
}

/// [`SandboxSpec`] as it goes over the wire, before its checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecFields {
    pub id: SandboxId,
    pub uuid: VmUuid,
    pub storage: SandboxStorage,
    pub base: SandboxBase,
    pub cid: SandboxCid,
    pub vcpus: u16,
    pub memory_mib: u32,
    pub system_gib: u32,
    pub home_gib: u32,
    pub account: UserName,
    pub folder: Option<SandboxFolder>,
    pub autostart: bool,
    pub guest: SandboxGuestConfig,
    /// Left out by a spec kept before checkpoints were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<SandboxCheckpointAt>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidSandboxSpec(String);

impl SandboxSpec {
    /// The most vCPUs a sandbox is given.
    pub const MAX_VCPUS: u16 = 64;
    /// Memory: 1 GiB to 1 TiB.
    pub const MIN_MEMORY_MIB: u32 = 1024;
    pub const MAX_MEMORY_MIB: u32 = 1 << 20;
    /// The system disk holds the base (4 GiB) and Docker's data.
    pub const MIN_SYSTEM_GIB: u32 = 8;
    pub const MIN_HOME_GIB: u32 = 1;
    pub const MAX_DISK_GIB: u32 = 64 * 1024;

    pub fn new(fields: SpecFields) -> Result<Self, InvalidSandboxSpec> {
        let invalid = |what: &str| Err(InvalidSandboxSpec(what.to_owned()));
        if !(1..=Self::MAX_VCPUS).contains(&fields.vcpus) {
            return invalid("a sandbox has 1 to 64 vCPUs");
        }
        if !(Self::MIN_MEMORY_MIB..=Self::MAX_MEMORY_MIB).contains(&fields.memory_mib) {
            return invalid("a sandbox has 1 GiB of memory at least");
        }
        if !(Self::MIN_SYSTEM_GIB..=Self::MAX_DISK_GIB).contains(&fields.system_gib) {
            return invalid("a sandbox's system disk has 8 GiB at least");
        }
        if !(Self::MIN_HOME_GIB..=Self::MAX_DISK_GIB).contains(&fields.home_gib) {
            return invalid("a sandbox's home disk has 1 GiB at least");
        }
        if fields.folder.as_ref().is_some_and(|folder| folder.path.is_whole()) {
            return invalid("a sandbox's folder is never a share's root");
        }
        if fields.checkpoint.is_some() && !fields.folder.as_ref().is_some_and(|folder| !folder.read_only) {
            return invalid("only a read-write folder has a checkpoint at each start");
        }
        Ok(Self {
            id: fields.id,
            uuid: fields.uuid,
            storage: fields.storage,
            base: fields.base,
            cid: fields.cid,
            vcpus: fields.vcpus,
            memory_mib: fields.memory_mib,
            system_gib: fields.system_gib,
            home_gib: fields.home_gib,
            account: fields.account,
            folder: fields.folder,
            autostart: fields.autostart,
            guest: fields.guest,
            checkpoint: fields.checkpoint,
        })
    }
}

impl TryFrom<SpecFields> for SandboxSpec {
    type Error = InvalidSandboxSpec;

    fn try_from(fields: SpecFields) -> Result<Self, Self::Error> {
        Self::new(fields)
    }
}

impl From<SandboxSpec> for SpecFields {
    fn from(spec: SandboxSpec) -> Self {
        Self {
            id: spec.id,
            uuid: spec.uuid,
            storage: spec.storage,
            base: spec.base,
            cid: spec.cid,
            vcpus: spec.vcpus,
            memory_mib: spec.memory_mib,
            system_gib: spec.system_gib,
            home_gib: spec.home_gib,
            account: spec.account,
            folder: spec.folder,
            autostart: spec.autostart,
            guest: spec.guest,
            checkpoint: spec.checkpoint,
        }
    }
}

/// The ZFS user property naming the sandbox a checkpoint was taken for,
/// beside the note `zendiloos:note=sandbox <name>`: the sandbox's own
/// retention looks only at those naming it, and the share's schedules
/// never at any taken by hand.
pub const CHECKPOINT_SANDBOX_PROPERTY: &str = "zendiloos:sandbox";
/// The ZFS user property saying why a checkpoint was taken.
pub const CHECKPOINT_WHY_PROPERTY: &str = "zendiloos:checkpoint";
/// The most entries of a folder's changes handed on at once.
pub const MAX_SANDBOX_CHANGES: u32 = 1000;

/// Why a sandbox's checkpoint was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointWhy {
    /// Before a start of a sandbox with a read-write folder.
    Start,
    /// By hand ("Checkpoint now").
    Hand,
    /// Before the folder was copied back from another checkpoint.
    Undo,
}

impl CheckpointWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Hand => "hand",
            Self::Undo => "undo",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Start, Self::Hand, Self::Undo].into_iter().find(|why| why.as_str() == text)
    }
}

/// What a start's checkpoint needs beside the spec's folder: the pool of
/// its share and the snapshot's note (`sandbox <name>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCheckpointAt {
    pub pool: PoolName,
    pub note: SnapshotNote,
}

/// The share a sandbox's folder is in, where its checkpoints are:
/// `<pool>/<share>`, mounted at `/volume<N>/<share>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxShare {
    pub pool: PoolName,
    pub volume: VolumeNumber,
    pub share: ShareName,
}

/// A checkpoint as the agent finds it: a snapshot of a share that names a
/// sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCheckpointFacts {
    pub label: SnapshotLabel,
    /// When ZFS took it, in seconds since the epoch.
    pub created: i64,
    /// What it holds that the share no longer does.
    pub used_bytes: u64,
    pub sandbox: SandboxId,
    /// None where the property is missing or not one of ours.
    pub why: Option<CheckpointWhy>,
}

/// What happened to an entry of a folder since a checkpoint, as `zfs diff`
/// says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxChangeKind {
    Added,
    Changed,
    Removed,
    Renamed,
}

/// One entry of a folder's changes since a checkpoint; paths relative to
/// the folder, `/` between names, bytes that are no UTF-8 replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxChange {
    pub kind: SandboxChangeKind,
    pub path: String,
    /// Where it went, for one renamed; empty where it left the folder.
    #[serde(default)]
    pub to: Option<String>,
    /// A folder rather than a file.
    #[serde(default)]
    pub folder: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VmId;

    #[test]
    fn a_sandboxs_domain_is_never_taken_for_a_vms() {
        let id = SandboxId::parse("0a1b2c3d4e5f").unwrap();
        assert_eq!(id.domain(), "zendiloos-sandbox-0a1b2c3d4e5f");
        assert_eq!(SandboxId::of_domain(&id.domain()), Some(id.clone()));
        assert_eq!(VmId::of_domain(&id.domain()), None, "the VMs' code ignores it");
        assert_eq!(SandboxId::of_domain("zendiloos-0a1b2c3d4e5f"), None, "nor is a VM a sandbox");
        for bad in ["0A1B2C3D4E5F", "0a1b2c3d4e5", "0a1b2c3d4e5f0", "0a1b2c3d4e5g", "", "../a1b2c3d4e5"] {
            assert!(SandboxId::parse(bad).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<SandboxId>("\"zendiloos\"").is_err());
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"0a1b2c3d4e5f\"");
    }

    #[test]
    fn base_images_are_numbered_from_one() {
        let base = SandboxBase::new(7).unwrap();
        assert_eq!((base.name(), base.get()), ("base-7".to_owned(), 7));
        assert_eq!(SandboxBase::of_name("base-7"), Some(base));
        assert_eq!(SandboxBase::of_name("base-12"), Some(SandboxBase::new(12).unwrap()));
        for bad in ["base-0", "base-07", "base-", "base-x", "base--1", "base-100000", "7", "base-7 "] {
            assert_eq!(SandboxBase::of_name(bad), None, "{bad}");
        }
        assert!(SandboxBase::new(0).is_err() && SandboxBase::new(SandboxBase::MAX + 1).is_err());
        assert!(serde_json::from_str::<SandboxBase>("0").is_err());
        assert_eq!(serde_json::from_str::<SandboxBase>("3").unwrap(), SandboxBase::new(3).unwrap());
    }

    #[test]
    fn a_build_takes_long_and_the_facts_only_read() {
        use crate::{Request, Role};
        let (pool, volume) = (PoolName::parse("tank").unwrap(), VolumeNumber::new(1).unwrap());
        let base = SandboxBase::new(1).unwrap();
        let build = Request::BuildSandboxBase { pool: pool.clone(), volume, base };
        assert_eq!((build.name(), build.role(), build.is_long()), ("build_sandbox_base", Role::System, true));
        assert!(!build.only_reads());
        let remove = Request::RemoveSandboxBase { pool: pool.clone(), volume, base };
        assert_eq!((remove.name(), remove.is_long()), ("remove_sandbox_base", true));
        let set_up = Request::SetUpSandboxStorage { pool: pool.clone(), volume };
        assert_eq!(
            (set_up.name(), set_up.is_long(), set_up.only_reads()),
            ("set_up_sandbox_storage", false, false)
        );
        let off = Request::RemoveSandboxStorage { pool, volume, pool_gone: false };
        assert_eq!(
            (off.name(), off.role(), off.is_long(), off.only_reads()),
            ("remove_sandbox_storage", Role::System, false, false)
        );
        let facts = Request::SandboxHost {};
        assert_eq!((facts.name(), facts.is_long(), facts.only_reads()), ("sandbox_host", false, true));
        // Read whole: nothing a caller adds goes unnoticed.
        let json = r#"{"op":"build_sandbox_base","pool":"tank","volume":1,"base":1,"mirror":"x"}"#;
        assert!(serde_json::from_str::<Request>(json).is_err());
        let json = r#"{"op":"build_sandbox_base","pool":"tank","volume":1,"base":0}"#;
        assert!(serde_json::from_str::<Request>(json).is_err());
    }

    #[test]
    fn labels_fit_ext4() {
        // ext4 keeps at most 16 bytes of a label.
        for label in [SANDBOX_ROOT_LABEL, SANDBOX_TOOLS_LABEL, SANDBOX_HOME_LABEL] {
            assert!(label.len() <= 16, "{label}");
        }
    }

    fn spec_json(change: impl FnOnce(&mut serde_json::Value)) -> serde_json::Value {
        let mut json = serde_json::json!({
            "id": "0a1b2c3d4e5f",
            "uuid": "8b45cec4-586f-4885-973a-9e24c63b82fe",
            "storage": {"pool": "tank", "volume": 1},
            "base": 2,
            "cid": 1000,
            "vcpus": 2,
            "memory_mib": 4096,
            "system_gib": 32,
            "home_gib": 8,
            "account": "alice",
            "folder": {"volume": 1, "share": "projects", "path": "website", "read_only": false},
            "autostart": false,
            "guest": "{\"version\":1,\"name\":\"website\"}"
        });
        change(&mut json);
        json
    }

    #[test]
    fn a_spec_is_read_only_whole_and_in_its_ranges() {
        let spec: SandboxSpec = serde_json::from_value(spec_json(|_| {})).unwrap();
        assert_eq!(spec.id.account(), "zdl-sbx-0a1b2c3d4e5f");
        assert_eq!(
            (spec.id.system_disk(), spec.id.home_disk()),
            ("0a1b2c3d4e5f-system".into(), "0a1b2c3d4e5f-home".into())
        );
        assert_eq!(spec.cid.get(), 1000);
        let back = serde_json::to_value(&spec).unwrap();
        assert_eq!(back, spec_json(|_| {}));
        let refused: [fn(&mut serde_json::Value); 11] = [
            |json| json["vcpus"] = 0.into(),
            |json| json["vcpus"] = 65.into(),
            |json| json["memory_mib"] = 512.into(),
            |json| json["system_gib"] = 4.into(),
            |json| json["home_gib"] = 0.into(),
            |json| json["cid"] = 2.into(),
            |json| json["cid"] = u32::MAX.into(),
            |json| json["folder"]["path"] = "".into(),
            |json| json["folder"]["path"] = "../x".into(),
            |json| json["guest"] = "[1]".into(),
            |json| json["mirror"] = "x".into(),
        ];
        for change in refused {
            let json = spec_json(change);
            assert!(serde_json::from_value::<SandboxSpec>(json.clone()).is_err(), "{json}");
        }
        let none: SandboxSpec =
            serde_json::from_value(spec_json(|json| json["folder"] = serde_json::Value::Null)).unwrap();
        assert!(none.folder.is_none());
        // A checkpoint at each start: a read-write folder's alone.
        let checkpoint = serde_json::json!({"pool": "tank", "note": "sandbox website"});
        let with: SandboxSpec =
            serde_json::from_value(spec_json(|json| json["checkpoint"] = checkpoint.clone())).unwrap();
        assert_eq!(with.checkpoint.as_ref().map(|at| at.note.as_str()), Some("sandbox website"));
        assert_eq!(serde_json::to_value(&with).unwrap()["checkpoint"], checkpoint);
        for change in [
            (|json: &mut serde_json::Value| json["folder"]["read_only"] = true.into()) as fn(&mut _),
            |json| json["folder"] = serde_json::Value::Null,
        ] {
            let json = spec_json(|json| {
                json["checkpoint"] = serde_json::json!({"pool": "tank", "note": "sandbox website"});
                change(json);
            });
            assert!(serde_json::from_value::<SandboxSpec>(json).is_err());
        }
    }

    #[test]
    fn labels_are_the_utc_time() {
        assert_eq!(SnapshotLabel::at_unix(0).unwrap().as_str(), "zdl-1970-01-01_00.00.00");
        // 2026-11-05 19:40:01 UTC, as the shares' own labels.
        assert_eq!(
            SnapshotLabel::at_unix(1_793_836_800 + 19 * 3600 + 40 * 60 + 1).unwrap().as_str(),
            "zdl-2026-11-05_19.40.01"
        );
        assert_eq!(SnapshotLabel::at_unix(951_782_400).unwrap().as_str(), "zdl-2000-02-29_00.00.00");
        assert_eq!(SnapshotLabel::at_unix(-1).unwrap().as_str(), "zdl-1969-12-31_23.59.59");
        assert!(SnapshotLabel::at_unix(i64::from(i32::MAX) * 200).is_none());
    }

    #[test]
    fn checkpoints_say_why_and_their_requests_are_classed() {
        use crate::Request;
        for why in [CheckpointWhy::Start, CheckpointWhy::Hand, CheckpointWhy::Undo] {
            assert_eq!(CheckpointWhy::parse(why.as_str()), Some(why));
        }
        assert_eq!(CheckpointWhy::parse("daily"), None);
        let share = SandboxShare {
            pool: PoolName::parse("tank").unwrap(),
            volume: VolumeNumber::new(1).unwrap(),
            share: ShareName::parse("projects").unwrap(),
        };
        let label = SnapshotLabel::parse("zdl-2026-12-07_10.00.00").unwrap();
        let folder = AppFolder::parse("web/site").unwrap();
        let changes =
            Request::SandboxChanges { share: share.clone(), label: label.clone(), folder, limit: 10 };
        assert_eq!(
            (changes.name(), changes.is_long(), changes.only_reads()),
            ("sandbox_changes", true, true)
        );
        // Places of their own, never the general long ones'.
        assert!(changes.is_sandbox_changes() && !changes.is_sandbox_undo() && !changes.is_count());
        assert!(!changes.is_volume_work() && !changes.is_backup_work() && !changes.is_walk());
        let listed = Request::SandboxCheckpoints { share: share.clone() };
        assert_eq!((listed.is_long(), listed.only_reads()), (false, true));
        let id = SandboxId::parse("0a1b2c3d4e5f").unwrap();
        let undo = Request::UndoSandboxFolder {
            sandbox: id.clone(),
            share: share.clone(),
            label: label.clone(),
            folder: AppFolder::parse("web").unwrap(),
        };
        assert_eq!((undo.name(), undo.is_long(), undo.only_reads()), ("undo_sandbox_folder", true, false));
        assert!(undo.is_sandbox_undo() && !undo.is_sandbox_changes() && !undo.is_volume_work());
        let start = Request::StartSandbox { spec: serde_json::from_value(spec_json(|_| {})).unwrap() };
        assert!(!start.is_sandbox_undo() && !start.is_sandbox_changes());
        assert!(!Request::SandboxCheckpoints { share: share.clone() }.is_sandbox_changes());
        let release = Request::ReleaseSandboxCheckpoint { sandbox: id, share, label };
        assert_eq!((release.name(), release.only_reads()), ("release_sandbox_checkpoint", false));
        let json = r#"{"op":"checkpoint_sandbox","sandbox":"0a1b2c3d4e5f","share":{"pool":"tank","volume":1,"share":"projects"},"why":"hand","note":"sandbox website"}"#;
        assert!(matches!(
            serde_json::from_str::<Request>(json).unwrap(),
            Request::CheckpointSandbox { why: CheckpointWhy::Hand, .. }
        ));
        let bad = json.replace("\"hand\"", "\"daily\"");
        assert!(serde_json::from_str::<Request>(&bad).is_err());
    }

    #[test]
    fn the_guests_configuration_is_one_printable_object() {
        assert!(SandboxGuestConfig::parse("{\"name\":\"a\",\n\"tz\":\"Europe/Berlin\"}").is_ok());
        for bad in ["", "1", "[]", "{\"a\":\"\u{1b}[31m\"}", "{\"a\":\"\0\"}"] {
            assert!(SandboxGuestConfig::parse(bad).is_err(), "{bad:?}");
        }
        let long = format!("{{\"a\":\"{}\"}}", "x".repeat(SandboxGuestConfig::MAX_BYTES));
        assert!(SandboxGuestConfig::parse(&long).is_err());
    }
}
