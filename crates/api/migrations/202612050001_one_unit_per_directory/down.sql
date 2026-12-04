DROP INDEX idx_email_receivers_directory;
DROP INDEX idx_email_senders_directory;
CREATE INDEX idx_email_receivers_directory ON email_receivers(directory_id);
CREATE INDEX idx_email_senders_directory ON email_senders(directory_id);

-- Address bindings and pinned domains are not reconstructed; units come back
-- unpinned and addresses unbound.
ALTER TABLE addresses
    ADD COLUMN receiver_id BIGINT REFERENCES email_receivers(id) ON DELETE SET NULL;
CREATE INDEX idx_addresses_receiver ON addresses(receiver_id) WHERE receiver_id IS NOT NULL;
ALTER TABLE email_receivers
    ADD COLUMN mail_domain TEXT,
    ADD COLUMN domain_disabled BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE email_senders
    ADD COLUMN mail_domain TEXT,
    ADD COLUMN domain_disabled BOOLEAN NOT NULL DEFAULT false;
CREATE UNIQUE INDEX idx_email_receivers_mail_domain
    ON email_receivers(mail_domain) WHERE mail_domain IS NOT NULL;
CREATE INDEX idx_email_senders_mail_domain
    ON email_senders(mail_domain) WHERE mail_domain IS NOT NULL;
