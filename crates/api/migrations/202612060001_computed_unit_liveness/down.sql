ALTER TABLE mail_domains
    ALTER COLUMN check_status SET DEFAULT '{"inbound":false,"outbound":false}';
UPDATE mail_domains SET check_status = DEFAULT, checked_at = NULL;
DROP INDEX idx_mail_domains_directory;
ALTER TABLE mail_domains DROP COLUMN surge_checked_at, DROP COLUMN directory_id;

ALTER TABLE email_senders RENAME COLUMN enabled TO is_active;
ALTER TABLE email_receivers RENAME COLUMN enabled TO is_active;
