-- What administrators were last told of each pool's damage
-- (zendiloos-storage, docs/architecture.md, 4.2), by the pool's GUID, so
-- that a look after a restart tells what is new since and repeats nothing:
-- the count of permanent data errors, lowered again as it falls, and when
-- the last finished scan known started (Unix seconds).
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE pool_errors_told (
    guid            TEXT NOT NULL PRIMARY KEY CHECK (length(guid) BETWEEN 1 AND 20 AND guid NOT GLOB '*[^0-9]*'),
    data_errors     INTEGER NOT NULL CHECK (data_errors >= 0),
    scan_started_at INTEGER
) STRICT;
