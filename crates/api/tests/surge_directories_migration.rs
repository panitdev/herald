//! DATABASE_URL=postgres://localhost/postgres cargo test -p herald-api
//! --test surge_directories_migration -- --ignored
//! Uses disposable databases; the role needs CREATEDB. No production restore
//! is needed for these fixtures; rehearse the cutover on a restore separately.

use diesel::connection::SimpleConnection;
use diesel::sql_types::Bool;
use diesel::{Connection, PgConnection, QueryableByName, RunQueryDsl};
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
const VERSION: &str = "202612030001";

#[derive(QueryableByName)]
struct Assertion {
    #[diesel(sql_type = Bool)]
    ok: bool,
}

fn assert_sql(conn: &mut PgConnection, expression: &str) {
    assert!(
        diesel::sql_query(format!("SELECT ({expression}) AS ok"))
            .get_result::<Assertion>(conn)
            .unwrap()
            .ok,
        "{expression}"
    );
}

fn scratch(test: impl FnOnce(&mut PgConnection)) {
    let base = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let name = format!("herald_directories_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnection::establish(&base).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let mut url = url::Url::parse(&base).unwrap();
    url.set_path(&format!("/{name}"));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut conn = PgConnection::establish(url.as_str()).unwrap();
        loop {
            let pending = conn.pending_migrations(MIGRATIONS).unwrap();
            let next = pending.first().expect("Watershed migration missing");
            if next.name().version().to_string() == VERSION {
                break;
            }
            conn.run_migration(next).unwrap();
        }
        test(&mut conn);
    }));
    admin
        .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn migrate(conn: &mut PgConnection) -> Result<(), String> {
    let pending = conn.pending_migrations(MIGRATIONS).unwrap();
    assert_eq!(pending[0].name().version().to_string(), VERSION);
    conn.run_migration(&pending[0])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn seed(conn: &mut PgConnection) {
    conn.batch_execute(r#"
        INSERT INTO users (id, identity_id, username, address) VALUES
            (1, '00000000-0000-0000-0000-0000000000a1', 'alice', 'Alice@Example.test'),
            (2, '00000000-0000-0000-0000-0000000000b1', 'bob', 'bob@example.test'),
            (3, '00000000-0000-0000-0000-0000000000c1', 'dormant', 'dormant@example.test');
        INSERT INTO workspaces (id, kind, name, owner_user_id) VALUES
            (10, 'personal', 'Alice', 1), (11, 'team', 'Team', 2);
        INSERT INTO workspace_members (workspace_id, user_id, role) VALUES (10, 1, 'admin'), (11, 2, 'admin');
        INSERT INTO email_receivers (id, display_name, inbound_token_hash, workspace_id)
            SELECT 20, 'system', 'keep-token', id FROM workspaces WHERE kind = 'system';
        INSERT INTO email_receivers (id, display_name, inbound_token_hash, workspace_id)
            VALUES (21, 'personal', 'personal-token', 10), (22, 'team', 'team-token', 11);
        INSERT INTO email_senders (id, display_name, provider, secret, workspace_id)
            SELECT 30, 'system', 'ses', '{"key":"keep-secret"}', id FROM workspaces WHERE kind = 'system';
        INSERT INTO email_senders (id, display_name, provider, workspace_id)
            VALUES (31, 'personal', 'ses', 10), (32, 'team', 'ses', 11);
        INSERT INTO addresses (id, address, receiver_id, sender_id) VALUES
            (101, 'alice@example.test', 20, 30),
            (102, 'bob@example.test', 21, 31),
            (103, 'alias@example.test', 22, 32);
        -- Alice has multiple addresses, Bob lacks a grant, and Dormant lacks
        -- both an address row and a grant. All three must keep their primary.
        INSERT INTO user_addresses (user_id, address_id) VALUES (1, 101), (1, 103);
        INSERT INTO mailboxes (id, address_id, name) VALUES
            (201, 101, 'Inbox'), (202, 102, 'Inbox'), (203, 103, 'Inbox');
        INSERT INTO raw_inbound_mails (id, blob_key, raw_sha256, raw_size, receiver_id)
            VALUES (301, 'keep-blob', 'keep-hash', 123, 22);
        INSERT INTO messages (id, raw_inbound_mail_id, subject, received_at)
            VALUES (401, 301, 'keep-message', now());
        INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (401, 203);
        INSERT INTO attachments (id, message_id, filename, blob_key)
            VALUES (501, 401, 'keep.txt', 'keep-attachment');
        CREATE TABLE watershed_address_import (surge_address_id UUID, address TEXT);
        INSERT INTO watershed_address_import VALUES
            ('00000000-0000-0000-0000-000000000101', 'ALICE@example.test'),
            ('00000000-0000-0000-0000-000000000102', 'bob@example.test'),
            ('00000000-0000-0000-0000-000000000103', 'alias@example.test'),
            ('00000000-0000-0000-0000-000000000104', 'dormant@example.test');
        CREATE TEMP TABLE original_mail AS
            SELECT 'mailboxes' AS kind, to_jsonb(t) AS data FROM mailboxes t
            UNION ALL SELECT 'messages', to_jsonb(t) FROM messages t
            UNION ALL SELECT 'message_mailboxes', to_jsonb(t) FROM message_mailboxes t
            UNION ALL SELECT 'attachments', to_jsonb(t) FROM attachments t;
        CREATE TEMP TABLE original_units AS
            SELECT 'receiver' AS kind, to_jsonb(t) - 'workspace_id' AS data FROM email_receivers t WHERE id = 20
            UNION ALL SELECT 'sender', to_jsonb(t) - 'workspace_id' FROM email_senders t WHERE id = 30;
    "#).unwrap();
}

fn assert_legacy_intact(conn: &mut PgConnection) {
    assert_sql(conn, "to_regclass('directories') IS NULL");
    assert_sql(conn, "(SELECT count(*) = 3 FROM workspaces)");
    assert_sql(conn, "(SELECT count(*) = 3 FROM email_receivers)");
    assert_sql(conn, "(SELECT count(*) = 3 FROM email_senders)");
    assert_sql(conn, "(SELECT count(*) = 3 FROM addresses)");
    assert_sql(conn, "(SELECT count(*) = 2 FROM user_addresses)");
    assert_sql(conn, "EXISTS (SELECT FROM users WHERE id = 1 AND username = 'alice' AND address = 'Alice@Example.test')");
    assert_sql(conn, "NOT EXISTS (SELECT FROM information_schema.columns WHERE table_schema = 'public' AND ((table_name = 'users' AND column_name IN ('directory_id', 'address_id')) OR (table_name = 'addresses' AND column_name = 'surge_address_id')))");
    assert_sql(
        conn,
        "EXISTS (SELECT FROM addresses WHERE id = 103 AND receiver_id = 22 AND sender_id = 32)",
    );
    assert_sql(
        conn,
        "EXISTS (SELECT FROM raw_inbound_mails WHERE id = 301 AND receiver_id = 22)",
    );
    assert_sql(
        conn,
        "NOT EXISTS (SELECT FROM __diesel_schema_migrations WHERE version = '202612030001')",
    );
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn populated_cutover_preserves_mail_and_selects_primary_addresses() {
    scratch(|conn| {
        seed(conn);
        migrate(conn).unwrap();
        assert_sql(conn, "(SELECT count(*) = 1 FROM directories WHERE id = '00000000-0000-0000-0000-000000000001')");
        assert_sql(conn, "(SELECT count(*) = 3 FROM users WHERE directory_id = '00000000-0000-0000-0000-000000000001')");
        assert_sql(
            conn,
            "(SELECT array_agg(address_id ORDER BY id) = ARRAY[101, 102, 3]::bigint[] FROM users)",
        );
        assert_sql(
            conn,
            "(SELECT count(*) = 4 FROM addresses WHERE surge_address_id IS NOT NULL)",
        );
        assert_sql(conn, "EXISTS (SELECT FROM addresses WHERE id = 101 AND surge_address_id = '00000000-0000-0000-0000-000000000101' AND receiver_id = 20 AND sender_id = 30)");
        assert_sql(conn, "(SELECT count(*) = 2 FROM addresses WHERE id IN (102, 103) AND receiver_id IS NULL AND sender_id IS NULL)");
        assert_sql(conn, "EXISTS (SELECT FROM raw_inbound_mails WHERE id = 301 AND blob_key = 'keep-blob' AND receiver_id IS NULL)");
        assert_sql(conn, "(SELECT count(*) = 1 FROM email_receivers)");
        assert_sql(conn, "(SELECT count(*) = 1 FROM email_senders)");
        assert_sql(conn, "NOT EXISTS (SELECT FROM (SELECT 'receiver' AS kind, to_jsonb(t) - 'directory_id' AS data FROM email_receivers t UNION ALL SELECT 'sender', to_jsonb(t) - 'directory_id' FROM email_senders t) actual FULL JOIN original_units USING (kind, data) WHERE actual.kind IS NULL OR original_units.kind IS NULL)");
        assert_sql(conn, "NOT EXISTS (SELECT FROM (SELECT 'mailboxes' AS kind, to_jsonb(t) AS data FROM mailboxes t UNION ALL SELECT 'messages', to_jsonb(t) FROM messages t UNION ALL SELECT 'message_mailboxes', to_jsonb(t) FROM message_mailboxes t UNION ALL SELECT 'attachments', to_jsonb(t) FROM attachments t) actual FULL JOIN original_mail USING (kind, data) WHERE actual.kind IS NULL OR original_mail.kind IS NULL)");
        for table in [
            "workspaces",
            "workspace_members",
            "user_addresses",
            "watershed_address_import",
        ] {
            assert_sql(conn, &format!("to_regclass('{table}') IS NULL"));
        }
        assert_sql(conn, "NOT EXISTS (SELECT FROM information_schema.columns WHERE table_schema = 'public' AND ((table_name = 'users' AND column_name IN ('username', 'address')) OR (table_name IN ('email_receivers', 'email_senders') AND column_name = 'workspace_id')))");
        // Constraints guard future writes as well as the cutover data.
        for sql in [
            "UPDATE users SET address_id = NULL WHERE id = 1",
            "UPDATE users SET address_id = 999 WHERE id = 1",
            "UPDATE users SET directory_id = '00000000-0000-0000-0000-000000000099' WHERE id = 1",
            "UPDATE email_receivers SET directory_id = NULL",
            "UPDATE email_senders SET directory_id = '00000000-0000-0000-0000-000000000099'",
            "UPDATE addresses SET surge_address_id = NULL WHERE id = 101",
            "UPDATE addresses SET surge_address_id = '00000000-0000-0000-0000-000000000101' WHERE id = 102",
        ] {
            assert!(conn.batch_execute(sql).is_err(), "accepted: {sql}");
        }
        assert!(conn
            .revert_last_migration(MIGRATIONS)
            .unwrap_err()
            .to_string()
            .contains("restore the pre-cutover"));
        assert_sql(conn, "(SELECT count(*) = 3 FROM mailboxes)");
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn empty_database_needs_no_staging_data() {
    scratch(|conn| {
        migrate(conn).unwrap();
        assert_sql(conn, "(SELECT count(*) = 1 FROM directories)");
        assert_sql(conn, "NOT EXISTS (SELECT FROM addresses)");
        assert_sql(conn, "to_regclass('watershed_address_import') IS NULL");
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn missing_address_rolls_back_every_change_and_can_retry() {
    scratch(|conn| {
        seed(conn);
        conn.batch_execute(
            "DELETE FROM watershed_address_import WHERE address = 'dormant@example.test'",
        )
        .unwrap();
        assert!(migrate(conn)
            .unwrap_err()
            .contains("addresses are missing Surge IDs"));
        assert_legacy_intact(conn);
        assert_sql(conn, "(SELECT count(*) = 3 FROM watershed_address_import)");
        conn.batch_execute("INSERT INTO watershed_address_import VALUES ('00000000-0000-0000-0000-000000000104', 'dormant@example.test')").unwrap();
        migrate(conn).unwrap();
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn missing_staging_table_rolls_back_its_creation() {
    scratch(|conn| {
        seed(conn);
        conn.batch_execute("DROP TABLE watershed_address_import")
            .unwrap();
        assert!(migrate(conn)
            .unwrap_err()
            .contains("addresses are missing Surge IDs"));
        assert_legacy_intact(conn);
        assert_sql(conn, "to_regclass('watershed_address_import') IS NULL");
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn ambiguous_import_is_rejected_atomically() {
    scratch(|conn| {
        seed(conn);
        conn.batch_execute("INSERT INTO watershed_address_import VALUES ('00000000-0000-0000-0000-000000000199', 'alice@EXAMPLE.test')").unwrap();
        assert!(migrate(conn).unwrap_err().contains("duplicate addresses"));
        assert_legacy_intact(conn);
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn reused_surge_id_is_rejected_atomically() {
    scratch(|conn| {
        seed(conn);
        conn.batch_execute("UPDATE watershed_address_import SET surge_address_id = '00000000-0000-0000-0000-000000000101' WHERE address = 'bob@example.test'").unwrap();
        assert!(migrate(conn)
            .unwrap_err()
            .contains("addresses_surge_address_id_key"));
        assert_legacy_intact(conn);
    });
}
