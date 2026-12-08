//! The plugin's rules: where sandboxes are offered, what the machine should
//! bring, where their storage is and how base images are numbered; and a
//! sandbox's.

use zendiloos_kernel::Timestamp;

mod checkpoint;
mod keys;
mod network;
mod opening;
mod sandbox;

pub use checkpoint::*;
pub use keys::*;
pub use network::*;
pub use opening::*;
pub use sandbox::*;

/// The architectures sandboxes are offered on: a sandbox is QEMU's `q35`
/// machine on amd64 and its `virt` machine on arm64, both started from
/// the base's kernel without firmware of the UEFI kind.
pub const ARCHITECTURES: [&str; 2] = ["amd64", "arm64"];

/// The memory below which the page warns: the NAS, ZFS's cache and one
/// sandbox of 4 GiB. Not refused.
pub const MEMORY_RECOMMENDED: u64 = 8 << 30;

/// Where the sandboxes' storage is: the dataset `<pool>/zendiloos.sandboxes`
/// mounted at `/volume<N>/@sandboxes`. One pool holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    pub pool: String,
    pub volume: u16,
}

/// A base image's state, as zendiloosd keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseState {
    /// Its job builds it.
    Building,
    /// Built: sandboxes are made from it.
    Ready,
}

impl BaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Building => "building",
            Self::Ready => "ready",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "building" => Some(Self::Building),
            "ready" => Some(Self::Ready),
            _ => None,
        }
    }
}

/// A base image: Debian built on the NAS, its zvol `base-<n>` with the
/// snapshot `@ready`, and its kernel and initramfs beside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// Counted up from 1; a number is never used twice.
    pub number: u32,
    pub state: BaseState,
    /// `/etc/debian_version` of its tree: `13.2`.
    pub debian: Option<String>,
    /// Its kernel's version: `6.12.57+deb13-cloud-amd64`.
    pub kernel: Option<String>,
    /// What its zvol holds.
    pub bytes: Option<u64>,
    pub started_at: Timestamp,
    pub built_at: Option<Timestamp>,
}

impl Base {
    /// `base-<n>`, as its zvol and folder are named.
    pub fn name(&self) -> String {
        base_name(self.number)
    }
}

/// `base-<n>`.
pub fn base_name(number: u32) -> String {
    format!("base-{number}")
}

/// The number of the next base: one more than any recorded, on the host,
/// or ever given (`last`, kept apart: a base removed or a build that failed
/// leaves its number taken), so a number is never used twice (a sandbox's
/// disk names the base it was cloned from).
pub fn next_number(recorded: &[u32], on_host: &[u32], last: u32) -> u32 {
    recorded.iter().chain(on_host).copied().chain([last]).max().unwrap_or(0) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_never_used_twice() {
        assert_eq!(next_number(&[], &[], 0), 1);
        assert_eq!(next_number(&[1, 2], &[], 0), 3);
        // One the host has and the records not (a build cut off, or a
        // configuration restored from before it) counts too.
        assert_eq!(next_number(&[1], &[4], 0), 5);
        // The newest removed, or a build that failed: its number stays taken.
        assert_eq!(next_number(&[1], &[1], 3), 4);
        assert_eq!(next_number(&[], &[], 7), 8);
        assert_eq!(base_name(3), "base-3");
    }

    #[test]
    fn states_are_kept_by_name() {
        for state in [BaseState::Building, BaseState::Ready] {
            assert_eq!(BaseState::parse(state.as_str()), Some(state));
        }
        assert_eq!(BaseState::parse("failed"), None);
    }
}
