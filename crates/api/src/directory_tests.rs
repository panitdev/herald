//! DATABASE_URL=... cargo test -p herald-api directory_tests -- --ignored
//! All fixtures live in disposable databases, with a mock Surge service.
use crate::{
    auth::AuthUser,
    config::{Config, SurgeMode},
    directories::DEFAULT_DIRECTORY_ID,
    email::registry,
    error::AppError,
    receivers,
    schema::{email_receivers, users},
    state::AppState,
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use diesel::{Connection, ExpressionMethods, PgConnection, QueryDsl, SelectableHelper};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use diesel_migrations::MigrationHarness;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

async fn scratch() -> (
    AppState,
    AsyncPgConnection,
    String,
    tokio::task::JoinHandle<()>,
    Arc<RwLock<(StatusCode, Value)>>,
) {
    let reply = Arc::new(RwLock::new((
        StatusCode::OK,
        json!({
            "name": "tenant.test", "directory_id": DEFAULT_DIRECTORY_ID, "verified_at": "2026-12-01T00:00:00Z"
        }),
    )));
    let app = Router::new().route("/v1/domains/tenant.test", get(|State(reply): State<Arc<RwLock<(StatusCode, Value)>>>, headers: HeaderMap| async move {
        assert_eq!(headers.get("authorization").unwrap(), "Bearer domain-reader");
        let (status, body) = reply.read().await.clone();
        (status, Json(body))
    })).with_state(reply.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let surge_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = std::env::var("DATABASE_URL").expect("DATABASE_URL required");
    let name = format!("herald_units_{}", Uuid::new_v4().simple());
    let mut admin = AsyncPgConnection::establish(&base).await.unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let mut url = url::Url::parse(&base).unwrap();
    url.set_path(&format!("/{name}"));
    let database_url = url.to_string();
    let migration_url = database_url.clone();
    tokio::task::spawn_blocking(move || {
        let mut conn = PgConnection::establish(&migration_url).unwrap();
        conn.run_pending_migrations(crate::MIGRATIONS).unwrap();
    })
    .await
    .unwrap();
    let config = Config {
        database_url: database_url.clone(),
        internal_secret: "existing-worker-token".into(),
        worker_url: "https://worker.test".into(),
        surge_mode: SurgeMode::Remote {
            url: surge_url.clone(),
            service_token: "domain-reader".into(),
        },
        surge_cookie_domain: "localhost".into(),
        surge_session_ttl_hours: 1,
        system_receiver_domain: "tenant.test".into(),
        system_directory_id: DEFAULT_DIRECTORY_ID,
        blob_store_root: std::path::PathBuf::from("/tmp/herald-directory-tests"),
        api_port: 0,
        cors_origins: vec!["http://localhost:3000".into()],
        snowflake_machine_id: 1,
        snowflake_node_id: 1,
        system_email: None,
    };
    let http = reqwest::Client::new();
    let auth = surge::remote(surge::RemoteConfig {
        base_url: surge_url.parse().unwrap(),
        service_token: secrecy::SecretString::from("domain-reader"),
        cache_ttl: std::time::Duration::from_secs(1),
        cache_max_entries: 10,
        timeout: std::time::Duration::from_secs(1),
    })
    .await
    .unwrap();
    let state = AppState {
        db: crate::db::init_pool(&database_url).await,
        blob_store: Arc::new(crate::blob_store::FsBlobStore::new(
            config.blob_store_root.clone(),
        )),
        workers: Arc::new(crate::worker_client::HttpWorkerFactory::new(http.clone())),
        config,
        http,
        auth,
        embedded_auth: None,
        ids: crate::ids::IdGen::new(1, 1),
        realtime: Default::default(),
        system_email: None,
    };
    (state, admin, name, server, reply)
}

async fn cleanup(
    state: AppState,
    mut admin: AsyncPgConnection,
    name: String,
    server: tokio::task::JoinHandle<()>,
) {
    drop(state);
    server.abort();
    admin
        .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn directory_units_are_isolated_in_listing_and_binding() {
    let (state, admin, name, server, _) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002');
            INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011'),
            (2, 'bob@other.test', '00000000-0000-0000-0000-000000000012');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (1, '00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000001', 1),
            (2, '00000000-0000-0000-0000-000000000022', '00000000-0000-0000-0000-000000000002', 2);
            INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash) VALUES
            (1, 'one', '00000000-0000-0000-0000-000000000001', 'one'),
            (2, 'two', '00000000-0000-0000-0000-000000000002', 'two');
            INSERT INTO email_senders (id, display_name, directory_id, provider, secret) VALUES
            (1, 'one', '00000000-0000-0000-0000-000000000001', 'resend', '{\"api_key\":\"one\"}'),
            (2, 'two', '00000000-0000-0000-0000-000000000002', 'resend', '{\"api_key\":\"two\"}');
            UPDATE addresses SET sender_id = 2 WHERE id = 1;",
        )
        .await
        .unwrap();
        for user_id in [1, 2] {
            let receiver_rows = receivers::list_available(&state, user_id).await.unwrap();
            let sender_rows = registry::list_available(&state, user_id).await.unwrap();
            assert_eq!(receiver_rows.len(), 1);
            assert_eq!(sender_rows.len(), 1);
            assert_eq!(receiver_rows[0].id, user_id);
            assert_eq!(sender_rows[0].id, user_id);
            receivers::require_member(&mut conn, &receiver_rows[0], user_id)
                .await
                .unwrap();
            registry::require_member(&mut conn, &sender_rows[0], user_id)
                .await
                .unwrap();
            assert!(matches!(
                receivers::require_member(&mut conn, &receiver_rows[0], 3 - user_id).await,
                Err(AppError::Forbidden(_))
            ));
            assert!(matches!(
                registry::require_member(&mut conn, &sender_rows[0], 3 - user_id).await,
                Err(AppError::Forbidden(_))
            ));
        }
        assert!(matches!(
            registry::resolve_sender_for_address(&state, 1, "alice@tenant.test").await,
            Err(AppError::Forbidden(_))
        ));
        let user = users::table
            .find(1)
            .select(crate::models::user::User::as_select())
            .first(&mut conn)
            .await
            .unwrap();
        let updated = diesel::update(users::table.find(1))
            .set(users::display_name.eq("Alice"))
            .returning(crate::models::user::User::as_returning())
            .get_result::<crate::models::user::User>(&mut conn)
            .await
            .unwrap();
        assert_eq!(updated.address, "alice@tenant.test");
        assert_eq!(updated.username, "alice");
        let response = crate::routes::email_receivers::list_email_receivers(
            State(state.clone()),
            AuthUser(user),
        )
        .await
        .unwrap();
        let body = serde_json::to_value(response.0).unwrap();
        assert_eq!(body[0]["directoryId"], DEFAULT_DIRECTORY_ID.to_string());
        assert_eq!(body[0]["access"], "member");
        assert!(body[0].get("workspaceId").is_none());
    }
    // Retired administration routes must be unavailable even with valid JSON.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_url = format!("http://{}", listener.local_addr().unwrap());
    let app = crate::routes::router().with_state(state.clone());
    let api = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for path in ["/api/me/email-receivers", "/api/me/email-senders"] {
        assert_eq!(
            state
                .http
                .post(format!("{api_url}{path}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    for path in [
        "/api/me/workspaces",
        "/api/me/workspaces/1/members",
        "/api/me/email-receivers/1",
        "/api/me/email-receivers/1/token",
        "/api/me/email-senders/1",
        "/api/me/addresses",
    ] {
        assert_eq!(
            state
                .http
                .post(format!("{api_url}{path}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    api.abort();
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn bootstrap_requires_surge_verification_and_preserves_worker_identity() {
    let (state, admin, name, server, reply) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        for invalid in [
            json!({"name":"tenant.test", "directory_id": DEFAULT_DIRECTORY_ID, "verified_at": null}),
            json!({"name":"tenant.test", "directory_id": Uuid::new_v4(), "verified_at":"2026-12-01T00:00:00Z"}),
        ] {
            reply.write().await.1 = invalid;
            let err = receivers::ensure_system_receiver(&state).await.unwrap_err();
            assert!(err.to_string().contains("tenant.test"));
            assert!(err.to_string().contains(&DEFAULT_DIRECTORY_ID.to_string()));
            assert_eq!(
                email_receivers::table
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .unwrap(),
                0
            );
        }
        reply.write().await.0 = StatusCode::FORBIDDEN;
        assert!(matches!(
            receivers::ensure_system_receiver(&state).await,
            Err(AppError::ServiceUnavailable(_))
        ));
        *reply.write().await = (
            StatusCode::OK,
            json!({"name":"tenant.test", "directory_id":DEFAULT_DIRECTORY_ID, "verified_at":"2026-12-01T00:00:00Z"}),
        );
        conn.batch_execute(
            "INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011'),
            (2, 'bob@other.test', '00000000-0000-0000-0000-000000000012');",
        )
        .await
        .unwrap();
        let token_hash = receivers::hash_token(&state.config.internal_secret);
        diesel::insert_into(email_receivers::table)
            .values(&crate::models::email_receiver::NewEmailReceiver {
                id: 900,
                directory_id: DEFAULT_DIRECTORY_ID,
                display_name: "Existing deployment receiver",
                mail_domain: Some("tenant.test"),
                config: json!({}),
                secret: None,
                inbound_token_hash: &token_hash,
                inbound_token_hint: "-token",
            })
            .execute(&mut conn)
            .await
            .unwrap();
        let first = receivers::ensure_system_receiver(&state).await.unwrap();
        assert_eq!(first.id, 900);
        let repeated = receivers::ensure_system_receiver(&state).await.unwrap();
        assert_eq!(first.id, repeated.id);
        assert_eq!(
            first.inbound_token_hash,
            receivers::hash_token(&state.config.internal_secret)
        );
        assert_eq!(
            receivers::authenticate(&state, &state.config.internal_secret)
                .await
                .unwrap()
                .id,
            first.id
        );
        assert!(receivers::is_system(&state, &repeated));
        let mut ordinary = repeated.clone();
        ordinary.inbound_token_hash = "ordinary".into();
        assert!(!receivers::is_system(&state, &ordinary));
        use crate::schema::addresses;
        let bindings = addresses::table
            .order(addresses::id)
            .select(addresses::receiver_id)
            .load::<Option<i64>>(&mut conn)
            .await
            .unwrap();
        assert_eq!(bindings, vec![Some(first.id), None]);
        let mut rotated = state.clone();
        rotated.config.internal_secret = "rotated-worker-token".into();
        assert_eq!(
            receivers::ensure_system_receiver(&rotated)
                .await
                .unwrap()
                .id,
            first.id
        );
        assert_eq!(
            receivers::system_receiver(&mut conn, &rotated)
                .await
                .unwrap()
                .unwrap()
                .id,
            first.id
        );
    }
    cleanup(state, admin, name, server).await;
}
