-- Sandboxes: the plugin's storage and its base images (zendiloos-sandboxes,
-- docs/architecture.md, 4.17).
--
-- The storage is the dataset `<pool>/zendiloos.sandboxes` of one pool
-- zendiloOS made, mounted at `/volume<N>/@sandboxes`: kept here so that a
-- configuration restored onto a NAS installed afresh knows where it was.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE sandbox_settings (
    id     INTEGER PRIMARY KEY CHECK (id = 1),
    pool   TEXT    NOT NULL CHECK (length(pool) BETWEEN 1 AND 255),
    volume INTEGER NOT NULL CHECK (volume BETWEEN 1 AND 999)
) STRICT;

-- A base image: the zvol `base-<number>` below the storage's dataset with
-- the snapshot `@ready`, its kernel and initramfs in `@sandboxes/base-<n>/`.
-- A number is never used twice. One being built is `building` until its
-- job ends; a build that fails leaves no row.
CREATE TABLE sandbox_bases (
    number     INTEGER PRIMARY KEY CHECK (number BETWEEN 1 AND 99999),
    state      TEXT    NOT NULL CHECK (state IN ('building', 'ready')),
    -- `/etc/debian_version` of its tree and its kernel's version.
    debian     TEXT    CHECK (debian IS NULL OR length(debian) <= 64),
    kernel     TEXT    CHECK (kernel IS NULL OR length(kernel) <= 128),
    -- What its zvol held once built.
    bytes      INTEGER CHECK (bytes IS NULL OR bytes >= 0),
    started_at INTEGER NOT NULL,
    built_at   INTEGER
) STRICT;
