-- A session's second secret for what the browser loads by its address (a
-- download, a preview, an icon), next to the CSRF token, which now goes
-- with every request of a session. Both are handed out only when the
-- session starts. The sessions from before were made without it, and the
-- interface no longer finds their CSRF token anywhere: they end, and their
-- browsers sign in once more. The empty default authenticates nothing.
-- Migrations are immutable once written; change the schema with a new file.
DELETE FROM sessions;
ALTER TABLE sessions ADD COLUMN link_token TEXT NOT NULL DEFAULT '';
