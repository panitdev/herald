-- Bindings are not reconstructed; addresses come back unbound.
ALTER TABLE addresses
    ADD COLUMN sender_id BIGINT REFERENCES email_senders(id) ON DELETE SET NULL;
CREATE INDEX idx_addresses_sender ON addresses(sender_id) WHERE sender_id IS NOT NULL;
