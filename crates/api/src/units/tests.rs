//! Service-layer tests against disposable databases and a mock Pyratite (see
//! `crate::directory_tests::scratch`).
use std::sync::Arc;

use axum::http::StatusCode;
use diesel::{ExpressionMethods, QueryDsl};
use diesel_async::{RunQueryDsl, SimpleAsyncConnection};
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::{
    directories::DEFAULT_DIRECTORY_ID,
    directory_tests::{cleanup, scratch, units, BrokenDns, NoMxDns, TestDns},
    error::AppError,
    receivers,
    schema::{email_receivers, email_senders, raw_inbound_mails},
    worker_client::{
        InboundWorkerClient, InboundWorkerFactory, MockWorkerClient, UnprocessedItem,
        WorkerEndpoint,
    },
};

const OTHER: Uuid = Uuid::from_u128(2);

fn bad_request(result: Result<impl std::fmt::Debug, AppError>, expected: &str) {
    match result {
        Err(AppError::BadRequest(message)) => assert!(
            message.contains(expected),
            "expected `{expected}`, got `{message}`"
        ),
        other => panic!("expected `{expected}`, got {other:?}"),
    }
}

struct Factory(Arc<dyn InboundWorkerClient>);
impl InboundWorkerFactory for Factory {
    fn client_for(&self, _: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient> {
        self.0.clone()
    }
}

struct Unreachable;
#[async_trait::async_trait]
impl InboundWorkerClient for Unreachable {
    async fn list_unprocessed(&self) -> Result<Vec<UnprocessedItem>, AppError> {
        Err(AppError::ServiceUnavailable("worker down".into()))
    }
    async fn get_unprocessed(&self, _: &str) -> Result<bytes::Bytes, AppError> {
        Err(AppError::ServiceUnavailable("worker down".into()))
    }
    async fn delete_unprocessed(&self, _: &str) -> Result<(), AppError> {
        Err(AppError::ServiceUnavailable("worker down".into()))
    }
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn receivers_are_created_rotated_switched_and_one_per_directory() {
    let (mut state, admin, name, server, reply, _) = scratch().await;
    let worker = Arc::new(MockWorkerClient::new());
    state.workers = Arc::new(Factory(worker.clone()));
    let units = units(&state);
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000002')",
        )
        .await
        .unwrap();
    }

    // Pyratite must report a verified domain: none for an unknown or other
    // directory, nor for an unverified one. Nothing is written.
    bad_request(
        units
            .create_receiver(OTHER, "https://w.test", None, TokenSource::Generate)
            .await,
        "no verified domain",
    );
    let verified = reply.read().await.clone();
    reply.write().await.1["verified_at"] = json!(null);
    bad_request(
        units
            .create_receiver(
                DEFAULT_DIRECTORY_ID,
                "https://w.test",
                None,
                TokenSource::Generate,
            )
            .await,
        "no verified domain",
    );
    *reply.write().await = (StatusCode::SERVICE_UNAVAILABLE, json!({}));
    assert!(matches!(
        units
            .create_receiver(
                DEFAULT_DIRECTORY_ID,
                "https://w.test",
                None,
                TokenSource::Generate
            )
            .await,
        Err(AppError::ServiceUnavailable(_))
    ));
    *reply.write().await = verified;
    assert!(units.list_receivers(None).await.unwrap().is_empty());

    // A generated token is returned once, works inbound, and is what Herald
    // presents to the worker.
    let (created, token) = units
        .create_receiver(
            DEFAULT_DIRECTORY_ID,
            " https://w.test/ ",
            None,
            TokenSource::Generate,
        )
        .await
        .unwrap();
    let token = token.expect("a generated token is shown");
    assert_eq!(token.len(), 64);
    assert_eq!(created.worker_url.as_deref(), Some("https://w.test"));
    assert_eq!(created.display_name, "tenant.test receiver");
    assert_eq!(created.token_hint, token[58..]);
    assert_eq!(created.mail_domain.as_deref(), Some("tenant.test"));
    assert!(created.enabled && created.live);
    let id: i64 = created.id.parse().unwrap();
    let record = receivers::authenticate(&state, &token).await.unwrap();
    assert_eq!(record.id, id);
    assert_eq!(record.worker_token(), Some(token.as_str()));
    assert_eq!(record.inbound_token_hash, receivers::hash_token(&token));
    // The view never carries the token.
    assert!(!serde_json::to_string(&created).unwrap().contains(&token));

    // One receiver per directory.
    bad_request(
        units
            .create_receiver(
                DEFAULT_DIRECTORY_ID,
                "https://w.test",
                None,
                TokenSource::Generate,
            )
            .await,
        "already has a receiver",
    );
    bad_request(
        units
            .create_receiver(
                DEFAULT_DIRECTORY_ID,
                "worker.test",
                None,
                TokenSource::Generate,
            )
            .await,
        "worker URL",
    );

    // Rotating keeps the receiver; the old token stops working. An existing
    // token is accepted and never echoed.
    let (rotated, shown) = units
        .rotate_receiver_token(
            DEFAULT_DIRECTORY_ID,
            TokenSource::Existing("kept-token".into()),
        )
        .await
        .unwrap();
    assert_eq!(shown, None);
    assert_eq!(rotated.id, created.id);
    assert_eq!(rotated.token_hint, "-token");
    assert!(receivers::authenticate(&state, &token).await.is_err());
    let record = receivers::authenticate(&state, "kept-token").await.unwrap();
    assert_eq!(record.worker_token(), Some("kept-token"));
    bad_request(
        units
            .rotate_receiver_token(
                DEFAULT_DIRECTORY_ID,
                TokenSource::Existing("bad token".into()),
            )
            .await,
        "bearer token",
    );
    bad_request(
        units
            .rotate_receiver_token(OTHER, TokenSource::Generate)
            .await,
        "has no receiver",
    );

    // A token belongs to one receiver only, or inbound would be ambiguous.
    // The other directory gets a domain by Pyratite moving it there.
    reply.write().await.1["directory_id"] = json!(OTHER);
    bad_request(
        units
            .create_receiver(
                OTHER,
                "https://w2.test",
                Some("Other"),
                TokenSource::Existing("kept-token".into()),
            )
            .await,
        "another receiver",
    );
    let (other, _) = units
        .create_receiver(
            OTHER,
            "https://w2.test",
            Some("Other"),
            TokenSource::Generate,
        )
        .await
        .unwrap();
    assert_eq!(other.display_name, "Other");
    assert_eq!(units.list_receivers(None).await.unwrap().len(), 2);
    let listed = units
        .list_receivers(Some(DEFAULT_DIRECTORY_ID))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    // The domain moved, so the first receiver is no longer live.
    assert!(!listed[0].live);
    reply.write().await.1["directory_id"] = json!(DEFAULT_DIRECTORY_ID);
    units
        .check_mail(DEFAULT_DIRECTORY_ID, &TestDns(true))
        .await
        .unwrap();

    // The operator's switch.
    let disabled = units
        .set_receiver_enabled(DEFAULT_DIRECTORY_ID, false)
        .await
        .unwrap();
    assert!(!disabled.enabled && !disabled.live);
    assert!(receivers::authenticate(&state, "kept-token").await.is_err());
    let enabled = units
        .set_receiver_enabled(DEFAULT_DIRECTORY_ID, true)
        .await
        .unwrap();
    assert!(enabled.enabled && enabled.live);
    assert!(receivers::authenticate(&state, "kept-token").await.is_ok());

    // Repointing the worker keeps the token, and is refused while the
    // current worker stages mail Herald could then no longer drain.
    worker.seed("inbound/repoint.eml", b"raw".as_ref());
    bad_request(
        units
            .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "https://w3.test/", false)
            .await,
        "stages 1",
    );
    worker
        .delete_unprocessed("inbound/repoint.eml")
        .await
        .unwrap();
    bad_request(
        units
            .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "worker.test", false)
            .await,
        "worker URL",
    );
    let moved = units
        .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "https://w3.test/", false)
        .await
        .unwrap();
    assert_eq!(moved.worker_url.as_deref(), Some("https://w3.test"));
    assert!(receivers::authenticate(&state, "kept-token").await.is_ok());
    {
        let mut unreachable = state.clone();
        unreachable.workers = Arc::new(Factory(Arc::new(Unreachable)));
        let unreachable = crate::directory_tests::units(&unreachable);
        assert!(matches!(
            unreachable
                .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "https://w4.test", false)
                .await,
            Err(AppError::ServiceUnavailable(_))
        ));
        // The URL it already has needs no staging read.
        unreachable
            .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "https://w3.test", false)
            .await
            .unwrap();
        let forced = unreachable
            .set_receiver_worker_url(DEFAULT_DIRECTORY_ID, "https://w4.test", true)
            .await
            .unwrap();
        assert_eq!(forced.worker_url.as_deref(), Some("https://w4.test"));
    }

    // Delete is refused while mail is staged in the worker or pending here.
    // Mail another receiver's worker staged (a shared bucket) does not count.
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO directories (id) VALUES ('00000000-0000-0000-0000-000000000003');
             INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash)
             VALUES (99, 'other', '00000000-0000-0000-0000-000000000003', '{}')",
            receivers::hash_token("other-token"),
        ))
        .await
        .unwrap();
    }
    worker.seed("inbound/staged.eml", b"raw".as_ref());
    worker.seed_marked(
        "inbound/theirs.eml",
        b"raw".as_ref(),
        receivers::hash_token("other-token"),
    );
    bad_request(
        units.delete_receiver(DEFAULT_DIRECTORY_ID, false).await,
        "stages 1",
    );
    worker
        .delete_unprocessed("inbound/staged.eml")
        .await
        .unwrap();
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO raw_inbound_mails (id, blob_key, raw_sha256, raw_size, receiver_id)
             VALUES (1, 'k1', 'h1', 3, {id}), (2, 'k2', 'h2', 3, {id})"
        ))
        .await
        .unwrap();
    }
    bad_request(
        units.delete_receiver(DEFAULT_DIRECTORY_ID, false).await,
        "holds 2 undelivered",
    );
    // Past the staging check: the other receiver's object did not count.
    worker
        .delete_unprocessed("inbound/theirs.eml")
        .await
        .unwrap();
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute("DELETE FROM email_receivers WHERE id = 99")
            .await
            .unwrap();
    }
    assert_eq!(
        units
            .list_receivers(Some(DEFAULT_DIRECTORY_ID))
            .await
            .unwrap()[0]
            .pending_mail,
        2
    );
    {
        let mut conn = state.db.get().await.unwrap();
        diesel::update(raw_inbound_mails::table)
            .set(raw_inbound_mails::processed_at.eq(chrono::Utc::now()))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    // An unreachable worker refuses delete unless the operator allows it.
    let mut down = state.clone();
    down.workers = Arc::new(Factory(Arc::new(Unreachable)));
    let down = crate::directory_tests::units(&down);
    assert!(matches!(
        down.delete_receiver(DEFAULT_DIRECTORY_ID, false).await,
        Err(AppError::ServiceUnavailable(_))
    ));
    let deleted = down
        .delete_receiver(DEFAULT_DIRECTORY_ID, true)
        .await
        .unwrap();
    assert_eq!(deleted.id, created.id);
    {
        let mut conn = state.db.get().await.unwrap();
        assert_eq!(
            email_receivers::table
                .filter(email_receivers::directory_id.eq(DEFAULT_DIRECTORY_ID))
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            0
        );
        // Delivered mail keeps its rows; only the receiver link is cleared.
        assert_eq!(
            raw_inbound_mails::table
                .filter(raw_inbound_mails::receiver_id.is_null())
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            2
        );
    }
    bad_request(
        units.delete_receiver(DEFAULT_DIRECTORY_ID, false).await,
        "has no receiver",
    );
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn pending_mail_without_a_receiver_is_retained_not_delivered() {
    let (state, admin, name, server, _, _) = scratch().await;
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO raw_inbound_mails (id, blob_key, raw_sha256, raw_size)
             VALUES (1, 'k1', 'h1', 3)",
        )
        .await
        .unwrap();
    }
    crate::mail::process_inbound_mail(state.clone(), 1).await;
    crate::mail::requeue_pending_inbound_mail(state.clone()).await;
    let mut conn = state.db.get().await.unwrap();
    let (processed, error) = raw_inbound_mails::table
        .find(1)
        .select((raw_inbound_mails::processed_at, raw_inbound_mails::error))
        .first::<(Option<chrono::DateTime<chrono::Utc>>, Option<String>)>(&mut conn)
        .await
        .unwrap();
    assert!(processed.is_none(), "unowned mail was marked processed");
    assert!(error.is_some_and(|e| e.contains("no receiver")));
    drop(conn);
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn sender_set_creates_then_replaces_the_directory_sender() {
    let (state, admin, name, server, _, _) = scratch().await;
    let units = units(&state);
    let resend = || SenderConfig::Resend {
        api_key: "re_first".into(),
    };
    bad_request(
        units.set_sender(OTHER, resend(), None).await,
        "no verified domain",
    );
    bad_request(
        units
            .set_sender(
                DEFAULT_DIRECTORY_ID,
                SenderConfig::Ses {
                    region: " ".into(),
                    access_key_id: "AKIA".into(),
                    secret_access_key: "s".into(),
                },
                None,
            )
            .await,
        "region",
    );
    let (created, was_created) = units
        .set_sender(DEFAULT_DIRECTORY_ID, resend(), None)
        .await
        .unwrap();
    assert!(was_created);
    assert_eq!(created.provider, "resend");
    assert_eq!(created.display_name, "tenant.test resend");
    assert!(created.has_secret && created.enabled);
    assert!(!serde_json::to_string(&created)
        .unwrap()
        .contains("re_first"));

    // Disable, then replace: same ID, switch kept, new provider and secret.
    units
        .set_sender_enabled(DEFAULT_DIRECTORY_ID, false)
        .await
        .unwrap();
    let (replaced, was_created) = units
        .set_sender(
            DEFAULT_DIRECTORY_ID,
            SenderConfig::Ses {
                region: "us-east-1".into(),
                access_key_id: "AKIA".into(),
                secret_access_key: "ses-secret".into(),
            },
            Some("Outbound"),
        )
        .await
        .unwrap();
    assert!(!was_created);
    assert_eq!(replaced.id, created.id);
    assert_eq!(replaced.provider, "ses");
    assert_eq!(replaced.display_name, "Outbound");
    assert_eq!(replaced.config, json!({"region": "us-east-1"}));
    assert!(!replaced.enabled);
    {
        let mut conn = state.db.get().await.unwrap();
        let (count, secret) = (
            email_senders::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            email_senders::table
                .select(email_senders::secret)
                .first::<Option<serde_json::Value>>(&mut conn)
                .await
                .unwrap(),
        );
        assert_eq!(count, 1);
        assert_eq!(
            secret,
            Some(json!({"access_key_id": "AKIA", "secret_access_key": "ses-secret"}))
        );
    }
    // Live only once enabled and the outbound records pass.
    units
        .set_sender_enabled(DEFAULT_DIRECTORY_ID, true)
        .await
        .unwrap();
    units
        .check_mail(DEFAULT_DIRECTORY_ID, &TestDns(true))
        .await
        .unwrap();
    let listed = units.list_senders(None).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].live);
    assert!(units.list_senders(Some(OTHER)).await.unwrap().is_empty());

    let deleted = units.delete_sender(DEFAULT_DIRECTORY_ID).await.unwrap();
    assert_eq!(deleted.id, created.id);
    assert!(units.list_senders(None).await.unwrap().is_empty());
    bad_request(
        units.delete_sender(DEFAULT_DIRECTORY_ID).await,
        "has no sender",
    );
    bad_request(
        units.set_sender_enabled(DEFAULT_DIRECTORY_ID, true).await,
        "has no sender",
    );
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn records_are_set_shown_and_checked_for_the_pyratite_domain() {
    let (state, admin, name, server, reply, _) = scratch().await;
    let units = units(&state);
    let input = || RecordsInput {
        mx: vec!["10 mx.tenant.test.".into()],
        spf: Some("v=spf1 -all".into()),
        dkim: vec![DkimRecord {
            name: "Mail._domainkey.tenant.test.".into(),
            record_type: "cname".into(),
            value: "key.provider.test.".into(),
        }],
        dmarc: Some("v=DMARC1; p=reject".into()),
    };

    // Names must belong to the directory's domain, and something must be given.
    bad_request(
        units
            .set_records(
                DEFAULT_DIRECTORY_ID,
                RecordsInput {
                    dkim: vec![DkimRecord {
                        name: "sel._domainkey.other.test".into(),
                        record_type: "TXT".into(),
                        value: "v=DKIM1".into(),
                    }],
                    ..Default::default()
                },
                &TestDns(true),
            )
            .await,
        "is not a dkim record for tenant.test",
    );
    bad_request(
        units
            .set_records(
                DEFAULT_DIRECTORY_ID,
                RecordsInput::default(),
                &TestDns(true),
            )
            .await,
        "at least one",
    );
    bad_request(
        units.set_records(OTHER, input(), &TestDns(true)).await,
        "no verified domain",
    );

    let set = units
        .set_records(DEFAULT_DIRECTORY_ID, input(), &TestDns(true))
        .await
        .unwrap();
    assert_eq!(set.domain, "tenant.test");
    assert_eq!(
        set.records,
        serde_json::from_value::<Vec<crate::mail_domains::MailRecord>>(
            crate::directory_tests::mail_records()
        )
        .unwrap()
    );
    assert!(set.checks.mx && set.outbound && set.checked_at.is_some());
    let shown = units.show_records(DEFAULT_DIRECTORY_ID).await.unwrap();
    assert_eq!(shown.records, set.records);
    assert_eq!(shown.checked_at, set.checked_at);

    // A changed set drops the old results before its own check: with DNS
    // failing, nothing passes rather than the old records' results.
    let changed = units
        .set_records(
            DEFAULT_DIRECTORY_ID,
            RecordsInput {
                spf: Some("v=spf1 include:new.test -all".into()),
                ..input()
            },
            &BrokenDns,
        )
        .await
        .unwrap();
    assert!(!changed.outbound && !changed.checks.mx && changed.checked_at.is_none());
    assert!(changed.error.is_some_and(|e| e.contains("SERVFAIL")));
    units
        .set_records(DEFAULT_DIRECTORY_ID, input(), &TestDns(true))
        .await
        .unwrap();

    // The check reports Pyratite, MX (diagnostic) and outbound, and unit liveness.
    {
        let mut conn = state.db.get().await.unwrap();
        conn.batch_execute(
            "INSERT INTO email_receivers (id, display_name, directory_id, inbound_token_hash) VALUES
             (1, 'r', '00000000-0000-0000-0000-000000000001', 'h');
             INSERT INTO email_senders (id, display_name, directory_id, provider) VALUES
             (1, 's', '00000000-0000-0000-0000-000000000001', 'resend');",
        )
        .await
        .unwrap();
    }
    let check = units
        .check_mail(DEFAULT_DIRECTORY_ID, &NoMxDns)
        .await
        .unwrap();
    assert_eq!(check.pyratite_domain.as_deref(), Some("tenant.test"));
    assert!(!check.mx_passing && check.outbound_passing);
    assert!(check.receiver.as_ref().is_some_and(|r| r.enabled && r.live));
    assert!(check.sender.as_ref().is_some_and(|s| s.enabled && s.live));

    // Pyratite no longer verifying the domain shows at once and is cached.
    reply.write().await.1["verified_at"] = json!(null);
    let check = units
        .check_mail(DEFAULT_DIRECTORY_ID, &TestDns(true))
        .await
        .unwrap();
    assert_eq!(check.pyratite_domain, None);
    assert!(check.mail.is_none() && !check.outbound_passing);
    assert!(check.receiver.is_some_and(|r| r.enabled && !r.live));
    assert!(check.sender.is_some_and(|s| s.enabled && !s.live));
    bad_request(
        units.show_records(DEFAULT_DIRECTORY_ID).await,
        "no verified domain",
    );
    cleanup(state, admin, name, server).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL and CREATEDB; uses a disposable database"]
async fn a_directory_herald_has_never_seen_can_be_configured() {
    // The cutover's new open directory: no user and no unit yet, so no row in
    // Herald's `directories` until Pyratite reports its domain.
    let (state, admin, name, server, reply, _) = scratch().await;
    let units = units(&state);
    let fresh = Uuid::from_u128(3);
    // A directory Pyratite does not know is never registered.
    bad_request(units.show_records(fresh).await, "no verified domain");
    let check = units.check_mail(fresh, &TestDns(true)).await.unwrap();
    assert_eq!(check.pyratite_domain, None);
    {
        let mut conn = state.db.get().await.unwrap();
        assert_eq!(
            crate::schema::directories::table
                .filter(crate::schema::directories::id.eq(fresh))
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            0
        );
    }
    reply.write().await.1["directory_id"] = json!(fresh);
    let check = units.check_mail(fresh, &TestDns(true)).await.unwrap();
    assert_eq!(check.pyratite_domain.as_deref(), Some("tenant.test"));
    assert!(check.receiver.is_none() && check.sender.is_none());
    let (receiver, token) = units
        .create_receiver(fresh, "https://w.test", None, TokenSource::Generate)
        .await
        .unwrap();
    assert!(receiver.live && token.is_some());
    let (sender, _) = units
        .set_sender(
            fresh,
            SenderConfig::Resend {
                api_key: "re_key".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(sender.live);
    cleanup(state, admin, name, server).await;
}
