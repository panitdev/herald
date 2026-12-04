//! Read-only listing. Operators manage units until Surge directory roles exist.
use crate::{
    auth::AuthUser, error::ApiResult, mail_domains, models::email_receiver::EmailReceiverRecord,
    receivers, state::AppState,
};
use axum::{extract::State, Json};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailReceiverResponse {
    id: String,
    /// The Surge directory that owns this receiver.
    directory_id: String,
    display_name: String,
    /// Staging endpoint herald drains recovered mail from, when configured.
    worker_url: Option<String>,
    /// Last characters of the inbound token, so a user can tell receivers apart.
    token_hint: String,
    /// True for the deployment receiver.
    is_system: bool,
    /// What the requesting user may do with this receiver.
    access: String,
    /// The operator's switch.
    enabled: bool,
    /// Live: enabled and Surge (as last checked) verifies the directory's domain.
    is_active: bool,
    /// The directory's mail domain as last checked with Surge.
    mail_domain: Option<String>,
    /// Whether the domain's MX record passes. Reported only; never gates inbound.
    mx_passing: bool,
    created_at: String,
}

pub async fn list_email_receivers(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<Vec<EmailReceiverResponse>>> {
    let records = receivers::list_for_user(&state, user.id).await?;
    let mut conn = state.db.get().await?;
    let mut response = Vec::with_capacity(records.len());
    for record in &records {
        let domain = mail_domains::directory_domain(&mut conn, record.directory_id).await?;
        response.push(receiver_response(record, &state, domain));
    }
    Ok(Json(response))
}

fn receiver_response(
    record: &EmailReceiverRecord,
    state: &AppState,
    domain: Option<(String, mail_domains::Checks)>,
) -> EmailReceiverResponse {
    EmailReceiverResponse {
        id: record.id.to_string(),
        directory_id: record.directory_id.to_string(),
        display_name: record.display_name.clone(),
        worker_url: record.worker_url().map(str::to_owned),
        token_hint: record.inbound_token_hint.clone(),
        is_system: receivers::is_system(state, record),
        access: "member".to_owned(),
        enabled: record.enabled,
        is_active: mail_domains::receiver_is_live(record.enabled, domain.as_ref()),
        mx_passing: domain.as_ref().is_some_and(|(_, checks)| checks.mx),
        mail_domain: domain.map(|(name, _)| name),
        created_at: record.created_at.to_rfc3339(),
    }
}
