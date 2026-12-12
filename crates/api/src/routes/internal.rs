use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
};
use bytes::Bytes;

use crate::{
    error::{ApiResult, AppError},
    mail::{ingest_raw_mail, normalize_envelope, process_inbound_mail},
    receivers,
    state::AppState,
};

/// Header carrying the SMTP envelope recipient (`message.to` in the worker).
pub const ENVELOPE_TO_HEADER: &str = "X-Herald-Envelope-To";

/// Accept a raw message from a registered receiver.
///
/// The bearer token identifies *which* receiver is delivering. The resolved
/// receiver is recorded on the raw mail row, and its directory bounds delivery:
/// recipients are matched only against addresses held in that directory. The
/// mail path never looks up a domain or calls Pyratite.
///
/// The worker reports the SMTP envelope recipient in `X-Herald-Envelope-To`
/// (one address per header line; the header may repeat). When present it, not
/// the To/Cc/Bcc headers, decides delivery, so Bcc and mailing-list mail reach
/// the right mailbox. Without it (older worker builds) delivery falls back to
/// the headers.
pub async fn inbound_mail(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let token = bearer_token(&headers)?;
    let receiver = receivers::authenticate(&state, &token).await?;

    let r2_key = headers
        .get("X-R2-Key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let envelope = normalize_envelope(
        headers
            .get_all(ENVELOPE_TO_HEADER)
            .iter()
            .filter_map(|value| value.to_str().ok()),
    );

    let mail_id =
        ingest_raw_mail(&state, body, r2_key.as_deref(), Some(receiver.id), envelope).await?;

    tokio::spawn(process_inbound_mail(state, mail_id));

    Ok(StatusCode::OK)
}

fn bearer_token(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned)
        .ok_or_else(|| AppError::Unauthorized("missing receiver token".into()))
}
