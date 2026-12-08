-- What is opened to each sandbox although the relay's rules close it
-- (zendiloos-sandboxes, docs/architecture.md, 4.18): hosts and networks in
-- the LAN, the NAS itself on a port named. Written as zendiloosd writes
-- them (`192.168.1.20`, `192.168.1.0/24`, `10.20.30.79:5432`), one space
-- between two; empty for none. 64 at most, each 21 bytes at most.
--
-- Migrations are immutable once written; change the schema with a new file.
ALTER TABLE sandboxes ADD COLUMN openings TEXT NOT NULL DEFAULT '' CHECK (length(openings) <= 1408);
