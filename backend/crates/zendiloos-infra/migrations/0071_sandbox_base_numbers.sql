-- Sandboxes: the highest number a base image was ever given
-- (zendiloos-sandboxes, docs/architecture.md, 4.17), so that the number of
-- one removed, or of one whose build failed, is never given again: a
-- sandbox's system disk names the base it was cloned from. Kept apart from
-- `sandbox_settings`, whose row goes when the storage is taken off its pool.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE sandbox_base_numbers (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    last INTEGER NOT NULL CHECK (last BETWEEN 0 AND 99999)
) STRICT;

INSERT INTO sandbox_base_numbers (id, last) SELECT 1, coalesce(max(number), 0) FROM sandbox_bases;
