-- Sandboxes themselves (zendiloos-sandboxes, docs/architecture.md, 4.17):
-- each a libvirt domain `zendiloos-sandbox-<id>` with its system disk (a
-- clone of base `base`), its home disk and, maybe, a folder of a share it
-- works on, served by virtiofsd as `account`. Its vsock address `cid` is
-- given once, for its life: the relay knows the sandbox by it.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE sandboxes (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 12 AND id NOT GLOB '*[^0-9a-f]*'),
    -- The guest's host name too.
    name             TEXT    NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 63),
    agent            TEXT    NOT NULL CHECK (agent IN ('claude-code', 'codex', 'shell')),
    account          TEXT    NOT NULL CHECK (length(account) BETWEEN 1 AND 32),
    -- The share (by id) and the folder in it; both or neither.
    folder_share     INTEGER,
    folder_path      TEXT    CHECK (folder_path IS NULL OR length(folder_path) BETWEEN 1 AND 1024),
    folder_read_only INTEGER NOT NULL DEFAULT 0 CHECK (folder_read_only IN (0, 1)),
    vcpus            INTEGER NOT NULL CHECK (vcpus BETWEEN 1 AND 64),
    memory_mib       INTEGER NOT NULL CHECK (memory_mib >= 1024),
    system_gib       INTEGER NOT NULL CHECK (system_gib >= 8),
    home_gib         INTEGER NOT NULL CHECK (home_gib >= 1),
    autostart        INTEGER NOT NULL CHECK (autostart IN (0, 1)),
    cid              INTEGER NOT NULL UNIQUE CHECK (cid BETWEEN 3 AND 4294967294),
    uuid             TEXT    NOT NULL CHECK (length(uuid) = 36),
    base             INTEGER NOT NULL CHECK (base BETWEEN 1 AND 99999),
    record           TEXT    NOT NULL CHECK (record IN ('creating', 'ready')),
    created_at       INTEGER NOT NULL,
    started_at       INTEGER,
    stopped_at       INTEGER,
    CHECK ((folder_share IS NULL) = (folder_path IS NULL))
) STRICT;
