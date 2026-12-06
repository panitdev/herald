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
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use diesel::{Connection, ExpressionMethods, PgConnection, QueryDsl, SelectableHelper};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use diesel_migrations::MigrationHarness;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::RwLock;
use uuid::Uuid;

pub(crate) async fn scratch() -> (
    AppState,
    AsyncPgConnection,
    String,
    tokio::task::JoinHandle<()>,
    Arc<RwLock<(StatusCode, Value)>>,
    Arc<AtomicUsize>,
) {
    let reply = Arc::new(RwLock::new((
        StatusCode::OK,
        json!({
            "name": "tenant.test", "directory_id": DEFAULT_DIRECTORY_ID, "verified_at": "2026-12-01T00:00:00Z"
        }),
    )));
    // Every request reaching the mock Surge, on any path, is counted.
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().route("/v1/domains/tenant.test", get(|State(reply): State<Arc<RwLock<(StatusCode, Value)>>>, headers: HeaderMap| async move {
        assert_eq!(headers.get("authorization").unwrap(), "Bearer domain-reader");
        let (status, body) = reply.read().await.clone();
        (status, Json(body))
    }))
    // The same single domain, listed by its owning directory. A non-OK reply
    // fails the listing too (404 reads as an unknown directory).
    .route("/v1/directories/{id}/domains", get(|State(reply): State<Arc<RwLock<(StatusCode, Value)>>>, Path(id): Path<Uuid>, headers: HeaderMap| async move {
        assert_eq!(headers.get("authorization").unwrap(), "Bearer domain-reader");
        let (status, body) = reply.read().await.clone();
        if status != StatusCode::OK {
            return (status, Json(json!({})));
        }
        let owned = body["directory_id"].as_str() == Some(id.to_string().as_str());
        let listed = if owned {
            json!([{"name": body["name"], "verified_at": body["verified_at"]}])
        } else {
            json!([])
        };
        (status, Json(listed))
    })).fallback(|| async { StatusCode::NOT_FOUND }).with_state(reply.clone())
        .layer(axum::middleware::from_fn(move |request: axum::extract::Request, next: axum::middleware::Next| {
            counter.fetch_add(1, Ordering::SeqCst);
            next.run(request)
        }));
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
        surge_mode: SurgeMode::Remote {
            url: surge_url.clone(),
            service_token: "domain-reader".into(),
        },
        surge_cookie_domain: "localhost".into(),
        surge_session_ttl_hours: 1,
        blob_store_root: std::path::PathBuf::from("/tmp/herald-directory-tests"),
        api_port: 0,
        cors_origins: vec!["http://localhost:3000".into()],
        snowflake_machine_id: 1,
        snowflake_node_id: 1,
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
    let surge = crate::domains::SurgeAccess::connect(
        &config.surge_mode,
        &database_url,
        std::time::Duration::from_secs(3600),
        http.clone(),
    )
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
        surge,
        ids: crate::ids::IdGen::new(1, 1),
        realtime: Default::default(),
    };
    {
        let mut conn = state.db.get().await.unwrap();
        diesel::insert_into(crate::schema::mail_domains::table)
            .values((
                crate::schema::mail_domains::name.eq("tenant.test"),
                crate::schema::mail_domains::records.eq(mail_records()),
            ))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    (state, admin, name, server, reply, hits)
}

pub(crate) async fn cleanup(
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
    let (state, admin, name, server, _, _) = scratch().await;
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
            let receiver_rows = receivers::list_for_user(&state, user_id).await.unwrap();
            let sender_rows = registry::list_for_user(&state, user_id).await.unwrap();
            assert_eq!(receiver_rows.len(), 1);
            assert_eq!(sender_rows.len(), 1);
            assert_eq!(receiver_rows[0].id, user_id);
            assert_eq!(sender_rows[0].id, user_id);
            crate::directories::require_member(&mut conn, receiver_rows[0].directory_id, user_id)
                .await
                .unwrap();
            registry::require_member(&mut conn, &sender_rows[0], user_id)
                .await
                .unwrap();
            assert!(matches!(
                crate::directories::require_member(
                    &mut conn,
                    receiver_rows[0].directory_id,
                    3 - user_id
                )
                .await,
                Err(AppError::Forbidden(_))
            ));
            assert!(matches!(
                registry::require_member(&mut conn, &sender_rows[0], 3 - user_id).await,
                Err(AppError::Forbidden(_))
            ));
        }
        // Sending uses only the directory's sender: a binding to another
        // directory's sender is ignored rather than honored.
        crate::mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert!(
            registry::resolve_sender_for_address(&state, 1, "alice@tenant.test")
                .await
                .is_ok()
        );
        // Surge verifies no domain for the other directory, so it cannot send.
        assert!(matches!(
            registry::resolve_sender_for_address(&state, 2, "bob@other.test").await,
            Err(AppError::BadRequest(message)) if message.contains("no verified mail domain")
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

/// The token the tests' deployment receiver keeps from its worker.
pub(crate) const WORKER_TOKEN: &str = "existing-worker-token";

/// Unit administration over the test state, as the CLI builds it.
pub(crate) fn units(state: &AppState) -> crate::units::Units {
    crate::units::Units {
        db: state.db.clone(),
        ids: state.ids.clone(),
        surge: state.surge.clone(),
        workers: state.workers.clone(),
    }
}

/// The default directory's receiver, created through the service layer with
/// the worker's existing token.
pub(crate) async fn create_receiver(
    state: &AppState,
) -> crate::models::email_receiver::EmailReceiverRecord {
    let (view, token) = units(state)
        .create_receiver(
            DEFAULT_DIRECTORY_ID,
            "https://worker.test",
            None,
            crate::units::TokenSource::Existing(WORKER_TOKEN.into()),
        )
        .await
        .unwrap();
    assert_eq!(token, None, "an existing token is never echoed");
    receivers::load(state, view.id.parse().unwrap())
        .await
        .unwrap()
}

pub(crate) fn mail_records() -> Value {
    json!([
        {"purpose":"mx", "name":"tenant.test", "record_type":"MX", "value":"10 mx.tenant.test."},
        {"purpose":"spf", "name":"tenant.test", "record_type":"TXT", "value":"v=spf1 -all"},
        {"purpose":"dkim", "name":"mail._domainkey.tenant.test", "record_type":"CNAME", "value":"key.provider.test."},
        {"purpose":"dmarc", "name":"_dmarc.tenant.test", "record_type":"TXT", "value":"v=DMARC1; p=reject"}
    ])
}

pub(crate) struct TestDns(pub bool);
#[async_trait::async_trait]
impl crate::mail_domains::Dns for TestDns {
    async fn lookup(
        &self,
        name: &str,
        kind: hickory_resolver::proto::rr::RecordType,
    ) -> Result<Vec<String>, AppError> {
        if !self.0 {
            return Ok(vec![]);
        }
        Ok(match (name, kind) {
            ("tenant.test", hickory_resolver::proto::rr::RecordType::MX) => {
                vec!["10 MX.TENANT.TEST.".into()]
            }
            ("tenant.test", _) => vec!["v=spf1 -all".into()],
            ("mail._domainkey.tenant.test", _) => vec!["key.provider.test.".into()],
            ("_dmarc.tenant.test", _) => vec!["v=DMARC1; p=reject".into()],
            _ => vec![],
        })
    }
}

/// Every record passes except MX, which points elsewhere.
pub(crate) struct NoMxDns;
#[async_trait::async_trait]
impl crate::mail_domains::Dns for NoMxDns {
    async fn lookup(
        &self,
        name: &str,
        kind: hickory_resolver::proto::rr::RecordType,
    ) -> Result<Vec<String>, AppError> {
        if kind == hickory_resolver::proto::rr::RecordType::MX {
            return Ok(vec!["10 mx.elsewhere.test.".into()]);
        }
        TestDns(true).lookup(name, kind).await
    }
}

/// Every lookup fails the way a timeout or SERVFAIL does.
pub(crate) struct BrokenDns;
#[async_trait::async_trait]
impl crate::mail_domains::Dns for BrokenDns {
    async fn lookup(
        &self,
        name: &str,
        _: hickory_resolver::proto::rr::RecordType,
    ) -> Result<Vec<String>, AppError> {
        Err(AppError::ServiceUnavailable(format!(
            "DNS {name}: SERVFAIL"
        )))
    }
}

/// Computed (receiver, sender) liveness of directory unit `id`.
async fn active(conn: &mut AsyncPgConnection, id: i64) -> (bool, bool) {
    use crate::{mail_domains, schema::email_senders};
    let (directory, receiver_enabled) = email_receivers::table
        .find(id)
        .select((email_receivers::directory_id, email_receivers::enabled))
        .first::<(Uuid, bool)>(conn)
        .await
        .unwrap();
    let sender_enabled = email_senders::table
        .find(id)
        .select(email_senders::enabled)
        .first::<bool>(conn)
        .await
        .unwrap();
    let domain = mail_domains::directory_domain(conn, directory)
        .await
        .unwrap();
    (
        mail_domains::receiver_is_live(receiver_enabled, domain.as_ref()),
        mail_domains::sender_is_live(sender_enabled, domain.as_ref()),
    )
}

async fn check_status(conn: &mut AsyncPgConnection) -> (Value, Option<String>) {
    use crate::schema::mail_domains;
    mail_domains::table
        .find("tenant.test")
        .select((mail_domains::check_status, mail_domains::error))
        .first(conn)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn units_serve_their_directorys_surge_domain_once_mail_dns_passes() {
    use crate::mail_domains;
    let (state, admin, name, server, reply, _) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002');
            INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash) VALUES
            (1, 'receiver', '00000000-0000-0000-0000-000000000001', 'token'),
            (2, 'other', '00000000-0000-0000-0000-000000000002', 'other');
            INSERT INTO email_senders (id, display_name, directory_id, provider) VALUES
            (1, 'sender', '00000000-0000-0000-0000-000000000001', 'resend'),
            (2, 'other', '00000000-0000-0000-0000-000000000002', 'resend');",
        )
        .await
        .unwrap();
        // One receiver and one sender per directory.
        for sql in [
            "INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash) VALUES (3, 'extra', '00000000-0000-0000-0000-000000000001', 'extra')",
            "INSERT INTO email_senders (id, display_name, directory_id, provider) VALUES (3, 'extra', '00000000-0000-0000-0000-000000000001', 'resend')",
        ] {
            assert!(conn.batch_execute(sql).await.is_err(), "accepted: {sql}");
        }
        let verified = reply.read().await.1.clone();
        // Verified ownership makes the receiver live whatever the mail DNS
        // says; the sender also needs its outbound records.
        mail_domains::reconcile(&state, &TestDns(false))
            .await
            .unwrap();
        assert_eq!(active(&mut conn, 1).await, (true, false));
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert_eq!(active(&mut conn, 1).await, (true, true));
        // The other directory owns no verified domain, so its units stay down.
        assert_eq!(active(&mut conn, 2).await, (false, false));
        for response in [
            (StatusCode::NOT_FOUND, json!({})),
            (
                StatusCode::OK,
                json!({"name":"tenant.test","directory_id":Uuid::new_v4(),"verified_at":"2026-12-01T00:00:00Z"}),
            ),
            (
                StatusCode::OK,
                json!({"name":"tenant.test","directory_id":DEFAULT_DIRECTORY_ID,"verified_at":null}),
            ),
        ] {
            *reply.write().await = response;
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            assert_eq!(active(&mut conn, 1).await, (false, false));
            *reply.write().await = (StatusCode::OK, verified.clone());
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            assert_eq!(active(&mut conn, 1).await, (true, true));
        }
        // A failed Surge read keeps the cached status rather than guessing.
        for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::FORBIDDEN] {
            *reply.write().await = (status, json!({}));
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            assert_eq!(active(&mut conn, 1).await, (true, true));
        }
        // The job never writes units: they stay enabled throughout.
        use crate::schema::email_senders;
        assert_eq!(
            email_receivers::table
                .filter(email_receivers::enabled.eq(false))
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap()
                + email_senders::table
                    .filter(email_senders::enabled.eq(false))
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .unwrap(),
            0
        );
        // Surge moving the domain to another directory moves liveness with it.
        *reply.write().await = (
            StatusCode::OK,
            json!({"name":"tenant.test","directory_id":"00000000-0000-0000-0000-000000000002","verified_at":"2026-12-01T00:00:00Z"}),
        );
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert_eq!(active(&mut conn, 1).await, (false, false));
        assert_eq!(active(&mut conn, 2).await, (true, true));
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn recovery_retains_suspended_receiver_mail_and_delivers_after_reverification() {
    use crate::{
        mail_domains,
        schema::{mailboxes, messages, raw_inbound_mails},
        worker_client::{
            InboundWorkerClient, InboundWorkerFactory, MockWorkerClient, WorkerEndpoint,
        },
    };
    struct Factory(Arc<MockWorkerClient>);
    impl InboundWorkerFactory for Factory {
        fn client_for(&self, _: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient> {
            self.0.clone()
        }
    }
    let (mut state, admin, name, server, reply, _) = scratch().await;
    let worker = Arc::new(MockWorkerClient::new());
    state.workers = Arc::new(Factory(worker.clone()));
    let receiver = create_receiver(&state).await;
    let verified = reply.read().await.1.clone();
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute("INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (1, '00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000001', 1);").await.unwrap();
        crate::mailboxes::ensure_system_mailboxes(&mut conn, &state.ids, 1)
            .await
            .unwrap();
        let mailbox_count = mailboxes::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap();
        conn.batch_execute(
            "INSERT INTO email_senders (id, display_name, directory_id, provider, secret) VALUES
            (1, 'sender', '00000000-0000-0000-0000-000000000001', 'resend', '{\"api_key\":\"test-key\"}');",
        )
        .await
        .unwrap();
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert!(registry::resolve_sender(&state, 1, Some("tenant.test"))
            .await
            .is_ok());
        assert!(registry::resolve_sender(&state, 1, Some("other.test"))
            .await
            .is_err());
        // An MX-ready deployment cannot send while its outbound records fail.
        diesel::update(crate::schema::mail_domains::table.find("tenant.test"))
            .set(crate::schema::mail_domains::records.eq(json!([mail_records()[0].clone()])))
            .execute(&mut conn)
            .await
            .unwrap();
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert!(crate::mail_domains::receiver_live(
            &mut conn,
            &receivers::load(&state, receiver.id).await.unwrap()
        )
        .await
        .unwrap());
        assert!(registry::resolve_sender(&state, 1, Some("tenant.test"))
            .await
            .is_err());
        diesel::update(crate::schema::mail_domains::table.find("tenant.test"))
            .set(crate::schema::mail_domains::records.eq(mail_records()))
            .execute(&mut conn)
            .await
            .unwrap();
        *reply.write().await = (StatusCode::NOT_FOUND, json!({}));
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        // Recovery is still admitted when the directory's domain is gone. The
        // receiver stays enabled (the operator's switch) but is not live.
        let restarted = receivers::load(&state, receiver.id).await.unwrap();
        assert!(restarted.enabled);
        assert!(!crate::mail_domains::receiver_live(&mut conn, &restarted)
            .await
            .unwrap());
        assert!(receivers::authenticate(&state, WORKER_TOKEN).await.is_err());
        assert!(registry::resolve_sender(&state, 1, Some("tenant.test"))
            .await
            .is_err());
        let raw = bytes::Bytes::from_static(b"From: sender@example.test\r\nTo: alice@tenant.test\r\nSubject: retained mail\r\n\r\nbody");
        worker.seed("inbound/suspended.eml", raw.clone());
        crate::recover_from_r2(state.clone()).await;
        let (id, receiver_id, blob_key) = raw_inbound_mails::table
            .select((
                raw_inbound_mails::id,
                raw_inbound_mails::receiver_id,
                raw_inbound_mails::blob_key,
            ))
            .first::<(i64, Option<i64>, String)>(&mut conn)
            .await
            .unwrap();
        crate::mail::process_inbound_mail(state.clone(), id).await;
        assert_eq!(receiver_id, Some(receiver.id));
        assert_eq!(state.blob_store.get(&blob_key).await.unwrap().bytes, raw);
        crate::recover_from_r2(state.clone()).await;
        assert_eq!(worker.list_unprocessed().await.unwrap().len(), 1);
        assert_eq!(
            messages::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            0
        );
        assert!(raw_inbound_mails::table
            .find(id)
            .select(raw_inbound_mails::processed_at)
            .first::<Option<chrono::DateTime<chrono::Utc>>>(&mut conn)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            mailboxes::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            mailbox_count
        );
        *reply.write().await = (StatusCode::OK, verified);
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        crate::mail::process_inbound_mail(state.clone(), id).await;
        assert_eq!(
            messages::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            1
        );
        assert!(worker.list_unprocessed().await.unwrap().is_empty());
        crate::recover_from_r2(state.clone()).await;
        assert_eq!(
            messages::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            1
        );
        // The receiver delivers only into its own directory, even to an
        // address on its domain held by another directory's user.
        conn.batch_execute("INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002');
            INSERT INTO addresses (id, address, surge_address_id) VALUES
            (2, 'bob@tenant.test', '00000000-0000-0000-0000-000000000012');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (2, '00000000-0000-0000-0000-000000000022', '00000000-0000-0000-0000-000000000002', 2);").await.unwrap();
        worker.seed(
            "inbound/other-directory.eml",
            bytes::Bytes::from_static(b"From: sender@example.test\r\nTo: bob@tenant.test\r\nSubject: wrong directory\r\n\r\nbody"),
        );
        crate::recover_from_r2(state.clone()).await;
        let other = raw_inbound_mails::table
            .filter(raw_inbound_mails::id.ne(id))
            .select(raw_inbound_mails::id)
            .first::<i64>(&mut conn)
            .await
            .unwrap();
        crate::mail::process_inbound_mail(state.clone(), other).await;
        let error = raw_inbound_mails::table
            .find(other)
            .select(raw_inbound_mails::error)
            .first::<Option<String>>(&mut conn)
            .await
            .unwrap();
        assert!(
            error.is_some_and(|e| e.contains("directory")),
            "delivered across directories"
        );
        // An unmatched recipient may be transient (not provisioned yet): the
        // mail stays pending and its staged copy is kept, never discarded.
        assert!(raw_inbound_mails::table
            .find(other)
            .select(raw_inbound_mails::processed_at)
            .first::<Option<chrono::DateTime<chrono::Utc>>>(&mut conn)
            .await
            .unwrap()
            .is_none());
        assert_eq!(worker.list_unprocessed().await.unwrap().len(), 1);
        assert_eq!(
            messages::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            1
        );
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn a_directory_sends_only_through_its_sender_from_its_surge_domain() {
    use crate::mail_domains;
    let (state, admin, name, server, reply, surge_hits) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (1, '00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000001', 1);",
        )
        .await
        .unwrap();
        // Sending reads only the cached status: it never reaches Surge.
        let send = |from: &'static str| {
            let state = state.clone();
            let surge_hits = surge_hits.clone();
            async move {
                let before = AtomicUsize::load(&surge_hits, Ordering::SeqCst);
                let result = registry::resolve_sender_for_address(&state, 1, from)
                    .await
                    .map(|_| ());
                assert_eq!(
                    AtomicUsize::load(&surge_hits, Ordering::SeqCst),
                    before,
                    "sending called Surge"
                );
                result
            }
        };
        let refused = |result: Result<(), AppError>, expected: &str| match result {
            Err(AppError::BadRequest(message)) => assert!(
                message.contains(expected),
                "expected `{expected}`, got `{message}`"
            ),
            other => panic!("expected `{expected}`, got {other:?}"),
        };

        // Nothing cached yet: the job has not seen this directory.
        refused(send("alice@tenant.test").await, "no verified mail domain");
        conn.batch_execute(
            "INSERT INTO email_senders (id, display_name, directory_id, provider, secret) VALUES
            (1, 'sender', '00000000-0000-0000-0000-000000000001', 'resend', '{\"api_key\":\"key\"}');",
        )
        .await
        .unwrap();
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert!(send("alice@tenant.test").await.is_ok());
        assert!(send(" Alice@Tenant.Test ").await.is_ok());
        // From must be on the directory's domain.
        refused(
            send("alice@other.test").await,
            "only sends from `tenant.test`",
        );
        refused(send("alice").await, "only sends from `tenant.test`");
        // An operator-disabled sender cannot send, and nothing stands in.
        diesel::update(crate::schema::email_senders::table.find(1))
            .set(crate::schema::email_senders::enabled.eq(false))
            .execute(&mut conn)
            .await
            .unwrap();
        refused(send("alice@tenant.test").await, "no active email sender");
        diesel::update(crate::schema::email_senders::table.find(1))
            .set(crate::schema::email_senders::enabled.eq(true))
            .execute(&mut conn)
            .await
            .unwrap();
        // Outbound records must pass; MX does not matter.
        mail_domains::reconcile(&state, &TestDns(false))
            .await
            .unwrap();
        refused(send("alice@tenant.test").await, "do not pass");
        mail_domains::reconcile(&state, &NoMxDns).await.unwrap();
        assert!(send("alice@tenant.test").await.is_ok());

        // The domain stops counting once the job sees Surge report it
        // unverified, owned elsewhere, or the directory unknown.
        let verified = reply.read().await.clone();
        for response in [
            (
                StatusCode::OK,
                json!({"name":"tenant.test","directory_id":DEFAULT_DIRECTORY_ID,"verified_at":null}),
            ),
            (
                StatusCode::OK,
                json!({"name":"tenant.test","directory_id":Uuid::new_v4(),"verified_at":"2026-12-01T00:00:00Z"}),
            ),
            (StatusCode::NOT_FOUND, json!({})),
        ] {
            *reply.write().await = response;
            assert!(send("alice@tenant.test").await.is_ok(), "read Surge live");
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            refused(send("alice@tenant.test").await, "no verified mail domain");
            *reply.write().await = verified.clone();
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
        }
        // A Surge outage does not stop sending: the cached status stands.
        for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::FORBIDDEN] {
            *reply.write().await = (status, json!({}));
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            assert!(send("alice@tenant.test").await.is_ok());
        }
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn operator_disables_survive_reconciliation() {
    use crate::mail_domains;
    let (state, admin, name, server, _, _) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash, enabled) VALUES
            (1, 'receiver', '00000000-0000-0000-0000-000000000001', '{}', false);
            INSERT INTO email_senders (id, display_name, directory_id, provider, enabled) VALUES
            (1, 'sender', '00000000-0000-0000-0000-000000000001', 'resend', false);",
            receivers::hash_token("disabled-token"),
        ))
        .await
        .unwrap();
        // Everything passes, yet the job never turns an operator's switch.
        for _ in 0..2 {
            mail_domains::reconcile(&state, &TestDns(true))
                .await
                .unwrap();
            assert_eq!(active(&mut conn, 1).await, (false, false));
        }
        assert!(matches!(
            receivers::authenticate(&state, "disabled-token").await,
            Err(AppError::Unauthorized(_))
        ));
        // Re-enabling is the operator's act, and takes effect without the job.
        conn.batch_execute(
            "UPDATE email_receivers SET enabled = true; UPDATE email_senders SET enabled = true;",
        )
        .await
        .unwrap();
        assert_eq!(active(&mut conn, 1).await, (true, true));
        assert_eq!(
            receivers::authenticate(&state, "disabled-token")
                .await
                .unwrap()
                .id,
            1
        );
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn mx_is_reported_and_dns_failures_keep_the_last_result() {
    use crate::mail_domains;
    let (state, admin, name, server, _, _) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash) VALUES
            (1, 'receiver', '00000000-0000-0000-0000-000000000001', '{}');
            INSERT INTO email_senders (id, display_name, directory_id, provider) VALUES
            (1, 'sender', '00000000-0000-0000-0000-000000000001', 'resend');",
            receivers::hash_token("receiver-token"),
        ))
        .await
        .unwrap();
        // A failing MX is recorded but leaves the receiver live.
        mail_domains::reconcile(&state, &NoMxDns).await.unwrap();
        assert_eq!(active(&mut conn, 1).await, (true, true));
        let (status, error) = check_status(&mut conn).await;
        assert_eq!(
            status,
            json!({"mx": false, "spf": true, "dkim": true, "dmarc": true})
        );
        assert_eq!(error, None);
        assert!(receivers::authenticate(&state, "receiver-token")
            .await
            .is_ok());
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        let checked_at = |conn: &mut AsyncPgConnection| {
            use crate::schema::mail_domains;
            mail_domains::table
                .find("tenant.test")
                .select(mail_domains::checked_at)
                .first::<Option<chrono::DateTime<chrono::Utc>>>(conn)
        };
        let passed_at = checked_at(&mut conn).await.unwrap();
        assert!(passed_at.is_some());
        // Timeouts and SERVFAIL keep the last result and when it was taken;
        // only the error is recorded.
        mail_domains::reconcile(&state, &BrokenDns).await.unwrap();
        let (status, error) = check_status(&mut conn).await;
        assert_eq!(
            status,
            json!({"mx": true, "spf": true, "dkim": true, "dmarc": true})
        );
        assert!(error.is_some_and(|e| e.contains("SERVFAIL")));
        assert_eq!(checked_at(&mut conn).await.unwrap(), passed_at);
        assert_eq!(active(&mut conn, 1).await, (true, true));
        // A real answer replaces it and clears the error.
        mail_domains::reconcile(&state, &TestDns(false))
            .await
            .unwrap();
        assert_eq!(
            check_status(&mut conn).await,
            (
                json!({"mx": false, "spf": false, "dkim": false, "dmarc": false}),
                None
            )
        );
        assert_eq!(active(&mut conn, 1).await, (true, false));
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn inbound_routes_by_the_token_receivers_directory_without_surge() {
    use crate::schema::{mailboxes, message_mailboxes, messages, raw_inbound_mails};
    let (state, admin, name, server, _, surge_hits) = scratch().await;
    let mut conn = state.db.get().await.unwrap();
    // Both directories hold an address on the same domain, so only the
    // receiver's directory can tell them apart. Units are seeded directly, so
    // nothing below has a reason to reach Surge.
    conn.batch_execute(&format!(
        "INSERT INTO directories (id) VALUES
            ('00000000-0000-0000-0000-000000000002'), ('00000000-0000-0000-0000-000000000003');
        INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011'),
            (2, 'bob@tenant.test', '00000000-0000-0000-0000-000000000012');
        INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (1, '00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000001', 1),
            (2, '00000000-0000-0000-0000-000000000022', '00000000-0000-0000-0000-000000000002', 2);
        INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash, enabled) VALUES
            (1, 'one', '00000000-0000-0000-0000-000000000001', '{}', true),
            (2, 'two', '00000000-0000-0000-0000-000000000002', '{}', true),
            (3, 'off', '00000000-0000-0000-0000-000000000003', '{}', false);
        -- The Surge status the reconcile job caches: each directory's one
        -- verified domain. Routing ignores it beyond liveness.
        UPDATE mail_domains SET directory_id = '00000000-0000-0000-0000-000000000001'
            WHERE name = 'tenant.test';
        INSERT INTO mail_domains (name, directory_id) VALUES
            ('other.test', '00000000-0000-0000-0000-000000000002');",
        receivers::hash_token("token-one"),
        receivers::hash_token("token-two"),
        receivers::hash_token("token-off"),
    ))
    .await
    .unwrap();
    let baseline = AtomicUsize::load(&surge_hits, Ordering::SeqCst);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/internal/mail/inbound",
        listener.local_addr().unwrap()
    );
    let app = crate::routes::router().with_state(state.clone());
    let api = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let post = |token: &'static str, raw: &'static str| {
        state
            .http
            .post(&url)
            .bearer_auth(token)
            .header("content-type", "message/rfc822")
            .body(raw)
            .send()
    };

    for token in ["unknown-token", "token-off"] {
        assert_eq!(
            post(token, "To: alice@tenant.test\r\n\r\nbody")
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED,
            "{token} was accepted"
        );
    }

    // The same message reaches both receivers: each delivers only into its own
    // directory, whichever recipients the message names.
    let shared = "From: sender@example.test\r\nTo: alice@tenant.test\r\nCc: bob@tenant.test\r\nSubject: both\r\n\r\nbody";
    let stray = "From: sender@example.test\r\nTo: bob@tenant.test\r\nSubject: stray\r\n\r\nbody";
    for (token, raw) in [
        ("token-one", shared),
        ("token-two", shared),
        ("token-one", stray),
    ] {
        assert_eq!(post(token, raw).await.unwrap().status(), StatusCode::OK);
    }
    let rows = raw_inbound_mails::table
        .order(raw_inbound_mails::id.asc())
        .select((raw_inbound_mails::id, raw_inbound_mails::receiver_id))
        .load::<(i64, Option<i64>)>(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|(_, receiver)| *receiver)
            .collect::<Vec<_>>(),
        [Some(1), Some(2), Some(1)]
    );

    // Processing is spawned by the route; wait until each row settles:
    // delivered (processed), or retained pending with an error.
    let mut settled = Vec::new();
    for (id, _) in &rows {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let (processed, error) = raw_inbound_mails::table
                .find(id)
                .select((raw_inbound_mails::processed_at, raw_inbound_mails::error))
                .first::<(Option<chrono::DateTime<chrono::Utc>>, Option<String>)>(&mut conn)
                .await
                .unwrap();
            if processed.is_some() || error.is_some() {
                settled.push((processed.is_some(), error));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "mail {id} never settled"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    assert_eq!(settled[0], (true, None));
    assert_eq!(settled[1], (true, None));
    // Unmatched in the receiver's directory: retained pending, not delivered.
    assert!(
        !settled[2].0
            && settled[2]
                .1
                .as_deref()
                .is_some_and(|e| e.contains("directory")),
        "delivered across directories: {:?}",
        settled[2]
    );

    let mut delivered = Vec::new();
    for (mail_id, _) in &rows {
        delivered.push(
            message_mailboxes::table
                .inner_join(messages::table)
                .inner_join(mailboxes::table)
                .filter(messages::raw_inbound_mail_id.eq(mail_id))
                .select(mailboxes::address_id)
                .load::<i64>(&mut conn)
                .await
                .unwrap(),
        );
    }
    assert_eq!(delivered, [vec![1], vec![2], vec![]]);

    assert_eq!(
        AtomicUsize::load(&surge_hits, Ordering::SeqCst),
        baseline,
        "the inbound mail path called Surge"
    );
    api.abort();
    drop(conn);
    cleanup(state, admin, name, server).await;
}

/// Address IDs whose mailboxes received the message ingested as `mail_id`.
async fn delivered_to(conn: &mut AsyncPgConnection, mail_id: i64) -> Vec<i64> {
    use crate::schema::{mailboxes, message_mailboxes, messages};
    let mut ids = message_mailboxes::table
        .inner_join(messages::table)
        .inner_join(mailboxes::table)
        .filter(messages::raw_inbound_mail_id.eq(mail_id))
        .select(mailboxes::address_id)
        .load::<i64>(conn)
        .await
        .unwrap();
    ids.sort();
    ids
}

type RawState = (
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
    Option<Vec<String>>,
);

/// `(processed_at, error, envelope_recipients)` of raw mail `mail_id`.
async fn raw_state(conn: &mut AsyncPgConnection, mail_id: i64) -> RawState {
    use crate::schema::raw_inbound_mails;
    raw_inbound_mails::table
        .find(mail_id)
        .select((
            raw_inbound_mails::processed_at,
            raw_inbound_mails::error,
            raw_inbound_mails::envelope_recipients,
        ))
        .first(conn)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn delivery_follows_the_envelope_recipient_and_falls_back_to_headers() {
    use crate::{
        mail::{ingest_raw_mail, normalize_envelope, process_inbound_mail},
        mail_domains,
        schema::{messages, raw_inbound_mails},
        worker_client::{
            InboundWorkerClient, InboundWorkerFactory, MockWorkerClient, WorkerEndpoint,
        },
    };
    struct Factory(Arc<MockWorkerClient>);
    impl InboundWorkerFactory for Factory {
        fn client_for(&self, _: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient> {
            self.0.clone()
        }
    }
    let (mut state, admin, name, server, _, _) = scratch().await;
    let worker = Arc::new(MockWorkerClient::new());
    state.workers = Arc::new(Factory(worker.clone()));
    let receiver = create_receiver(&state).await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO addresses (id, address, surge_address_id) VALUES
            (1, 'alice@tenant.test', '00000000-0000-0000-0000-000000000011'),
            (2, 'bob@tenant.test', '00000000-0000-0000-0000-000000000012'),
            (3, 'carol@tenant.test', '00000000-0000-0000-0000-000000000013');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (1, '00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000001', 1),
            (2, '00000000-0000-0000-0000-000000000022', '00000000-0000-0000-0000-000000000001', 2),
            (3, '00000000-0000-0000-0000-000000000023', '00000000-0000-0000-0000-000000000001', 3);",
        )
        .await
        .unwrap();
        mail_domains::reconcile(&state, &TestDns(true))
            .await
            .unwrap();
        assert!(mail_domains::receiver_live(&mut conn, &receiver)
            .await
            .unwrap());

        // Live delivery: ingest as the route does, then process.
        let receiver_id = receiver.id;
        let deliver = |raw: &'static str, envelope: Option<&'static str>| {
            let state = state.clone();
            async move {
                let id = ingest_raw_mail(
                    &state,
                    bytes::Bytes::from_static(raw.as_bytes()),
                    None,
                    Some(receiver_id),
                    envelope.and_then(|to| normalize_envelope([to])),
                )
                .await
                .unwrap();
                process_inbound_mail(state.clone(), id).await;
                id
            }
        };

        // Bcc: the headers name only someone elsewhere; the envelope names
        // alice (in any case, with angle brackets).
        let bcc = deliver(
            "From: s@example.test\r\nTo: someone@elsewhere.test\r\nSubject: bcc\r\n\r\nbody",
            Some("<Alice@Tenant.TEST>"),
        )
        .await;
        assert_eq!(delivered_to(&mut conn, bcc).await, [1]);
        let (processed, error, envelope) = raw_state(&mut conn, bcc).await;
        assert!(processed.is_some() && error.is_none());
        assert_eq!(envelope, Some(vec!["alice@tenant.test".to_owned()]));

        // Mailing list: To is the list, the envelope is the subscriber.
        let list = deliver(
            "From: s@example.test\r\nTo: team@lists.example.test\r\nList-Id: <team.lists.example.test>\r\nSubject: list\r\n\r\nbody",
            Some("bob@tenant.test"),
        )
        .await;
        assert_eq!(delivered_to(&mut conn, list).await, [2]);

        // The envelope is authoritative: bob, named only in Cc, is not given
        // the copy SMTP delivered for alice.
        let shared = "From: s@example.test\r\nTo: alice@tenant.test\r\nCc: bob@tenant.test\r\nSubject: shared\r\n\r\nbody";
        let first = deliver(shared, Some("alice@tenant.test")).await;
        assert_eq!(delivered_to(&mut conn, first).await, [1]);
        // The receiver hands over the same bytes for bob: one row, one
        // message, a second mailbox, and alice is not delivered twice.
        let second = deliver(shared, Some("bob@tenant.test")).await;
        assert_eq!(second, first);
        assert_eq!(delivered_to(&mut conn, first).await, [1, 2]);
        assert_eq!(
            messages::table
                .filter(messages::raw_inbound_mail_id.eq(first))
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            1
        );
        let (processed, _, envelope) = raw_state(&mut conn, first).await;
        assert_eq!(
            envelope,
            Some(vec![
                "alice@tenant.test".to_owned(),
                "bob@tenant.test".to_owned()
            ])
        );
        // A repeat for a recipient already served does not reopen the row.
        deliver(shared, Some("alice@tenant.test")).await;
        assert_eq!(raw_state(&mut conn, first).await.0, processed);
        assert_eq!(delivered_to(&mut conn, first).await, [1, 2]);

        // No envelope recipient in the directory: retained pending, and not
        // delivered to the header recipient either.
        let unknown = deliver(
            "From: s@example.test\r\nTo: alice@tenant.test\r\nSubject: unknown\r\n\r\nbody",
            Some("dave@tenant.test"),
        )
        .await;
        let (processed, error, _) = raw_state(&mut conn, unknown).await;
        assert!(processed.is_none());
        assert!(error.is_some_and(|e| e.contains("directory")));
        assert!(delivered_to(&mut conn, unknown).await.is_empty());
        // Once the address exists, the retry delivers it.
        conn.batch_execute(
            "INSERT INTO addresses (id, address, surge_address_id) VALUES
            (4, 'dave@tenant.test', '00000000-0000-0000-0000-000000000014');
            INSERT INTO users (id, identity_id, directory_id, address_id) VALUES
            (4, '00000000-0000-0000-0000-000000000024', '00000000-0000-0000-0000-000000000001', 4);",
        )
        .await
        .unwrap();
        process_inbound_mail(state.clone(), unknown).await;
        assert_eq!(delivered_to(&mut conn, unknown).await, [4]);
        assert!(raw_state(&mut conn, unknown).await.0.is_some());

        // The route reads the envelope the worker sends.
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {WORKER_TOKEN}").parse().unwrap(),
        );
        headers.insert("x-herald-envelope-to", "carol@tenant.test".parse().unwrap());
        let routed =
            "From: s@example.test\r\nTo: someone@elsewhere.test\r\nSubject: routed\r\n\r\nbody";
        assert_eq!(
            crate::routes::internal::inbound_mail(
                State(state.clone()),
                headers,
                bytes::Bytes::from_static(routed.as_bytes()),
            )
            .await
            .unwrap(),
            StatusCode::OK
        );
        let routed_id = raw_inbound_mails::table
            .filter(raw_inbound_mails::id.ne_all([bcc, list, first, unknown]))
            .select(raw_inbound_mails::id)
            .first::<i64>(&mut conn)
            .await
            .unwrap();
        assert_eq!(
            raw_state(&mut conn, routed_id).await.2,
            Some(vec!["carol@tenant.test".to_owned()])
        );
        // The route spawned processing too; processing is idempotent.
        process_inbound_mail(state.clone(), routed_id).await;
        assert_eq!(delivered_to(&mut conn, routed_id).await, [3]);

        // Replay: an object staged with the envelope recorded is routed by it;
        // one staged without it (no metadata, as from an older worker) falls
        // back to its headers.
        worker.seed_for(
            "inbound/with-envelope.eml",
            bytes::Bytes::from_static(b"From: s@example.test\r\nTo: team@lists.example.test\r\nSubject: staged list\r\n\r\nbody"),
            "bob@tenant.test",
        );
        worker.seed(
            "inbound/legacy.eml",
            bytes::Bytes::from_static(b"From: s@example.test\r\nTo: carol@tenant.test\r\nBcc: alice@tenant.test\r\nSubject: staged legacy\r\n\r\nbody"),
        );
        crate::recover_from_r2(state.clone()).await;
        let mut staged = Vec::new();
        for key in ["inbound/with-envelope.eml", "inbound/legacy.eml"] {
            staged.push(
                raw_inbound_mails::table
                    .filter(raw_inbound_mails::r2_key.eq(key))
                    .select(raw_inbound_mails::id)
                    .first::<i64>(&mut conn)
                    .await
                    .unwrap(),
            );
        }
        let (with_envelope, legacy) = (staged[0], staged[1]);
        assert_eq!(
            raw_state(&mut conn, with_envelope).await.2,
            Some(vec!["bob@tenant.test".to_owned()])
        );
        assert_eq!(raw_state(&mut conn, legacy).await.2, None);
        process_inbound_mail(state.clone(), with_envelope).await;
        process_inbound_mail(state.clone(), legacy).await;
        assert_eq!(delivered_to(&mut conn, with_envelope).await, [2]);
        assert_eq!(delivered_to(&mut conn, legacy).await, [1, 3]);
        assert!(worker.list_unprocessed().await.unwrap().is_empty());
    }
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn recovery_never_replays_mail_another_receivers_worker_staged() {
    use crate::{
        schema::raw_inbound_mails,
        worker_client::{
            InboundWorkerClient, InboundWorkerFactory, MockWorkerClient, WorkerEndpoint,
        },
    };
    // Every endpoint resolves to the same staging: two receivers' workers
    // misconfigured onto one R2 bucket.
    struct Shared(Arc<MockWorkerClient>);
    impl InboundWorkerFactory for Shared {
        fn client_for(&self, _: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient> {
            self.0.clone()
        }
    }
    let (mut state, admin, name, server, _, _) = scratch().await;
    let bucket = Arc::new(MockWorkerClient::new());
    state.workers = Arc::new(Shared(bucket.clone()));
    let ours = create_receiver(&state).await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002')
               ON CONFLICT DO NOTHING;
             INSERT INTO email_receivers
               (id, display_name, directory_id, inbound_token_hash, config, secret) VALUES
               (9, 'theirs', '00000000-0000-0000-0000-000000000002', '{}',
                '{{\"worker_url\":\"https://other-worker.test\"}}',
                '{{\"worker_token\":\"their-token\"}}');",
            receivers::hash_token("their-token"),
        ))
        .await
        .unwrap();
    }
    let raw =
        |to: &str| format!("From: sender@example.test\r\nTo: {to}\r\nSubject: staged\r\n\r\nbody");
    let (our_mail, their_mail) = (raw("alice@tenant.test"), raw("bob@other.test"));
    bucket.seed_marked(
        "inbound/ours.eml",
        our_mail.clone(),
        receivers::hash_token(WORKER_TOKEN),
    );
    bucket.seed_marked(
        "inbound/theirs.eml",
        their_mail.clone(),
        receivers::hash_token("their-token"),
    );
    crate::recover_from_r2(state.clone()).await;
    {
        let mut conn = state.db.get().await.unwrap();
        // Keyed by content: replayed mail may already be processed, which
        // clears its r2_key.
        let mut replayed = raw_inbound_mails::table
            .select((
                raw_inbound_mails::raw_sha256,
                raw_inbound_mails::receiver_id,
            ))
            .load::<(String, Option<i64>)>(&mut conn)
            .await
            .unwrap();
        replayed.sort();
        let mut expected = vec![
            (receivers::hash_token(&our_mail), Some(ours.id)),
            (receivers::hash_token(&their_mail), Some(9)),
        ];
        expected.sort();
        // Each object is replayed once, by the receiver whose worker staged
        // it, although both receivers' scans listed both.
        assert_eq!(replayed, expected);
    }
    cleanup(state, admin, name, server).await;
}
