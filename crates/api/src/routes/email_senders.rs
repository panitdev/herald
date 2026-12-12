//! Read-only directory senders and an authenticated test-send action.
use crate::{
    auth::AuthUser,
    email::{registry, EmailAddress, OutboundEmail},
    error::{ApiResult, AppError},
    mail_domains,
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
    /// The Pyratite directory that owns this sender.
    directory_id: String,
    display_name: String,
    from_address: Option<String>,
    /// What the requesting user may do with this sender.
    access: String,
    /// Whether a secret credential is stored (the secret itself is never returned).
    has_secret: bool,
    /// The operator's switch.
    enabled: bool,
    /// Live: enabled, Pyratite (as last checked) verifies the directory's domain,
    /// and its SPF, DKIM and DMARC records pass.
    is_active: bool,
    /// The directory's mail domain as last checked with Pyratite.
    mail_domain: Option<String>,
    created_at: String,
}

pub async fn list_email_senders(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<Vec<EmailSenderResponse>>> {
    let records = registry::list_for_user(&state, user.id).await?;
    let mut conn = state.db.get().await?;
    let mut response = Vec::with_capacity(records.len());
    for record in &records {
        let domain = mail_domains::directory_domain(&mut conn, record.directory_id).await?;
        response.push(sender_response(record, domain));
    }
    Ok(Json(response))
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

/// Send a test email through the caller's directory sender.
///
/// `from` must be on the directory's mail domain. Delivery errors from the
/// provider are surfaced to the caller.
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

fn sender_response(
    record: &EmailSenderRecord,
    domain: Option<(String, mail_domains::Checks)>,
) -> EmailSenderResponse {
    EmailSenderResponse {
        id: record.id.to_string(),
        provider: record.provider.clone(),
        directory_id: record.directory_id.to_string(),
        display_name: record.display_name.clone(),
        from_address: record.from_address.clone(),
        access: "member".to_owned(),
        has_secret: record.secret.is_some(),
        enabled: record.enabled,
        is_active: mail_domains::sender_is_live(record.enabled, domain.as_ref()),
        mail_domain: domain.map(|(name, _)| name),
        created_at: record.created_at.to_rfc3339(),
    }
}
