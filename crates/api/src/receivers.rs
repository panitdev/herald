//! Directory-owned inbound email receivers.
use diesel::{
    BoolExpressionMethods, ExpressionMethods, OptionalExtension, QueryDsl, SelectableHelper,
    TextExpressionMethods,
};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    directories,
    error::AppError,
    models::email_receiver::{EmailReceiverRecord, NewEmailReceiver},
    schema::{addresses, email_receivers},
    state::AppState,
    worker_client::{InboundWorkerClient, WorkerEndpoint},
};

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Resolve the receiver a bearer token belongs to. Lookup is by digest, so the
/// plaintext never has to be compared against stored data.
pub async fn authenticate(state: &AppState, token: &str) -> Result<EmailReceiverRecord, AppError> {
    let mut conn = state.db.get().await?;
    let receiver = email_receivers::table
        .filter(email_receivers::inbound_token_hash.eq(hash_token(token)))
        .filter(email_receivers::is_active.eq(true))
        .select(EmailReceiverRecord::as_select())
        .first(&mut conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.authenticate.lookup"))?;

    receiver.ok_or_else(|| AppError::Unauthorized("invalid receiver token".into()))
}

pub async fn load(state: &AppState, receiver_id: i64) -> Result<EmailReceiverRecord, AppError> {
    let mut conn = state.db.get().await?;
    load_with_conn(&mut conn, receiver_id).await
}

pub async fn load_with_conn(
    conn: &mut AsyncPgConnection,
    receiver_id: i64,
) -> Result<EmailReceiverRecord, AppError> {
    email_receivers::table
        .find(receiver_id)
        .select(EmailReceiverRecord::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.load.lookup"))?
        .ok_or(AppError::NotFound)
}

/// Resolve the deployment receiver by its configured credential and directory.
/// Other units in the same directory never gain the unbound-address fallback.
pub async fn system_receiver(
    conn: &mut AsyncPgConnection,
    state: &AppState,
) -> Result<Option<EmailReceiverRecord>, AppError> {
    email_receivers::table
        .filter(email_receivers::directory_id.eq(state.config.system_directory_id))
        .filter(email_receivers::inbound_token_hash.eq(hash_token(&state.config.internal_secret)))
        .select(EmailReceiverRecord::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.system_receiver.lookup"))
}

pub fn is_system(state: &AppState, receiver: &EmailReceiverRecord) -> bool {
    receiver.directory_id == state.config.system_directory_id
        && receiver.inbound_token_hash == hash_token(&state.config.internal_secret)
        && receiver
            .mail_domain
            .as_deref()
            .is_some_and(|domain| domain.eq_ignore_ascii_case(&state.config.system_receiver_domain))
}

/// Only active receivers in the caller's own directory are usable.
pub async fn list_available(
    state: &AppState,
    user_id: i64,
) -> Result<Vec<EmailReceiverRecord>, AppError> {
    let mut conn = state.db.get().await?;
    let directory_id = directories::for_user(&mut conn, user_id).await?;
    email_receivers::table
        .filter(email_receivers::is_active.eq(true))
        .filter(email_receivers::directory_id.eq(directory_id))
        .order(email_receivers::created_at.asc())
        .select(EmailReceiverRecord::as_select())
        .load(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "receivers.list_available"))
}

pub async fn require_member(
    conn: &mut AsyncPgConnection,
    receiver: &EmailReceiverRecord,
    user_id: i64,
) -> Result<(), AppError> {
    directories::require_member(conn, receiver.directory_id, user_id).await
}

/// Build a staging client for a receiver, when it exposes a staging endpoint.
pub fn worker_client(
    state: &AppState,
    receiver: &EmailReceiverRecord,
) -> Option<std::sync::Arc<dyn InboundWorkerClient>> {
    let url = receiver.worker_url()?;
    let token = receiver.worker_token()?;
    Some(state.workers.client_for(&WorkerEndpoint {
        url: url.to_owned(),
        token: token.to_owned(),
    }))
}

/// Create (or refresh) the deployment-wide receiver from the environment.
///
/// This is what keeps the already-deployed Cloudflare worker working across
/// this change: its `HERALD_INTERNAL_SECRET` stays a valid inbound token, now
/// as the system receiver's credential. Existing unbound addresses are bound to
/// it so delivery filtering has something to match against.
pub async fn ensure_system_receiver(state: &AppState) -> Result<EmailReceiverRecord, AppError> {
    ensure_system_receiver_with_dns(state, &crate::mail_domains::SystemDns).await
}

pub async fn ensure_system_receiver_with_dns(
    state: &AppState,
    dns: &dyn crate::mail_domains::Dns,
) -> Result<EmailReceiverRecord, AppError> {
    if let Err(error) = crate::domains::require_verified(
        state,
        &state.config.system_receiver_domain,
        state.config.system_directory_id,
    )
    .await
    {
        // A revoked deployment domain must not prevent recovery of its already
        // staged mail after a restart. A new, unverified unit is still refused.
        let mut conn = state.db.get().await?;
        if let Some(existing) = system_receiver(&mut conn, state).await? {
            return diesel::update(email_receivers::table.find(existing.id))
                .set((
                    email_receivers::is_active.eq(false),
                    email_receivers::domain_disabled.eq(true),
                ))
                .returning(EmailReceiverRecord::as_returning())
                .get_result(&mut conn)
                .await
                .map_err(|err| AppError::db(err, "receivers.suspend_system_receiver"));
        }
        return Err(error);
    }
    let checks =
        crate::mail_domains::refresh(state, &state.config.system_receiver_domain, dns).await?;
    let mut conn = state.db.get().await?;
    diesel::sql_query("INSERT INTO directories (id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind::<diesel::sql_types::Uuid, _>(state.config.system_directory_id)
        .execute(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.directory"))?;

    let mail_domain = state.config.system_receiver_domain.to_lowercase();
    let config = json!({ "worker_url": state.config.worker_url });
    let secret = json!({ "worker_token": state.config.internal_secret });
    let token_hash = hash_token(&state.config.internal_secret);
    let token_hint = state
        .config
        .internal_secret
        .chars()
        .rev()
        .take(6)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();

    // The domain lookup also preserves the receiver ID when an operator rotates
    // HERALD_INTERNAL_SECRET. Conflicting rows fail rather than losing a claim.
    let existing = email_receivers::table
        .filter(email_receivers::directory_id.eq(state.config.system_directory_id))
        .filter(
            email_receivers::inbound_token_hash
                .eq(&token_hash)
                .or(email_receivers::mail_domain.eq(&mail_domain)),
        )
        .order(email_receivers::inbound_token_hash.eq(&token_hash).desc())
        .select(EmailReceiverRecord::as_select())
        .first(&mut conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.lookup"))?;

    let receiver = match existing {
        Some(existing) => {
            let updated = diesel::update(email_receivers::table.find(existing.id))
                .set((
                    email_receivers::mail_domain.eq(Some(&mail_domain)),
                    email_receivers::config.eq(&config),
                    email_receivers::secret.eq(Some(&secret)),
                    email_receivers::inbound_token_hash.eq(&token_hash),
                    email_receivers::inbound_token_hint.eq(&token_hint),
                    email_receivers::is_active.eq(checks.inbound),
                    email_receivers::domain_disabled.eq(!checks.inbound),
                    email_receivers::updated_at.eq(chrono::Utc::now()),
                ))
                .returning(EmailReceiverRecord::as_returning())
                .get_result(&mut conn)
                .await;

            updated.map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.update"))?
        }
        None => {
            let new_receiver = NewEmailReceiver {
                id: state.next_id(),
                directory_id: state.config.system_directory_id,
                display_name: "Deployment receiver",
                mail_domain: Some(&mail_domain),
                config,
                secret: Some(secret),
                inbound_token_hash: &token_hash,
                inbound_token_hint: &token_hint,
            };

            diesel::insert_into(email_receivers::table)
                .values((
                    &new_receiver,
                    email_receivers::is_active.eq(checks.inbound),
                    email_receivers::domain_disabled.eq(!checks.inbound),
                ))
                .returning(EmailReceiverRecord::as_returning())
                .get_result(&mut conn)
                .await
                .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.insert"))?
        }
    };

    // Only claim addresses the system receiver could legitimately receive for.
    // A blanket backfill would quietly re-bind addresses orphaned by a deleted
    // user receiver, defeating the domain guard in `mail::is_deliverable` on the
    // next boot.
    let Some(receiver_domain) = receiver.mail_domain.as_deref() else {
        return Ok(receiver);
    };
    let domain_suffix = format!("%@{receiver_domain}");
    let bound = diesel::update(
        addresses::table
            .filter(addresses::receiver_id.is_null())
            .filter(addresses::address.like(&domain_suffix)),
    )
    .set(addresses::receiver_id.eq(receiver.id))
    .execute(&mut conn)
    .await
    .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.bind_addresses"))?;

    if bound > 0 {
        tracing::info!(
            receiver_id = receiver.id,
            count = bound,
            "bound previously unbound addresses to the system receiver"
        );
    }

    Ok(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_stored_as_sha256_digests() {
        let hash = hash_token("receiver-secret");
        assert_eq!(hash.len(), 64);
        assert_ne!(hash, hash_token("other-secret"));
    }
}
