-- Offline Watershed cutover. Diesel runs this entire migration in a transaction.
-- Load watershed_address_import from Surge before starting Herald. Rollback of
-- a completed cutover requires restoring the pre-cutover database dump.
CREATE TABLE directories (
    id         UUID PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Surge migration 22's default directory, independent of deployment or domain.
INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000001');

ALTER TABLE users ADD COLUMN directory_id UUID REFERENCES directories(id);
ALTER TABLE email_receivers ADD COLUMN directory_id UUID REFERENCES directories(id);
ALTER TABLE email_senders ADD COLUMN directory_id UUID REFERENCES directories(id);

UPDATE users SET directory_id = '00000000-0000-0000-0000-000000000001';
UPDATE email_receivers SET directory_id = '00000000-0000-0000-0000-000000000001'
FROM workspaces WHERE workspaces.id = email_receivers.workspace_id AND workspaces.kind = 'system';
UPDATE email_senders SET directory_id = '00000000-0000-0000-0000-000000000001'
FROM workspaces WHERE workspaces.id = email_senders.workspace_id AND workspaces.kind = 'system';

-- Cascades delete their units; address and raw-mail bindings become NULL.
-- No address, mailbox, message, or attachment is deleted.
DELETE FROM workspaces WHERE kind IN ('personal', 'team');

ALTER TABLE users ALTER COLUMN directory_id SET NOT NULL;
ALTER TABLE email_receivers
    ALTER COLUMN directory_id SET NOT NULL,
    DROP COLUMN workspace_id;
ALTER TABLE email_senders
    ALTER COLUMN directory_id SET NOT NULL,
    DROP COLUMN workspace_id;
DROP TABLE workspace_members;
DROP TABLE workspaces;

CREATE INDEX idx_users_directory ON users(directory_id);
CREATE INDEX idx_email_receivers_directory ON email_receivers(directory_id);
CREATE INDEX idx_email_senders_directory ON email_senders(directory_id);

-- Dormant users may never have passed through ensure_user_address. Reuse an
-- existing address case-insensitively; otherwise use the user's snowflake,
-- as the original multi-address migration did. Never replace an existing ID.
DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM addresses GROUP BY lower(address) HAVING count(*) > 1) THEN
        RAISE EXCEPTION 'Watershed: Herald addresses are ambiguous ignoring case';
    END IF;
END $$;

INSERT INTO addresses (id, address, created_at)
SELECT u.id, lower(u.address), u.created_at
FROM users u
WHERE NOT EXISTS (SELECT 1 FROM addresses a WHERE lower(a.address) = lower(u.address))
ON CONFLICT (address) DO NOTHING;

INSERT INTO user_addresses (user_id, address_id, created_at)
SELECT u.id, a.id, u.created_at
FROM users u JOIN addresses a ON lower(a.address) = lower(u.address)
ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS watershed_address_import (
    surge_address_id UUID,
    address TEXT
);

-- Reject ambiguous input rather than letting UPDATE ... FROM choose a row.
DO $$ BEGIN
    IF EXISTS (
        SELECT 1 FROM watershed_address_import
        GROUP BY lower(address) HAVING count(*) > 1
    ) THEN
        RAISE EXCEPTION 'Watershed: duplicate addresses in watershed_address_import';
    END IF;
END $$;

ALTER TABLE addresses ADD COLUMN surge_address_id UUID UNIQUE;
UPDATE addresses a SET surge_address_id = i.surge_address_id
FROM watershed_address_import i WHERE lower(a.address) = lower(i.address);

DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM addresses WHERE surge_address_id IS NULL) THEN
        RAISE EXCEPTION 'Watershed: addresses are missing Surge IDs; load every address into watershed_address_import before migrating';
    END IF;
END $$;

ALTER TABLE addresses ALTER COLUMN surge_address_id SET NOT NULL;
DROP TABLE watershed_address_import;

ALTER TABLE users ADD COLUMN address_id BIGINT REFERENCES addresses(id);
UPDATE users u SET address_id = a.id
FROM user_addresses ua JOIN addresses a ON a.id = ua.address_id
WHERE ua.user_id = u.id AND lower(a.address) = lower(u.address);
ALTER TABLE users ALTER COLUMN address_id SET NOT NULL;
CREATE INDEX idx_users_address ON users(address_id);
DROP TABLE user_addresses;
ALTER TABLE users DROP COLUMN username, DROP COLUMN address;
