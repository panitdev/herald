//! Directory-owned inbound email receivers.
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, SelectableHelper};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use sha2::{Digest, Sha256};

use crate::{
    directories,
    error::AppError,
    models::email_receiver::EmailReceiverRecord,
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
/// Herald's database (liveness uses the cached Pyratite status); no domain lookup
/// and no Pyratite call.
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
