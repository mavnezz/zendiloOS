-- The keys the sandboxes' gateway adds (zendiloos-sandboxes,
-- docs/architecture.md, 4.17 *Keys*), and what each sandbox is given:
-- a key per provider, OpenCode among the agents, a command run at start.
--
-- A key's secret is a column of its row, as the Backup plugin keeps its
-- tokens: only zendiloosd reads this database, the encrypted configuration
-- backup carries it, and nothing zendiloosd answers holds it; the relay
-- gets it for the running sandboxes that were given it.
--
-- Migrations are immutable once written; change the schema with a new file.
CREATE TABLE sandbox_keys (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 64),
    kind        TEXT    NOT NULL CHECK (kind IN ('anthropic_api_key', 'claude_token', 'openai_api_key')),
    secret      TEXT    NOT NULL CHECK (length(secret) BETWEEN 1 AND 4096),
    created_at  INTEGER NOT NULL,
    -- When its secret was last replaced, or it was added.
    replaced_at INTEGER NOT NULL
) STRICT;

-- The sandboxes anew, to let their agent be OpenCode too (a CHECK changes
-- only with its table), every column of before carried over (how many
-- checkpoints each keeps, 0073, among them); a key a sandbox uses is not
-- removed.
CREATE TABLE sandboxes_new (
    id               TEXT    PRIMARY KEY CHECK (length(id) = 12 AND id NOT GLOB '*[^0-9a-f]*'),
    -- The guest's host name too.
    name             TEXT    NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 63),
    agent            TEXT    NOT NULL CHECK (agent IN ('claude-code', 'codex', 'opencode', 'shell')),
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
    checkpoints_keep INTEGER NOT NULL DEFAULT 10 CHECK (checkpoints_keep BETWEEN 1 AND 100),
    -- The key the gateway adds for each provider; none: the guest's own
    -- credentials pass unchanged.
    anthropic_key    INTEGER REFERENCES sandbox_keys (id) ON DELETE RESTRICT,
    openai_key       INTEGER REFERENCES sandbox_keys (id) ON DELETE RESTRICT,
    -- Started in a tmux session of its own at every start.
    run_at_start     TEXT    CHECK (run_at_start IS NULL OR length(run_at_start) BETWEEN 1 AND 1024),
    CHECK ((folder_share IS NULL) = (folder_path IS NULL))
) STRICT;

INSERT INTO sandboxes_new (id, name, agent, account, folder_share, folder_path, folder_read_only, vcpus,
    memory_mib, system_gib, home_gib, autostart, cid, uuid, base, record, created_at, started_at, stopped_at,
    checkpoints_keep)
SELECT id, name, agent, account, folder_share, folder_path, folder_read_only, vcpus, memory_mib, system_gib,
    home_gib, autostart, cid, uuid, base, record, created_at, started_at, stopped_at, checkpoints_keep
FROM sandboxes;

DROP TABLE sandboxes;
ALTER TABLE sandboxes_new RENAME TO sandboxes;

CREATE INDEX sandboxes_anthropic_key ON sandboxes (anthropic_key);
CREATE INDEX sandboxes_openai_key ON sandboxes (openai_key);
