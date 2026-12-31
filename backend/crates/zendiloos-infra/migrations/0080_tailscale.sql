-- When the NAS's key for its Tailscale network expires, as last seen, and
-- the last stage of that told (zendiloos-tailscale, docs/architecture.md,
-- 4.19): `soon`, `very_soon` or `expired`, so that each is told once. One
-- row, made when there is something to keep. Everything else about
-- Tailscale is tailscaled's to know.
--
-- Migrations are immutable once written; change the schema with a new file.

CREATE TABLE tailscale_key (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    expires_at INTEGER,
    told       TEXT CHECK (told IN ('soon', 'very_soon', 'expired'))
) STRICT;
