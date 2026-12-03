//! Session provisioning against the Watershed schema. These queries deliberately
//! name the cutover columns: the remaining workspace-era queries are replaced by
//! the directory-ownership task.
use chrono::{DateTime, Utc};
use diesel::{
    sql_query,
    sql_types::{BigInt, Nullable, Text, Timestamptz, Uuid as SqlUuid},
    OptionalExtension, QueryableByName,
};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use super::SurgeIdentity;
use crate::{error::AppError, ids::IdGen, mailboxes::ensure_system_mailboxes, models::user::User};

#[derive(QueryableByName)]
struct StoredUser {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = SqlUuid)]
    identity_id: Uuid,
    #[diesel(sql_type = SqlUuid)]
    directory_id: Uuid,
    #[diesel(sql_type = SqlUuid)]
    surge_address_id: Uuid,
    #[diesel(sql_type = Text)]
    address: String,
    #[diesel(sql_type = Text)]
    display_name: String,
    #[diesel(sql_type = Nullable<Text>)]
    avatar_url: Option<String>,
    #[diesel(sql_type = Timestamptz)]
    created_at: DateTime<Utc>,
    #[diesel(sql_type = Timestamptz)]
    updated_at: DateTime<Utc>,
}

#[derive(QueryableByName)]
struct AddressId {
    #[diesel(sql_type = BigInt)]
    id: i64,
}

const LOOKUP_USER: &str = "SELECT u.id, u.identity_id, u.directory_id, a.surge_address_id,
    a.address, u.display_name, u.avatar_url, u.created_at, u.updated_at
    FROM users u JOIN addresses a ON a.id = u.address_id WHERE u.identity_id = $1";

async fn lookup(
    conn: &mut AsyncPgConnection,
    identity_id: Uuid,
) -> Result<Option<StoredUser>, AppError> {
    sql_query(LOOKUP_USER)
        .bind::<SqlUuid, _>(identity_id)
        .get_result(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "auth.resolve_user.lookup"))
}

fn verify(user: StoredUser, session: &SurgeIdentity) -> Result<User, AppError> {
    if user.surge_address_id != session.address_id
        || user.directory_id != session.directory_id
        || !user.address.eq_ignore_ascii_case(&session.address)
    {
        tracing::warn!(user_id = user.id, identity_id = %session.identity_id,
            stored_address_id = %user.surge_address_id, session_address_id = %session.address_id,
            "refusing Surge session with changed address or directory");
        return Err(AppError::Unauthorized(
            "session address does not match provisioned user".into(),
        ));
    }
    // The workspace-era response model still exposes these two fields. Neither
    // is persisted in users after cutover; use the verified session and address.
    Ok(User {
        id: user.id,
        identity_id: user.identity_id,
        username: session.username.clone(),
        address: user.address,
        display_name: user.display_name,
        avatar_url: user.avatar_url,
        created_at: user.created_at,
        updated_at: user.updated_at,
    })
}

pub(super) async fn resolve_user(
    conn: &mut AsyncPgConnection,
    ids: &IdGen,
    session: &SurgeIdentity,
) -> Result<User, AppError> {
    conn.transaction::<_, AppError, _>(|conn| Box::pin(async move {
        if let Some(user) = lookup(conn, session.identity_id).await? {
            return verify(user, session);
        }
        let (_, domain) = session.address.split_once('@')
            .filter(|(local, domain)| !local.is_empty() && !domain.is_empty() && !domain.contains('@'))
            .ok_or_else(|| AppError::Unauthorized("session has no valid mail address".into()))?;

        tracing::debug!(identity_id = %session.identity_id, directory_id = %session.directory_id,
            directory_kind = %session.directory_kind, "provisioning user from Surge session");
        sql_query("INSERT INTO directories (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind::<SqlUuid, _>(session.directory_id).execute(conn).await
            .map_err(|err| AppError::db(err, "auth.resolve_user.insert_directory"))?;

        // Never overwrite a Surge ID on conflict: a reused name must not grant
        // access to the mailbox belonging to its previous address ID.
        let address = sql_query("INSERT INTO addresses (id, address, surge_address_id, receiver_id)
            VALUES ($1, $2, $3, (SELECT id FROM email_receivers
                WHERE directory_id = $4 AND lower(mail_domain) = lower($5) AND is_active LIMIT 1))
            ON CONFLICT (address) DO UPDATE SET receiver_id = EXCLUDED.receiver_id
            WHERE addresses.surge_address_id = EXCLUDED.surge_address_id RETURNING id")
            .bind::<BigInt, _>(ids.next()).bind::<Text, _>(session.address.to_lowercase())
            .bind::<SqlUuid, _>(session.address_id).bind::<SqlUuid, _>(session.directory_id)
            .bind::<Text, _>(domain).get_result::<AddressId>(conn).await.optional()
            .map_err(|err| AppError::db(err, "auth.resolve_user.ensure_address"))?
            .ok_or_else(|| {
                tracing::warn!(identity_id = %session.identity_id, address_id = %session.address_id,
                    "refusing to replace an existing Surge address ID");
                AppError::Unauthorized("address is already provisioned with another ID".into())
            })?;

        sql_query("INSERT INTO users (id, identity_id, directory_id, address_id, display_name, avatar_url)
            VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (identity_id) DO NOTHING")
            .bind::<BigInt, _>(ids.next()).bind::<SqlUuid, _>(session.identity_id)
            .bind::<SqlUuid, _>(session.directory_id).bind::<BigInt, _>(address.id)
            .bind::<Text, _>(&session.display_name).bind::<Nullable<Text>, _>(session.avatar_url.as_deref())
            .execute(conn).await.map_err(|err| AppError::db(err, "auth.resolve_user.insert_user"))?;
        let user = verify(lookup(conn, session.identity_id).await?.ok_or(AppError::Internal)?, session)?;
        ensure_system_mailboxes(conn, ids, address.id).await?;
        Ok(user)
    })).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use diesel::{Connection, PgConnection};
    use diesel_async::SimpleAsyncConnection;
    use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};

    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

    fn session() -> SurgeIdentity {
        SurgeIdentity {
            identity_id: Uuid::new_v4(),
            directory_id: Uuid::new_v4(),
            directory_kind: "managed".into(),
            username: "local-name".into(),
            address: "surge-chosen@tenant.test".into(),
            address_id: Uuid::new_v4(),
            display_name: "Session display name".into(),
            avatar_url: None,
        }
    }

    async fn scratch() -> (AsyncPgConnection, AsyncPgConnection, String) {
        let base = std::env::var("DATABASE_URL").expect("DATABASE_URL required");
        let name = format!("herald_provisioning_{}", Uuid::new_v4().simple());
        let mut admin = AsyncPgConnection::establish(&base).await.unwrap();
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let mut url = url::Url::parse(&base).unwrap();
        url.set_path(&format!("/{name}"));
        let connection_url = url.to_string();
        tokio::task::spawn_blocking(move || {
            let mut conn = PgConnection::establish(&connection_url).unwrap();
            conn.run_pending_migrations(MIGRATIONS).unwrap();
        })
        .await
        .unwrap();
        (
            admin,
            AsyncPgConnection::establish(url.as_str()).await.unwrap(),
            name,
        )
    }

    async fn cleanup(mut admin: AsyncPgConnection, conn: AsyncPgConnection, name: String) {
        drop(conn);
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
    async fn provisions_session_address_and_directory_receiver_and_is_idempotent() {
        let (admin, mut conn, name) = scratch().await;
        let session = session();
        let ids = IdGen::new(1, 1);
        sql_query("INSERT INTO directories (id) VALUES ($1)")
            .bind::<SqlUuid, _>(session.directory_id)
            .execute(&mut conn)
            .await
            .unwrap();
        sql_query("INSERT INTO email_receivers (id, directory_id, display_name, mail_domain, inbound_token_hash)
            VALUES (1, $1, 'tenant', 'tenant.test', 'test-token')")
            .bind::<SqlUuid, _>(session.directory_id).execute(&mut conn).await.unwrap();
        sql_query("INSERT INTO addresses (id, address, surge_address_id) VALUES (101, $1, $2)")
            .bind::<Text, _>(&session.address)
            .bind::<SqlUuid, _>(session.address_id)
            .execute(&mut conn)
            .await
            .unwrap();
        let first = resolve_user(&mut conn, &ids, &session).await.unwrap();
        assert_eq!(first.address, session.address);
        assert_eq!(first.display_name, session.display_name);
        let repeated = resolve_user(&mut conn, &ids, &session).await.unwrap();
        assert_eq!(first.id, repeated.id);
        let address = sql_query(
            "SELECT a.receiver_id AS id FROM addresses a JOIN users u ON u.address_id = a.id
            WHERE u.identity_id = $1 AND u.directory_id = $2 AND a.surge_address_id = $3",
        )
        .bind::<SqlUuid, _>(session.identity_id)
        .bind::<SqlUuid, _>(session.directory_id)
        .bind::<SqlUuid, _>(session.address_id)
        .get_result::<AddressId>(&mut conn)
        .await
        .unwrap();
        assert_eq!(address.id, 1);
        let existing = sql_query("SELECT address_id AS id FROM users WHERE id = $1")
            .bind::<BigInt, _>(first.id)
            .get_result::<AddressId>(&mut conn)
            .await
            .unwrap();
        assert_eq!(existing.id, 101);
        let mailboxes = sql_query("SELECT count(*) AS id FROM mailboxes")
            .get_result::<AddressId>(&mut conn)
            .await
            .unwrap();
        assert!(mailboxes.id > 0);
        cleanup(admin, conn, name).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
    async fn rejects_changed_address_id_and_reused_address_without_mutation() {
        let (admin, mut conn, name) = scratch().await;
        let mut session = session();
        let ids = IdGen::new(1, 1);
        let user = resolve_user(&mut conn, &ids, &session).await.unwrap();
        let original_id = session.address_id;
        session.address_id = Uuid::new_v4();
        assert!(matches!(
            resolve_user(&mut conn, &ids, &session).await,
            Err(AppError::Unauthorized(_))
        ));
        session.identity_id = Uuid::new_v4();
        session.directory_id = Uuid::new_v4();
        assert!(matches!(
            resolve_user(&mut conn, &ids, &session).await,
            Err(AppError::Unauthorized(_))
        ));
        assert!(lookup(&mut conn, session.identity_id)
            .await
            .unwrap()
            .is_none());
        let stored = lookup(&mut conn, user.identity_id).await.unwrap().unwrap();
        assert_eq!(stored.surge_address_id, original_id);
        let directories = sql_query("SELECT count(*) AS id FROM directories")
            .get_result::<AddressId>(&mut conn)
            .await
            .unwrap();
        assert_eq!(directories.id, 2); // default + first login; rejected login rolls back
        cleanup(admin, conn, name).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
    async fn never_binds_a_receiver_in_another_directory_and_handles_concurrent_logins() {
        let (admin, mut conn, name) = scratch().await;
        let session = session();
        let ids = IdGen::new(1, 1);
        conn.batch_execute("INSERT INTO email_receivers (id, directory_id, display_name, mail_domain, inbound_token_hash)
            VALUES (1, '00000000-0000-0000-0000-000000000001', 'other directory', 'tenant.test', 'test-token')").await.unwrap();
        let base = std::env::var("DATABASE_URL").unwrap();
        let mut url = url::Url::parse(&base).unwrap();
        url.set_path(&format!("/{name}"));
        let mut second = AsyncPgConnection::establish(url.as_str()).await.unwrap();
        let (first, raced) = tokio::join!(
            resolve_user(&mut conn, &ids, &session),
            resolve_user(&mut second, &ids, &session)
        );
        assert_eq!(first.unwrap().id, raced.unwrap().id);
        let unbound = sql_query("SELECT count(*) AS id FROM addresses WHERE receiver_id IS NULL")
            .get_result::<AddressId>(&mut conn)
            .await
            .unwrap();
        assert_eq!(unbound.id, 1);
        drop(second);
        cleanup(admin, conn, name).await;
    }
}
