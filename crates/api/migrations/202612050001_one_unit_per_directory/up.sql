-- A unit serves its directory's single Surge domain, so units no longer name
-- a domain and each directory has at most one receiver and one sender.
-- Refuse ambiguous data instead of choosing which unit survives.
DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM email_receivers GROUP BY directory_id HAVING count(*) > 1) THEN
        RAISE EXCEPTION 'A directory has more than one receiver; delete the extras before migrating';
    END IF;
    IF EXISTS (SELECT 1 FROM email_senders GROUP BY directory_id HAVING count(*) > 1) THEN
        RAISE EXCEPTION 'A directory has more than one sender; delete the extras before migrating';
    END IF;
END $$;

-- is_active becomes the operator's enabled flag and liveness is computed from
-- Surge and DNS status, so undo the verification suspension 202612040001
-- applied. An operator disable (is_active without domain_disabled) is kept.
UPDATE email_receivers SET is_active = true WHERE domain_disabled;
UPDATE email_senders SET is_active = true WHERE domain_disabled;

-- Dropping the columns also drops their indexes, including the receivers'
-- global unique index on mail_domain. mail_domains keeps the mail records.
ALTER TABLE email_receivers DROP COLUMN mail_domain, DROP COLUMN domain_disabled;
ALTER TABLE email_senders DROP COLUMN mail_domain, DROP COLUMN domain_disabled;

-- Inbound routing follows the receiver's directory, not a per-address binding.
ALTER TABLE addresses DROP COLUMN receiver_id;

DROP INDEX idx_email_receivers_directory;
DROP INDEX idx_email_senders_directory;
CREATE UNIQUE INDEX idx_email_receivers_directory ON email_receivers(directory_id);
CREATE UNIQUE INDEX idx_email_senders_directory ON email_senders(directory_id);
