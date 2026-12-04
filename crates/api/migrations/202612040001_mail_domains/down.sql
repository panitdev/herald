ALTER TABLE email_receivers DROP COLUMN domain_disabled;
ALTER TABLE email_senders DROP COLUMN domain_disabled;
DROP TABLE mail_domains;
