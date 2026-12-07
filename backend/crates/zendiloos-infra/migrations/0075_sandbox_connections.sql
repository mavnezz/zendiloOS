-- The sandboxes' connection log (zendiloos-sandboxes, docs/architecture.md,
-- 4.18): what the relay told zendiloosd of each connection when it ended
-- or was refused, kept 14 days and 100 000 entries at most, the oldest
-- going first. A row `lost` says how many entries never arrived (the log
-- was read too slowly). The sandbox is named by its id, and its entries
-- stay after it was removed until they are old enough to go.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE sandbox_connections (
    -- Counted up as entries arrive: the newest is the highest.
    id          INTEGER PRIMARY KEY,
    -- When it began (a lost entry: when it was said), in milliseconds since
    -- 1970 (UTC).
    at_ms       INTEGER NOT NULL,
    -- NULL for a peer that was no running sandbox, and for a lost entry.
    sandbox     TEXT    CHECK (sandbox IS NULL OR (length(sandbox) = 12 AND sandbox NOT GLOB '*[^0-9a-f]*')),
    cid         INTEGER NOT NULL DEFAULT 0 CHECK (cid BETWEEN 0 AND 4294967295),
    service     TEXT    NOT NULL CHECK (service IN ('tcp', 'dns', 'gateway', 'lost')),
    duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
    -- `address:port`, the provider's host and port for the gateway.
    destination TEXT    CHECK (destination IS NULL OR length(destination) <= 300),
    -- The server name, the DNS question, the gateway's method and path.
    name        TEXT    CHECK (name IS NULL OR length(name) <= 300),
    status      INTEGER CHECK (status IS NULL OR status BETWEEN 0 AND 999),
    up          INTEGER NOT NULL DEFAULT 0 CHECK (up >= 0),
    down        INTEGER NOT NULL DEFAULT 0 CHECK (down >= 0),
    outcome     TEXT    NOT NULL CHECK (outcome IN ('ok', 'refused', 'failed', 'lost')),
    reason      TEXT    CHECK (reason IS NULL OR length(reason) <= 64),
    -- Refusals like it the relay left out since its last entry; for a lost
    -- entry, how many were lost.
    count       INTEGER NOT NULL DEFAULT 0 CHECK (count >= 0),
    CHECK ((service = 'lost') = (outcome = 'lost'))
) STRICT;

CREATE INDEX sandbox_connections_sandbox ON sandbox_connections (sandbox, id);
CREATE INDEX sandbox_connections_outcome ON sandbox_connections (outcome, id);
CREATE INDEX sandbox_connections_at ON sandbox_connections (at_ms);
