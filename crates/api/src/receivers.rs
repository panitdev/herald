//! Directory-owned inbound email receivers.
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, SelectableHelper};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    directories,
    error::AppError,
    models::email_receiver::{EmailReceiverRecord, NewEmailReceiver},
    schema::email_receivers,
    state::AppState,
    worker_client::{InboundWorkerClient, WorkerEndpoint},
};

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Resolve the live receiver a bearer token belongs to. Lookup is by digest,
/// so the plaintext never has to be compared against stored data.
///
/// This is the whole of inbound routing: token -> receiver -> the receiver's
/// directory, whose addresses are the only delivery targets. It reads only
/// Herald's database (liveness uses the cached Surge status); no domain lookup
/// and no Surge call.
pub async fn authenticate(state: &AppState, token: &str) -> Result<EmailReceiverRecord, AppError> {
    let mut conn = state.db.get().await?;
    let receiver = email_receivers::table
        .filter(email_receivers::inbound_token_hash.eq(hash_token(token)))
        .select(EmailReceiverRecord::as_select())
        .first(&mut conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.authenticate.lookup"))?;
    match receiver {
        Some(receiver) if crate::mail_domains::receiver_live(&mut conn, &receiver).await? => {
            Ok(receiver)
        }
        _ => Err(AppError::Unauthorized("invalid receiver token".into())),
    }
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
}

/// The receivers of the caller's own directory, live or not.
pub async fn list_for_user(
    state: &AppState,
    user_id: i64,
) -> Result<Vec<EmailReceiverRecord>, AppError> {
    let mut conn = state.db.get().await?;
    let directory_id = directories::for_user(&mut conn, user_id).await?;
    email_receivers::table
        .filter(email_receivers::directory_id.eq(directory_id))
        .order(email_receivers::created_at.asc())
        .select(EmailReceiverRecord::as_select())
        .load(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "receivers.list_for_user"))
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

/// Create (or refresh) the system directory's receiver from the environment.
///
/// This is what keeps the already-deployed Cloudflare worker working across
/// this change: its `HERALD_INTERNAL_SECRET` stays a valid inbound token, now
/// as the receiver's credential. The receiver serves the directory's single
/// Surge domain, so it stores no domain of its own.
///
/// Bootstrap never writes `enabled` on an existing receiver: that is the
/// operator's switch. It records what Surge reports in the cache that liveness
/// is computed from, so a revoked domain leaves the receiver not live while its
/// staged mail can still be recovered.
pub async fn ensure_system_receiver(
    state: &AppState,
    dns: &dyn crate::mail_domains::Dns,
) -> Result<EmailReceiverRecord, AppError> {
    let directory_id = state.config.system_directory_id;
    let domain = &state.config.system_receiver_domain;
    let mut conn = state.db.get().await?;
    diesel::sql_query("INSERT INTO directories (id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind::<diesel::sql_types::Uuid, _>(directory_id)
        .execute(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.directory"))?;
    drop(conn);
    if let Err(error) = crate::domains::require_verified(&state.surge, domain, directory_id).await {
        // Surge refused the domain: it stops counting as verified. A failed
        // read keeps the cached status, as the reconcile job does.
        if matches!(error, AppError::Forbidden(_)) {
            crate::mail_domains::release(state, domain, directory_id).await?;
        }
        // A revoked deployment domain must not prevent recovery of its already
        // staged mail after a restart. A new, unverified unit is still refused.
        let mut conn = state.db.get().await?;
        return match directory_receiver(&mut conn, directory_id).await? {
            Some(existing) => Ok(existing),
            None => Err(error),
        };
    }
    crate::mail_domains::record_surge_status(state, directory_id, Some(domain)).await?;
    crate::mail_domains::refresh(state, domain, dns).await?;
    let mut conn = state.db.get().await?;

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

    // The directory has one receiver, so its ID survives an operator rotating
    // HERALD_INTERNAL_SECRET.
    let receiver = match directory_receiver(&mut conn, directory_id).await? {
        Some(existing) => diesel::update(email_receivers::table.find(existing.id))
            .set((
                email_receivers::config.eq(&config),
                email_receivers::secret.eq(Some(&secret)),
                email_receivers::inbound_token_hash.eq(&token_hash),
                email_receivers::inbound_token_hint.eq(&token_hint),
                email_receivers::updated_at.eq(chrono::Utc::now()),
            ))
            .returning(EmailReceiverRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.update"))?,
        None => {
            let new_receiver = NewEmailReceiver {
                id: state.next_id(),
                directory_id,
                display_name: "Deployment receiver",
                config,
                secret: Some(secret),
                inbound_token_hash: &token_hash,
                inbound_token_hint: &token_hint,
            };
            diesel::insert_into(email_receivers::table)
                .values(&new_receiver)
                .returning(EmailReceiverRecord::as_returning())
                .get_result(&mut conn)
                .await
                .map_err(|err| AppError::db(err, "receivers.ensure_system_receiver.insert"))?
        }
    };
    Ok(receiver)
}

/// A directory has at most one receiver.
pub async fn directory_receiver(
    conn: &mut AsyncPgConnection,
    directory_id: uuid::Uuid,
) -> Result<Option<EmailReceiverRecord>, AppError> {
    email_receivers::table
        .filter(email_receivers::directory_id.eq(directory_id))
        .select(EmailReceiverRecord::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "receivers.directory_receiver"))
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
