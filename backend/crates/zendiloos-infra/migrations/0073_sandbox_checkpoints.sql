-- A sandbox's checkpoints (zendiloos-sandboxes, docs/architecture.md, 4.17):
-- snapshots of its folder's share, kept on the pool, not here; each
-- sandbox keeps its newest `checkpoints_keep` of them.
--
-- Migrations are immutable once written; change the schema with a new file.
ALTER TABLE sandboxes
    ADD COLUMN checkpoints_keep INTEGER NOT NULL DEFAULT 10 CHECK (checkpoints_keep BETWEEN 1 AND 100);
