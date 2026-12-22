-- Which backup of the configuration runs: 'schedule' or 'manual', none
-- while none does. Still set at a start, zendiloosd's end cut it off.
ALTER TABLE configuration_backup ADD COLUMN running TEXT CHECK (running IN ('schedule', 'manual'));
