//! Read-only listing. Operators manage units until Surge directory roles exist.
use crate::{
    auth::AuthUser, error::ApiResult, models::email_receiver::EmailReceiverRecord, receivers,
    state::AppState,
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
    mail_domain: Option<String>,
    /// Staging endpoint herald drains recovered mail from, when configured.
    worker_url: Option<String>,
    /// Last characters of the inbound token, so a user can tell receivers apart.
    token_hint: String,
    /// True for the deployment receiver.
    is_system: bool,
    /// What the requesting user may do with this receiver.
    access: String,
    is_active: bool,
    created_at: String,
}

pub async fn list_email_receivers(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<Vec<EmailReceiverResponse>>> {
    let records = receivers::list_available(&state, user.id).await?;
    Ok(Json(
        records
            .iter()
            .map(|record| receiver_response(record, &state))
            .collect(),
    ))
}

fn receiver_response(record: &EmailReceiverRecord, state: &AppState) -> EmailReceiverResponse {
    EmailReceiverResponse {
        id: record.id.to_string(),
        directory_id: record.directory_id.to_string(),
        display_name: record.display_name.clone(),
        mail_domain: record.mail_domain.clone(),
        worker_url: record.worker_url().map(str::to_owned),
        token_hint: record.inbound_token_hint.clone(),
        is_system: receivers::is_system(state, record),
        access: "member".to_owned(),
        is_active: record.is_active,
        created_at: record.created_at.to_rfc3339(),
    }
}
