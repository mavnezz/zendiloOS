//! A configuration backup: one file, `zendiloos-config-<name>-<UTC
//! time>.tar.zst.age`, a tar archive compressed with zstd and encrypted
//! with age's passphrase (scrypt); inside, a manifest first, then the
//! database and the host's files.
//!
//! The backups a plan writes are recorded as written; those beyond the
//! ones kept are removed in the order they were written, never by the time
//! in a name: a folder others may write to, a clock that was wrong, or
//! another machine's backups in the same folder decide nothing
//! ([`retention`]).

use zendiloos_kernel::Timestamp;

/// The archive's layout; a backup of another is refused.
pub const FORMAT: u32 = 1;
pub const PREFIX: &str = "zendiloos-config-";
pub const SUFFIX: &str = ".tar.zst.age";

/// What a backup says of itself, before anything of it is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub format: u32,
    /// zendiloOS's version that made it.
    pub version: String,
    /// The database's schema: its newest migration.
    pub schema: i64,
    pub host_name: String,
    pub created_at: Timestamp,
}

/// The file name of a backup of `host` made at `at`: its name as a file
/// name takes it, and the time as `20261112T030000Z`.
pub fn archive_name(host: &str, at: Timestamp) -> String {
    let host: String = host
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' })
        .take(63)
        .collect();
    let host = if host.is_empty() { "nas".to_owned() } else { host };
    let t = at.utc();
    format!(
        "{PREFIX}{host}-{:04}{:02}{:02}T{:02}{:02}{:02}Z{SUFFIX}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// The time part of a backup's name (`20261112T030000Z`), if it is one.
pub fn stamp(name: &str) -> Option<&str> {
    let middle = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let stamp = middle.rsplit('-').next()?;
    let digits = stamp.len() == 16
        && stamp.as_bytes()[8] == b'T'
        && stamp.ends_with('Z')
        && stamp.bytes().enumerate().all(|(at, b)| at == 8 || at == 15 || b.is_ascii_digit());
    (digits && middle.len() > stamp.len() + 1).then_some(stamp)
}

/// The machine's part of a backup's name (`office` of
/// `zendiloos-config-office-20261112T030000Z.tar.zst.age`), if it is one.
pub fn host_part(name: &str) -> Option<&str> {
    let stamp = stamp(name)?;
    let middle = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    middle.strip_suffix(stamp)?.strip_suffix('-')
}

/// A file in a target folder: its name and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderFile {
    pub name: String,
    pub bytes: u64,
}

/// A backup the plan wrote into a target folder, as recorded: `id` goes up
/// in the order they were written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenBackup {
    pub id: i64,
    pub name: String,
    pub bytes: u64,
}

/// What to do with the backups recorded for a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retention {
    /// Beyond those kept: removed from the folder, then forgotten.
    pub remove: Vec<WrittenBackup>,
    /// No longer the file written (gone, or another of that name now):
    /// forgotten, the folder left as it is.
    pub forget: Vec<WrittenBackup>,
}

/// Of the backups recorded for a folder (`written`, in any order) and the
/// files in it now, those to remove so that the last `keep` written stay,
/// at least one; `just_written` never goes. Only a recorded backup still
/// there with its size counts or goes; files nobody recorded are never
/// touched, whatever their names say.
pub fn retention(
    written: &[WrittenBackup],
    files: &[FolderFile],
    keep: usize,
    just_written: &str,
) -> Retention {
    let mut written: Vec<&WrittenBackup> = written.iter().collect();
    written.sort_by_key(|backup| std::cmp::Reverse(backup.id));
    let mut retention = Retention::default();
    let mut seen = std::collections::BTreeSet::new();
    let mut kept = 0;
    for backup in written {
        let there = files.iter().any(|file| file.name == backup.name && file.bytes == backup.bytes);
        // Recorded twice (written again under its name): the newer record is the file.
        if !there || !seen.insert(backup.name.as_str()) {
            retention.forget.push(backup.clone());
        } else if kept < keep.max(1) || backup.name == just_written {
            kept += 1;
        } else {
            retention.remove.push(backup.clone());
        }
    }
    retention
}

/// The backups of this machine in a folder no backup was recorded for yet,
/// written before records were kept (or by this machine before it was set
/// up anew): named like `just_written`, the machine's part the same, and
/// stamped no later than it. Oldest first, to be recorded in that order
/// before it. A name stamped later than now is no backup of this machine.
pub fn adoptable(files: &[FolderFile], just_written: &str) -> Vec<FolderFile> {
    let (Some(host), Some(now)) = (host_part(just_written), stamp(just_written)) else { return Vec::new() };
    let mut found: Vec<&FolderFile> = files
        .iter()
        .filter(|file| file.name != just_written)
        .filter(|file| host_part(&file.name) == Some(host) && stamp(&file.name).is_some_and(|at| at <= now))
        .collect();
    found.sort_by(|a, b| stamp(&a.name).cmp(&stamp(&b.name)));
    found.into_iter().cloned().collect()
}

/// How a backup's database stands to this release's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFit {
    /// The same migrations.
    Current,
    /// Older: the migrations it lacks run when it is opened.
    Older,
    /// Newer than this release knows: refused, never guessed at.
    Newer,
}

pub fn fit(found: i64, supported: i64) -> SchemaFit {
    match found.cmp(&supported) {
        std::cmp::Ordering::Equal => SchemaFit::Current,
        std::cmp::Ordering::Less => SchemaFit::Older,
        std::cmp::Ordering::Greater => SchemaFit::Newer,
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_kernel::UtcTime;

    use super::*;

    fn at(day: u8, hour: u8) -> Timestamp {
        UtcTime { year: 2026, month: 11, day, hour, minute: 0, second: 0 }.timestamp().unwrap()
    }

    #[test]
    fn names_say_the_machine_and_the_time() {
        assert_eq!(archive_name("office", at(12, 3)), "zendiloos-config-office-20261112T030000Z.tar.zst.age");
        assert_eq!(archive_name("My NAS", at(12, 3)), "zendiloos-config-my-nas-20261112T030000Z.tar.zst.age");
        assert_eq!(archive_name("", at(12, 3)), "zendiloos-config-nas-20261112T030000Z.tar.zst.age");
        assert_eq!(stamp(&archive_name("zendiloos-vm2", at(1, 0))), Some("20261101T000000Z"));
        for other in [
            "photo.jpg",
            "zendiloos-config-20261112T030000Z.tar.zst.age",
            "zendiloos-config-nas-2026111T030000Z.tar.zst.age",
            "zendiloos-config-nas-20261112T030000Z.tar.zst",
        ] {
            assert_eq!(stamp(other), None, "{other}");
        }
    }

    fn file(name: &str, bytes: u64) -> FolderFile {
        FolderFile { name: name.to_owned(), bytes }
    }

    fn written(id: i64, name: &str, bytes: u64) -> WrittenBackup {
        WrittenBackup { id, name: name.to_owned(), bytes }
    }

    fn names(backups: &[WrittenBackup]) -> Vec<&str> {
        backups.iter().map(|backup| backup.name.as_str()).collect()
    }

    #[test]
    fn the_last_written_are_kept_and_nothing_else_goes() {
        let (one, two, three) =
            (archive_name("nas", at(1, 3)), archive_name("nas", at(2, 3)), archive_name("nas", at(3, 3)));
        let files = [file(&three, 30), file("notes.txt", 5), file(&one, 10), file(&two, 20)];
        let record = [written(1, &one, 10), written(2, &two, 20), written(3, &three, 30)];

        let retention = retention(&record, &files, 2, &three);

        assert_eq!(names(&retention.remove), [one.as_str()]);
        assert!(retention.forget.is_empty());
        assert!(super::retention(&record, &files, 10, &three).remove.is_empty());
        assert_eq!(super::retention(&record, &files, 0, &three).remove.len(), 2, "the last always stays");
    }

    #[test]
    fn names_from_the_future_and_of_other_machines_decide_nothing() {
        // Someone who may write the folder puts names there stamped years
        // ahead; another machine's backups lie there too.
        let planted: Vec<FolderFile> = ["a", "b", "c"]
            .iter()
            .map(|host| file(&archive_name(host, at(1, 0)).replace("2026", "2999"), 1))
            .collect();
        let other = file(&archive_name("old-nas", at(1, 0)), 7);
        let (old, new) = (archive_name("nas", at(2, 3)), archive_name("nas", at(3, 3)));
        let mut files = planted.clone();
        files.extend([other, file(&old, 10), file(&new, 20)]);
        let record = [written(1, &old, 10), written(2, &new, 20)];

        let retention = retention(&record, &files, 1, &new);

        assert_eq!(names(&retention.remove), [old.as_str()], "only what was written goes");
        assert!(retention.forget.is_empty());
    }

    #[test]
    fn the_order_written_counts_not_the_time_in_a_name() {
        // Written while the clock was ahead, then behind: the one written
        // last stays, whatever its name says.
        let ahead = archive_name("nas", at(20, 3));
        let behind = archive_name("nas", at(2, 3));
        let files = [file(&ahead, 10), file(&behind, 20)];
        let record = [written(1, &ahead, 10), written(2, &behind, 20)];

        let retention = retention(&record, &files, 1, &behind);

        assert_eq!(names(&retention.remove), [ahead.as_str()]);
    }

    #[test]
    fn a_backup_gone_or_replaced_is_forgotten_and_left_alone() {
        let (one, two, three) =
            (archive_name("nas", at(1, 3)), archive_name("nas", at(2, 3)), archive_name("nas", at(3, 3)));
        // `one` was removed by hand; `two` is another file now.
        let files = [file(&two, 99), file(&three, 30)];
        let record =
            [written(1, &one, 10), written(2, &two, 20), written(3, &three, 30), written(4, &three, 30)];

        let retention = retention(&record, &files, 1, &three);

        assert!(retention.remove.is_empty(), "{retention:?}");
        assert_eq!(retention.forget.iter().map(|b| b.id).collect::<Vec<_>>(), [3, 2, 1]);
    }

    #[test]
    fn this_machines_older_backups_are_taken_on_once() {
        let new = archive_name("nas", at(3, 3));
        let files = [
            file(&archive_name("nas", at(2, 3)), 2),
            file(&archive_name("nas", at(1, 3)), 1),
            file(&archive_name("other", at(1, 3)), 5),
            file(&archive_name("nas", at(1, 3)).replace("2026", "2999"), 9),
            file("notes.txt", 3),
            file(&new, 4),
        ];

        let found = adoptable(&files, &new);

        assert_eq!(found, [file(&archive_name("nas", at(1, 3)), 1), file(&archive_name("nas", at(2, 3)), 2)]);
        assert_eq!(host_part(&archive_name("my-nas", at(1, 3))), Some("my-nas"));
        assert_eq!(host_part("notes.txt"), None);
        assert!(adoptable(&files, "notes.txt").is_empty());
    }

    #[test]
    fn a_newer_schema_does_not_fit() {
        assert_eq!(fit(53, 55), SchemaFit::Older);
        assert_eq!(fit(55, 55), SchemaFit::Current);
        assert_eq!(fit(56, 55), SchemaFit::Newer);
    }
}
