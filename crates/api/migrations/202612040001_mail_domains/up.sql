-- Mail configuration only. Ownership is always read from Surge.
CREATE TABLE mail_domains (
    name TEXT PRIMARY KEY CHECK (name = lower(name)),
    records JSONB NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(records) = 'array'),
    check_status JSONB NOT NULL DEFAULT '{"inbound":false,"outbound":false}',
    checked_at TIMESTAMPTZ,
    error TEXT
);
INSERT INTO mail_domains (name)
SELECT lower(mail_domain) FROM email_receivers WHERE mail_domain IS NOT NULL
UNION SELECT lower(mail_domain) FROM email_senders WHERE mail_domain IS NOT NULL;

-- Distinguish verification suspension from an operator disabling a unit.
ALTER TABLE email_receivers ADD COLUMN domain_disabled BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE email_senders ADD COLUMN domain_disabled BOOLEAN NOT NULL DEFAULT false;
UPDATE email_receivers SET domain_disabled = true, is_active = false WHERE mail_domain IS NOT NULL AND is_active;
UPDATE email_senders SET domain_disabled = true, is_active = false WHERE mail_domain IS NOT NULL AND is_active;
