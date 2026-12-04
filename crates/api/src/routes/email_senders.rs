//! Read-only directory senders and an authenticated test-send action.
use crate::{
    auth::AuthUser,
    email::{registry, EmailAddress, OutboundEmail},
    error::{ApiResult, AppError},
    models::email_sender::EmailSenderRecord,
    state::AppState,
};
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailSenderResponse {
    id: String,
    provider: String,
    /// The Surge directory that owns this sender.
    directory_id: String,
    display_name: String,
    mail_domain: Option<String>,
    from_address: Option<String>,
    /// What the requesting user may do with this sender.
    access: String,
    /// Whether a secret credential is stored (the secret itself is never returned).
    has_secret: bool,
    is_active: bool,
    created_at: String,
}

pub async fn list_email_senders(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<Vec<EmailSenderResponse>>> {
    let records = registry::list_available(&state, user.id).await?;
    Ok(Json(records.iter().map(sender_response).collect()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestSendRequest {
    /// Address to send the test message to.
    to: String,
    /// From address; defaults to the user's primary address. Its domain drives
    /// which sender the resolver selects.
    from: Option<String>,
    subject: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestSendResponse {
    provider: String,
    message_id: Option<String>,
}

/// Send a test email, resolving the sender from the caller's sending domain.
///
/// This exercises the full abstraction: domain-aware sender resolution across
/// the user's own and system senders, with the environment system sender as a
/// fallback. Delivery errors from the provider are surfaced to the caller.
pub async fn send_test_email(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(input): Json<TestSendRequest>,
) -> ApiResult<Json<TestSendResponse>> {
    let to = input.to.trim();
    if !looks_like_email(to) {
        return Err(AppError::BadRequest(
            "to must be a valid email address".into(),
        ));
    }

    let from = input
        .from
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(user.address.as_str())
        .to_owned();
    if !looks_like_email(&from) {
        return Err(AppError::BadRequest(
            "from must be a valid email address".into(),
        ));
    }

    let sender = registry::resolve_sender_for_address(&state, user.id, &from).await?;

    let subject = input
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("herald test email")
        .to_owned();

    let mut email = OutboundEmail::new(
        EmailAddress::new(from),
        vec![EmailAddress::new(to.to_owned())],
        subject,
    );
    email.text = Some("This is a test email sent through herald.".to_owned());

    let outcome = sender.send(&email).await?;

    Ok(Json(TestSendResponse {
        provider: outcome.provider.as_str().to_owned(),
        message_id: outcome.message_id,
    }))
}

fn looks_like_email(value: &str) -> bool {
    match value.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        }
        None => false,
    }
}

fn sender_response(record: &EmailSenderRecord) -> EmailSenderResponse {
    EmailSenderResponse {
        id: record.id.to_string(),
        provider: record.provider.clone(),
        directory_id: record.directory_id.to_string(),
        display_name: record.display_name.clone(),
        mail_domain: record.mail_domain.clone(),
        from_address: record.from_address.clone(),
        access: "member".to_owned(),
        has_secret: record.secret.is_some(),
        is_active: record.is_active,
        created_at: record.created_at.to_rfc3339(),
    }
}
