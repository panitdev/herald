//! DATABASE_URL=postgres://localhost/postgres cargo test -p herald-api
//! --test one_unit_per_directory_migration -- --ignored
//! Uses disposable databases; the role needs CREATEDB.

use diesel::connection::SimpleConnection;
use diesel::sql_types::Bool;
use diesel::{Connection, PgConnection, QueryableByName, RunQueryDsl};
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
const VERSION: &str = "202612050001";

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

/// Runs every migration before VERSION, then the test.
fn scratch(test: impl FnOnce(&mut PgConnection)) {
    let base = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let name = format!("herald_one_unit_{}", uuid::Uuid::new_v4().simple());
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
            let next = pending.first().expect("unit migration missing");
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
    conn.batch_execute(
        r#"
        INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002');
        INSERT INTO email_receivers (id, display_name, inbound_token_hash, directory_id, mail_domain, domain_disabled, is_active) VALUES
            (20, 'deployment', 'keep-token', '00000000-0000-0000-0000-000000000001', 'tenant.test', true, false),
            (21, 'other', 'other-token', '00000000-0000-0000-0000-000000000002', NULL, false, false);
        INSERT INTO email_senders (id, display_name, provider, directory_id, mail_domain) VALUES
            (30, 'deployment', 'resend', '00000000-0000-0000-0000-000000000001', 'tenant.test');
        INSERT INTO mail_domains (name) VALUES ('tenant.test') ON CONFLICT DO NOTHING;
        INSERT INTO addresses (id, address, surge_address_id, receiver_id, sender_id) VALUES
            (101, 'alice@tenant.test', '00000000-0000-0000-0000-000000000101', 20, 30);
        INSERT INTO raw_inbound_mails (id, blob_key, raw_sha256, raw_size, receiver_id)
            VALUES (301, 'keep-blob', 'sha', 1, 20);
    "#,
    )
    .unwrap();
}

const DROPPED_COLUMNS: &str = "SELECT FROM information_schema.columns WHERE table_schema = 'public' AND ((table_name IN ('email_receivers', 'email_senders') AND column_name IN ('mail_domain', 'domain_disabled')) OR (table_name = 'addresses' AND column_name = 'receiver_id'))";

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn units_lose_their_domain_and_directories_hold_one_of_each() {
    scratch(|conn| {
        seed(conn);
        migrate(conn).unwrap();
        assert_sql(conn, &format!("NOT EXISTS ({DROPPED_COLUMNS})"));
        assert_sql(conn, "(SELECT count(*) = 2 FROM email_receivers)");
        assert_sql(conn, "(SELECT count(*) = 1 FROM email_senders)");
        assert_sql(conn, "EXISTS (SELECT FROM email_receivers WHERE id = 20 AND inbound_token_hash = 'keep-token')");
        // A verification suspension is lifted (liveness is computed later);
        // an operator disable without one is kept.
        assert_sql(
            conn,
            "EXISTS (SELECT FROM email_receivers WHERE id = 20 AND is_active)",
        );
        assert_sql(
            conn,
            "EXISTS (SELECT FROM email_receivers WHERE id = 21 AND NOT is_active)",
        );
        assert_sql(
            conn,
            "EXISTS (SELECT FROM addresses WHERE id = 101 AND sender_id = 30)",
        );
        // Raw mail keeps the receiver that accepted it, and DNS records stay.
        assert_sql(
            conn,
            "EXISTS (SELECT FROM raw_inbound_mails WHERE id = 301 AND receiver_id = 20)",
        );
        assert_sql(
            conn,
            "EXISTS (SELECT FROM mail_domains WHERE name = 'tenant.test')",
        );
        for sql in [
            "INSERT INTO email_receivers (id, display_name, inbound_token_hash, directory_id) VALUES (22, 'extra', 'extra', '00000000-0000-0000-0000-000000000001')",
            "INSERT INTO email_senders (id, display_name, provider, directory_id) VALUES (31, 'extra', 'resend', '00000000-0000-0000-0000-000000000001')",
        ] {
            assert!(conn.batch_execute(sql).is_err(), "accepted: {sql}");
        }
        conn.batch_execute("INSERT INTO email_senders (id, display_name, provider, directory_id) VALUES (32, 'other', 'resend', '00000000-0000-0000-0000-000000000002')").unwrap();
    });
}

#[test]
#[ignore = "requires DATABASE_URL and a Postgres role with CREATEDB"]
fn several_units_in_one_directory_are_refused_atomically() {
    for (extra, message) in [
        (
            "INSERT INTO email_receivers (id, display_name, inbound_token_hash, directory_id) VALUES (22, 'extra', 'extra', '00000000-0000-0000-0000-000000000001')",
            "more than one receiver",
        ),
        (
            "INSERT INTO email_senders (id, display_name, provider, directory_id) VALUES (31, 'extra', 'resend', '00000000-0000-0000-0000-000000000001')",
            "more than one sender",
        ),
    ] {
        scratch(|conn| {
            seed(conn);
            conn.batch_execute(extra).unwrap();
            assert!(migrate(conn).unwrap_err().contains(message));
            assert_sql(conn, &format!("(SELECT count(*) = 5 FROM ({DROPPED_COLUMNS}) c)"));
            assert_sql(
                conn,
                "EXISTS (SELECT FROM addresses WHERE id = 101 AND receiver_id = 20)",
            );
        });
    }
}
