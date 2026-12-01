-- The ZFS GUID of each share's dataset (zendiloos-sharing,
-- docs/architecture.md, 4.4), as ZFS gives it: decimal text, as it is 64
-- bits without a sign. A deletion destroys a dataset only if it still
-- carries this GUID; a dataset of the share's name that is another one (a
-- share made anew under the name, a configuration restored from before)
-- is never touched, and the share is forgotten.
--
-- NULL until known: noted when the share is made, and at every start for
-- the shares that have none, from the dataset of their name; set aside
-- (NULL) at the first start after a restore of the configuration, to be
-- noted from what the pool holds then.
--
-- Migrations are immutable once written; change the schema with a new file.
ALTER TABLE shares ADD COLUMN dataset_guid TEXT
    CHECK (dataset_guid IS NULL OR (length(dataset_guid) BETWEEN 1 AND 20 AND dataset_guid NOT GLOB '*[^0-9]*'));
