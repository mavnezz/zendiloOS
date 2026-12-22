//! A sandbox's rules (docs/architecture.md, 4.17): its name (the guest's
//! host name), its agent, resources and folder, the vsock address it is
//! given and the memory a start leaves the NAS.

use std::collections::BTreeSet;

use zendiloos_kernel::Timestamp;

use super::{Opening, SandboxKeys};

/// The lowest vsock address (CID) a sandbox is given: libvirt counts its
/// automatic ones up from 3, so the two never meet.
pub const FIRST_CID: u32 = 1000;
/// What a start leaves the NAS besides ZFS's least cache.
pub const NAS_RESERVE: u64 = 2 << 30;

pub const DEFAULT_VCPUS: u16 = 2;
pub const DEFAULT_MEMORY_MIB: u32 = 4096;
pub const DEFAULT_SYSTEM_GIB: u32 = 32;
pub const DEFAULT_HOME_GIB: u32 = 8;
pub const MAX_VCPUS: u16 = 64;
pub const MIN_MEMORY_MIB: u32 = 1024;
pub const MIN_SYSTEM_GIB: u32 = 8;
pub const MIN_HOME_GIB: u32 = 1;
pub const MAX_DISK_GIB: u32 = 64 * 1024;
/// The longest folder in a share a sandbox works on.
pub const MAX_FOLDER: usize = 1024;

/// A value a sandbox may not have, and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(pub String);

fn invalid<T>(why: &str) -> Result<T, Invalid> {
    Err(Invalid(why.to_owned()))
}

/// A sandbox's name, which is its guest's host name: 1 to 63 lowercase
/// letters, digits and `-`, not at either end.
pub fn check_name(name: &str) -> Result<String, Invalid> {
    let name = name.trim();
    let fits = (1..=63).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if fits {
        Ok(name.to_owned())
    } else {
        invalid("a sandbox's name is 1 to 63 lowercase letters, digits and '-', not at either end")
    }
}

/// Which agent a sandbox is made for: written into its guest's
/// configuration, whose guest tools install it from its publisher on its
/// first start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Opencode,
    Shell,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Shell => "shell",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::Opencode),
            "shell" => Some(Self::Shell),
            _ => None,
        }
    }
}

/// The longest command run at start.
pub const MAX_RUN_AT_START: usize = 1024;

/// A command run at every start in a tmux session of its own, for an agent
/// meant to work unattended: spaces around it dropped, none when empty;
/// one line of at most [`MAX_RUN_AT_START`] bytes, no control character.
pub fn check_run_at_start(command: &str) -> Result<Option<String>, Invalid> {
    let command = command.trim();
    if command.is_empty() {
        return Ok(None);
    }
    if command.len() > MAX_RUN_AT_START || command.chars().any(char::is_control) {
        return invalid("the command run at start is one line of 1024 bytes at most");
    }
    Ok(Some(command.to_owned()))
}

/// What a sandbox is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    pub vcpus: u16,
    pub memory_mib: u32,
    pub system_gib: u32,
    pub home_gib: u32,
}

impl Default for Resources {
    fn default() -> Self {
        Self {
            vcpus: DEFAULT_VCPUS,
            memory_mib: DEFAULT_MEMORY_MIB,
            system_gib: DEFAULT_SYSTEM_GIB,
            home_gib: DEFAULT_HOME_GIB,
        }
    }
}

impl Resources {
    /// Within their ranges and the machine's threads and memory.
    pub fn check(&self, cores: u32, memory_bytes: u64) -> Result<(), Invalid> {
        let cores = u16::try_from(cores.max(1)).unwrap_or(u16::MAX).min(MAX_VCPUS);
        if !(1..=cores).contains(&self.vcpus) {
            return Err(Invalid(format!("a sandbox has 1 to {cores} vCPUs on this machine")));
        }
        if self.memory_mib < MIN_MEMORY_MIB {
            return invalid("a sandbox has 1 GiB of memory at least");
        }
        if memory_bytes > 0 && u64::from(self.memory_mib) << 20 > memory_bytes {
            return invalid("a sandbox has no more memory than the machine");
        }
        if !(MIN_SYSTEM_GIB..=MAX_DISK_GIB).contains(&self.system_gib) {
            return invalid("a sandbox's system disk has 8 GiB at least");
        }
        if !(MIN_HOME_GIB..=MAX_DISK_GIB).contains(&self.home_gib) {
            return invalid("a sandbox's home disk has 1 GiB at least");
        }
        Ok(())
    }

    /// A disk would shrink: disks only grow.
    pub fn shrinks(&self, before: &Resources) -> bool {
        self.system_gib < before.system_gib || self.home_gib < before.home_gib
    }

    pub fn memory_bytes(&self) -> u64 {
        u64::from(self.memory_mib) << 20
    }
}

/// The folder a sandbox works on: a folder of a share, never its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub share_id: i64,
    /// In the share: names separated by `/`.
    pub path: String,
    pub read_only: bool,
}

impl Folder {
    /// Whether the two are the same folder or one is in the other.
    pub fn overlaps(&self, other: &Self) -> bool {
        let holds = |outer: &str, inner: &str| {
            inner.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        self.share_id == other.share_id && (holds(&self.path, &other.path) || holds(&other.path, &self.path))
    }
}

/// A folder in a share as it is kept: its names joined by `/`, none empty,
/// `.` or `..`, no NUL, at most [`MAX_FOLDER`] bytes; never the share's
/// root. Slashes at either end are dropped.
pub fn check_folder(path: &str) -> Result<String, Invalid> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return invalid("a sandbox works on a folder in a share, never on the share's root");
    }
    let fits = path.len() <= MAX_FOLDER
        && path.split('/').all(|name| {
            !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('\0')
        });
    if fits { Ok(path.to_owned()) } else { invalid("not a folder in a share") }
}

/// A sandbox's record's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Record {
    /// Its job makes it.
    Creating,
    Ready,
}

impl Record {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Ready => "ready",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "creating" => Some(Self::Creating),
            "ready" => Some(Self::Ready),
            _ => None,
        }
    }
}

/// A sandbox as zendiloosd keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Twelve lowercase hex digits.
    pub id: String,
    pub name: String,
    pub agent: AgentKind,
    /// The account zendiloOS manages that virtiofsd works as in the folder.
    pub account: String,
    pub folder: Option<Folder>,
    pub resources: Resources,
    /// Started by the agent as the NAS starts.
    pub autostart: bool,
    /// The key the gateway adds for it, per provider.
    pub keys: SandboxKeys,
    /// Started in a tmux session of its own at every start.
    pub run_at_start: Option<String>,
    /// How many of its checkpoints it keeps.
    pub checkpoints_keep: u32,
    /// What is opened to it although the relay's rules close it.
    pub openings: Vec<Opening>,
    /// Its vsock address, fixed in its domain.
    pub cid: u32,
    /// Its domain's UUID, kept for good.
    pub uuid: String,
    /// The base its system disk is a clone of.
    pub base: u32,
    pub record: Record,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub stopped_at: Option<Timestamp>,
}

/// The lowest CID from [`FIRST_CID`] up that is not `taken`: the sandboxes'
/// and those the relay may still hold for one removed.
pub fn next_cid(taken: &BTreeSet<u32>) -> u32 {
    (FIRST_CID..u32::MAX).find(|cid| !taken.contains(cid)).unwrap_or(u32::MAX - 1)
}

/// Whether a sandbox of `wanted` bytes may start: what the running sandboxes
/// and VMs were given (`given`), it, and the NAS's reserve (2 GiB and ZFS's
/// least cache, `arc_min`) within the machine's memory (`total`).
pub fn memory_fits(total: u64, arc_min: u64, given: u64, wanted: u64) -> bool {
    given.saturating_add(wanted).saturating_add(NAS_RESERVE).saturating_add(arc_min) <= total
}

/// What a sandbox does, as libvirt says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    /// Its job makes it.
    Creating,
    Running,
    /// QEMU holds it: most likely its storage has no space left for what
    /// its guest writes. It keeps its memory, and goes on once let.
    Paused,
    Stopped,
    /// libvirt has no domain for it (its storage's pool not imported).
    Missing,
    /// libvirt could not be asked.
    Unknown,
}

impl Power {
    /// From `virsh list`'s state, `None` for a domain not listed.
    pub fn of_virsh(state: Option<&str>) -> Self {
        match state {
            None => Self::Missing,
            Some("paused") => Self::Paused,
            Some("running" | "idle" | "blocked" | "in shutdown" | "pmsuspended") => Self::Running,
            Some(_) => Self::Stopped,
        }
    }

    /// Its QEMU is there, with its memory, disks and folder: running or
    /// paused.
    pub fn on(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Missing => "missing",
            Self::Unknown => "unknown",
        }
    }
}

/// What libvirt counts of a running sandbox (`virsh domstats`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    /// CPU time of all its vCPUs, in nanoseconds.
    pub cpu_time_ns: Option<u64>,
    /// Memory in KiB: given, what the guest sees, can use without swapping
    /// and has not used at all (through the balloon), and what QEMU holds.
    pub memory_current_kib: Option<u64>,
    pub memory_available_kib: Option<u64>,
    pub memory_usable_kib: Option<u64>,
    pub memory_unused_kib: Option<u64>,
    pub memory_rss_kib: Option<u64>,
}

impl Counters {
    /// The memory it uses, as its guest says through the balloon (in all
    /// less what it can use without swapping), else what QEMU holds, at
    /// most what it was given.
    pub fn memory_used_bytes(&self) -> Option<u64> {
        let guest = match (self.memory_available_kib, self.memory_usable_kib, self.memory_unused_kib) {
            (Some(available), Some(usable), _) => Some(available.saturating_sub(usable)),
            (Some(available), None, Some(unused)) => Some(available.saturating_sub(unused)),
            _ => None,
        };
        let held =
            self.memory_rss_kib.map(|rss| self.memory_current_kib.map_or(rss, |current| rss.min(current)));
        guest.or(held).map(|kib| kib.saturating_mul(1024))
    }
}

/// What a running sandbox uses now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    /// Busy share of its vCPUs, 0 to 100; none at the first look.
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
}

impl Load {
    /// From two looks `seconds` apart at a sandbox with `vcpus`.
    pub fn of(vcpus: u16, before: Option<&Counters>, now: &Counters, seconds: f64) -> Self {
        let cpu = match (before.and_then(|before| before.cpu_time_ns), now.cpu_time_ns) {
            (Some(then), Some(now)) if now >= then && seconds > 0.0 => Some(
                ((now - then) as f64 / 1e9 / seconds / f64::from(vcpus.max(1)) * 100.0).clamp(0.0, 100.0)
                    as f32,
            ),
            _ => None,
        };
        Self { cpu_percent: cpu, memory_used_bytes: now.memory_used_bytes() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_host_names() {
        assert_eq!(check_name(" website ").unwrap(), "website");
        assert!(check_name("nas-scripts-2").is_ok());
        for bad in ["", "Website", "-web", "web-", "web site", "web.site", &"a".repeat(64)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn resources_fit_the_machine_and_disks_only_grow() {
        let gib = 1_u64 << 30;
        assert!(Resources::default().check(8, 16 * gib).is_ok());
        let with = |change: fn(&mut Resources)| {
            let mut resources = Resources::default();
            change(&mut resources);
            resources.check(4, 8 * gib)
        };
        assert!(with(|r| r.vcpus = 0).is_err());
        assert!(with(|r| r.vcpus = 5).is_err(), "more than the machine's threads");
        assert!(with(|r| r.memory_mib = 512).is_err());
        assert!(with(|r| r.memory_mib = 16 * 1024).is_err(), "more than the machine");
        assert!(with(|r| r.system_gib = 4).is_err());
        assert!(with(|r| r.home_gib = 0).is_err());
        let before = Resources::default();
        let mut after = before;
        after.home_gib = 16;
        assert!(!after.shrinks(&before) && before.shrinks(&after));
    }

    #[test]
    fn a_folder_is_never_the_shares_root_nor_leaves_it() {
        assert_eq!(check_folder("/projects/website/").unwrap(), "projects/website");
        for bad in ["", "/", "..", "a/../b", "a//b", "./a", "a\0b"] {
            assert!(check_folder(bad).is_err(), "{bad:?}");
        }
        assert!(check_folder(&"a/".repeat(600)).is_err());
    }

    #[test]
    fn a_command_run_at_start_is_one_line() {
        assert_eq!(check_run_at_start("  ").unwrap(), None);
        assert_eq!(check_run_at_start(" claude -p 'go on' ").unwrap().as_deref(), Some("claude -p 'go on'"));
        for bad in ["a\nb", "a\tb", "a\u{1b}[2J", &"x".repeat(MAX_RUN_AT_START + 1)] {
            assert!(check_run_at_start(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cids_are_given_from_1000_up_never_twice() {
        assert_eq!(next_cid(&BTreeSet::new()), 1000);
        assert_eq!(next_cid(&[1000, 1001, 1003].into()), 1002);
        // Those the relay may still hold count as taken.
        assert_eq!(next_cid(&[3, 42].into()), 1000);
    }

    #[test]
    fn a_start_leaves_the_nas_its_reserve() {
        let gib = 1_u64 << 30;
        assert!(memory_fits(16 * gib, gib, 9 * gib, 4 * gib));
        assert!(!memory_fits(16 * gib, gib, 9 * gib + 1, 4 * gib));
        assert!(!memory_fits(4 * gib, 0, 0, 4 * gib));
        assert!(!memory_fits(u64::MAX - 1, u64::MAX, 1, 1), "never overflows into a yes");
    }

    #[test]
    fn power_and_load_from_libvirt() {
        assert_eq!(Power::of_virsh(Some("running")), Power::Running);
        assert_eq!(Power::of_virsh(Some("in shutdown")), Power::Running);
        let folder = |share_id, path: &str| Folder { share_id, path: path.into(), read_only: false };
        assert!(folder(7, "web").overlaps(&folder(7, "web")));
        assert!(
            folder(7, "web").overlaps(&folder(7, "web/site")) && folder(7, "a/b").overlaps(&folder(7, "a"))
        );
        assert!(
            !folder(7, "web").overlaps(&folder(7, "website"))
                && !folder(7, "web").overlaps(&folder(8, "web"))
        );
        assert_eq!(Power::of_virsh(Some("paused")), Power::Paused);
        assert_eq!(Power::of_virsh(Some("shut off")), Power::Stopped);
        assert!(Power::Running.on() && Power::Paused.on() && !Power::Stopped.on() && !Power::Missing.on());
        assert_eq!(Power::of_virsh(None), Power::Missing);
        let before = Counters { cpu_time_ns: Some(1_000_000_000), ..Counters::default() };
        let now = Counters {
            cpu_time_ns: Some(2_000_000_000),
            memory_available_kib: Some(4 << 20),
            memory_usable_kib: Some(3 << 20),
            ..Counters::default()
        };
        let load = Load::of(2, Some(&before), &now, 2.0);
        assert_eq!(load.cpu_percent, Some(25.0));
        assert_eq!(load.memory_used_bytes, Some(1 << 30));
        assert_eq!(Load::of(2, None, &now, 0.0).cpu_percent, None);
        let held = Counters {
            memory_rss_kib: Some(600 << 10),
            memory_current_kib: Some(512 << 10),
            ..Counters::default()
        };
        assert_eq!(held.memory_used_bytes(), Some(512 << 20));
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Opencode, AgentKind::Shell] {
            assert_eq!(AgentKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(AgentKind::parse("aider"), None);
        assert_eq!(Record::parse(Record::Creating.as_str()), Some(Record::Creating));
    }
}
