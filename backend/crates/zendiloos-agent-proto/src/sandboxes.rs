//! Sandboxes, small virtual machines for coding agents (docs/architecture.md,
//! 4.17): what zendiloosd may ask of the agent about the plugin, its storage
//! and the base images every sandbox's system disk is cloned from. Every
//! value is checked here, while the request is read.

use serde::{Deserialize, Serialize};

use crate::{PoolName, VolumeNumber};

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
/// The guest tools' program on that disk, which the base image's unit
/// `zendiloos-guest.service` starts.
pub const SANDBOX_GUEST_PROGRAM: &str = "zendiloos-sandbox-guest";
/// The label of a sandbox's home disk, mounted at `/home/agent`.
pub const SANDBOX_HOME_LABEL: &str = "zendiloos-home";
/// The virtiofs tag of a sandbox's folder, mounted at `/workspace`.
pub const SANDBOX_FOLDER_TAG: &str = "workspace";
/// The account the agent works as in a sandbox, and its UID and GID.
pub const SANDBOX_ACCOUNT: &str = "agent";
pub const SANDBOX_ACCOUNT_ID: u32 = 1000;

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
        let off = Request::RemoveSandboxStorage { pool, volume };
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
}
