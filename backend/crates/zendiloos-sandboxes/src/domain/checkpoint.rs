//! A sandbox's checkpoints (docs/architecture.md, 4.17): snapshots of its
//! folder's share, each naming the sandbox, taken before a start (of a
//! read-write folder), by hand and before an undo. A sandbox keeps its
//! newest few and removes only older ones of its own; the share's own
//! snapshots and other sandboxes' are never its to remove, and the share's
//! schedules never remove one taken for a sandbox (they keep only their
//! own).

use zendiloos_kernel::Timestamp;

use super::Invalid;

/// How many checkpoints a sandbox keeps unless its settings say otherwise.
pub const DEFAULT_KEEP: u32 = 10;
/// The most a sandbox keeps: they are cheap, but the share's list of
/// snapshots (and Windows' "Previous Versions") shows them all.
pub const MAX_KEEP: u32 = 100;
/// The most changes of a folder shown at once.
pub const MAX_CHANGES: u32 = 1000;

/// How many checkpoints a sandbox keeps: 1 to [`MAX_KEEP`].
pub fn check_keep(keep: u32) -> Result<u32, Invalid> {
    if (1..=MAX_KEEP).contains(&keep) {
        Ok(keep)
    } else {
        Err(Invalid(format!("a sandbox keeps 1 to {MAX_KEEP} checkpoints")))
    }
}

/// The note a checkpoint carries in the share's list: `sandbox <name>`.
pub fn note(name: &str) -> String {
    format!("sandbox {name}")
}

/// Why a checkpoint was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointWhy {
    /// Before a start of the sandbox.
    Start,
    /// By hand: "Checkpoint now".
    Hand,
    /// Before its folder was copied back from another checkpoint.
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

/// A checkpoint of a sandbox's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// The share's snapshot: `zdl-YYYY-MM-DD_HH.MM.SS`.
    pub label: String,
    /// When ZFS took it.
    pub taken_at: Timestamp,
    /// None for one whose reason is not said.
    pub why: Option<CheckpointWhy>,
    /// What it holds that the share no longer does.
    pub used_bytes: u64,
}

/// Those of a sandbox's `checkpoints` beyond its `keep` newest: what its
/// retention removes. Newest by when ZFS took them, then by label.
pub fn outdated(checkpoints: &[Checkpoint], keep: u32) -> Vec<&Checkpoint> {
    let mut newest_first: Vec<&Checkpoint> = checkpoints.iter().collect();
    newest_first.sort_by(|a, b| (b.taken_at, &b.label).cmp(&(a.taken_at, &a.label)));
    newest_first.into_iter().skip(usize::try_from(keep).unwrap_or(usize::MAX)).collect()
}

/// What happened to an entry of a folder since a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Changed,
    Removed,
    Renamed,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Removed => "removed",
            Self::Renamed => "renamed",
        }
    }
}

/// An entry of a folder changed since a checkpoint; its path relative to
/// the folder (empty for the folder itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: String,
    /// Where one renamed within the folder went.
    pub to: Option<String>,
    pub folder: bool,
}

/// A folder's changes since a checkpoint: the first few, how many in all,
/// and whether there are more than shown.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Changes {
    pub changes: Vec<Change>,
    pub total: u64,
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(label: &str, seconds: i64) -> Checkpoint {
        Checkpoint {
            label: label.into(),
            taken_at: Timestamp::from_unix_seconds(seconds),
            why: Some(CheckpointWhy::Start),
            used_bytes: 0,
        }
    }

    #[test]
    fn retention_lets_go_of_all_but_the_newest() {
        let checkpoints = [at("c", 30), at("a", 10), at("e", 50), at("b", 20), at("d", 40)];
        let labels = |keep| -> Vec<&str> {
            outdated(&checkpoints, keep).into_iter().map(|checkpoint| checkpoint.label.as_str()).collect()
        };
        assert_eq!(labels(3), ["b", "a"]);
        assert_eq!(labels(5), Vec::<&str>::new());
        assert_eq!(labels(10), Vec::<&str>::new());
        assert_eq!(labels(1), ["d", "c", "b", "a"]);
        // Taken within one second (a label a second ahead): by label.
        let same = [at("zdl-2026-12-07_10.00.01", 100), at("zdl-2026-12-07_10.00.00", 100)];
        let gone: Vec<&str> = outdated(&same, 1).iter().map(|c| c.label.as_str()).collect();
        assert_eq!(gone, ["zdl-2026-12-07_10.00.00"]);
    }

    #[test]
    fn a_sandbox_keeps_one_to_a_hundred() {
        assert_eq!(check_keep(10), Ok(10));
        assert!(check_keep(0).is_err() && check_keep(MAX_KEEP + 1).is_err());
        assert_eq!(note("website"), "sandbox website");
        for why in [CheckpointWhy::Start, CheckpointWhy::Hand, CheckpointWhy::Undo] {
            assert_eq!(CheckpointWhy::parse(why.as_str()), Some(why));
        }
        assert_eq!(CheckpointWhy::parse("daily"), None);
        assert_eq!(ChangeKind::Renamed.as_str(), "renamed");
    }
}
