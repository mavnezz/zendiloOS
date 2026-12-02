-- Whether the web interface tells browsers to use nothing but HTTPS for
-- its name (HSTS, a year), as set on the Web interface page: off unless
-- turned on, and only with a certificate from an authority, never the
-- machine's own. Migrations are immutable once written; change the schema
-- with a new file.
ALTER TABLE web_server ADD COLUMN hsts INTEGER NOT NULL DEFAULT 0
    CHECK (hsts IN (0, 1) AND (hsts = 0 OR certificate_id IS NOT NULL));
