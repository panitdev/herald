//! Sender resolution within the caller's Surge directory.
use diesel::{ExpressionMethods, JoinOnDsl, OptionalExtension, QueryDsl, SelectableHelper};
use diesel_async::{AsyncPgConnection, RunQueryDsl};

use super::{build_sender, DynEmailSender, EmailProvider};
use crate::{
    directories,
    error::AppError,
    models::email_sender::EmailSenderRecord,
    schema::{addresses, email_senders, users},
    state::AppState,
};

/// Load active senders in the caller's directory.
pub async fn list_available(
    state: &AppState,
    user_id: i64,
) -> Result<Vec<EmailSenderRecord>, AppError> {
    let mut conn = state.db.get().await?;
    let directory_id = directories::for_user(&mut conn, user_id).await?;

    let rows = email_senders::table
        .filter(email_senders::is_active.eq(true))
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

/// The directory's domain, as Surge reported it in the user's canonical
/// address. A directory has exactly one domain.
async fn directory_domain(conn: &mut AsyncPgConnection, user_id: i64) -> Result<String, AppError> {
    let address: String = users::table
        .inner_join(addresses::table.on(addresses::id.eq(users::address_id)))
        .filter(users::id.eq(user_id))
        .select(addresses::address)
        .first(conn)
        .await
        .map_err(|err| AppError::db(err, "email.registry.directory_domain"))?;
    address
        .split_once('@')
        .map(|(_, domain)| domain.to_ascii_lowercase())
        .ok_or(AppError::Internal)
}

/// Resolve the sender for `user_id` sending from `from_domain`.
///
/// A directory has at most one sender, and it sends only from the directory's
/// domain. Falls back to the environment system sender when the system
/// directory has no active sender.
pub async fn resolve_sender(
    state: &AppState,
    user_id: i64,
    from_domain: Option<&str>,
) -> Result<DynEmailSender, AppError> {
    {
        let mut conn = state.db.get().await?;
        let domain = directory_domain(&mut conn, user_id).await?;
        if !from_domain.is_some_and(|from| from.eq_ignore_ascii_case(&domain)) {
            return Err(AppError::BadRequest(format!(
                "this directory only sends from `{domain}`"
            )));
        }
    }
    if let Some(record) = list_available(state, user_id).await?.into_iter().next() {
        return build_from_record(state.http.clone(), &record);
    }

    let mut conn = state.db.get().await?;
    if directories::for_user(&mut conn, user_id).await? != state.config.system_directory_id {
        return Err(AppError::BadRequest(
            "no email sender is configured for this directory".into(),
        ));
    }
    let system_receiver = crate::receivers::system_receiver(&mut conn, state).await?;
    if !system_receiver.is_some_and(|r| r.is_active)
        || !from_domain
            .is_some_and(|domain| domain.eq_ignore_ascii_case(&state.config.system_receiver_domain))
    {
        return Err(AppError::BadRequest(
            "system sending domain is disabled or does not match".into(),
        ));
    }
    let outbound_ready: Option<serde_json::Value> = crate::schema::mail_domains::table
        .find(state.config.system_receiver_domain.to_ascii_lowercase())
        .select(crate::schema::mail_domains::check_status)
        .first(&mut conn)
        .await
        .optional()?;
    if !outbound_ready.is_some_and(|checks| {
        checks.get("outbound").and_then(serde_json::Value::as_bool) == Some(true)
    }) {
        return Err(AppError::BadRequest(
            "system sending domain mail records are not ready".into(),
        ));
    }
    state.system_email.clone().ok_or_else(|| {
        AppError::BadRequest("no email sender is configured for this account".into())
    })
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

/// Resolve the sender for a specific `From` address.
///
/// An address bound to a sender unit always uses it. Everything else falls
/// through to the directory's sender.
pub async fn resolve_sender_for_address(
    state: &AppState,
    user_id: i64,
    from_address: &str,
) -> Result<DynEmailSender, AppError> {
    let normalized = from_address.trim().to_lowercase();
    let mut conn = state.db.get().await?;

    let bound_sender_id: Option<Option<i64>> = addresses::table
        .filter(addresses::address.eq(&normalized))
        .select(addresses::sender_id)
        .first(&mut conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "email.registry.resolve_for_address.lookup_address"))?;

    if let Some(Some(sender_id)) = bound_sender_id {
        let record = load_with_conn(&mut conn, sender_id).await?;
        require_member(&mut conn, &record, user_id).await?;
        if !record.is_active {
            return Err(AppError::BadRequest(
                "the sender bound to this address is disabled".into(),
            ));
        }
        let domain = directory_domain(&mut conn, user_id).await?;
        if !normalized
            .split_once('@')
            .is_some_and(|(_, from)| from.eq_ignore_ascii_case(&domain))
        {
            return Err(AppError::BadRequest(format!(
                "this directory only sends from `{domain}`"
            )));
        }
        return build_from_record(state.http.clone(), &record);
    }

    let from_domain = normalized
        .split_once('@')
        .map(|(_, domain)| domain.to_owned());
    resolve_sender(state, user_id, from_domain.as_deref()).await
}
