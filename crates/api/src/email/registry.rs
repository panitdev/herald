//! Sender resolution within the caller's Surge directory.
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, SelectableHelper};
use diesel_async::{AsyncPgConnection, RunQueryDsl};

use super::{build_sender, DynEmailSender, EmailProvider};
use crate::{
    directories, error::AppError, mail_domains, models::email_sender::EmailSenderRecord,
    schema::email_senders, state::AppState,
};

/// The senders of the caller's own directory, live or not.
pub async fn list_for_user(
    state: &AppState,
    user_id: i64,
) -> Result<Vec<EmailSenderRecord>, AppError> {
    let mut conn = state.db.get().await?;
    let directory_id = directories::for_user(&mut conn, user_id).await?;

    let rows = email_senders::table
        .filter(email_senders::directory_id.eq(directory_id))
        .order(email_senders::created_at.desc())
        .select(EmailSenderRecord::as_select())
        .load(&mut conn)
        .await?;
    Ok(rows)
}

/// Build a concrete sender adapter from a stored row.
pub fn build_from_record(
    http: reqwest::Client,
    record: &EmailSenderRecord,
) -> Result<DynEmailSender, AppError> {
    let provider = EmailProvider::parse(&record.provider).ok_or_else(|| {
        AppError::BadRequest(format!("unknown email provider `{}`", record.provider))
    })?;
    build_sender(http, provider, &record.config, record.secret.as_ref())
}

/// Resolve the sender for `user_id` sending from `from_domain`.
///
/// A directory sends only through its own live sender, and only from its mail
/// domain: the one domain Surge reports verified for it. Both come from the
/// status the reconcile job caches, never from Surge directly: the plan keeps
/// Surge off the mail path, so a Surge outage does not stop sending. A domain
/// Surge stops verifying stops sending at the next reconcile pass (at most
/// three minutes).
pub async fn resolve_sender(
    state: &AppState,
    user_id: i64,
    from_domain: Option<&str>,
) -> Result<DynEmailSender, AppError> {
    let mut conn = state.db.get().await?;
    let directory_id = directories::for_user(&mut conn, user_id).await?;
    let Some((domain, checks)) = mail_domains::directory_domain(&mut conn, directory_id).await?
    else {
        return Err(AppError::BadRequest(
            "this directory has no verified mail domain".into(),
        ));
    };
    if !from_domain.is_some_and(|from| from.eq_ignore_ascii_case(&domain)) {
        return Err(AppError::BadRequest(format!(
            "this directory only sends from `{domain}`"
        )));
    }
    // At most one sender per directory (unique `directory_id`).
    let Some(record) = email_senders::table
        .filter(email_senders::directory_id.eq(directory_id))
        .filter(email_senders::enabled.eq(true))
        .select(EmailSenderRecord::as_select())
        .first(&mut conn)
        .await
        .optional()?
    else {
        return Err(AppError::BadRequest(
            "no active email sender is configured for this directory".into(),
        ));
    };
    // The rest of `mail_domains::sender_is_live`, checked last for its message.
    if !checks.outbound() {
        return Err(AppError::BadRequest(format!(
            "the SPF, DKIM and DMARC records of `{domain}` do not pass"
        )));
    }
    build_from_record(state.http.clone(), &record)
}

pub async fn load_with_conn(
    conn: &mut AsyncPgConnection,
    sender_id: i64,
) -> Result<EmailSenderRecord, AppError> {
    email_senders::table
        .find(sender_id)
        .select(EmailSenderRecord::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "email.registry.load.lookup"))?
        .ok_or(AppError::NotFound)
}

pub async fn require_member(
    conn: &mut AsyncPgConnection,
    sender: &EmailSenderRecord,
    user_id: i64,
) -> Result<(), AppError> {
    directories::require_member(conn, sender.directory_id, user_id).await
}

/// Resolve the sender for a specific `From` address: the directory's sender,
/// provided the address is on the directory's mail domain.
pub async fn resolve_sender_for_address(
    state: &AppState,
    user_id: i64,
    from_address: &str,
) -> Result<DynEmailSender, AppError> {
    let normalized = from_address.trim().to_lowercase();
    let from_domain = normalized.split_once('@').map(|(_, domain)| domain);
    resolve_sender(state, user_id, from_domain).await
}
