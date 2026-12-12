//! A directory's one inbound receiver.
//!
//! A receiver has one token, used in both directions: the worker presents it
//! to `/internal/mail/inbound`, and Herald presents it to the worker's staging
//! endpoint. Herald stores its SHA-256 digest (to authenticate the worker) and
//! the token itself in `secret.worker_token` (to call the worker).
use chrono::{DateTime, Utc};
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, SelectableHelper};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::{violates, Units};
use crate::{
    error::AppError,
    mail_domains,
    models::email_receiver::{EmailReceiverRecord, NewEmailReceiver},
    receivers::hash_token,
    schema::{email_receivers, raw_inbound_mails},
    worker_client::{retain_own, WorkerEndpoint},
};

/// Where a receiver's token comes from.
pub enum TokenSource {
    /// Generate a new random token; it is returned once.
    Generate,
    /// Keep a token the worker already holds (e.g. a deployed worker's).
    Existing(String),
}

/// A receiver as administration shows it. Never carries the token.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverView {
    pub id: String,
    pub directory_id: Uuid,
    pub display_name: String,
    pub worker_url: Option<String>,
    /// Last characters of the token, to tell tokens apart.
    pub token_hint: String,
    /// The operator's switch.
    pub enabled: bool,
    /// Enabled and Pyratite (as last cached) verifies the directory's domain.
    pub live: bool,
    /// The directory's mail domain as last cached from Pyratite.
    pub mail_domain: Option<String>,
    /// Diagnostic only; never gates inbound.
    pub mx_passing: bool,
    /// Mail accepted by this receiver and not yet delivered.
    pub pending_mail: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const TOKEN_HASH_KEY: &str = "email_receivers_inbound_token_hash_key";
const ONE_PER_DIRECTORY: &str = "idx_email_receivers_directory";

/// 32 random bytes from the OS, hex encoded.
fn generate_token() -> Result<String, AppError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| {
        tracing::error!(error = %err, "no OS randomness for a receiver token");
        AppError::Internal
    })?;
    Ok(hex::encode(bytes))
}

/// The worker sends the token as a bearer credential, so it must fit the
/// RFC 6750 token syntax its bearer check enforces.
fn validate_token(token: &str) -> Result<(), AppError> {
    let body = token.trim_end_matches('=');
    let valid = !body.is_empty()
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~+/".contains(c));
    if valid {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "a receiver token must be a bearer token: letters, digits and -._~+/ with optional trailing =".into(),
        ))
    }
}

fn resolve_token(source: TokenSource) -> Result<(String, bool), AppError> {
    match source {
        TokenSource::Generate => Ok((generate_token()?, true)),
        TokenSource::Existing(token) => {
            validate_token(&token)?;
            Ok((token, false))
        }
    }
}

fn token_hint(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    chars[chars.len().saturating_sub(6)..].iter().collect()
}

fn normalize_worker_url(worker_url: &str) -> Result<String, AppError> {
    let trimmed = worker_url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed)
        .map_err(|err| AppError::BadRequest(format!("invalid worker URL: {err}")))?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host().is_none() {
        return Err(AppError::BadRequest(
            "the worker URL must be an http(s) URL".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn token_error(err: diesel::result::Error, context: &'static str) -> AppError {
    if violates(&err, TOKEN_HASH_KEY) {
        AppError::BadRequest("this token already belongs to another receiver".into())
    } else if violates(&err, ONE_PER_DIRECTORY) {
        AppError::BadRequest("this directory already has a receiver".into())
    } else {
        AppError::db(err, context)
    }
}

async fn find(
    conn: &mut AsyncPgConnection,
    directory_id: Uuid,
) -> Result<EmailReceiverRecord, AppError> {
    crate::receivers::directory_receiver(conn, directory_id)
        .await?
        .ok_or_else(|| AppError::BadRequest(format!("directory {directory_id} has no receiver")))
}

async fn view(
    conn: &mut AsyncPgConnection,
    record: &EmailReceiverRecord,
) -> Result<ReceiverView, AppError> {
    let domain = mail_domains::directory_domain(conn, record.directory_id).await?;
    let pending_mail = raw_inbound_mails::table
        .filter(raw_inbound_mails::receiver_id.eq(record.id))
        .filter(raw_inbound_mails::processed_at.is_null())
        .count()
        .get_result(conn)
        .await
        .map_err(|err| AppError::db(err, "units.receivers.pending"))?;
    Ok(ReceiverView {
        id: record.id.to_string(),
        directory_id: record.directory_id,
        display_name: record.display_name.clone(),
        worker_url: record.worker_url().map(str::to_owned),
        token_hint: record.inbound_token_hint.clone(),
        enabled: record.enabled,
        live: mail_domains::receiver_is_live(record.enabled, domain.as_ref()),
        mx_passing: domain.as_ref().is_some_and(|(_, checks)| checks.mx),
        mail_domain: domain.map(|(name, _)| name),
        pending_mail,
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

impl Units {
    /// Refuse while the receiver's current worker stages mail of its own:
    /// Herald drains staging only through the worker URL it holds, so that
    /// mail must be ingested before the receiver is deleted or repointed. An
    /// unreadable staging also refuses, unless `allow_unreachable_worker`.
    async fn require_nothing_staged(
        &self,
        conn: &mut AsyncPgConnection,
        existing: &EmailReceiverRecord,
        allow_unreachable_worker: bool,
    ) -> Result<(), AppError> {
        if let (Some(url), Some(token)) = (existing.worker_url(), existing.worker_token()) {
            let worker = self.workers.client_for(&WorkerEndpoint {
                url: url.to_owned(),
                token: token.to_owned(),
            });
            // Mail another receiver's worker staged (in a shared bucket) is
            // not this receiver's to wait for.
            let foreign: Vec<String> = email_receivers::table
                .filter(email_receivers::id.ne(existing.id))
                .select(email_receivers::inbound_token_hash)
                .load(conn)
                .await?;
            let foreign = foreign.iter().map(String::as_str).collect();
            match worker
                .list_unprocessed()
                .await
                .map(|items| retain_own(items, &foreign).0)
            {
                Ok(staged) if !staged.is_empty() => {
                    return Err(AppError::BadRequest(format!(
                        "the receiver's worker still stages {} message(s); let recovery ingest and deliver them first",
                        staged.len()
                    )))
                }
                Ok(_) => {}
                Err(err) if allow_unreachable_worker => {
                    tracing::warn!(error = %err, "worker staging unreadable; proceeding anyway as asked");
                }
                Err(err) => {
                    return Err(AppError::ServiceUnavailable(format!(
                        "cannot read the receiver's worker staging ({err}); retry, or allow an unreachable worker"
                    )))
                }
            }
        }
        Ok(())
    }

    /// Create the directory's receiver. Returns the token when it was
    /// generated, the only time it is ever shown; an existing token is not
    /// echoed back. Refused when the directory already has a receiver or
    /// Pyratite reports no verified domain for it.
    pub async fn create_receiver(
        &self,
        directory_id: Uuid,
        worker_url: &str,
        display_name: Option<&str>,
        token: TokenSource,
    ) -> Result<(ReceiverView, Option<String>), AppError> {
        let worker_url = normalize_worker_url(worker_url)?;
        let (token, generated) = resolve_token(token)?;
        let domain = self.verified_domain(directory_id).await?;
        let display_name = display_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{domain} receiver"));
        let mut conn = self.db.get().await?;
        let record = diesel::insert_into(email_receivers::table)
            .values(&NewEmailReceiver {
                id: self.ids.next(),
                directory_id,
                display_name: &display_name,
                config: json!({ "worker_url": worker_url }),
                secret: Some(json!({ "worker_token": token })),
                inbound_token_hash: &hash_token(&token),
                inbound_token_hint: &token_hint(&token),
            })
            .returning(EmailReceiverRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| token_error(err, "units.receivers.create"))?;
        Ok((view(&mut conn, &record).await?, generated.then_some(token)))
    }

    /// Every receiver, or the one of `directory_id`.
    pub async fn list_receivers(
        &self,
        directory_id: Option<Uuid>,
    ) -> Result<Vec<ReceiverView>, AppError> {
        let mut conn = self.db.get().await?;
        let mut query = email_receivers::table
            .order(email_receivers::created_at.asc())
            .select(EmailReceiverRecord::as_select())
            .into_boxed();
        if let Some(directory_id) = directory_id {
            query = query.filter(email_receivers::directory_id.eq(directory_id));
        }
        let records = query
            .load(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.receivers.list"))?;
        let mut views = Vec::with_capacity(records.len());
        for record in &records {
            views.push(view(&mut conn, record).await?);
        }
        Ok(views)
    }

    /// Replace the receiver's token in both directions. The worker must be
    /// given the new token: until then it is refused, stages inbound mail, and
    /// Herald cannot drain that staging; nothing is lost.
    pub async fn rotate_receiver_token(
        &self,
        directory_id: Uuid,
        token: TokenSource,
    ) -> Result<(ReceiverView, Option<String>), AppError> {
        let (token, generated) = resolve_token(token)?;
        let mut conn = self.db.get().await?;
        let existing = find(&mut conn, directory_id).await?;
        let mut secret = existing.secret.clone().unwrap_or_else(|| json!({}));
        secret["worker_token"] = json!(token);
        let record = diesel::update(email_receivers::table.find(existing.id))
            .set((
                email_receivers::secret.eq(Some(secret)),
                email_receivers::inbound_token_hash.eq(hash_token(&token)),
                email_receivers::inbound_token_hint.eq(token_hint(&token)),
                email_receivers::updated_at.eq(Utc::now()),
            ))
            .returning(EmailReceiverRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| token_error(err, "units.receivers.rotate"))?;
        Ok((view(&mut conn, &record).await?, generated.then_some(token)))
    }

    /// Turn the operator's switch. A disabled receiver refuses inbound mail
    /// (the worker stages it) and keeps already accepted mail pending.
    pub async fn set_receiver_enabled(
        &self,
        directory_id: Uuid,
        enabled: bool,
    ) -> Result<ReceiverView, AppError> {
        let mut conn = self.db.get().await?;
        let existing = find(&mut conn, directory_id).await?;
        let record = diesel::update(email_receivers::table.find(existing.id))
            .set((
                email_receivers::enabled.eq(enabled),
                email_receivers::updated_at.eq(Utc::now()),
            ))
            .returning(EmailReceiverRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.receivers.enable"))?;
        view(&mut conn, &record).await
    }

    /// Point the receiver at another worker; the token is kept, so the new
    /// worker must hold it. Refused while the current worker stages mail of
    /// this receiver, which Herald could no longer drain (unless
    /// `allow_unreachable_worker` and that staging cannot be read).
    pub async fn set_receiver_worker_url(
        &self,
        directory_id: Uuid,
        worker_url: &str,
        allow_unreachable_worker: bool,
    ) -> Result<ReceiverView, AppError> {
        let worker_url = normalize_worker_url(worker_url)?;
        let mut conn = self.db.get().await?;
        let existing = find(&mut conn, directory_id).await?;
        if existing.worker_url() == Some(worker_url.as_str()) {
            return view(&mut conn, &existing).await;
        }
        self.require_nothing_staged(&mut conn, &existing, allow_unreachable_worker)
            .await?;
        let mut config = existing.config.clone();
        if !config.is_object() {
            config = json!({});
        }
        config["worker_url"] = json!(worker_url);
        let record = diesel::update(email_receivers::table.find(existing.id))
            .set((
                email_receivers::config.eq(config),
                email_receivers::updated_at.eq(Utc::now()),
            ))
            .returning(EmailReceiverRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.receivers.set_worker_url"))?;
        view(&mut conn, &record).await
    }

    /// Delete the directory's receiver, refusing while it holds mail.
    ///
    /// Mail is owned through its receiver: a raw row whose receiver is gone has
    /// no directory to deliver into, and guessing one could hand it to the
    /// wrong directory. So deletion is refused while the receiver has pending
    /// rows, or mail staged in its worker (unless `allow_unreachable_worker`
    /// and the worker cannot be asked). The check and the delete share one
    /// transaction holding the receiver row, so a concurrent ingest either
    /// commits first (and is counted) or fails and is staged by the worker.
    pub async fn delete_receiver(
        &self,
        directory_id: Uuid,
        allow_unreachable_worker: bool,
    ) -> Result<ReceiverView, AppError> {
        let mut conn = self.db.get().await?;
        let existing = find(&mut conn, directory_id).await?;
        self.require_nothing_staged(&mut conn, &existing, allow_unreachable_worker)
            .await?;
        let shown = view(&mut conn, &existing).await?;
        conn.transaction::<_, AppError, _>(|conn| {
            Box::pin(async move {
                email_receivers::table
                    .find(existing.id)
                    .select(email_receivers::id)
                    .for_update()
                    .first::<i64>(conn)
                    .await
                    .optional()?
                    .ok_or(AppError::NotFound)?;
                let pending: i64 = raw_inbound_mails::table
                    .filter(raw_inbound_mails::receiver_id.eq(existing.id))
                    .filter(raw_inbound_mails::processed_at.is_null())
                    .count()
                    .get_result(conn)
                    .await?;
                if pending > 0 {
                    return Err(AppError::BadRequest(format!(
                        "the receiver holds {pending} undelivered message(s); enable it and let them deliver first"
                    )));
                }
                diesel::delete(email_receivers::table.find(existing.id))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .await?;
        Ok(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_long_random_bearer_tokens() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        validate_token(&a).unwrap();
    }

    #[test]
    fn existing_tokens_must_be_bearer_tokens() {
        for ok in ["asdf", "abc.DEF-_~+/123==", "x="] {
            validate_token(ok).unwrap();
        }
        for bad in ["", "=", "has space", "new\nline", "quote\"", "a=b"] {
            assert!(validate_token(bad).is_err(), "{bad:?}");
        }
        assert_eq!(token_hint("0123456789"), "456789");
        assert_eq!(token_hint("abc"), "abc");
    }

    #[test]
    fn worker_urls_are_http_and_lose_trailing_slashes() {
        assert_eq!(
            normalize_worker_url(" https://worker.test/ ").unwrap(),
            "https://worker.test"
        );
        assert!(normalize_worker_url("ftp://worker.test").is_err());
        assert!(normalize_worker_url("worker.test").is_err());
    }
}
