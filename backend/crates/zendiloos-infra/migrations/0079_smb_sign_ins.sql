-- Wrong passwords over SMB (docs/architecture.md, 4.5): they count towards
-- blocking an address as the web interface's do. Whether a block came from
-- them, and up to where Samba's log of failed sign-ins was read, so that a
-- restart counts nothing twice.
--
-- Migrations are immutable once written; change the schema with a new file.

-- 1: after wrong passwords over SMB; 0: at the web interface, or by an
-- administrator (`automatic` is 0).
ALTER TABLE blocked_addresses ADD COLUMN over_smb INTEGER NOT NULL DEFAULT 0 CHECK (over_smb IN (0, 1));

CREATE TABLE smb_sign_ins (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    -- As the agent's adapter in zendiloos-infra writes it (JSON).
    position TEXT    NOT NULL
) STRICT;
