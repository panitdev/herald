-- Liveness is computed, never stored: is_active becomes the operator's
-- enabled flag, and only operators change it.
ALTER TABLE email_receivers RENAME COLUMN is_active TO enabled;
ALTER TABLE email_senders RENAME COLUMN is_active TO enabled;

-- Cached Surge status, refreshed by the reconcile job: the directory Surge
-- last reported this domain verified for. A domain belongs to at most one
-- directory and a directory has at most one domain. Surge stays the authority;
-- this cache lets the mail paths decide liveness without calling it.
ALTER TABLE mail_domains
    ADD COLUMN directory_id UUID REFERENCES directories(id),
    ADD COLUMN surge_checked_at TIMESTAMPTZ;
CREATE UNIQUE INDEX idx_mail_domains_directory ON mail_domains(directory_id);

-- Per-record results; the reconcile job rewrites them on its first pass.
ALTER TABLE mail_domains
    ALTER COLUMN check_status SET DEFAULT '{"mx":false,"spf":false,"dkim":false,"dmarc":false}';
UPDATE mail_domains SET check_status = DEFAULT, checked_at = NULL;
