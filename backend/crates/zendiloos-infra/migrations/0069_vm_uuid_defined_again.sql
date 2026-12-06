-- Bounded context Vms (docs/architecture.md, 4.13 and 4.15): the UUID of
-- each VM's libvirt domain, so a domain defined again from these settings
-- (after a restore onto a system disk installed afresh) is the same machine
-- to its guest; NULL until zendiloosd learnt it of a VM made before. And
-- when a VM's domain was last defined again from the database, whose UEFI
-- variables and TPM state are then new on this machine (a backup of the VM
-- brings them back); NULL once that note is dismissed or a backup was
-- restored onto it.
--
-- Migrations are immutable once written; change the schema with a new file.

ALTER TABLE vms ADD COLUMN uuid TEXT
    CHECK (uuid IS NULL OR (length(uuid) = 36 AND uuid GLOB
        '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'));
ALTER TABLE vms ADD COLUMN defined_again_at INTEGER;
