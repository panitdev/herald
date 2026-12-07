-- Sending always uses the directory's own sender, so the per-address sender
-- binding is dead. Dropping the column also drops idx_addresses_sender.
ALTER TABLE addresses DROP COLUMN sender_id;
