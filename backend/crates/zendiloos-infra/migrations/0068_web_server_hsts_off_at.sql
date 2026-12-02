-- When HSTS was last turned off (Unix seconds), while it is off; NULL if it
-- never was on. For a year from then the web interface tells browsers to
-- forget it (max-age=0), and the certificate in use keeps its names; never
-- otherwise, as max-age=0 would also clear what an app on another port of
-- the name told browsers. Migrations are immutable once written; change
-- the schema with a new file.
ALTER TABLE web_server ADD COLUMN hsts_off_at INTEGER
    CHECK (hsts_off_at IS NULL OR hsts = 0);
