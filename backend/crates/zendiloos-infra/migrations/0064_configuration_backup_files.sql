-- The backups the configuration backup's plan wrote (zendiloos-recovery,
-- docs/architecture.md, 4.15), each with the folder it went into and its
-- size, in the order written (`id`). Only these count towards the plan's
-- `keep`, and only these are removed beyond it, the oldest written first;
-- the time in a file's name decides nothing, nor does a file in the folder
-- nobody recorded (another machine's backups, a name someone else put
-- there). A recorded file no longer there with its size is forgotten and
-- left alone.
--
-- This machine's backups already in a folder that has none recorded (those
-- written before this table, or before the machine was set up anew or its
-- configuration restored) are recorded at the next run, once: named after
-- this machine and stamped no later than that run. A share that goes takes
-- its records with it.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE configuration_backup_files (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    target_kind TEXT    NOT NULL CHECK (target_kind IN ('share', 'drive')),
    share_id    INTEGER REFERENCES shares (id) ON DELETE CASCADE,
    drive       TEXT,
    folder      TEXT    NOT NULL CHECK (length(folder) <= 1024),
    name        TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
    bytes       INTEGER NOT NULL CHECK (bytes >= 0),
    CHECK ((target_kind = 'share') = (share_id IS NOT NULL)),
    CHECK ((target_kind = 'drive') = (drive IS NOT NULL))
) STRICT;

CREATE INDEX configuration_backup_files_by_folder
    ON configuration_backup_files (target_kind, share_id, drive, folder);
